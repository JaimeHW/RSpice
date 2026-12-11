//! Projections from every core result type into [`AnalysisResultDocument`].
//!
//! Each constructor takes the identity inputs explicitly — the analysis
//! instance, and for a post-process its parent — and returns a builder so the
//! caller can still attach the coordinate, topology fingerprint, and artifact
//! namespaces it owns. Nothing here infers identity from a result's contents.
//!
//! Every projection is fallible. A source result whose names, shapes, or values
//! cannot be represented exactly is rejected with
//! [`ResultDocumentError::SourceResult`] naming the offending series, never
//! reshaped into something that merely looks plausible.
//!
//! [`AnalysisResultDocument`]: super::AnalysisResultDocument

mod dc;
mod frequency_table;

use std::collections::{BTreeMap, HashSet};

use num_complex::Complex64;

use super::payload::{
    AcMatchContributorDocument, AcMatchPayload, AcPayload, AcSensitivityEntry,
    CompressionReportDocument, DcMatchContributorDocument, DcMatchPayload, DcSweepAxisDocument,
    DcSweepPayload, DigitalEventBus, DigitalEventPoint, DigitalEventTrace, DistortionPayload,
    DistortionProductSeries, DistortionProductTag, DistortionTone, EnvelopeCarrierDocument,
    EnvelopeContinuationDocument, EnvelopeNodeSpectrum, EnvelopePayload, FftMetricsDocument,
    FftPayload, FftSourceDocument, FloquetEvidenceDocument, FloquetOrbitTag, FourierPayload,
    HarmonicBalancePayload, HbReactiveSpectrumDocument, MonteCarloPayload,
    MonteCarloVariableStatistics, NamedObservable, NamedObservableSeries, NoiseContributionSeries,
    NoisePayload, NoiseSourceIdentityDocument, NyquistSample, OperatingPointPayload,
    OscillatorPhaseNoiseDocument, PNoiseBandwidth, PNoiseContribution, PNoiseContributor,
    PNoisePayload, PacConversionEntry, PacConversionMatrixDocument, PacPayload,
    PacRelativeSweepDocument, PacSidebandDescriptor, PoleZeroPayload, PortDocument,
    PortNoiseCovarianceNormalization, PortNoisePayload, PstbModeDocument, PstbPayload,
    PstbStabilityTag, PxfGroupDelaySample, PxfPayload, RealEventPoint, RealEventTrace,
    ResultPayload, RootSetEvidenceDocument, SParameterPayload, SensitivityElementTag,
    SensitivityEntry, SensitivityPayload, StabilityPayload, TransferFunctionPayload,
    TransientPayload, TwoPortNoiseEntry,
};
use super::{
    AnalysisResultDocument, AnalysisResultDocumentBuilder, AxisValues, ComplexSample,
    DeviceParameterSeries, DeviceStateSeries, ResultAxis, ResultAxisKind, ResultDocumentError,
    ResultScalar, ResultSignal, ScalarUnavailability, ScalarValue, SeriesAvailability,
    SeriesQualifier, SeriesValues,
};
use crate::Value;
use crate::analysis::ac::AcResult;
use crate::analysis::acmatch::AcMatchResult;
use crate::analysis::dcmatch::DcMatchResult;
use crate::analysis::distortion::{DistortionAnalysisResult, DistortionPointResult};
use crate::analysis::fourier::{FourierResult, HarmonicComponent};
use crate::analysis::harmonic_balance::HbResult;
use crate::analysis::measure_signals::impulse_observation::current_parameter;
use crate::analysis::monte_carlo::{
    MeanConfidenceInterval, MeanConfidenceMethod, MonteCarloResult,
};
use crate::analysis::noise::NoiseResult;
use crate::analysis::pac::PacResult;
use crate::analysis::pnoise::{PhaseNoisePoint, PnoiseResult};
use crate::analysis::pole_zero::PoleZeroResult;
use crate::analysis::pss::PssResult;
use crate::analysis::pxf::PxfResult;
use crate::analysis::s_param::{PortNoiseAssembly, SParameterResult};
use crate::analysis::sensitivity::{AcSensitivityResult, SensitivityResult, SensitivityValue};
use crate::analysis::stb::StbResult;
use crate::analysis::transfer::{SweptTransferResult, TransferFunctionResult};
use crate::circuit::DeviceOpReport;
use crate::engine::waveform::TransientCompressionReport;
use crate::engine::{
    DcSweepPointResult, DigitalBusDeclaration, DigitalTrace, TransientFftResult, TransientResult,
    validate_digital_bus_table,
};
use crate::engine::{EnvelopeResult, PeriodicNoiseResult, PeriodicStabilityResult};
use crate::execution::plan::AnalysisInstanceId;
use crate::execution::schema::{
    SignalDescriptor, SignalKind, SignalOwner, SignalShape, SignalUnit, SignalValueType,
};
use crate::result_scalar::{
    boolean_scalar, count_scalar, derived_metric_scalar, real_or_unbounded_scalar, real_scalar,
};
use crate::solver::{InstanceUnknown, SimulationResult};

pub(super) mod hbxf;
pub(super) mod psp;
pub(super) mod quasi_periodic;
mod transient_rows;

pub use transient_rows::{
    HeldColumns, TransientColumns, TransientDocumentStream, TransientRowPlan, TransientRows,
    TransientStreamError,
};

//=============================================================================
// Shared helpers
//=============================================================================

fn source_error(location: &'static str, detail: impl Into<String>) -> ResultDocumentError {
    ResultDocumentError::SourceResult {
        location,
        detail: detail.into(),
    }
}

/// How one result signal is classified: what kind of quantity it is, its
/// unit, its scalar type, its shape, and which part of the run owns it.
struct SignalClassification {
    kind: SignalKind,
    unit: SignalUnit,
    value_type: SignalValueType,
    shape: SignalShape,
    owner: SignalOwner,
}

fn descriptor(
    location: &'static str,
    canonical: String,
    display: String,
    classification: SignalClassification,
) -> Result<SignalDescriptor, ResultDocumentError> {
    let SignalClassification {
        kind,
        unit,
        value_type,
        shape,
        owner,
    } = classification;
    SignalDescriptor::new(canonical, display, kind, unit, value_type, shape, owner)
        .map_err(|error| source_error(location, error.to_string()))
}

fn series_shape(point_count: usize) -> SignalShape {
    if point_count == 1 {
        SignalShape::Scalar
    } else {
        SignalShape::Vector
    }
}

fn voltage_descriptor(
    location: &'static str,
    node: &str,
    value_type: SignalValueType,
    point_count: usize,
) -> Result<SignalDescriptor, ResultDocumentError> {
    descriptor(
        location,
        format!("v({node})"),
        format!("V({node})"),
        SignalClassification {
            kind: SignalKind::Voltage,
            unit: SignalUnit::Volt,
            value_type,
            shape: series_shape(point_count),
            owner: SignalOwner::Node(node.to_owned()),
        },
    )
}

/// A real node value in its discipline's units: volts, or `units` where the
/// node's potential is not a voltage (`K` on a thermal net).
fn potential_descriptor(
    location: &'static str,
    node: &str,
    units: Option<&str>,
    point_count: usize,
) -> Result<SignalDescriptor, ResultDocumentError> {
    descriptor(
        location,
        format!("v({node})"),
        format!("V({node})"),
        SignalClassification {
            kind: SignalKind::Voltage,
            unit: units.map_or(SignalUnit::Volt, |units| {
                SignalUnit::Custom(units.to_owned())
            }),
            value_type: SignalValueType::Real,
            shape: series_shape(point_count),
            owner: SignalOwner::Node(node.to_owned()),
        },
    )
}

fn current_descriptor(
    location: &'static str,
    branch: &str,
    value_type: SignalValueType,
    point_count: usize,
) -> Result<SignalDescriptor, ResultDocumentError> {
    descriptor(
        location,
        format!("i({branch})"),
        format!("I({branch})"),
        SignalClassification {
            kind: SignalKind::Current,
            unit: SignalUnit::Ampere,
            value_type,
            shape: series_shape(point_count),
            owner: SignalOwner::Branch(branch.to_owned()),
        },
    )
}

fn analysis_descriptor(
    location: &'static str,
    canonical: &str,
    display: &str,
    unit: SignalUnit,
    value_type: SignalValueType,
    point_count: usize,
) -> Result<SignalDescriptor, ResultDocumentError> {
    descriptor(
        location,
        canonical.to_owned(),
        display.to_owned(),
        SignalClassification {
            kind: SignalKind::Scalar,
            unit,
            value_type,
            shape: series_shape(point_count),
            owner: SignalOwner::Analysis,
        },
    )
}

fn finite_samples(
    location: &'static str,
    name: &str,
    values: &[Value],
) -> Result<Vec<Option<f64>>, ResultDocumentError> {
    let mut samples = Vec::with_capacity(values.len());
    for (index, value) in values.iter().enumerate() {
        if !value.is_finite() {
            return Err(source_error(
                location,
                format!("'{name}' sample {index} is {value}, which JSON cannot represent"),
            ));
        }
        samples.push(Some(*value));
    }
    Ok(samples)
}

fn finite_complex_samples(
    location: &'static str,
    name: &str,
    values: &[Complex64],
) -> Result<Vec<Option<ComplexSample>>, ResultDocumentError> {
    let mut samples = Vec::with_capacity(values.len());
    for (index, value) in values.iter().enumerate() {
        if !value.re.is_finite() || !value.im.is_finite() {
            return Err(source_error(
                location,
                format!("'{name}' sample {index} is not finite"),
            ));
        }
        samples.push(Some(ComplexSample::new(value.re, value.im)));
    }
    Ok(samples)
}

fn finite_axis(
    location: &'static str,
    name: &str,
    values: &[Value],
) -> Result<Vec<f64>, ResultDocumentError> {
    for (index, value) in values.iter().enumerate() {
        if !value.is_finite() {
            return Err(source_error(
                location,
                format!("axis '{name}' coordinate {index} is {value}"),
            ));
        }
    }
    Ok(values.to_vec())
}

/// Project a run's bus declarations onto the document's spelling of one.
///
/// The table is judged against the traces it declares over *before* it is
/// published rather than only when the finished document validates itself, so
/// a producer that declares a bus over a node it did not retain is told which
/// bus and which member at the point it made the mistake.
fn digital_bus_documents(
    location: &'static str,
    buses: &[DigitalBusDeclaration],
    digital_traces: &[DigitalTrace],
) -> Result<Vec<DigitalEventBus>, ResultDocumentError> {
    if buses.is_empty() {
        return Ok(Vec::new());
    }
    validate_digital_bus_table(
        buses,
        digital_traces.iter().map(|trace| trace.node_name.as_str()),
    )
    .map_err(|error| source_error(location, error.to_string()))?;
    Ok(buses.iter().map(DigitalEventBus::from).collect())
}

/// A statistic the producing result reports as `NaN` when it is undefined.
fn defined_or_missing(value: Value) -> Option<f64> {
    value.is_finite().then_some(value)
}

/// Complex payload entries, which are always present: a payload table is not a
/// signal series and has no validity mask to record absence in.
fn finite_complex_entries(
    location: &'static str,
    name: &str,
    values: &[Complex64],
) -> Result<Vec<ComplexSample>, ResultDocumentError> {
    values
        .iter()
        .map(|value| {
            if value.re.is_finite() && value.im.is_finite() {
                Ok(ComplexSample::new(value.re, value.im))
            } else {
                Err(source_error(location, format!("'{name}' entry is {value}")))
            }
        })
        .collect()
}

fn volt_squared_per_hertz() -> SignalUnit {
    SignalUnit::Custom("V^2/Hz".to_owned())
}

fn ampere_squared_per_hertz() -> SignalUnit {
    SignalUnit::Custom("A^2/Hz".to_owned())
}

fn input_noise_density_unit(
    quantity: Option<crate::analysis::noise::NoiseInputQuantity>,
) -> SignalUnit {
    match quantity {
        Some(crate::analysis::noise::NoiseInputQuantity::Current) => ampere_squared_per_hertz(),
        _ => volt_squared_per_hertz(),
    }
}

fn percent() -> SignalUnit {
    SignalUnit::Custom("percent".to_owned())
}

fn dbc_per_hertz() -> SignalUnit {
    SignalUnit::Custom("dBc/Hz".to_owned())
}

fn require_named_columns(
    location: &'static str,
    role: &str,
    names: &[String],
    values: usize,
) -> Result<(), ResultDocumentError> {
    if names.len() != values {
        return Err(source_error(
            location,
            format!("{role} has {values} columns but {} names", names.len()),
        ));
    }
    if let Some(index) = names.iter().position(|name| name.trim().is_empty()) {
        return Err(source_error(
            location,
            format!("{role} column {index} has no name"),
        ));
    }
    Ok(())
}

/// The unit a module's `units` text states, in the vocabulary a result
/// document carries; text it has no name for is kept as written.
fn stated_unit(units: &str) -> Option<SignalUnit> {
    let units = units.trim();
    Some(match units {
        "" => return None,
        "V" => SignalUnit::Volt,
        "A" => SignalUnit::Ampere,
        "S" | "A/V" | "mho" => SignalUnit::Siemens,
        "Ohm" | "ohm" | "Ohms" | "ohms" => SignalUnit::Ohm,
        "W" => SignalUnit::Watt,
        "Hz" => SignalUnit::Hertz,
        "s" => SignalUnit::Second,
        _ => SignalUnit::Custom(units.to_owned()),
    })
}

/// The branch names a result solved, lower case, for [`device_parameter_unit`].
fn solved_branch_names<'a>(names: impl IntoIterator<Item = &'a str>) -> HashSet<String> {
    names
        .into_iter()
        .map(|name| name.trim().to_ascii_lowercase())
        .collect()
}

/// The unit of a device-parameter series, as the output layer classifies the
/// parameter wherever it reads one.
///
/// A lead current (`@q1[ic]`) is a current, and so is a parameter whose
/// `device:param` spelling names a branch the result solved: a metered
/// Verilog-A terminal, `@x1[iout]`, is the branch of its zero-volt meter
/// whatever the length of its label. Both are in amperes. No other device
/// parameter declares a unit, so none is claimed for it.
fn device_parameter_unit(
    device: &str,
    parameter: &str,
    solved_branches: &HashSet<String>,
) -> Option<SignalUnit> {
    let metered = || {
        solved_branches
            .contains(&format!("{}:{}", device.trim(), parameter.trim()).to_ascii_lowercase())
    };
    (current_parameter(parameter) || metered()).then_some(SignalUnit::Ampere)
}

/// Build one device-state history per device seen in the supplied reports.
///
/// A device that is absent from one report keeps its column and records an
/// absent region and absent parameter values at that point.
fn device_states_from_reports(
    location: &'static str,
    reports: &[&DeviceOpReport],
    solved_branches: &HashSet<String>,
) -> Result<Vec<DeviceStateSeries>, ResultDocumentError> {
    let point_count = reports.len();
    let mut order: Vec<String> = Vec::new();
    let mut kinds: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut parameter_order: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // The units and description a module states for a quantity it reports.
    let mut stated: BTreeMap<(String, String), (Option<SignalUnit>, Option<String>)> =
        BTreeMap::new();
    for report in reports {
        for entry in &report.entries {
            if entry.name.trim().is_empty() {
                return Err(source_error(
                    location,
                    "a device operating-point entry has no name",
                ));
            }
            let key = entry.name.to_ascii_lowercase();
            if !kinds.contains_key(&key) {
                order.push(key.clone());
                kinds.insert(key.clone(), Some(entry.family().to_owned()));
                parameter_order.insert(key.clone(), Vec::new());
            }
            let parameters = parameter_order
                .get_mut(&key)
                .ok_or_else(|| source_error(location, "device parameter order lost its device"))?;
            for (parameter, _, _) in entry.quantities() {
                if !parameters.iter().any(|known| known.as_str() == parameter) {
                    parameters.push(parameter.to_owned());
                }
            }
            for quantity in entry.module.iter().flat_map(|module| &module.quantities) {
                stated
                    .entry((key.clone(), quantity.name.clone()))
                    .or_insert_with(|| {
                        (
                            stated_unit(&quantity.units),
                            (!quantity.description.is_empty())
                                .then(|| quantity.description.clone()),
                        )
                    });
            }
        }
    }

    let mut states = Vec::with_capacity(order.len());
    for key in order {
        let parameters = parameter_order
            .get(&key)
            .ok_or_else(|| source_error(location, "device parameter order lost its device"))?;
        let mut regions = Vec::with_capacity(point_count);
        let mut columns: Vec<Vec<Option<f64>>> = parameters
            .iter()
            .map(|_| Vec::with_capacity(point_count))
            .collect();
        let mut display_name = key.clone();
        for report in reports {
            let entry = report
                .entries
                .iter()
                .find(|entry| entry.name.eq_ignore_ascii_case(&key));
            match entry {
                Some(entry) => {
                    display_name = entry.name.clone();
                    regions.push(entry.region.map(str::to_owned));
                    for (index, parameter) in parameters.iter().enumerate() {
                        let value = entry
                            .quantities()
                            .find(|(name, _, _)| *name == parameter.as_str())
                            .map(|(_, value, _)| value);
                        let value = match value {
                            Some(value) if !value.is_finite() => {
                                return Err(source_error(
                                    location,
                                    format!("device '{key}' parameter '{parameter}' is {value}"),
                                ));
                            }
                            other => other,
                        };
                        columns
                            .get_mut(index)
                            .ok_or_else(|| {
                                source_error(location, "device parameter column vanished")
                            })?
                            .push(value);
                    }
                }
                None => {
                    regions.push(None);
                    for column in &mut columns {
                        column.push(None);
                    }
                }
            }
        }
        let device_kind = kinds.get(&key).cloned().flatten();
        let parameters = parameters
            .iter()
            .zip(columns)
            .map(|(name, values)| {
                let (unit, description) = match stated.get(&(key.clone(), name.clone())) {
                    Some((unit, description)) => (unit.clone(), description.clone()),
                    None => (
                        device_parameter_unit(&display_name, name, solved_branches),
                        None,
                    ),
                };
                DeviceParameterSeries {
                    unit,
                    description,
                    name: name.clone(),
                    availability: SeriesAvailability::Available,
                    values,
                }
            })
            .collect();
        states.push(DeviceStateSeries::new(
            display_name,
            device_kind,
            regions,
            parameters,
        )?);
    }
    Ok(states)
}

//=============================================================================
// Constructors
//=============================================================================

impl AnalysisResultDocument {
    /// Project one converged operating point.
    pub fn from_operating_point(
        analysis: AnalysisInstanceId,
        result: &SimulationResult,
        device_report: Option<&DeviceOpReport>,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "operating-point result";
        require_named_columns(
            LOCATION,
            "operating-point node voltages",
            &result.node_names,
            result.node_voltages.len(),
        )?;
        require_named_columns(
            LOCATION,
            "operating-point branch currents",
            &result.branch_names,
            result.branch_currents.len(),
        )?;

        let mut signals = Vec::new();
        let mut instance_currents = Vec::new();
        // An event-only net gets no voltage descriptor at all, exactly as it
        // gets none in a transient document: a descriptor promises the signal
        // exists and this run chose what to keep of it, and the voltage of a
        // net that carries events does not exist. Its slot in `node_voltages`
        // holds the placeholder row's number, which is why it cannot simply
        // be projected.
        for (index, (name, value)) in result
            .node_names
            .iter()
            .zip(&result.node_voltages)
            .enumerate()
        {
            if result.event_only_node_kind(index).is_some() {
                continue;
            }
            let samples = SeriesValues::Real {
                samples: finite_samples(LOCATION, name, std::slice::from_ref(value))?,
            };
            // A Verilog-A instance's own unknowns are listed as the
            // operating-point projection lists them.
            let (descriptor, listed) = match result.instance_unknown(index) {
                None => (
                    potential_descriptor(LOCATION, name, result.potential_units(index), 1)?,
                    &mut signals,
                ),
                Some(InstanceUnknown::BranchCurrent) => (
                    current_descriptor(LOCATION, name, SignalValueType::Real, 1)?,
                    &mut instance_currents,
                ),
                Some(InstanceUnknown::Private) => continue,
            };
            listed.push(ResultSignal::new(
                descriptor,
                None,
                SeriesAvailability::Available,
                samples,
            )?);
        }
        for (name, value) in result.branch_names.iter().zip(&result.branch_currents) {
            signals.push(ResultSignal::new(
                current_descriptor(LOCATION, name, SignalValueType::Real, 1)?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real {
                    samples: finite_samples(LOCATION, name, std::slice::from_ref(value))?,
                },
            )?);
        }
        signals.append(&mut instance_currents);

        let mut observables = Vec::with_capacity(result.dc_observables.len());
        for (name, value) in &result.dc_observables {
            if !value.is_finite() {
                return Err(source_error(
                    LOCATION,
                    format!("observable '{name}' is {value}"),
                ));
            }
            observables.push(NamedObservable {
                name: name.clone(),
                unit: None,
                value: Some(*value),
            });
        }

        let device_states = match device_report {
            Some(report) => device_states_from_reports(
                LOCATION,
                &[report],
                &solved_branch_names(result.branch_names.iter().map(String::as_str)),
            )?,
            None => Vec::new(),
        };

        Ok(Self::builder(
            analysis,
            ResultPayload::Op(OperatingPointPayload { observables }),
            1,
        )
        .signals(signals)
        .device_states(device_states))
    }

    /// Project one `.DC` card with every authored sweep axis it declares.
    ///
    /// `axes` runs outermost first. A nested `.DC v1 ... v2 ...` card re-runs
    /// the inner sweep for every outer value, so the point list is the
    /// row-major flattening of that grid and every axis is published: dropping
    /// the outer source would leave a result whose points cannot be told
    /// apart.
    pub fn from_nested_dc_sweep(
        analysis: AnalysisInstanceId,
        axes: &[DcSweepAxisDocument],
        points: &[DcSweepPointResult],
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "DC sweep result";
        let (sweep_variable, sweep_unit) = match axes.last() {
            Some(axis) => (axis.name.clone(), axis.unit.clone()),
            None => {
                return Err(source_error(
                    LOCATION,
                    "a DC sweep must name at least one sweep variable",
                ));
            }
        };
        let declared = axes
            .iter()
            .try_fold(1usize, |product, axis| {
                product.checked_mul(axis.value_count)
            })
            .ok_or_else(|| source_error(LOCATION, "the declared DC sweep grid overflows"))?;
        if declared != points.len() {
            return Err(source_error(
                LOCATION,
                format!(
                    "the declared DC sweep grid has {declared} points but the result has {}",
                    points.len()
                ),
            ));
        }
        let first = points
            .first()
            .ok_or_else(|| source_error(LOCATION, "a DC sweep needs at least one point"))?;
        let point_count = points.len();
        let node_names = &first.result.node_names;
        let branch_names = &first.result.branch_names;
        require_named_columns(
            LOCATION,
            "DC sweep node voltages",
            node_names,
            first.result.node_voltages.len(),
        )?;
        require_named_columns(
            LOCATION,
            "DC sweep branch currents",
            branch_names,
            first.result.branch_currents.len(),
        )?;
        for point in points {
            if &point.result.node_names != node_names || &point.result.branch_names != branch_names
            {
                return Err(source_error(
                    LOCATION,
                    "DC sweep points do not share one signal schema",
                ));
            }
        }

        let sweep_values = points
            .iter()
            .map(|point| point.sweep_value)
            .collect::<Vec<_>>();
        let axis = ResultAxis::new(
            format!("sweep:{sweep_variable}"),
            sweep_variable.as_str(),
            ResultAxisKind::SweepValue,
            sweep_unit,
            AxisValues::Real {
                values: finite_axis(LOCATION, &sweep_variable, &sweep_values)?,
            },
        )?;

        let mut signals = Vec::with_capacity(node_names.len() + branch_names.len());
        let mut instance_currents = Vec::new();
        for (index, name) in node_names.iter().enumerate() {
            // Absent at every point, for the reason the operating-point
            // builder above gives: the sweep publishes no voltage for a net
            // only the event domain resolves.
            if first.result.event_only_node_kind(index).is_some() {
                continue;
            }
            let instance_unknown = first.result.instance_unknown(index);
            if instance_unknown == Some(InstanceUnknown::Private) {
                continue;
            }
            let column = points
                .iter()
                .map(|point| {
                    point
                        .result
                        .node_voltages
                        .get(index)
                        .copied()
                        .ok_or_else(|| {
                            source_error(
                                LOCATION,
                                format!("node '{name}' is missing at a sweep point"),
                            )
                        })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let samples = SeriesValues::Real {
                samples: finite_samples(LOCATION, name, &column)?,
            };
            let (descriptor, listed) = if instance_unknown.is_some() {
                (
                    current_descriptor(LOCATION, name, SignalValueType::Real, point_count)?,
                    &mut instance_currents,
                )
            } else {
                (
                    potential_descriptor(
                        LOCATION,
                        name,
                        first.result.potential_units(index),
                        point_count,
                    )?,
                    &mut signals,
                )
            };
            listed.push(ResultSignal::new(
                descriptor,
                None,
                SeriesAvailability::Available,
                samples,
            )?);
        }
        for (index, name) in branch_names.iter().enumerate() {
            let column = points
                .iter()
                .map(|point| {
                    point
                        .result
                        .branch_currents
                        .get(index)
                        .copied()
                        .ok_or_else(|| {
                            source_error(
                                LOCATION,
                                format!("branch '{name}' is missing at a sweep point"),
                            )
                        })
                })
                .collect::<Result<Vec<_>, _>>()?;
            signals.push(ResultSignal::new(
                current_descriptor(LOCATION, name, SignalValueType::Real, point_count)?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real {
                    samples: finite_samples(LOCATION, name, &column)?,
                },
            )?);
        }
        signals.append(&mut instance_currents);

        let mut observable_names: Vec<String> = Vec::new();
        for point in points {
            for (name, _) in &point.result.dc_observables {
                if !observable_names.iter().any(|known| known == name) {
                    observable_names.push(name.clone());
                }
            }
        }
        let mut observables = Vec::with_capacity(observable_names.len());
        for name in observable_names {
            let mut values = Vec::with_capacity(point_count);
            for point in points {
                let value = point.result.try_dc_observable_named(&name);
                if let Some(value) = value
                    && !value.is_finite()
                {
                    return Err(source_error(
                        LOCATION,
                        format!("observable '{name}' is {value}"),
                    ));
                }
                values.push(value);
            }
            observables.push(NamedObservableSeries {
                name,
                unit: None,
                values,
            });
        }

        let reports = points
            .iter()
            .map(|point| &point.device_op_report)
            .collect::<Vec<_>>();
        let device_states = device_states_from_reports(
            LOCATION,
            &reports,
            &solved_branch_names(branch_names.iter().map(String::as_str)),
        )?;

        Ok(Self::builder(
            analysis,
            ResultPayload::Dc(DcSweepPayload {
                sweep_variables: axes.to_vec(),
                observables,
            }),
            point_count,
        )
        .axis(axis)
        .signals(signals)
        .device_states(device_states))
    }

    /// Project one AC small-signal frequency sweep.
    pub fn from_ac(
        analysis: AnalysisInstanceId,
        points: &[AcResult],
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        Self::ac_projection(analysis, points, &crate::NoAbort)
    }

    fn ac_projection(
        analysis: AnalysisInstanceId,
        points: &[AcResult],
        abort: &dyn crate::AbortSignal,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "AC result";
        let (axis, signals) = complex_frequency_sweep_with_abort(
            LOCATION,
            points,
            |point| point.frequency,
            |point| (&point.node_names, &point.voltages),
            |point| (&point.branch_names, &point.currents),
            None,
            abort,
        )?;
        let point_count = points.len();
        Ok(Self::builder(
            analysis,
            ResultPayload::Ac(AcPayload::default()),
            point_count,
        )
        .axis(axis)
        .signals(signals))
    }

    /// Project one transient result and, optionally, its compression report.
    pub fn from_transient(
        analysis: AnalysisInstanceId,
        result: &TransientResult,
        compression: Option<&TransientCompressionReport>,
        fft_children: Vec<super::payload::FftChildReference>,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "transient result";
        result
            .validate_impulses()
            .map_err(|detail| source_error(LOCATION, detail))?;
        let point_count = result.time.len();
        if point_count == 0 {
            return Err(source_error(
                LOCATION,
                "a transient needs at least one sample",
            ));
        }
        if result.step_sizes.len() != point_count {
            return Err(source_error(
                LOCATION,
                format!(
                    "transient step sizes have {} entries for {point_count} samples",
                    result.step_sizes.len()
                ),
            ));
        }
        require_named_columns(
            LOCATION,
            "transient node voltages",
            &result.node_names,
            result.voltages.len(),
        )?;
        require_named_columns(
            LOCATION,
            "transient branch currents",
            &result.branch_names,
            result.branch_currents.len(),
        )?;

        let axis = ResultAxis::new(
            "time",
            "Time",
            ResultAxisKind::Time,
            SignalUnit::Second,
            AxisValues::Real {
                values: finite_axis(LOCATION, "time", &result.time)?,
            },
        )?;

        let mut signals = Vec::with_capacity(result.voltages.len() + result.branch_currents.len());
        for named in transient_inventory(LOCATION, result, point_count)? {
            signals.push(projected_real_series(
                LOCATION,
                named.descriptor,
                named.name,
                named.waveform,
                point_count,
            )?);
        }

        let mut store_traces = Vec::with_capacity(result.store_traces.len());
        for trace in &result.store_traces {
            if trace.values.len() != point_count {
                return Err(source_error(
                    LOCATION,
                    format!(
                        "store trace '{}' has {} samples for {point_count} times",
                        trace.name,
                        trace.values.len()
                    ),
                ));
            }
            store_traces.push(NamedObservableSeries {
                name: trace.name.clone(),
                unit: None,
                values: finite_samples(LOCATION, &trace.name, &trace.values)?,
            });
        }

        let device_states = transient_device_states(LOCATION, result, |trace| {
            if trace.values.len() != point_count {
                return Err(source_error(
                    LOCATION,
                    format!(
                        "device trace '{}:{}' has {} samples for {point_count} times",
                        trace.device_name,
                        trace.parameter,
                        trace.values.len()
                    ),
                ));
            }
            finite_samples(LOCATION, &trace.parameter, &trace.values)
        })?;

        let mut digital_traces = Vec::with_capacity(result.digital_traces.len());
        for trace in &result.digital_traces {
            let mut points = Vec::with_capacity(trace.points.len());
            for point in &trace.points {
                if !point.time.is_finite() {
                    return Err(source_error(
                        LOCATION,
                        format!(
                            "digital trace '{}' has a non-finite event time",
                            trace.node_name
                        ),
                    ));
                }
                points.push(DigitalEventPoint {
                    time: point.time,
                    state: point.value.state.into(),
                    strength: point.value.strength.into(),
                });
            }
            digital_traces.push(DigitalEventTrace {
                node_name: trace.node_name.clone(),
                points,
                hdl_time_precision: trace.hdl_time_precision,
            });
        }

        let mut real_traces = Vec::with_capacity(result.real_traces.len());
        for trace in &result.real_traces {
            let mut points = Vec::with_capacity(trace.points.len());
            for point in &trace.points {
                if !point.time.is_finite() || !point.value.is_finite() {
                    return Err(source_error(
                        LOCATION,
                        format!(
                            "real event trace '{}' has a non-finite sample",
                            trace.node_name
                        ),
                    ));
                }
                points.push(RealEventPoint {
                    time: point.time,
                    value: point.value,
                });
            }
            real_traces.push(RealEventTrace {
                node_name: trace.node_name.clone(),
                points,
            });
        }

        let payload = TransientPayload {
            voltage_impulses: result.voltage_impulses.clone(),
            current_impulses: result.current_impulses.clone(),
            step_sizes: finite_axis(LOCATION, "step size", &result.step_sizes)?,
            store_traces,
            digital_traces,
            digital_buses: digital_bus_documents(
                LOCATION,
                &result.digital_buses,
                &result.digital_traces,
            )?,
            real_traces,
            hdl_sources: result.hdl_sources.iter().map(Into::into).collect(),
            fft_children,
            compression: compression.map(CompressionReportDocument::from),
        };

        Ok(
            Self::builder(analysis, ResultPayload::Tran(payload), point_count)
                .axis(axis)
                .signals(signals)
                .device_states(device_states)
                .scalars(transient_scalars(result)?),
        )
    }

    /// Project one noise sweep.
    pub fn from_noise(
        analysis: AnalysisInstanceId,
        points: &[NoiseResult],
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        Self::noise_projection(analysis, points, &crate::NoAbort)
    }

    fn noise_projection(
        analysis: AnalysisInstanceId,
        points: &[NoiseResult],
        abort: &dyn crate::AbortSignal,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "noise result";
        let first = points
            .first()
            .ok_or_else(|| source_error(LOCATION, "a noise sweep needs at least one point"))?;
        if points
            .iter()
            .any(|point| point.input_quantity != first.input_quantity)
        {
            return Err(source_error(
                LOCATION,
                "noise points disagree on the input quantity",
            ));
        }
        let point_count = points.len();
        let (axis, mut signals) = complex_frequency_sweep_with_abort(
            LOCATION,
            points,
            |point| point.frequency,
            |point| (&point.node_names, &point.voltages),
            |point| (&point.branch_names, &point.currents),
            None,
            abort,
        )?;

        /// A total-noise channel: its signal name, its display label, the
        /// unit it is reported in, and how to read it off one noise point.
        type NoiseTotalChannel = (
            &'static str,
            &'static str,
            SignalUnit,
            fn(&NoiseResult) -> Value,
        );

        let totals: [NoiseTotalChannel; 3] = [
            (
                "onoise_spectrum",
                "ONOISE",
                volt_squared_per_hertz(),
                |point| point.output_noise_density,
            ),
            (
                "inoise_spectrum",
                "INOISE",
                input_noise_density_unit(first.input_quantity),
                |point| point.input_referred_density,
            ),
            (
                "input_gain_squared",
                "GAIN^2",
                if first.input_quantity == Some(crate::analysis::noise::NoiseInputQuantity::Current)
                {
                    SignalUnit::Custom("ohm^2".into())
                } else {
                    SignalUnit::Dimensionless
                },
                |point| point.input_gain_squared,
            ),
        ];
        for (canonical, display, unit, extract) in totals {
            super::check_abort(abort)?;
            let column = points.iter().map(extract).collect::<Vec<_>>();
            signals.push(ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    canonical,
                    display,
                    unit,
                    SignalValueType::Real,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real {
                    samples: finite_samples(LOCATION, canonical, &column)?,
                },
            )?);
        }

        let mut catalog = Vec::with_capacity(first.contribution_catalog.len());
        for identity in &first.contribution_catalog {
            super::check_abort(abort)?;
            catalog.push(NoiseSourceIdentityDocument {
                device: identity.device.clone(),
                mechanism: identity.mechanism.clone(),
            });
        }

        let mut order: Vec<(String, Option<String>)> = Vec::new();
        for point in points {
            super::check_abort(abort)?;
            for contribution in &point.contributions {
                super::check_abort(abort)?;
                let key = (
                    contribution.identity.device.clone(),
                    contribution.identity.mechanism.clone(),
                );
                if !order.contains(&key) {
                    order.push(key);
                }
            }
        }
        let mut contributions = Vec::with_capacity(order.len());
        for (device, mechanism) in order {
            super::check_abort(abort)?;
            let mut mechanism_kind = None;
            let mut output = Vec::with_capacity(point_count);
            let mut input = Vec::with_capacity(point_count);
            let mut share = Vec::with_capacity(point_count);
            for point in points {
                super::check_abort(abort)?;
                // A generated model's unlabelled noise calls on one branch
                // repeat their mechanism's identity; the repeats are
                // independent, so their powers and shares sum under it.
                let mut found = point
                    .contributions
                    .iter()
                    .filter(|contribution| {
                        contribution.identity.device == device
                            && contribution.identity.mechanism == mechanism
                    })
                    .peekable();
                match found.peek() {
                    Some(first) => {
                        mechanism_kind = Some(first.noise_type.into());
                        let mut sums = [0.0; 3];
                        for contribution in found {
                            for (value, sum) in [
                                contribution.output_contribution,
                                contribution.input_contribution,
                                contribution.percentage,
                            ]
                            .into_iter()
                            .zip(&mut sums)
                            {
                                if !value.is_finite() {
                                    return Err(source_error(
                                        LOCATION,
                                        format!("noise contribution of '{device}' is {value}"),
                                    ));
                                }
                                *sum += value;
                            }
                        }
                        for (sum, column) in
                            sums.into_iter().zip([&mut output, &mut input, &mut share])
                        {
                            column.push(Some(sum));
                        }
                    }
                    None => {
                        output.push(None);
                        input.push(None);
                        share.push(None);
                    }
                }
            }
            let mechanism_kind = mechanism_kind.ok_or_else(|| {
                source_error(
                    LOCATION,
                    format!("noise contributor '{device}' has no samples"),
                )
            })?;
            contributions.push(NoiseContributionSeries {
                identity: NoiseSourceIdentityDocument { device, mechanism },
                mechanism_kind,
                output_contribution: output,
                input_contribution: input,
                percentage: share,
            });
        }

        let payload = NoisePayload {
            contribution_catalog: catalog,
            mechanisms_unavailable: first.mechanisms_unavailable.clone(),
            contributions,
        };
        Ok(
            Self::builder(analysis, ResultPayload::Noise(payload), point_count)
                .axis(axis)
                .signals(signals),
        )
    }

    /// Project one S-parameter sweep.
    pub fn from_s_parameters(
        analysis: AnalysisInstanceId,
        result: &SParameterResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "S-parameter result";
        if result.data.is_empty() {
            return Err(source_error(
                LOCATION,
                "an S-parameter sweep needs at least one frequency",
            ));
        }
        if result.ports.len() != result.num_ports {
            return Err(source_error(
                LOCATION,
                "the port list disagrees with the declared port count",
            ));
        }
        let point_count = result.data.len();
        let frequencies = result
            .data
            .iter()
            .map(|matrix| matrix.frequency)
            .collect::<Vec<_>>();
        let axis = ResultAxis::new(
            "frequency",
            "Frequency",
            ResultAxisKind::Frequency,
            SignalUnit::Hertz,
            AxisValues::Real {
                values: finite_axis(LOCATION, "frequency", &frequencies)?,
            },
        )?;

        let mut signals = Vec::with_capacity(result.num_ports * result.num_ports);
        for row in 1..=result.num_ports {
            for column in 1..=result.num_ports {
                let name = format!("s({row},{column})");
                let values = result
                    .data
                    .iter()
                    .map(|matrix| matrix.get(row, column))
                    .collect::<Vec<_>>();
                signals.push(ResultSignal::new(
                    analysis_descriptor(
                        LOCATION,
                        &name,
                        &format!("S({row},{column})"),
                        SignalUnit::Dimensionless,
                        SignalValueType::Complex,
                        point_count,
                    )?,
                    None,
                    SeriesAvailability::Available,
                    SeriesValues::Complex {
                        samples: finite_complex_samples(LOCATION, &name, &values)?,
                    },
                )?);
            }
        }

        let payload = SParameterPayload {
            reference_impedance: result.z0,
            ports: result
                .ports
                .iter()
                .map(|port| PortDocument {
                    number: port.number,
                    node_positive: port.node_pos.clone(),
                    node_negative: port.node_neg.clone(),
                    reference_impedance: port.z0,
                })
                .collect(),
            angular_frequencies: result.data.iter().map(|matrix| matrix.omega).collect(),
        };

        Ok(
            Self::builder(analysis, ResultPayload::Sp(payload), point_count)
                .axis(axis)
                .signals(signals),
        )
    }

    /// Project one port-noise correlation sweep with its provenance.
    ///
    /// The analysis identity is the `.SP` card that produced it, because
    /// port-noise is that card's optional second result.
    ///
    /// The whole assembly is projected, not only its covariance: the
    /// temperature the sweep was evaluated at, the `4kT` thermal reference the
    /// covariance is normalized against, and — for a two-port network — the
    /// standard noise figures derived from it are all evidence a consumer
    /// cannot recover from the matrix alone.
    pub fn from_port_noise(
        analysis: AnalysisInstanceId,
        assembly: &PortNoiseAssembly,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "port-noise result";
        let points = assembly.points.as_slice();
        let first = points
            .first()
            .ok_or_else(|| source_error(LOCATION, "a port-noise sweep needs at least one point"))?;
        let port_count = first.current_correlation.len();
        let point_count = points.len();
        for point in points {
            if point.current_correlation.len() != port_count
                || point
                    .current_correlation
                    .iter()
                    .any(|row| row.len() != port_count)
            {
                return Err(source_error(
                    LOCATION,
                    "port-noise correlation matrices are not square and uniform",
                ));
            }
        }
        let frequencies = points
            .iter()
            .map(|point| point.frequency)
            .collect::<Vec<_>>();
        let axis = ResultAxis::new(
            "frequency",
            "Frequency",
            ResultAxisKind::Frequency,
            SignalUnit::Hertz,
            AxisValues::Real {
                values: finite_axis(LOCATION, "frequency", &frequencies)?,
            },
        )?;

        let mut signals = Vec::with_capacity(port_count * port_count);
        for row in 0..port_count {
            for column in 0..port_count {
                let name = format!("cy({},{})", row + 1, column + 1);
                let values = points
                    .iter()
                    .map(|point| {
                        point
                            .current_correlation
                            .get(row)
                            .and_then(|entries| entries.get(column))
                            .copied()
                            .ok_or_else(|| source_error(LOCATION, "correlation entry vanished"))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                signals.push(ResultSignal::new(
                    analysis_descriptor(
                        LOCATION,
                        &name,
                        &format!("CY({},{})", row + 1, column + 1),
                        ampere_squared_per_hertz(),
                        SignalValueType::Complex,
                        point_count,
                    )?,
                    None,
                    SeriesAvailability::Available,
                    SeriesValues::Complex {
                        samples: finite_complex_samples(LOCATION, &name, &values)?,
                    },
                )?);
            }
        }

        let two_port = match &assembly.two_port {
            Some(parameters) => {
                if parameters.len() != point_count {
                    return Err(source_error(
                        LOCATION,
                        "the two-port noise parameters do not cover every swept frequency",
                    ));
                }
                parameters
                    .iter()
                    .zip(&frequencies)
                    .map(|(parameter, frequency)| TwoPortNoiseEntry {
                        frequency: *frequency,
                        noise_resistance_ohm: parameter.noise_resistance,
                        noise_factor: parameter.noise_factor,
                        minimum_noise_factor: parameter.minimum_noise_factor,
                        optimum_source_reflection: ComplexSample {
                            real: parameter.optimum_source_reflection.re,
                            imaginary: parameter.optimum_source_reflection.im,
                        },
                    })
                    .collect()
            }
            None => Vec::new(),
        };

        Ok(Self::builder(
            analysis,
            ResultPayload::PortNoise(PortNoisePayload {
                port_count,
                reference_temperature_kelvin: assembly.reference_temperature_kelvin,
                covariance_normalization: PortNoiseCovarianceNormalization::AmpereSquaredPerHertz,
                thermal_normalization_joule: 4.0
                    * crate::constants::K_BOLTZMANN
                    * assembly.reference_temperature_kelvin,
                two_port,
            }),
            point_count,
        )
        .axis(axis)
        .signals(signals))
    }

    /// Project one `.DISTO` sweep with its Volterra products.
    pub fn from_distortion(
        analysis: AnalysisInstanceId,
        result: &DistortionAnalysisResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "distortion result";
        let first = result
            .points
            .first()
            .ok_or_else(|| source_error(LOCATION, "a distortion sweep needs at least one point"))?;
        let point_count = result.points.len();
        let products = first
            .products
            .iter()
            .map(|product| product.product)
            .collect::<Vec<_>>();
        let fixed_f2 = result
            .f2_over_f1
            .map(|ratio| {
                crate::analysis::distortion::checked_second_frequency(
                    first.fundamental_f1.frequency,
                    ratio,
                )
            })
            .transpose()
            .map_err(|detail| source_error(LOCATION, detail))?;
        for point in &result.points {
            let observed = point
                .products
                .iter()
                .map(|product| product.product)
                .collect::<Vec<_>>();
            if observed != products {
                return Err(source_error(
                    LOCATION,
                    "distortion points do not share one product set",
                ));
            }
            if point
                .fundamental_f2
                .as_ref()
                .map(|response| response.frequency)
                != fixed_f2
            {
                return Err(source_error(
                    LOCATION,
                    "distortion F2 response disagrees with the fixed tone frequency or mode",
                ));
            }
        }

        let frequencies = result
            .points
            .iter()
            .map(|point| point.fundamental_f1.frequency)
            .collect::<Vec<_>>();
        let axis = ResultAxis::new(
            "frequency",
            "Frequency",
            ResultAxisKind::Frequency,
            SignalUnit::Hertz,
            AxisValues::Real {
                values: finite_axis(LOCATION, "frequency", &frequencies)?,
            },
        )?;

        let responses = |select: &dyn Fn(&DistortionPointResult) -> Option<&AcResult>| {
            result
                .points
                .iter()
                .map(|point| {
                    select(point).cloned().ok_or_else(|| {
                        source_error(LOCATION, "a distortion response vanished between checks")
                    })
                })
                .collect::<Result<Vec<_>, _>>()
        };

        let mut signals = distortion_response_signals(
            LOCATION,
            &responses(&|point| Some(&point.fundamental_f1))?,
            Some(SeriesQualifier::DistortionFundamental {
                tone: DistortionTone::F1,
            }),
        )?;
        if first.fundamental_f2.is_some() {
            signals.extend(distortion_response_signals(
                LOCATION,
                &responses(&|point| point.fundamental_f2.as_ref())?,
                Some(SeriesQualifier::DistortionFundamental {
                    tone: DistortionTone::F2,
                }),
            )?);
        }

        let mut product_series = Vec::with_capacity(products.len());
        for (index, product) in products.iter().enumerate() {
            let tag = DistortionProductTag::from(*product);
            signals.extend(distortion_response_signals(
                LOCATION,
                &responses(&|point| point.products.get(index).map(|entry| &entry.response))?,
                Some(SeriesQualifier::DistortionProduct { product: tag }),
            )?);
            let product_frequencies = result
                .points
                .iter()
                .map(|point| {
                    point
                        .products
                        .get(index)
                        .map(|entry| entry.response.frequency)
                        .ok_or_else(|| source_error(LOCATION, "a distortion product vanished"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            product_series.push(DistortionProductSeries {
                product: tag,
                order: tag.order(),
                frequencies: finite_axis(LOCATION, "product frequency", &product_frequencies)?,
            });
        }

        let payload = DistortionPayload {
            f2_over_f1: result.f2_over_f1,
            products: product_series,
        };
        Ok(
            Self::builder(analysis, ResultPayload::Distortion(payload), point_count)
                .axis(axis)
                .signals(signals),
        )
    }

    /// Project one `.TF` small-signal transfer-function result.
    pub fn from_transfer_function(
        analysis: AnalysisInstanceId,
        result: &TransferFunctionResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "transfer-function result";
        let scalars = vec![
            real_scalar(
                LOCATION,
                "transfer_gain",
                "Transfer gain",
                result.gain_unit.clone(),
                result.gain,
            )?,
            // An ideal voltage source presents unbounded input impedance and
            // an ideal current source unbounded output impedance. Both are
            // exact answers, not overflow.
            real_or_unbounded_scalar(
                LOCATION,
                "input_impedance",
                "Input impedance",
                SignalUnit::Ohm,
                result.input_impedance,
            )?,
            real_or_unbounded_scalar(
                LOCATION,
                "output_impedance",
                "Output impedance",
                SignalUnit::Ohm,
                result.output_impedance,
            )?,
        ];
        let payload = TransferFunctionPayload {
            output: result.output.clone(),
            input: result.input.clone(),
        };
        Ok(Self::builder(analysis, ResultPayload::Tf(payload), 0).scalars(scalars))
    }

    /// Project one swept `.TF` result as the frequency response it is: one
    /// complex curve per independent source on the swept frequency axis,
    /// named as the ratio it is (`V(out)/VIN`) and in the output's unit per
    /// the source's, the shape an AC sweep is published in.
    pub fn from_swept_transfer_function(
        analysis: AnalysisInstanceId,
        result: &SweptTransferResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "swept transfer-function result";
        let point_count = result.frequencies.len();
        if point_count == 0 {
            return Err(source_error(
                LOCATION,
                "a swept transfer function needs at least one frequency",
            ));
        }
        let axis = ResultAxis::new(
            "frequency",
            "Frequency",
            ResultAxisKind::Frequency,
            SignalUnit::Hertz,
            AxisValues::Real {
                values: finite_axis(LOCATION, "frequency", &result.frequencies)?,
            },
        )?;
        let signals = result
            .sources
            .iter()
            .map(|source| {
                let name = result.curve_name(source);
                if source.transfer.len() != point_count {
                    return Err(source_error(
                        LOCATION,
                        format!(
                            "'{name}' has {} samples for {point_count} frequencies",
                            source.transfer.len()
                        ),
                    ));
                }
                ResultSignal::new(
                    analysis_descriptor(
                        LOCATION,
                        &name,
                        &name,
                        source.unit(result.output_is_current),
                        SignalValueType::Complex,
                        point_count,
                    )?,
                    None,
                    SeriesAvailability::Available,
                    SeriesValues::Complex {
                        samples: finite_complex_samples(LOCATION, &name, &source.transfer)?,
                    },
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self::builder(
            analysis,
            ResultPayload::Ac(AcPayload::default()),
            point_count,
        )
        .axis(axis)
        .signals(signals))
    }

    /// Project one `.DCMATCH` mismatch-variance result.
    ///
    /// The three sigmas are published as scalars because they are what a
    /// reader asks for first, and the contributor table stays in the payload
    /// because it is a ranked table rather than a signal on an axis.
    pub fn from_dc_match(
        analysis: AnalysisInstanceId,
        result: &DcMatchResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        let scalars = result.document_scalars()?;
        // Every number below is checked by `DcMatchPayload::validate`, which
        // the builder runs before the document is handed back.
        let payload = DcMatchPayload {
            output: result.output.clone(),
            nominal_value: result.nominal_value,
            sigma_multiplier: result.sigma_multiplier,
            sigma_total: result.sigma_total,
            sigma_mismatch: result.sigma_mismatch,
            sigma_process: result.sigma_process,
            contributors: result
                .contributors
                .iter()
                .map(|contributor| DcMatchContributorDocument {
                    instance: contributor.instance.clone(),
                    parameter: contributor.parameter.clone(),
                    scope: contributor.scope,
                    sigma_parameter: contributor.sigma_parameter,
                    sensitivity: contributor.sensitivity,
                    contribution: contributor.contribution,
                    share: contributor.share,
                })
                .collect(),
            evaluated_contributors: result.evaluated_contributors,
            applied_correlations_mismatch: result.applied_correlations_mismatch,
            applied_correlations_process: result.applied_correlations_process,
        };
        Ok(Self::builder(analysis, ResultPayload::DcMatch(payload), 0).scalars(scalars))
    }

    /// Project one `.ACMATCH` result.
    ///
    /// The nominal response and the three spreads are signals on the sweep's
    /// frequency axis, so they plot and export like any AC trace; the ranked
    /// contributors are the payload, each with its own value at every point
    /// of that axis.
    pub fn from_ac_match(
        analysis: AnalysisInstanceId,
        result: &AcMatchResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "AC mismatch result";
        let point_count = result.points.len();
        let frequencies = result
            .points
            .iter()
            .map(|point| point.frequency)
            .collect::<Vec<_>>();
        let axis = ResultAxis::new(
            "frequency",
            "Frequency",
            ResultAxisKind::Frequency,
            SignalUnit::Hertz,
            AxisValues::Real {
                values: finite_axis(LOCATION, "frequency", &frequencies)?,
            },
        )?;
        let unit = result.output_unit();
        let nominal = result
            .points
            .iter()
            .map(|point| point.nominal)
            .collect::<Vec<_>>();
        let deviation = result
            .points
            .iter()
            .map(|point| point.sigma_deviation)
            .collect::<Vec<_>>();
        // A spread the engine could not state at a point is a missing sample,
        // never a placeholder number.
        let optional = |name: &str, values: Vec<Option<Value>>| {
            values
                .into_iter()
                .enumerate()
                .map(|(index, value)| match value {
                    Some(value) if !value.is_finite() => Err(source_error(
                        LOCATION,
                        format!("'{name}' sample {index} is {value}, which JSON cannot represent"),
                    )),
                    value => Ok(value),
                })
                .collect::<Result<Vec<_>, _>>()
        };
        let signal = |canonical: &str,
                      display: &str,
                      unit: SignalUnit,
                      value_type: SignalValueType,
                      values: SeriesValues| {
            ResultSignal::new(
                analysis_descriptor(LOCATION, canonical, display, unit, value_type, point_count)?,
                None,
                SeriesAvailability::Available,
                values,
            )
        };
        let signals = vec![
            signal(
                "nominal",
                &result.output,
                unit.clone(),
                SignalValueType::Complex,
                SeriesValues::Complex {
                    samples: finite_complex_samples(LOCATION, "nominal", &nominal)?,
                },
            )?,
            signal(
                "sigma_deviation",
                "Deviation sigma",
                unit.clone(),
                SignalValueType::Real,
                SeriesValues::Real {
                    samples: finite_samples(LOCATION, "sigma_deviation", &deviation)?,
                },
            )?,
            signal(
                "sigma_magnitude",
                "Magnitude sigma",
                unit,
                SignalValueType::Real,
                SeriesValues::Real {
                    samples: optional(
                        "sigma_magnitude",
                        result
                            .points
                            .iter()
                            .map(|point| point.sigma_magnitude)
                            .collect(),
                    )?,
                },
            )?,
            signal(
                "sigma_phase",
                "Phase sigma",
                SignalUnit::Degree,
                SignalValueType::Real,
                SeriesValues::Real {
                    samples: optional(
                        "sigma_phase",
                        result
                            .points
                            .iter()
                            .map(|point| point.sigma_phase_degrees)
                            .collect(),
                    )?,
                },
            )?,
        ];
        // Every number below is checked by `AcMatchPayload::validate` and the
        // document's own pass, which the builder runs before the document is
        // handed back.
        let payload = AcMatchPayload {
            output: result.output.clone(),
            sigma_multiplier: result.sigma_multiplier,
            contributors: result
                .contributors
                .iter()
                .map(|contributor| AcMatchContributorDocument {
                    instance: contributor.instance.clone(),
                    parameter: contributor.parameter.clone(),
                    scope: contributor.scope,
                    sigma_parameter: contributor.sigma_parameter,
                    contributions: contributor
                        .contributions
                        .iter()
                        .copied()
                        .map(ComplexSample::from)
                        .collect(),
                    shares: contributor.shares.clone(),
                })
                .collect(),
            evaluated_contributors: result.evaluated_contributors,
            applied_correlations_mismatch: result.applied_correlations_mismatch,
            applied_correlations_process: result.applied_correlations_process,
        };
        Ok(
            Self::builder(analysis, ResultPayload::AcMatch(payload), point_count)
                .axis(axis)
                .signals(signals),
        )
    }

    /// Project one `.STB` loop-gain result.
    pub fn from_stability(
        analysis: AnalysisInstanceId,
        result: &StbResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "stability result";
        let point_count = result.bode_points.len();
        let frequencies = result
            .bode_points
            .iter()
            .map(|point| point.frequency)
            .collect::<Vec<_>>();
        let axis = ResultAxis::new(
            "frequency",
            "Frequency",
            ResultAxisKind::Frequency,
            SignalUnit::Hertz,
            AxisValues::Real {
                values: finite_axis(LOCATION, "frequency", &frequencies)?,
            },
        )?;

        let magnitude = result
            .bode_points
            .iter()
            .map(|point| point.magnitude)
            .collect::<Vec<_>>();
        let magnitude_db = result
            .bode_points
            .iter()
            .map(|point| point.magnitude_db)
            .collect::<Vec<_>>();
        let phase = result
            .bode_points
            .iter()
            .map(|point| point.phase_deg)
            .collect::<Vec<_>>();
        let loop_gain = result
            .bode_points
            .iter()
            .map(|point| point.loop_gain)
            .collect::<Vec<_>>();

        let signals = vec![
            ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    "loop_gain",
                    "L(jw)",
                    SignalUnit::Dimensionless,
                    SignalValueType::Complex,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Complex {
                    samples: finite_complex_samples(LOCATION, "loop_gain", &loop_gain)?,
                },
            )?,
            ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    "loop_gain_magnitude",
                    "|L(jw)|",
                    SignalUnit::Dimensionless,
                    SignalValueType::Real,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real { samples: magnitude },
            )?,
            ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    "loop_gain_db",
                    "|L(jw)| dB",
                    SignalUnit::decibel(),
                    SignalValueType::Real,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real {
                    samples: magnitude_db,
                },
            )?,
            ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    "loop_gain_phase",
                    "arg L(jw)",
                    SignalUnit::Degree,
                    SignalValueType::Real,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real { samples: phase },
            )?,
        ];

        let scalars = result.document_scalars()?;

        let mut nyquist = Vec::with_capacity(result.nyquist_points.len());
        for point in &result.nyquist_points {
            if !point.frequency.is_finite() || !point.real.is_finite() || !point.imag.is_finite() {
                return Err(source_error(LOCATION, "a Nyquist sample is not finite"));
            }
            nyquist.push(NyquistSample {
                frequency: point.frequency,
                real: point.real,
                imaginary: point.imag,
            });
        }

        let payload = StabilityPayload {
            circuit_poles: result.circuit_poles.clone(),
            success: result.success,
            warnings: result.warnings.clone(),
            nyquist,
        };
        let builder =
            Self::builder(analysis, ResultPayload::Stb(payload), point_count).scalars(scalars);
        Ok(if point_count == 0 {
            builder
        } else {
            builder.axis(axis).signals(signals)
        })
    }

    /// Project one `.SENS` result.
    pub fn from_sensitivity(
        analysis: AnalysisInstanceId,
        result: &SensitivityResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "sensitivity result";
        let mut entries = Vec::with_capacity(result.sensitivities.len());
        for sensitivity in &result.sensitivities {
            for (label, value) in [
                ("nominal value", sensitivity.nominal_value),
                ("absolute sensitivity", sensitivity.absolute),
            ] {
                if !value.is_finite() {
                    return Err(source_error(
                        LOCATION,
                        format!("{label} of '{}' is {value}", sensitivity.vector_name),
                    ));
                }
            }
            entries.push(SensitivityEntry {
                vector_name: sensitivity.vector_name.clone(),
                element: sensitivity.element.clone(),
                element_kind: sensitivity.element_type.into(),
                parameter: sensitivity.parameter.clone(),
                nominal_value: sensitivity.nominal_value,
                absolute: sensitivity.absolute,
                normalized: sensitivity.normalized,
            });
        }
        let scalars = vec![real_scalar(
            LOCATION,
            "output_value",
            "Output value",
            result.output_unit.clone(),
            result.output_value,
        )?];
        let payload = SensitivityPayload {
            output: result.output.clone(),
            entries,
            ac_entries: Vec::new(),
        };
        Ok(Self::builder(analysis, ResultPayload::Sensitivity(payload), 0).scalars(scalars))
    }

    /// Project one derivative of an output with respect to one netlist
    /// parameter.
    ///
    /// This is the shape a single-parameter probe produces: a `.PARAM` may
    /// drive several elements at once, so the derivative belongs to the
    /// parameter rather than to any device instance, and there is exactly one
    /// entry. Everything the shared payload declares is still present —
    /// the authored output, its operating-point value, the parameter's nominal
    /// value, and both the absolute and the normalized derivative — so the
    /// probe publishes the same document a `.SENS` card does rather than a
    /// narrower one — including the row's identity: a design parameter is
    /// named `PARAM:<NAME>` here exactly as a `.SENS` card names it, so a
    /// probe document and a card document can be read by one reader.
    pub fn from_parameter_sensitivity(
        analysis: AnalysisInstanceId,
        output: &str,
        output_value: Value,
        output_unit: SignalUnit,
        parameter: &str,
        nominal_value: Value,
        absolute: Value,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "parameter sensitivity result";
        for (label, value) in [
            ("output value", output_value),
            ("nominal value", nominal_value),
            ("absolute sensitivity", absolute),
        ] {
            if !value.is_finite() {
                return Err(source_error(
                    LOCATION,
                    format!("{label} of '{parameter}' is {value}"),
                ));
            }
        }
        let normalized = SensitivityValue::normalized(nominal_value, absolute, output_value);
        let scalars = vec![real_scalar(
            LOCATION,
            "output_value",
            "Output value",
            output_unit,
            output_value,
        )?];
        let name = parameter.to_ascii_uppercase();
        let payload = SensitivityPayload {
            output: output.to_owned(),
            entries: vec![SensitivityEntry {
                vector_name: format!("PARAM:{name}"),
                element: name.clone(),
                element_kind: SensitivityElementTag::Parameter,
                parameter: name,
                nominal_value,
                absolute,
                normalized,
            }],
            ac_entries: Vec::new(),
        };
        Ok(Self::builder(analysis, ResultPayload::Sensitivity(payload), 0).scalars(scalars))
    }

    /// Project one `.SENS ... AC` result.
    ///
    /// The frequency grid becomes the document's axis and the nominal complex
    /// output becomes a signal on it; every parameter's complex derivative
    /// trace is carried in the payload beside them. The DC and AC forms of
    /// `.SENS` share a result family and a payload type, and which one a
    /// document carries is visible in that payload rather than inferred from
    /// whether it has an axis.
    pub fn from_ac_sensitivity(
        analysis: AnalysisInstanceId,
        result: &AcSensitivityResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "AC sensitivity result";
        let point_count = result.frequencies.len();
        if point_count == 0 {
            return Err(source_error(
                LOCATION,
                "an AC sensitivity sweep needs at least one frequency",
            ));
        }
        if result.output_values.len() != point_count {
            return Err(source_error(
                LOCATION,
                "the nominal output does not cover every swept frequency",
            ));
        }
        let axis = ResultAxis::new(
            "frequency",
            "Frequency",
            ResultAxisKind::Frequency,
            SignalUnit::Hertz,
            AxisValues::Real {
                values: finite_axis(LOCATION, "frequency", &result.frequencies)?,
            },
        )?;
        let signals = vec![ResultSignal::new(
            analysis_descriptor(
                LOCATION,
                "output",
                "Nominal output",
                result.output_unit.clone(),
                SignalValueType::Complex,
                point_count,
            )?,
            None,
            SeriesAvailability::Available,
            SeriesValues::Complex {
                samples: finite_complex_samples(LOCATION, "output", &result.output_values)?,
            },
        )?];

        let mut ac_entries = Vec::with_capacity(result.sensitivities.len());
        for trace in &result.sensitivities {
            for (label, length) in [
                ("absolute sensitivity", trace.absolute.len()),
                ("normalized sensitivity", trace.normalized.len()),
            ] {
                if length != point_count {
                    return Err(source_error(
                        LOCATION,
                        format!(
                            "{label} of '{}' does not cover every swept frequency",
                            trace.vector_name
                        ),
                    ));
                }
            }
            for (label, values) in [
                ("magnitude sensitivity", &trace.magnitude),
                ("phase sensitivity", &trace.phase),
            ] {
                if values.len() != point_count {
                    return Err(source_error(
                        LOCATION,
                        format!(
                            "{label} of '{}' does not cover every swept frequency",
                            trace.vector_name
                        ),
                    ));
                }
            }
            if !trace.nominal_value.is_finite() {
                return Err(source_error(
                    LOCATION,
                    format!(
                        "nominal value of '{}' is {}",
                        trace.vector_name, trace.nominal_value
                    ),
                ));
            }
            ac_entries.push(AcSensitivityEntry {
                vector_name: trace.vector_name.clone(),
                element: trace.element.clone(),
                element_kind: trace.element_type.into(),
                parameter: trace.parameter.clone(),
                nominal_value: trace.nominal_value,
                absolute: finite_complex_entries(LOCATION, "absolute", &trace.absolute)?,
                normalized: trace
                    .normalized
                    .iter()
                    .map(|value| {
                        value.map(|value| ComplexSample {
                            real: value.re,
                            imaginary: value.im,
                        })
                    })
                    .collect(),
                magnitude: trace.magnitude.clone(),
                phase: trace.phase.clone(),
            });
        }

        let payload = SensitivityPayload {
            output: result.output.clone(),
            entries: Vec::new(),
            ac_entries,
        };
        Ok(
            Self::builder(analysis, ResultPayload::Sensitivity(payload), point_count)
                .axis(axis)
                .signals(signals),
        )
    }

    /// Project one `.PZ` result with its root-set evidence.
    pub fn from_pole_zero(
        analysis: AnalysisInstanceId,
        result: &PoleZeroResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "pole-zero result";
        let project = |roots: &[Complex64], role: &'static str| {
            roots
                .iter()
                .map(|root| {
                    if root.re.is_finite() && root.im.is_finite() {
                        Ok(ComplexSample::new(root.re, root.im))
                    } else {
                        Err(source_error(LOCATION, format!("a {role} is not finite")))
                    }
                })
                .collect::<Result<Vec<_>, _>>()
        };
        let payload = PoleZeroPayload {
            input: result.input.clone(),
            output: result.output.clone(),
            root_unit: Some(SignalUnit::RadianPerSecond),
            gain_unit: Some(result.gain_unit.clone()),
            poles: project(&result.poles, "pole")?,
            zeros: project(&result.zeros, "zero")?,
            pole_evidence: RootSetEvidenceDocument::from(&result.pole_evidence),
            zero_evidence: RootSetEvidenceDocument::from(&result.zero_evidence),
            dc_gain: result.dc_gain,
            high_frequency_gain: result.hf_gain,
        };
        Ok(Self::builder(analysis, ResultPayload::PoleZero(payload), 0))
    }

    /// Project one `.FOUR` harmonic decomposition of an authored output.
    pub fn from_fourier(
        analysis: AnalysisInstanceId,
        parent: AnalysisInstanceId,
        output: &str,
        output_unit: SignalUnit,
        result: &FourierResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "Fourier result";
        if result.harmonics.is_empty() {
            return Err(source_error(LOCATION, "a Fourier result needs harmonics"));
        }
        let point_count = result.harmonics.len();
        let harmonic_axis = ResultAxis::new(
            "harmonic",
            "Harmonic",
            ResultAxisKind::HarmonicIndex,
            SignalUnit::Dimensionless,
            AxisValues::Integer {
                values: result
                    .harmonics
                    .iter()
                    .map(|harmonic| harmonic.harmonic_number as i64)
                    .collect(),
            },
        )?;
        let frequencies = result
            .harmonics
            .iter()
            .map(|harmonic| harmonic.frequency)
            .collect::<Vec<_>>();
        let frequency_axis = ResultAxis::new(
            "frequency",
            "Frequency",
            ResultAxisKind::Frequency,
            SignalUnit::Hertz,
            AxisValues::Real {
                values: finite_axis(LOCATION, "frequency", &frequencies)?,
            },
        )?;

        let magnitudes = result
            .harmonics
            .iter()
            .map(|harmonic| harmonic.magnitude)
            .collect::<Vec<_>>();
        let phases = result
            .harmonics
            .iter()
            .map(HarmonicComponent::sine_referenced_phase)
            .collect::<Vec<_>>();
        let signals = vec![
            ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    "harmonic_magnitude",
                    "Harmonic magnitude",
                    output_unit.clone(),
                    SignalValueType::Real,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real {
                    samples: finite_samples(LOCATION, "harmonic_magnitude", &magnitudes)?,
                },
            )?,
            ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    "harmonic_phase",
                    "Harmonic phase",
                    SignalUnit::Degree,
                    SignalValueType::Real,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real {
                    samples: finite_samples(LOCATION, "harmonic_phase", &phases)?,
                },
            )?,
        ];

        let mut scalars = vec![
            real_scalar(
                LOCATION,
                "fundamental_frequency",
                "Fundamental frequency",
                SignalUnit::Hertz,
                result.fundamental_freq,
            )?,
            real_scalar(
                LOCATION,
                "dc_component",
                "DC component",
                output_unit,
                result.dc_component,
            )?,
        ];
        let thd = match result.thd {
            Some(value) if !value.is_finite() => {
                return Err(source_error(LOCATION, format!("THD is {value}")));
            }
            other => other,
        };
        scalars.push(ResultScalar::new(
            "total_harmonic_distortion",
            "THD",
            Some(percent()),
            ScalarValue::Real { value: thd },
        )?);

        Ok(Self::builder(
            analysis,
            ResultPayload::Fourier(FourierPayload {
                output: output.to_owned(),
            }),
            point_count,
        )
        .parent_analysis(parent)
        .axis(harmonic_axis)
        .axis(frequency_axis)
        .signals(signals)
        .scalars(scalars))
    }

    /// Project one transient `.FFT` spectrum.
    pub fn from_transient_fft(
        analysis: AnalysisInstanceId,
        parent: AnalysisInstanceId,
        output_unit: SignalUnit,
        result: &TransientFftResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "transient FFT result";
        result
            .validate_status()
            .map_err(|detail| source_error(LOCATION, detail))?;
        let mut payload = FftPayload {
            status: Some(result.status),
            source: FftSourceDocument::from(&result.output),
            output_name: result.output_name.clone(),
            physical_type: result.physical_type.to_owned(),
            start_time: result.start_time,
            stop_time: result.stop_time,
            sample_interval: result.sample_interval,
            sample_count: result.point_count,
            accurate_sampling: result.accurate_sampling,
            coefficient_format: result.format.into(),
            compatibility_mode: result.mode.into(),
            window: result.window.into(),
            window_name: result.window_name.clone(),
            alpha: result.alpha,
            coherent_gain: result.coherent_gain,
            frequency_resolution: result.frequency_resolution,
            fundamental_bin: result.fundamental_bin,
            minimum_metric_bin: result.minimum_metric_bin,
            maximum_metric_bin: result.maximum_metric_bin,
            metrics: None,
        };
        if !result.status.is_complete() {
            return Ok(
                Self::builder(analysis, ResultPayload::Fft(payload), 0).parent_analysis(parent)
            );
        }
        let point_count = result.bins.len();
        let bin_axis = ResultAxis::new(
            "bin",
            "Bin",
            ResultAxisKind::BinIndex,
            SignalUnit::Dimensionless,
            AxisValues::Integer {
                values: result.bins.iter().map(|bin| bin.index as i64).collect(),
            },
        )?;
        let frequencies = result
            .bins
            .iter()
            .map(|bin| bin.frequency)
            .collect::<Vec<_>>();
        let frequency_axis = ResultAxis::new(
            "frequency",
            "Frequency",
            ResultAxisKind::Frequency,
            SignalUnit::Hertz,
            AxisValues::Real {
                values: finite_axis(LOCATION, "frequency", &frequencies)?,
            },
        )?;

        let coefficients = result
            .bins
            .iter()
            .map(|bin| Complex64::new(bin.real, bin.imaginary))
            .collect::<Vec<_>>();
        let magnitudes = result
            .bins
            .iter()
            .map(|bin| bin.magnitude)
            .collect::<Vec<_>>();
        let phases = result
            .bins
            .iter()
            .map(|bin| bin.phase_degrees)
            .collect::<Vec<_>>();
        let signals = vec![
            ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    "spectrum",
                    "Spectrum",
                    output_unit.clone(),
                    SignalValueType::Complex,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Complex {
                    samples: finite_complex_samples(LOCATION, "spectrum", &coefficients)?,
                },
            )?,
            ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    "spectrum_magnitude",
                    "Magnitude",
                    output_unit,
                    SignalValueType::Real,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real {
                    samples: finite_samples(LOCATION, "spectrum_magnitude", &magnitudes)?,
                },
            )?,
            ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    "spectrum_phase",
                    "Phase",
                    SignalUnit::Degree,
                    SignalValueType::Real,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real {
                    samples: finite_samples(LOCATION, "spectrum_phase", &phases)?,
                },
            )?,
        ];

        let metrics = match &result.metrics {
            None => None,
            Some(metrics) => {
                let mut harmonics = Vec::with_capacity(metrics.largest_harmonics.len());
                for harmonic in &metrics.largest_harmonics {
                    harmonics.push(super::payload::FftHarmonicDocument {
                        rank: harmonic.rank,
                        bin: harmonic.bin,
                        frequency: harmonic.frequency,
                        magnitude: harmonic.magnitude,
                        magnitude_db: harmonic.magnitude_db,
                        phase_degrees: harmonic.phase_degrees,
                    });
                }
                Some(FftMetricsDocument {
                    fundamental_magnitude: metrics.fundamental_magnitude,
                    thd_ratio: metrics.thd_ratio,
                    thd_db: metrics.thd_db,
                    sndr_db: metrics.sndr_db,
                    enob_bits: metrics.enob_bits,
                    snr_db: metrics.snr_db,
                    sfdr_db: metrics.sfdr_db,
                    sfdr_spur_bin: metrics.sfdr_spur_bin,
                    sfdr_spur_frequency: metrics.sfdr_spur_frequency,
                    largest_harmonics: harmonics,
                })
            }
        };

        payload.metrics = metrics;

        Ok(
            Self::builder(analysis, ResultPayload::Fft(payload), point_count)
                .parent_analysis(parent)
                .axis(bin_axis)
                .axis(frequency_axis)
                .signals(signals),
        )
    }

    /// Project Monte Carlo statistics with units supplied by the producer.
    /// The resolver receives each exact, case-sensitive variable name once.
    /// Unknown units should return `None`, including for legacy populations.
    pub fn from_monte_carlo_with_units(
        analysis: AnalysisInstanceId,
        result: &MonteCarloResult,
        unit_for: impl Fn(&str) -> Option<SignalUnit>,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "Monte Carlo result";
        let successful_runs = result
            .num_runs
            .checked_sub(result.num_failures)
            .ok_or_else(|| source_error(LOCATION, "failed runs exceed attempted runs"))?;
        if result.all_converged != (result.num_failures == 0) {
            return Err(source_error(
                LOCATION,
                "convergence flag disagrees with failed run count",
            ));
        }
        let first_trial = result.sampling.map_or(0, |sampling| sampling.first_trial);
        let end_trial = first_trial.checked_add(result.num_runs).ok_or_else(|| {
            source_error(LOCATION, "trial range overflows the supported index range")
        })?;
        if let Some(indices) = &result.successful_trial_indices
            && (indices.len() != successful_runs
                || indices
                    .iter()
                    .any(|&index| index < first_trial || index >= end_trial)
                || indices
                    .windows(2)
                    .any(|pair| matches!(pair, [left, right] if left >= right)))
        {
            return Err(source_error(
                LOCATION,
                "trial identities disagree with the retained population",
            ));
        }
        let mut names = result.variables.keys().cloned().collect::<Vec<_>>();
        names.sort();
        let mut statistics = Vec::with_capacity(names.len());
        let mut confidence_scalars = Vec::new();
        if let Some(confidence) = result.confidence {
            if confidence.successful_samples != successful_runs
                || confidence.conditional_on_successful_trials != (result.num_failures != 0)
                || !confidence.level_pct.is_finite()
                || confidence.level_pct <= 0.0
                || confidence.level_pct >= 100.0
            {
                return Err(source_error(
                    LOCATION,
                    "mean confidence population is inconsistent",
                ));
            }
            confidence_scalars.push(ResultScalar::new(
                "mean_confidence_level_pct",
                "Mean confidence level",
                Some(percent()),
                ScalarValue::Real {
                    value: Some(confidence.level_pct),
                },
            )?);
            confidence_scalars.push(ResultScalar::new(
                "mean_confidence_method",
                "Mean confidence method",
                None,
                ScalarValue::Text {
                    value: confidence.method.tag().to_owned(),
                },
            )?);
            confidence_scalars.push(boolean_scalar(
                "mean_confidence_conditional_on_success",
                "Confidence conditional on successful trials",
                confidence.conditional_on_successful_trials,
            )?);
            let assumptions = match confidence.method {
                MeanConfidenceMethod::StudentT => {
                    "Independent normal observations; otherwise Student-t coverage is approximate."
                }
                MeanConfidenceMethod::PercentileBootstrap { resamples, seed } => {
                    if resamples < 2 {
                        return Err(source_error(
                            LOCATION,
                            "bootstrap needs at least two resamples",
                        ));
                    }
                    confidence_scalars.push(count_scalar(
                        "mean_confidence_bootstrap_resamples",
                        "Bootstrap resamples",
                        resamples,
                    )?);
                    confidence_scalars.push(ResultScalar::new(
                        "mean_confidence_bootstrap_seed",
                        "Bootstrap seed",
                        None,
                        ScalarValue::Count { value: seed },
                    )?);
                    "Independent observations; empirical bootstrap coverage depends on sample size and resampling resolution."
                }
            };
            confidence_scalars.push(ResultScalar::new(
                "mean_confidence_assumptions",
                "Mean confidence assumptions",
                None,
                ScalarValue::Text {
                    value: assumptions.to_owned(),
                },
            )?);
        }
        for name in names {
            let variable = result
                .variables
                .get(&name)
                .ok_or_else(|| source_error(LOCATION, "a Monte Carlo variable vanished"))?;
            if variable.name != name || variable.samples.len() != successful_runs {
                return Err(source_error(
                    LOCATION,
                    format!(
                        "variable '{name}' has an inconsistent identity or successful sample count"
                    ),
                ));
            }
            let samples = finite_samples(LOCATION, &name, &variable.samples)?;
            let unit = unit_for(&name);
            if !variable.bin_edges.is_empty()
                && variable.bin_edges.len() != variable.histogram.len() + 1
            {
                return Err(source_error(
                    LOCATION,
                    format!("variable '{name}' has an inconsistent histogram"),
                ));
            }
            match (result.confidence, variable.mean_confidence) {
                (None, None) => {}
                (Some(_), Some(interval)) => {
                    // Scalar IDs normalize ASCII case; statistical variable
                    // names do not. An injective UTF-8 encoding preserves
                    // distinct names such as Gain/gain in the shared document.
                    let variable_id = super::wire::encode_hex(name.as_bytes());
                    let (lower, upper, state) = match interval {
                        MeanConfidenceInterval::Available { lower, upper }
                            if successful_runs >= 2
                                && lower.is_finite()
                                && upper.is_finite()
                                && lower <= upper =>
                        {
                            (Some(lower), Some(upper), "available")
                        }
                        MeanConfidenceInterval::InsufficientSamples if successful_runs < 2 => {
                            (None, None, "insufficient_samples")
                        }
                        MeanConfidenceInterval::Unrepresentable if successful_runs >= 2 => {
                            (None, None, "unrepresentable")
                        }
                        _ => {
                            return Err(source_error(LOCATION, "invalid mean confidence interval"));
                        }
                    };
                    for (bound, value) in [("lower", lower), ("upper", upper)] {
                        confidence_scalars.push(ResultScalar::new(
                            format!("mean_confidence_{bound}:{variable_id}"),
                            format!("{name} mean confidence {bound}"),
                            unit.clone(),
                            ScalarValue::Real { value },
                        )?);
                    }
                    confidence_scalars.push(ResultScalar::new(
                        format!("mean_confidence_state:{variable_id}"),
                        format!("{name} mean confidence availability"),
                        None,
                        ScalarValue::Text {
                            value: state.to_owned(),
                        },
                    )?);
                }
                _ => {
                    return Err(source_error(
                        LOCATION,
                        "mean confidence method and intervals disagree",
                    ));
                }
            }
            statistics.push(MonteCarloVariableStatistics {
                name: variable.name.clone(),
                unit,
                samples,
                mean: defined_or_missing(variable.mean),
                standard_deviation: defined_or_missing(variable.std_dev),
                minimum: defined_or_missing(variable.min),
                maximum: defined_or_missing(variable.max),
                histogram: variable.histogram.clone(),
                bin_edges: finite_axis(LOCATION, "histogram edge", &variable.bin_edges)?,
            });
        }

        let mut scalars = vec![
            count_scalar("completed_runs", "Completed runs", result.num_runs)?,
            count_scalar("failed_runs", "Failed runs", result.num_failures)?,
            count_scalar("successful_runs", "Successful runs", successful_runs)?,
            boolean_scalar("all_converged", "All runs converged", result.all_converged)?,
        ];
        scalars.extend(confidence_scalars);
        if let Some(sampling) = result.sampling {
            if sampling.first_trial != 0 {
                scalars.push(count_scalar(
                    "first_trial",
                    "First trial index (zero based)",
                    sampling.first_trial,
                )?);
            }
            scalars.push(ResultScalar::new(
                "sampling_seed",
                "Sampling seed",
                None,
                ScalarValue::Count {
                    value: sampling.seed,
                },
            )?);
            scalars.push(ResultScalar::new(
                "sampling_policy",
                "Sampling policy",
                None,
                ScalarValue::Text {
                    value: sampling.policy.to_owned(),
                },
            )?);
        }
        Ok(Self::builder(
            analysis,
            ResultPayload::MonteCarlo(MonteCarloPayload {
                successful_trial_indices: result.successful_trial_indices.clone(),
                statistics,
            }),
            0,
        )
        .scalars(scalars))
    }

    /// Project one periodic steady-state result.
    pub fn from_pss(
        analysis: AnalysisInstanceId,
        result: &PssResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "PSS result";
        let point_count = result.time.len();
        if point_count == 0 {
            return Err(source_error(LOCATION, "a PSS result needs a time grid"));
        }
        require_named_columns(
            LOCATION,
            "PSS periodic waveforms",
            &result.node_names,
            result.waveforms.len(),
        )?;
        require_named_columns(
            LOCATION,
            "PSS branch currents",
            &result.branch_names,
            result.branch_waveforms.len(),
        )?;
        let axis = ResultAxis::new(
            "time",
            "Time",
            ResultAxisKind::Time,
            SignalUnit::Second,
            AxisValues::Real {
                values: finite_axis(LOCATION, "time", &result.time)?,
            },
        )?;
        let mut signals =
            Vec::with_capacity(result.waveforms.len() + result.branch_waveforms.len());
        for (names, waveforms, is_current) in [
            (&result.node_names, &result.waveforms, false),
            (&result.branch_names, &result.branch_waveforms, true),
        ] {
            for (name, waveform) in names.iter().zip(waveforms) {
                if waveform.values.len() != point_count {
                    return Err(source_error(
                        LOCATION,
                        format!(
                            "periodic waveform '{name}' has {} samples for {point_count} times",
                            waveform.values.len()
                        ),
                    ));
                }
                signals.push(ResultSignal::new(
                    if is_current {
                        current_descriptor(LOCATION, name, SignalValueType::Real, point_count)?
                    } else {
                        voltage_descriptor(LOCATION, name, SignalValueType::Real, point_count)?
                    },
                    None,
                    SeriesAvailability::Available,
                    SeriesValues::Real {
                        samples: finite_samples(LOCATION, name, &waveform.values)?,
                    },
                )?);
            }
        }

        let scalars = vec![
            real_scalar(
                LOCATION,
                "period",
                "Period",
                SignalUnit::Second,
                result.period,
            )?,
            real_scalar(
                LOCATION,
                "fundamental_frequency",
                "Fundamental frequency",
                SignalUnit::Hertz,
                result.frequency,
            )?,
            count_scalar(
                "shooting_iterations",
                "Shooting iterations",
                result.iterations,
            )?,
            real_scalar(
                LOCATION,
                "residual_norm",
                "Residual norm",
                SignalUnit::Dimensionless,
                result.residual_norm,
            )?,
            boolean_scalar(
                "period_detected",
                "Period auto-detected",
                result.period_detected,
            )?,
        ];

        let mut multipliers = Vec::with_capacity(result.floquet_multipliers.len());
        for multiplier in &result.floquet_multipliers {
            if !multiplier.re.is_finite() || !multiplier.im.is_finite() {
                return Err(source_error(LOCATION, "a Floquet multiplier is not finite"));
            }
            multipliers.push(ComplexSample::new(multiplier.re, multiplier.im));
        }
        let payload = super::payload::PssPayload {
            floquet_multipliers: multipliers,
            floquet_evidence: FloquetEvidenceDocument::from(&result.floquet_evidence),
            floquet_orbit_kind: result.floquet_orbit_kind.into(),
            trivial_floquet_multiplier_index: result.trivial_floquet_multiplier_index,
        };

        Ok(
            Self::builder(analysis, ResultPayload::Pss(payload), point_count)
                .axis(axis)
                .signals(signals)
                .scalars(scalars),
        )
    }

    /// Project one periodic AC result with all of its sideband spectra.
    ///
    /// Two authored settings travel on the result rather than in it. The
    /// spectra are solved at a unit drive, so every published response is
    /// scaled by [`PacResult::pac_magnitude`]; the conversion matrix is a
    /// transfer and is published unscaled. [`PacResult::include_dc`] selects
    /// whether the sideband-zero spectra are reported at all — the solve
    /// always spanned them, because the sidebands are coupled.
    pub fn from_pac(
        analysis: AnalysisInstanceId,
        result: &PacResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "PAC result";
        let sideband_range = result.conversion_matrix.sideband_range();
        if result.conversion_matrix.fundamental() != result.fundamental_frequency
            || result.conversion_matrix.frequencies() != result.frequencies
            || sideband_range != (result.sideband_min..=result.sideband_max)
        {
            return Err(source_error(
                LOCATION,
                "PAC conversion matrix coordinates disagree with the result",
            ));
        }
        let point_count = result.frequencies.len();
        if point_count == 0 {
            return Err(source_error(
                LOCATION,
                "a PAC sweep needs at least one frequency",
            ));
        }
        let drive = result.pac_magnitude;
        if !drive.is_finite() || drive <= 0.0 {
            return Err(source_error(
                LOCATION,
                "a PAC drive amplitude must be finite and positive",
            ));
        }
        let axis = ResultAxis::new(
            "offset_frequency",
            "Offset frequency",
            ResultAxisKind::OffsetFrequency,
            SignalUnit::Hertz,
            AxisValues::Real {
                values: finite_axis(LOCATION, "offset frequency", &result.frequencies)?,
            },
        )?;

        let mut signals = Vec::new();
        let mut sidebands = Vec::new();
        for sideband in sideband_range.clone() {
            if sideband == 0 && !result.include_dc {
                continue;
            }
            let qualifier = SeriesQualifier::PacSideband { sideband };
            let mut offsets = Vec::with_capacity(point_count);
            let mut absolutes = Vec::with_capacity(point_count);
            let mut node_columns = vec![Vec::with_capacity(point_count); result.node_names.len()];
            let mut branch_columns =
                vec![Vec::with_capacity(point_count); result.branch_names.len()];
            for index in 0..point_count {
                let data = result.get_sideband_data(index, sideband).ok_or_else(|| {
                    source_error(
                        LOCATION,
                        format!("sideband {sideband} is missing at frequency index {index}"),
                    )
                })?;
                if data.sideband != sideband {
                    return Err(source_error(
                        LOCATION,
                        "PAC sideband record identity disagrees with its position",
                    ));
                }
                offsets.push(data.frequency_offset);
                absolutes.push(data.absolute_frequency);
                if data.node_voltages.len() != result.node_names.len()
                    || data.branch_currents.len() != result.branch_names.len()
                {
                    return Err(source_error(
                        LOCATION,
                        "a PAC sideband record disagrees with the result schema",
                    ));
                }
                for (column, value) in node_columns.iter_mut().zip(&data.node_voltages) {
                    column.push(value * drive);
                }
                for (column, value) in branch_columns.iter_mut().zip(&data.branch_currents) {
                    column.push(value * drive);
                }
            }
            for (name, column) in result.node_names.iter().zip(&node_columns) {
                signals.push(ResultSignal::new(
                    voltage_descriptor(LOCATION, name, SignalValueType::Complex, point_count)?,
                    Some(qualifier.clone()),
                    SeriesAvailability::Available,
                    SeriesValues::Complex {
                        samples: finite_complex_samples(LOCATION, name, column)?,
                    },
                )?);
            }
            for (name, column) in result.branch_names.iter().zip(&branch_columns) {
                signals.push(ResultSignal::new(
                    current_descriptor(LOCATION, name, SignalValueType::Complex, point_count)?,
                    Some(qualifier.clone()),
                    SeriesAvailability::Available,
                    SeriesValues::Complex {
                        samples: finite_complex_samples(LOCATION, name, column)?,
                    },
                )?);
            }
            sidebands.push(PacSidebandDescriptor {
                sideband,
                frequency_offsets: finite_axis(LOCATION, "sideband offset", &offsets)?,
                absolute_frequencies: finite_axis(LOCATION, "sideband frequency", &absolutes)?,
            });
        }
        if sidebands.is_empty() {
            return Err(source_error(
                LOCATION,
                "a PAC run that withholds sideband zero must analyse another sideband",
            ));
        }

        let conversion_matrix = if result.conversion_matrix.is_materialized() {
            let mut entries = Vec::new();
            for frequency_index in 0..result.conversion_matrix.num_frequencies() {
                for output_sideband in sideband_range.clone() {
                    for input_sideband in sideband_range.clone() {
                        let value = result
                            .conversion_matrix
                            .get(frequency_index, output_sideband, input_sideband)
                            .map_err(|error| source_error(LOCATION, error.to_string()))?;
                        if !value.re.is_finite() || !value.im.is_finite() {
                            return Err(source_error(
                                LOCATION,
                                "a PAC conversion element is not finite",
                            ));
                        }
                        entries.push(PacConversionEntry {
                            frequency_index,
                            output_sideband,
                            input_sideband,
                            value: ComplexSample::new(value.re, value.im),
                        });
                    }
                }
            }
            Some(PacConversionMatrixDocument { entries })
        } else {
            None
        };

        let scalars = vec![
            count_scalar("newton_iterations", "Newton iterations", result.iterations)?,
            real_scalar(
                LOCATION,
                "residual_norm",
                "Residual norm",
                SignalUnit::Dimensionless,
                result.residual,
            )?,
        ];

        let payload = PacPayload {
            fundamental_frequency: result.fundamental_frequency,
            sideband_minimum: result.sideband_min,
            sideband_maximum: result.sideband_max,
            input_source: result.input_source.clone(),
            output_node: result.output_node.clone(),
            iterations: result.iterations,
            residual: result.residual,
            sidebands,
            conversion_matrix,
            relative_sweep: match result.relative_harmonic {
                Some(harmonic) => Some(PacRelativeSweepDocument {
                    harmonic,
                    values: finite_axis(LOCATION, "relative sweep", result.sweep_values())?,
                }),
                None => None,
            },
        };

        Ok(
            Self::builder(analysis, ResultPayload::Pac(payload), point_count)
                .axis(axis)
                .signals(signals)
                .scalars(scalars),
        )
    }

    /// Project one periodic transfer function: the single conversion path an
    /// authored `.PXF` card names, over the offset-frequency sweep it asked
    /// for.
    ///
    /// The card travels beside the result because a `PxfResult` is the
    /// numbers, not the measurement: which source drove the transfer and which
    /// probe read it are the card's own statement, and the same shape is why
    /// `from_pnoise` carries its authored output beside the spectrum.
    ///
    /// The four curve metrics are published as scalars. The Studio's own route
    /// computes and drops them; a curve with no -3 dB point or no 0 dB
    /// crossing records that determination rather than a fabricated number.
    pub fn from_pxf(
        analysis: AnalysisInstanceId,
        card: &crate::netlist::PxfCard,
        result: &PxfResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "PXF result";
        let point_count = result.points.len();
        if point_count == 0 {
            return Err(source_error(
                LOCATION,
                "a PXF sweep needs at least one transfer point",
            ));
        }
        // The card states the measurement and the result carries it out. If
        // the two name different sideband pairs they are not the same run, and
        // the document would describe a path nothing computed.
        if card.input_sideband != result.input_sideband
            || card.output_sideband != result.output_sideband
        {
            return Err(source_error(
                LOCATION,
                format!(
                    "the card measures sideband {} -> {} but the result carries {} -> {}",
                    card.input_sideband,
                    card.output_sideband,
                    result.input_sideband,
                    result.output_sideband
                ),
            ));
        }

        for (index, point) in result.points.iter().enumerate() {
            if point.sideband_in != result.input_sideband
                || point.sideband_out != result.output_sideband
            {
                return Err(source_error(
                    LOCATION,
                    format!("transfer point {index} names a different sideband conversion path"),
                ));
            }
        }

        let offsets = result
            .points
            .iter()
            .map(|point| point.freq_in)
            .collect::<Vec<_>>();
        let axis = ResultAxis::new(
            "offset_frequency",
            "Offset frequency",
            ResultAxisKind::OffsetFrequency,
            SignalUnit::Hertz,
            AxisValues::Real {
                values: finite_axis(LOCATION, "offset frequency", &offsets)?,
            },
        )?;

        let qualifier = SeriesQualifier::PxfConversion {
            input: card.input_sideband,
            output: card.output_sideband,
        };
        let transfers = result
            .points
            .iter()
            .map(|point| point.transfer)
            .collect::<Vec<_>>();
        let output_frequencies = result
            .points
            .iter()
            .map(|point| point.freq_out)
            .collect::<Vec<_>>();
        let signals = vec![
            ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    "transfer",
                    "Transfer",
                    // Volts out per unit of whatever the drive's own unit is:
                    // dimensionless for a voltage source, ohms for a current
                    // one. The document does not carry which kind of source
                    // `input_source` names, and `Dimensionless` would assert a
                    // pure ratio for a case that is not one.
                    SignalUnit::Unspecified,
                    SignalValueType::Complex,
                    point_count,
                )?,
                Some(qualifier),
                SeriesAvailability::Available,
                SeriesValues::Complex {
                    samples: finite_complex_samples(LOCATION, "transfer", &transfers)?,
                },
            )?,
            ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    "output_frequency",
                    "Converted output frequency",
                    SignalUnit::Hertz,
                    SignalValueType::Real,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real {
                    samples: finite_samples(LOCATION, "output_frequency", &output_frequencies)?,
                },
            )?,
        ];

        // The peak is a maximum over the sweep points whose magnitude is
        // finite. It is absent exactly when that set is empty -- an
        // identically zero transfer has `-inf` dB everywhere -- so there is no
        // crossing involved in either direction.
        let peak_absent = ScalarUnavailability::EmptyDomain;
        // The -3 dB bandwidth is measured relative to the peak, so without a
        // peak there is no level to fall below and the metric inherits the
        // empty domain rather than reporting a crossing that never happened.
        let bandwidth_absent = if result.peak_gain.is_some() {
            ScalarUnavailability::NoCrossover
        } else {
            ScalarUnavailability::EmptyDomain
        };
        // An exact unity sample is an observation even on a singleton sweep.
        // Absence means neither a unity sample nor a finite bracket was found.
        let unity_absent = ScalarUnavailability::NoCrossover;
        let scalars = vec![
            derived_metric_scalar(
                LOCATION,
                "peak_gain_db",
                "Peak gain",
                SignalUnit::decibel(),
                peak_absent,
                result.peak_gain.map(|(_, gain_db)| gain_db),
            )?,
            derived_metric_scalar(
                LOCATION,
                "peak_gain_frequency",
                "Peak gain frequency",
                SignalUnit::Hertz,
                peak_absent,
                result.peak_gain.map(|(frequency, _)| frequency),
            )?,
            derived_metric_scalar(
                LOCATION,
                "bandwidth_3db",
                "-3 dB bandwidth",
                SignalUnit::Hertz,
                bandwidth_absent,
                result.bandwidth_3db,
            )?,
            derived_metric_scalar(
                LOCATION,
                "unity_gain_frequency",
                "Unity gain frequency",
                SignalUnit::Hertz,
                unity_absent,
                result.unity_gain_freq,
            )?,
        ];

        let mut group_delay = Vec::with_capacity(point_count.saturating_sub(1));
        for (frequency, delay) in result.group_delay_curve() {
            if frequency.is_finite() && delay.is_nan() {
                // The primary grid identifies the omitted interval. A zero
                // transfer or unrepresentable derivative has no finite delay.
                continue;
            }
            if !frequency.is_finite() || !delay.is_finite() {
                return Err(source_error(
                    LOCATION,
                    format!("group delay at {frequency} Hz is not representable"),
                ));
            }
            group_delay.push(PxfGroupDelaySample { frequency, delay });
        }
        let dc_gain = result
            .dc_gain
            .map(|gain| {
                if gain.re.is_finite() && gain.im.is_finite() {
                    Ok(ComplexSample::new(gain.re, gain.im))
                } else {
                    Err(source_error(LOCATION, "the PXF DC gain is not finite"))
                }
            })
            .transpose()?;

        let payload = PxfPayload {
            fundamental_frequency: result.fundamental_freq,
            input_sideband: card.input_sideband,
            output_sideband: card.output_sideband,
            max_sideband: card.max_sideband,
            input_source: card.input_source.clone(),
            output_node: card.output_node.clone(),
            reference_node: card.output_ref.clone(),
            group_delay,
            dc_gain,
        };

        Ok(
            Self::builder(analysis, ResultPayload::Pxf(payload), point_count)
                .axis(axis)
                .signals(signals)
                .scalars(scalars),
        )
    }

    /// Project one periodic-stability run: the complete Floquet spectrum of
    /// the carrier's monodromy, on the mode-index axis it lives on.
    ///
    /// The card travels beside the result so the projection can refuse a card
    /// that states a different classification boundary or subharmonic policy
    /// than the spectrum was produced under, because then the two are not the
    /// same run.
    ///
    /// The six per-mode curves are published at the **complete** spectrum: a
    /// truncated spectrum cannot prove stability.
    pub fn from_pstb(
        analysis: AnalysisInstanceId,
        card: &crate::netlist::PstbCard,
        stability: &PeriodicStabilityResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "PSTB result";
        let result = &stability.result;
        if !card
            .probe_instance
            .eq_ignore_ascii_case(&stability.probe_instance)
        {
            return Err(source_error(
                LOCATION,
                format!(
                    "the card names probe '{}' but the spectrum was measured at '{}'",
                    card.probe_instance, stability.probe_instance,
                ),
            ));
        }
        let mode_count = result.multipliers.len();
        if mode_count == 0 {
            return Err(source_error(
                LOCATION,
                "a PSTB spectrum needs at least one Floquet mode",
            ));
        }
        if card.stability_threshold != result.stability_threshold
            || card.detect_subharmonics != result.detect_subharmonics
        {
            return Err(source_error(
                LOCATION,
                format!(
                    "the card asks for boundary {} with subharmonic detection {} but the spectrum \
                     was produced under boundary {} with detection {}",
                    card.stability_threshold,
                    card.detect_subharmonics,
                    result.stability_threshold,
                    result.detect_subharmonics
                ),
            ));
        }
        if stability.probe_participation.len() != mode_count {
            return Err(source_error(
                LOCATION,
                "the probe's participation is stated for every retained mode or for none",
            ));
        }

        let axis = ResultAxis::new(
            "mode",
            "Mode",
            ResultAxisKind::Index,
            SignalUnit::Dimensionless,
            AxisValues::Real {
                values: (1..=mode_count).map(|index| index as Value).collect(),
            },
        )?;

        let mut magnitude = Vec::with_capacity(mode_count);
        let mut phase_degrees = Vec::with_capacity(mode_count);
        let mut margin_db = Vec::with_capacity(mode_count);
        let mut damping = Vec::with_capacity(mode_count);
        let mut natural_frequency = Vec::with_capacity(mode_count);
        let mut modes = Vec::with_capacity(mode_count);
        for (multiplier, participation) in result
            .multipliers
            .iter()
            .zip(stability.probe_participation.iter().copied())
        {
            magnitude.push(multiplier.magnitude());
            phase_degrees.push(multiplier.phase_degrees());
            margin_db.push(multiplier.stability_margin_db());
            damping.push(multiplier.damping());
            natural_frequency.push(multiplier.natural_frequency());
            modes.push(PstbModeDocument {
                multiplier: ComplexSample::new(multiplier.value.re, multiplier.value.im),
                exponent: ComplexSample::new(multiplier.exponent.re, multiplier.exponent.im),
                probe_participation: participation,
                is_unstable: multiplier.is_unstable,
                is_trivial: multiplier.is_trivial,
                subharmonic_order: multiplier.subharmonic_order,
            });
        }

        let curve = |name: &'static str,
                     display: &'static str,
                     unit: SignalUnit,
                     values: &[Value]|
         -> Result<ResultSignal, ResultDocumentError> {
            ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    name,
                    display,
                    unit,
                    SignalValueType::Real,
                    mode_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real {
                    samples: finite_samples(LOCATION, name, values)?,
                },
            )
        };
        let signals = vec![
            curve(
                "multiplier_magnitude",
                "Floquet |lambda|",
                SignalUnit::Dimensionless,
                &magnitude,
            )?,
            curve(
                "multiplier_phase_deg",
                "Floquet phase",
                SignalUnit::Degree,
                &phase_degrees,
            )?,
            curve(
                "stability_margin_db",
                "Stability margin",
                SignalUnit::decibel(),
                &margin_db,
            )?,
            curve(
                "mode_damping",
                "Mode damping",
                SignalUnit::Custom("1/s".to_owned()),
                &damping,
            )?,
            curve(
                "mode_frequency_hz",
                "Mode frequency",
                SignalUnit::Hertz,
                &natural_frequency,
            )?,
            curve(
                "probe_mode_participation",
                "Probe mode participation",
                SignalUnit::Dimensionless,
                &stability.probe_participation,
            )?,
        ];

        let scalars = vec![
            real_scalar(
                LOCATION,
                "period",
                "Orbit period",
                SignalUnit::Second,
                result.period,
            )?,
            real_scalar(
                LOCATION,
                "fundamental_frequency",
                "Fundamental frequency",
                SignalUnit::Hertz,
                result.fundamental_frequency,
            )?,
            boolean_scalar("converged", "Converged", result.converged)?,
            count_scalar("num_unstable", "Unstable modes", result.num_unstable)?,
            real_scalar(
                LOCATION,
                "max_multiplier_magnitude",
                "Largest |lambda|",
                SignalUnit::Dimensionless,
                result.max_multiplier_magnitude,
            )?,
            match result.min_stability_margin_db {
                Some(margin) => real_scalar(
                    LOCATION,
                    "min_stability_margin_db",
                    "Smallest stability margin",
                    SignalUnit::decibel(),
                    margin,
                )?,
                // The margin is a minimum over the modes that are not the
                // autonomous phase mode, and that set can be empty -- a
                // spectrum holding only its phase mode. That is a
                // determination about the orbit, and `-inf` would report a
                // margin the orbit does not have. The set being empty is not
                // a crossing the spectrum failed to make, so it is not
                // `NoCrossover`: nothing here crosses anything.
                None => ResultScalar::new(
                    "min_stability_margin_db",
                    "Smallest stability margin",
                    Some(SignalUnit::decibel()),
                    ScalarValue::Unavailable {
                        reason: ScalarUnavailability::EmptyDomain,
                    },
                )?,
            },
        ];

        let payload = PstbPayload {
            period: result.period,
            fundamental_frequency: result.fundamental_frequency,
            probe_instance: stability.probe_instance.clone(),
            probe_state_index: stability.probe_state_index,
            probe_state_projection: stability.probe_state_projection.clone(),
            stability_threshold: result.stability_threshold,
            detect_subharmonics: result.detect_subharmonics,
            floquet_evidence: FloquetEvidenceDocument::from(&result.floquet_evidence),
            floquet_orbit_kind: FloquetOrbitTag::from(result.orbit_kind),
            trivial_multiplier_index: result.trivial_multiplier_index,
            stability_classification: PstbStabilityTag::from(result.stability),
            modes,
            num_unstable: result.num_unstable,
            subharmonics: result.subharmonics.clone(),
            iterations: result.iterations,
        };

        Ok(
            Self::builder(analysis, ResultPayload::Pstb(payload), mode_count)
                .axis(axis)
                .signals(signals)
                .scalars(scalars),
        )
    }

    /// Project one phase-noise result.
    pub fn from_pnoise(
        analysis: AnalysisInstanceId,
        result: &PeriodicNoiseResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        match result {
            PeriodicNoiseResult::Spectral(result) => Self::from_spectral_pnoise(analysis, result),
            PeriodicNoiseResult::Driven { output, result } => {
                Self::from_driven_pnoise(analysis, output, result)
            }
            PeriodicNoiseResult::Oscillator { output, result } => {
                Self::from_oscillator_pnoise(analysis, output, result)
            }
        }
    }

    /// Project one driven `.PNOISE` run.
    ///
    /// A driven run reports an absolute output voltage PSD, not a
    /// carrier-normalized ratio, so it is published in V^2/Hz with each noise
    /// source's own contribution beside it. There is no carrier to normalize
    /// against and inventing one would be a fabricated number.
    fn from_driven_pnoise(
        analysis: AnalysisInstanceId,
        output: &str,
        result: &crate::engine::PnoiseAnalysisResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "driven PNoise result";
        let point_count = result.frequencies.len();
        let timing = result
            .sampling
            .as_ref()
            .is_some_and(|sampling| sampling.request.is_timing());
        if let Some(sampling) = &result.sampling {
            sampling
                .validate()
                .map_err(|detail| source_error(LOCATION, detail))?;
            if sampling.carrier_frequency_hz != result.fundamental_freq
                || result.sidebands.output != 0
                || result
                    .frequencies
                    .iter()
                    .any(|f| *f <= 0.0 || *f > result.fundamental_freq / 2.0)
            {
                return Err(source_error(
                    LOCATION,
                    "sampled PNoise carrier, sideband or offset band is inconsistent",
                ));
            }
        }
        let output_unit = SignalUnit::Custom(result.output_spectral_unit().into());
        if point_count == 0 {
            return Err(source_error(
                LOCATION,
                "a periodic-noise sweep needs at least one offset",
            ));
        }
        if result.output_noise.len() != point_count {
            return Err(source_error(
                LOCATION,
                "the output noise density does not cover every swept offset",
            ));
        }
        let axis = ResultAxis::new(
            "offset_frequency",
            "Offset frequency",
            ResultAxisKind::OffsetFrequency,
            SignalUnit::Hertz,
            AxisValues::Real {
                values: finite_axis(LOCATION, "offset frequency", &result.frequencies)?,
            },
        )?;

        let mut signals = vec![ResultSignal::new(
            analysis_descriptor(
                LOCATION,
                "output_noise",
                "Output noise density",
                output_unit.clone(),
                SignalValueType::Real,
                point_count,
            )?,
            None,
            SeriesAvailability::Available,
            SeriesValues::Real {
                samples: finite_samples(LOCATION, "output_noise", &result.output_noise)?,
            },
        )?];
        if let Some(input_noise) = &result.input_noise {
            if input_noise.len() != point_count {
                return Err(source_error(
                    LOCATION,
                    "the input-referred noise density does not cover every swept offset",
                ));
            }
            signals.push(ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    "input_referred_noise",
                    "Input-referred noise density",
                    input_noise_density_unit(result.input_quantity),
                    SignalValueType::Real,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real {
                    samples: finite_samples(LOCATION, "input_referred_noise", input_noise)?,
                },
            )?);
        }
        for (label, density) in &result.contributors {
            if density.len() != point_count {
                return Err(source_error(
                    LOCATION,
                    format!("contributor '{label}' does not cover every swept offset"),
                ));
            }
            let canonical = format!("contribution:{}", label.to_ascii_lowercase());
            signals.push(ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    &canonical,
                    &format!("Noise from {label}"),
                    output_unit.clone(),
                    SignalValueType::Real,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real {
                    samples: finite_samples(LOCATION, &canonical, density)?,
                },
            )?);
        }

        let mut scalars = vec![
            real_scalar(
                LOCATION,
                "carrier_frequency",
                "Carrier frequency",
                SignalUnit::Hertz,
                result.fundamental_freq,
            )?,
            boolean_scalar("converged", "Converged", result.converged)?,
        ];
        if result.sidebands.input != 0 || result.sidebands.output != 0 {
            for (name, label, value) in [
                ("input_sideband", "Input sideband", result.sidebands.input),
                (
                    "output_sideband",
                    "Output sideband",
                    result.sidebands.output,
                ),
            ] {
                scalars.push(real_scalar(
                    LOCATION,
                    name,
                    label,
                    SignalUnit::Dimensionless,
                    f64::from(value),
                )?);
            }
        }
        // Present only when the card asked to integrate; absent is "not
        // asked", never "zero".
        if let Some(total) = result.integrated_output_noise {
            scalars.push(real_scalar(
                LOCATION,
                "integrated_output_noise",
                "Integrated output noise",
                if timing {
                    SignalUnit::Second
                } else {
                    SignalUnit::Volt
                },
                total,
            )?);
        }
        if let Some(total) = result.integrated_input_noise {
            scalars.push(real_scalar(
                LOCATION,
                "integrated_input_referred_noise",
                "Integrated input-referred noise",
                if result.input_quantity
                    == Some(crate::analysis::noise::NoiseInputQuantity::Current)
                {
                    SignalUnit::Ampere
                } else {
                    SignalUnit::Volt
                },
                total,
            )?);
        }
        let payload = PNoisePayload {
            sampling: result.sampling.clone(),
            output_node: output.to_owned(),
            jitter_bandwidth: None,
            contributors: Vec::new(),
            oscillator: None,
        };
        Ok(
            Self::builder(analysis, ResultPayload::PNoise(payload), point_count)
                .axis(axis)
                .signals(signals)
                .scalars(scalars),
        )
    }

    /// Project one autonomous oscillator phase-noise run.
    ///
    /// The spectrum is carrier-normalized by construction, and the Demir
    /// diffusion evidence travels with it so a reader can check that the
    /// published curve preserves carrier power. The output's single-sideband
    /// noise in V^2/Hz is published under the name and unit a driven run
    /// gives its output noise, so a deck reads its output noise the same way
    /// whether the circuit is driven or oscillates.
    fn from_oscillator_pnoise(
        analysis: AnalysisInstanceId,
        output: &str,
        result: &crate::engine::OscPnoiseResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "oscillator PNoise result";
        let point_count = result.frequencies.len();
        if point_count == 0 {
            return Err(source_error(
                LOCATION,
                "a phase-noise sweep needs at least one offset",
            ));
        }
        if result.phase_noise_dbc.len() != point_count {
            return Err(source_error(
                LOCATION,
                "the phase-noise density does not cover every swept offset",
            ));
        }
        let axis = ResultAxis::new(
            "offset_frequency",
            "Offset frequency",
            ResultAxisKind::OffsetFrequency,
            SignalUnit::Hertz,
            AxisValues::Real {
                values: finite_axis(LOCATION, "offset frequency", &result.frequencies)?,
            },
        )?;
        let mut signals = vec![ResultSignal::new(
            analysis_descriptor(
                LOCATION,
                "phase_noise",
                "Phase noise",
                dbc_per_hertz(),
                SignalValueType::Real,
                point_count,
            )?,
            None,
            SeriesAvailability::Available,
            SeriesValues::Real {
                samples: finite_samples(LOCATION, "phase_noise", &result.phase_noise_dbc)?,
            },
        )?];
        if result.output_noise.len() != point_count {
            return Err(source_error(
                LOCATION,
                "the output noise density does not cover every swept offset",
            ));
        }
        signals.push(ResultSignal::new(
            analysis_descriptor(
                LOCATION,
                "output_noise",
                "Output noise density",
                SignalUnit::Custom("V^2/Hz".into()),
                SignalValueType::Real,
                point_count,
            )?,
            None,
            SeriesAvailability::Available,
            SeriesValues::Real {
                samples: finite_samples(LOCATION, "output_noise", &result.output_noise)?,
            },
        )?);
        if result.phase_error_psd.len() != point_count {
            return Err(source_error(
                LOCATION,
                "the phase-error PSD does not cover every swept offset",
            ));
        }
        signals.push(ResultSignal::new(
            analysis_descriptor(
                LOCATION,
                "phase_error_psd",
                "Phase-error density",
                SignalUnit::Custom("rad^2/Hz".into()),
                SignalValueType::Real,
                point_count,
            )?,
            None,
            SeriesAvailability::Available,
            SeriesValues::Real {
                samples: finite_samples(LOCATION, "phase_error_psd", &result.phase_error_psd)?,
            },
        )?);
        for (label, density) in &result.phase_noise_contributors {
            if density.len() != point_count {
                return Err(source_error(
                    LOCATION,
                    format!("contributor '{label}' does not cover every swept offset"),
                ));
            }
            let canonical = format!("contribution:{}", label.to_ascii_lowercase());
            signals.push(ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    &canonical,
                    &format!("Phase noise from {label}"),
                    SignalUnit::Custom("rad^2/Hz".into()),
                    SignalValueType::Real,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real {
                    samples: finite_samples(LOCATION, &canonical, density)?,
                },
            )?);
        }
        // The solved period is the carrier: reporting it as a frequency here
        // keeps the scalar name meaning the same thing it does for a driven
        // run, and the period itself is retained in the payload.
        let carrier = if result.period.is_finite() && result.period > 0.0 {
            1.0 / result.period
        } else {
            return Err(source_error(
                LOCATION,
                format!("the solved oscillation period is {}", result.period),
            ));
        };
        let mut scalars = vec![
            real_scalar(
                LOCATION,
                "carrier_frequency",
                "Carrier frequency",
                SignalUnit::Hertz,
                carrier,
            )?,
            boolean_scalar("converged", "Converged", true)?,
        ];
        // Present only when the card asked to integrate; absent is "not
        // asked", never "zero".
        if let Some(total) = result.integrated_phase_noise {
            scalars.push(real_scalar(
                LOCATION,
                "integrated_phase_noise",
                "Integrated phase noise",
                SignalUnit::Radian,
                total,
            )?);
            scalars.push(real_scalar(
                LOCATION,
                "timing_jitter_rms",
                "RMS timing jitter",
                SignalUnit::Second,
                total * result.period / std::f64::consts::TAU,
            )?);
        }
        for value in [result.diffusion_constant, result.period, result.corner_hz] {
            if !value.is_finite() {
                return Err(source_error(
                    LOCATION,
                    format!("a phase-diffusion figure is {value}"),
                ));
            }
        }
        let payload = PNoisePayload {
            sampling: None,
            output_node: output.to_owned(),
            jitter_bandwidth: None,
            contributors: Vec::new(),
            oscillator: Some(OscillatorPhaseNoiseDocument {
                diffusion_constant: result.diffusion_constant,
                period: result.period,
                corner_frequency: result.corner_hz,
            }),
        };
        Ok(
            Self::builder(analysis, ResultPayload::PNoise(payload), point_count)
                .axis(axis)
                .signals(signals)
                .scalars(scalars),
        )
    }

    /// Project one directly assembled spectral phase-noise result.
    fn from_spectral_pnoise(
        analysis: AnalysisInstanceId,
        result: &PnoiseResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "PNoise result";
        let point_count = result.spectral_points.len();
        if point_count == 0 {
            return Err(source_error(
                LOCATION,
                "a phase-noise sweep needs at least one point",
            ));
        }
        let offsets = result
            .spectral_points
            .iter()
            .map(|point| point.offset_freq)
            .collect::<Vec<_>>();
        let axis = ResultAxis::new(
            "offset_frequency",
            "Offset frequency",
            ResultAxisKind::OffsetFrequency,
            SignalUnit::Hertz,
            AxisValues::Real {
                values: finite_axis(LOCATION, "offset frequency", &offsets)?,
            },
        )?;

        let density = result
            .spectral_points
            .iter()
            .map(|point| point.pn_dbc_hz)
            .collect::<Vec<_>>();
        let mut signals = vec![ResultSignal::new(
            analysis_descriptor(
                LOCATION,
                "phase_noise",
                "Phase noise",
                dbc_per_hertz(),
                SignalValueType::Real,
                point_count,
            )?,
            None,
            SeriesAvailability::Available,
            SeriesValues::Real {
                samples: finite_samples(LOCATION, "phase_noise", &density)?,
            },
        )?];

        /// An optional phase-noise channel: its signal name, its display
        /// label, and how to read it off one point when the run produced it.
        type OptionalPhaseNoiseChannel = (
            &'static str,
            &'static str,
            fn(&PhaseNoisePoint) -> Option<Value>,
        );

        let optional: [OptionalPhaseNoiseChannel; 3] = [
            ("am_noise", "AM noise", |point| point.am_noise),
            ("upper_sideband_noise", "Upper sideband", |point| {
                point.upper_sideband
            }),
            ("lower_sideband_noise", "Lower sideband", |point| {
                point.lower_sideband
            }),
        ];
        for (canonical, display, extract) in optional {
            let column = result
                .spectral_points
                .iter()
                .map(extract)
                .collect::<Vec<_>>();
            if column.iter().all(Option::is_none) {
                continue;
            }
            for value in column.iter().flatten() {
                if !value.is_finite() {
                    return Err(source_error(
                        LOCATION,
                        format!("'{canonical}' sample is {value}"),
                    ));
                }
            }
            signals.push(ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    canonical,
                    display,
                    dbc_per_hertz(),
                    SignalValueType::Real,
                    point_count,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real { samples: column },
            )?);
        }

        let mut scalars = vec![
            real_scalar(
                LOCATION,
                "carrier_frequency",
                "Carrier frequency",
                SignalUnit::Hertz,
                result.carrier_freq,
            )?,
            boolean_scalar("converged", "Converged", result.converged)?,
        ];
        if let Some(jitter) = result.rms_jitter {
            scalars.push(real_scalar(
                LOCATION,
                "rms_jitter",
                "RMS jitter",
                SignalUnit::Second,
                jitter,
            )?);
        }
        if let Some(phase_error) = result.rms_phase_error {
            scalars.push(real_scalar(
                LOCATION,
                "rms_phase_error",
                "RMS phase error",
                SignalUnit::Radian,
                phase_error,
            )?);
        }

        let mut contributors = Vec::with_capacity(result.contributors.len());
        for contributor in &result.contributors {
            let mut contributions = Vec::with_capacity(contributor.contributions.len());
            for (offset, value) in &contributor.contributions {
                if !offset.is_finite() || !value.is_finite() {
                    return Err(source_error(
                        LOCATION,
                        format!("contributor '{}' has a non-finite sample", contributor.name),
                    ));
                }
                contributions.push(PNoiseContribution {
                    offset_frequency: *offset,
                    contribution_dbc_per_hz: *value,
                });
            }
            contributors.push(PNoiseContributor {
                name: contributor.name.clone(),
                device_type: contributor.device_type.clone(),
                contributions,
                percentage: contributor.percentage,
            });
        }

        let payload = PNoisePayload {
            sampling: None,
            output_node: result.output_node.clone(),
            jitter_bandwidth: result
                .jitter_bandwidth
                .map(|(start, stop)| PNoiseBandwidth { start, stop }),
            contributors,
            oscillator: None,
        };

        Ok(
            Self::builder(analysis, ResultPayload::PNoise(payload), point_count)
                .axis(axis)
                .signals(signals)
                .scalars(scalars),
        )
    }

    /// Project one harmonic-balance result.
    pub fn from_harmonic_balance(
        analysis: AnalysisInstanceId,
        result: &HbResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "harmonic-balance result";
        let (axes, signals) = harmonic_balance_series(LOCATION, result)?;
        let point_count = result.harmonic_frequencies.len();
        let scalars = vec![
            boolean_scalar("converged", "Converged", result.converged)?,
            count_scalar("newton_iterations", "Newton iterations", result.iterations)?,
            real_scalar(
                LOCATION,
                "residual_norm",
                "Residual norm",
                SignalUnit::Dimensionless,
                result.residual_norm,
            )?,
            real_scalar(
                LOCATION,
                "fundamental_frequency",
                "Fundamental frequency",
                SignalUnit::Hertz,
                result.fundamental_freq,
            )?,
            count_scalar("harmonic_count", "Harmonics", result.num_harmonics)?,
            real_scalar(
                LOCATION,
                "solve_time_seconds",
                "Solve time",
                SignalUnit::Second,
                result.solve_time_seconds,
            )?,
        ];

        let mut reactive_spectra = Vec::with_capacity(result.reactive_spectra.len());
        for spectrum in &result.reactive_spectra {
            reactive_spectra.push(HbReactiveSpectrumDocument {
                device_name: spectrum.device_name.clone(),
                kind: spectrum.kind.into(),
                voltage_coefficients: complex_document_samples(
                    LOCATION,
                    &spectrum.device_name,
                    &spectrum.voltage_coefficients,
                )?,
                current_coefficients: complex_document_samples(
                    LOCATION,
                    &spectrum.device_name,
                    &spectrum.current_coefficients,
                )?,
                dc_current_is_exact: spectrum.dc_current_is_exact,
            });
        }

        let payload = HarmonicBalancePayload {
            tones: result.tones.clone(),
            reactive_spectra,
            continuation_limitations: result
                .continuation_limitations
                .iter()
                .map(Into::into)
                .collect(),
        };

        let mut builder = Self::builder(analysis, ResultPayload::Hb(payload), point_count);
        for axis in axes {
            builder = builder.axis(axis);
        }
        Ok(builder.signals(signals).scalars(scalars))
    }

    /// Project one envelope-following result.
    pub fn from_envelope(
        analysis: AnalysisInstanceId,
        result: &EnvelopeResult,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        const LOCATION: &str = "envelope result";
        let transient =
            Self::from_transient(analysis, result.continued_transient(), None, Vec::new())?;
        let carrier = result.carrier();
        let mut node_spectra = Vec::with_capacity(carrier.spectral_voltages.len());
        for spectrum in &carrier.spectral_voltages {
            node_spectra.push(EnvelopeNodeSpectrum {
                node_name: spectrum.node_name.clone(),
                coefficients: complex_document_samples(
                    LOCATION,
                    &spectrum.node_name,
                    &spectrum.coefficients,
                )?,
            });
        }
        let state = result.state();
        let payload = EnvelopePayload {
            continuation: EnvelopeContinuationDocument {
                guarantee: result.guarantee().into(),
                carrier_fundamental_frequency: state.fundamental_freq(),
                carrier_harmonics: state.num_harmonics(),
                hb_config_identity: state.hb_config_identity().to_owned(),
                canonical_frozen_sources: state.canonical_frozen_sources().to_vec(),
                original_netlist_identity: state.original_netlist_identity().to_owned(),
                resolved_simulation_identity: state.resolved_simulation_identity().to_owned(),
                history_step: state.history_step(),
                time_origin: state.time_origin(),
                slow_time_duration: result.slow_time_duration(),
                slow_time_max_step: result.slow_time_max_step(),
            },
            carrier: EnvelopeCarrierDocument {
                converged: carrier.converged,
                iterations: carrier.iterations,
                residual_norm: carrier.residual_norm,
                fundamental_frequency: carrier.fundamental_freq,
                harmonic_frequencies: finite_axis(
                    LOCATION,
                    "carrier harmonic frequency",
                    &carrier.harmonic_frequencies,
                )?,
                node_spectra,
            },
            transient: transient_payload_of(&transient)?,
        };
        Ok(transient.replace_payload(ResultPayload::Envelope(Box::new(payload))))
    }
}

//=============================================================================
// Shared projections
//=============================================================================

fn complex_document_samples(
    location: &'static str,
    name: &str,
    values: &[Complex64],
) -> Result<Vec<ComplexSample>, ResultDocumentError> {
    values
        .iter()
        .map(|value| {
            if value.re.is_finite() && value.im.is_finite() {
                Ok(ComplexSample::new(value.re, value.im))
            } else {
                Err(source_error(
                    location,
                    format!("'{name}' has a non-finite coefficient"),
                ))
            }
        })
        .collect()
}

/// One node or branch signal a transient result names, with its waveform: empty where the run
/// did not keep it.
struct TransientSignal<'r> {
    descriptor: SignalDescriptor,
    name: &'r str,
    waveform: &'r [Value],
}

/// The node and branch signals a transient result names, in its document's order: the node
/// values, the branch currents, then each Verilog-A instance's own branch currents.
fn transient_inventory<'r>(
    location: &'static str,
    result: &'r TransientResult,
    point_count: usize,
) -> Result<Vec<TransientSignal<'r>>, ResultDocumentError> {
    let mut signals = Vec::with_capacity(result.voltages.len() + result.branch_currents.len());
    // An event-only net gets no voltage descriptor at all, not an
    // unprojected one: `NotProjected` promises that the descriptor is
    // evidence the signal exists and this run chose not to keep it, and
    // the voltage of an event net does not exist. The net reaches the
    // document through its event trace, which is its carrier.
    let event_only = result.event_only_node_mask();
    let mut instance_currents = Vec::new();
    for (index, (name, waveform)) in result.node_names.iter().zip(&result.voltages).enumerate() {
        if event_only.get(index).copied().unwrap_or(false) {
            continue;
        }
        // A Verilog-A instance's own unknowns are listed as the
        // operating-point builder lists them.
        let (descriptor, listed) = match result.instance_unknowns.get(index).copied().flatten() {
            None => {
                let units = result.potential_units.get(index).and_then(Option::as_deref);
                (
                    potential_descriptor(location, name, units, point_count)?,
                    &mut signals,
                )
            }
            Some(InstanceUnknown::BranchCurrent) => (
                current_descriptor(location, name, SignalValueType::Real, point_count)?,
                &mut instance_currents,
            ),
            Some(InstanceUnknown::Private) => continue,
        };
        listed.push(TransientSignal {
            descriptor,
            name,
            waveform,
        });
    }
    for (name, waveform) in result.branch_names.iter().zip(&result.branch_currents) {
        signals.push(TransientSignal {
            descriptor: current_descriptor(location, name, SignalValueType::Real, point_count)?,
            name,
            waveform,
        });
    }
    signals.append(&mut instance_currents);
    Ok(signals)
}

/// A transient's device values grouped by device, each trace's values given by `values`, then
/// the values the run computed but did not keep, named with none.
fn transient_device_states(
    location: &'static str,
    result: &TransientResult,
    mut values: impl FnMut(
        &crate::engine::TransientDeviceOpTrace,
    ) -> Result<Vec<Option<f64>>, ResultDocumentError>,
) -> Result<Vec<DeviceStateSeries>, ResultDocumentError> {
    let mut device_columns: BTreeMap<String, Vec<DeviceParameterSeries>> = BTreeMap::new();
    let mut device_order: Vec<String> = Vec::new();
    let solved_branches = solved_branch_names(result.branch_names.iter().map(String::as_str));
    for trace in &result.device_op_traces {
        let entry = device_columns
            .entry(trace.device_name.clone())
            .or_insert_with(|| {
                device_order.push(trace.device_name.clone());
                Vec::new()
            });
        entry.push(DeviceParameterSeries {
            name: trace.parameter.clone(),
            unit: device_parameter_unit(&trace.device_name, &trace.parameter, &solved_branches),
            description: None,
            availability: SeriesAvailability::Available,
            values: values(trace)?,
        });
    }
    // The values the run computed but did not keep complete each device's
    // inventory by name, as an unsaved node keeps its descriptor.
    for device in &result.unsaved_device_ops {
        let entry = device_columns
            .entry(device.device_name.clone())
            .or_insert_with(|| {
                device_order.push(device.device_name.clone());
                Vec::new()
            });
        for parameter in &device.parameters {
            if entry
                .iter()
                .any(|kept| kept.name.eq_ignore_ascii_case(parameter))
            {
                continue;
            }
            entry.push(DeviceParameterSeries {
                name: parameter.clone(),
                unit: device_parameter_unit(&device.device_name, parameter, &solved_branches),
                description: None,
                availability: SeriesAvailability::NotProjected,
                values: Vec::new(),
            });
        }
    }
    let mut device_states = Vec::with_capacity(device_order.len());
    for name in device_order {
        let parameters = device_columns
            .remove(&name)
            .ok_or_else(|| source_error(location, "device trace grouping lost a device"))?;
        device_states.push(DeviceStateSeries::new(name, None, Vec::new(), parameters)?);
    }
    Ok(device_states)
}

/// A transient's efficiency report as scalars, so every export of its document carries it.
fn transient_scalars(result: &TransientResult) -> Result<Vec<ResultScalar>, ResultDocumentError> {
    match result
        .energy
        .as_ref()
        .and_then(|ledger| ledger.report.as_ref())
    {
        Some(report) => efficiency_scalars(report),
        None => Ok(Vec::new()),
    }
}

fn projected_real_series(
    location: &'static str,
    descriptor: SignalDescriptor,
    name: &str,
    waveform: &[Value],
    point_count: usize,
) -> Result<ResultSignal, ResultDocumentError> {
    // A series the run did not keep is named with no samples.
    if waveform.is_empty() {
        return ResultSignal::new(
            descriptor,
            None,
            SeriesAvailability::NotProjected,
            SeriesValues::Real {
                samples: Vec::new(),
            },
        );
    }
    if waveform.len() != point_count {
        return Err(source_error(
            location,
            format!(
                "'{name}' has {} samples for {point_count} times",
                waveform.len()
            ),
        ));
    }
    ResultSignal::new(
        descriptor,
        None,
        SeriesAvailability::Available,
        SeriesValues::Real {
            samples: finite_samples(location, name, waveform)?,
        },
    )
}

fn complex_frequency_sweep<T>(
    location: &'static str,
    points: &[T],
    frequency: impl Fn(&T) -> Value,
    voltages: impl Fn(&T) -> (&Vec<String>, &Vec<Complex64>),
    currents: impl Fn(&T) -> (&Vec<String>, &Vec<Complex64>),
    qualifier: Option<SeriesQualifier>,
) -> Result<(ResultAxis, Vec<ResultSignal>), ResultDocumentError> {
    complex_frequency_sweep_with_abort(
        location,
        points,
        frequency,
        voltages,
        currents,
        qualifier,
        &crate::NoAbort,
    )
}

fn complex_frequency_sweep_with_abort<T>(
    location: &'static str,
    points: &[T],
    frequency: impl Fn(&T) -> Value,
    voltages: impl Fn(&T) -> (&Vec<String>, &Vec<Complex64>),
    currents: impl Fn(&T) -> (&Vec<String>, &Vec<Complex64>),
    qualifier: Option<SeriesQualifier>,
    abort: &dyn crate::AbortSignal,
) -> Result<(ResultAxis, Vec<ResultSignal>), ResultDocumentError> {
    super::check_abort(abort)?;
    let first = points
        .first()
        .ok_or_else(|| source_error(location, "a frequency sweep needs at least one point"))?;
    let point_count = points.len();
    let (node_names, node_values) = voltages(first);
    let (branch_names, branch_values) = currents(first);
    require_named_columns(location, "node voltages", node_names, node_values.len())?;
    require_named_columns(
        location,
        "branch currents",
        branch_names,
        branch_values.len(),
    )?;
    for point in points {
        super::check_abort(abort)?;
        if voltages(point).0 != node_names || currents(point).0 != branch_names {
            return Err(source_error(
                location,
                "frequency points do not share one signal schema",
            ));
        }
    }

    let frequencies = points.iter().map(&frequency).collect::<Vec<_>>();
    let axis = ResultAxis::new(
        "frequency",
        "Frequency",
        ResultAxisKind::Frequency,
        SignalUnit::Hertz,
        AxisValues::Real {
            values: finite_axis(location, "frequency", &frequencies)?,
        },
    )?;

    let mut signals = Vec::with_capacity(node_names.len() + branch_names.len());
    for (index, name) in node_names.iter().enumerate() {
        super::check_abort(abort)?;
        let column = points
            .iter()
            .map(|point| {
                super::check_abort(abort)?;
                voltages(point).1.get(index).copied().ok_or_else(|| {
                    source_error(location, format!("node '{name}' is missing at a point"))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        signals.push(ResultSignal::new(
            voltage_descriptor(location, name, SignalValueType::Complex, point_count)?,
            qualifier.clone(),
            SeriesAvailability::Available,
            SeriesValues::Complex {
                samples: finite_complex_samples(location, name, &column)?,
            },
        )?);
    }
    for (index, name) in branch_names.iter().enumerate() {
        super::check_abort(abort)?;
        let column = points
            .iter()
            .map(|point| {
                super::check_abort(abort)?;
                currents(point).1.get(index).copied().ok_or_else(|| {
                    source_error(location, format!("branch '{name}' is missing at a point"))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        signals.push(ResultSignal::new(
            current_descriptor(location, name, SignalValueType::Complex, point_count)?,
            qualifier.clone(),
            SeriesAvailability::Available,
            SeriesValues::Complex {
                samples: finite_complex_samples(location, name, &column)?,
            },
        )?);
    }
    Ok((axis, signals))
}

fn distortion_response_signals(
    location: &'static str,
    responses: &[AcResult],
    qualifier: Option<SeriesQualifier>,
) -> Result<Vec<ResultSignal>, ResultDocumentError> {
    let (_, signals) = complex_frequency_sweep(
        location,
        responses,
        |response| response.frequency,
        |response| (&response.node_names, &response.voltages),
        |response| (&response.branch_names, &response.currents),
        qualifier,
    )?;
    Ok(signals)
}

fn harmonic_balance_series(
    location: &'static str,
    result: &HbResult,
) -> Result<(Vec<ResultAxis>, Vec<ResultSignal>), ResultDocumentError> {
    let point_count = result.harmonic_frequencies.len();
    if point_count == 0 {
        return Err(source_error(
            location,
            "an HB result needs harmonic frequencies",
        ));
    }
    let harmonic_axis = ResultAxis::new(
        "harmonic",
        "Harmonic",
        ResultAxisKind::HarmonicIndex,
        SignalUnit::Dimensionless,
        AxisValues::Integer {
            values: (0..point_count).map(|index| index as i64).collect(),
        },
    )?;
    let frequency_axis = ResultAxis::new(
        "frequency",
        "Frequency",
        ResultAxisKind::Frequency,
        SignalUnit::Hertz,
        AxisValues::Real {
            values: finite_axis(location, "harmonic frequency", &result.harmonic_frequencies)?,
        },
    )?;

    let mut signals =
        Vec::with_capacity(result.spectral_voltages.len() + result.mna_branch_currents.len());
    for spectrum in &result.spectral_voltages {
        check_harmonic_grid(
            location,
            &spectrum.node_name,
            &spectrum.frequencies,
            &result.harmonic_frequencies,
            spectrum.coefficients.len(),
        )?;
        signals.push(ResultSignal::new(
            voltage_descriptor(
                location,
                &spectrum.node_name,
                SignalValueType::Complex,
                point_count,
            )?,
            None,
            SeriesAvailability::Available,
            SeriesValues::Complex {
                samples: finite_complex_samples(
                    location,
                    &spectrum.node_name,
                    &spectrum.coefficients,
                )?,
            },
        )?);
    }
    for spectrum in &result.mna_branch_currents {
        check_harmonic_grid(
            location,
            &spectrum.device_name,
            &spectrum.frequencies,
            &result.harmonic_frequencies,
            spectrum.coefficients.len(),
        )?;
        signals.push(ResultSignal::new(
            current_descriptor(
                location,
                &spectrum.device_name,
                SignalValueType::Complex,
                point_count,
            )?,
            None,
            SeriesAvailability::Available,
            SeriesValues::Complex {
                samples: finite_complex_samples(
                    location,
                    &spectrum.device_name,
                    &spectrum.coefficients,
                )?,
            },
        )?);
    }
    Ok((vec![harmonic_axis, frequency_axis], signals))
}

fn check_harmonic_grid(
    location: &'static str,
    name: &str,
    declared: &[Value],
    expected: &[Value],
    coefficient_count: usize,
) -> Result<(), ResultDocumentError> {
    if coefficient_count != expected.len() {
        return Err(source_error(
            location,
            format!(
                "'{name}' has {coefficient_count} coefficients for {} harmonics",
                expected.len()
            ),
        ));
    }
    if !declared.is_empty() && declared != expected {
        return Err(source_error(
            location,
            format!("'{name}' declares a different harmonic frequency grid"),
        ));
    }
    Ok(())
}

fn transient_payload_of(
    builder: &AnalysisResultDocumentBuilder,
) -> Result<TransientPayload, ResultDocumentError> {
    match builder.payload_ref() {
        ResultPayload::Tran(payload) => Ok(payload.clone()),
        other => Err(source_error(
            "envelope result",
            format!(
                "the continued transient produced a {} payload",
                other.result_kind().tag()
            ),
        )),
    }
}

/// A transient's efficiency report as scalars: its window, the powers, the stored energy
/// change, the efficiency and the checksum, then each device's dissipation, RMS current and peak
/// current. Every value is a number, so a flat table carries them all; the window's kind and the
/// input and load devices are in the labels.
fn efficiency_scalars(
    report: &crate::analysis::transient::energy::EfficiencyReport,
) -> Result<Vec<ResultScalar>, ResultDocumentError> {
    use crate::analysis::transient::energy::EfficiencyWindow;
    let joule = || SignalUnit::Custom("J".to_owned());
    // A value that is not finite is published without a value rather than refusing the whole
    // document.
    let real = |value: Option<Value>| ScalarValue::Real {
        value: value.filter(|value| value.is_finite()),
    };
    let window = match report.window_kind {
        EfficiencyWindow::SteadyState => "steady-state window",
        EfficiencyWindow::LastPeriod => "last whole period",
        EfficiencyWindow::WholeRun => "whole run",
        EfficiencyWindow::Chosen => "chosen window",
    };
    let named = |label: &str, device: Option<&str>| match device {
        Some(device) => format!("{label} ({device})"),
        None => label.to_owned(),
    };
    let mut scalars = vec![
        ResultScalar::new(
            "efficiency_window_start",
            format!("Efficiency window start ({window})"),
            Some(SignalUnit::Second),
            real(Some(report.window.0)),
        )?,
        ResultScalar::new(
            "efficiency_window_end",
            format!("Efficiency window end ({window})"),
            Some(SignalUnit::Second),
            real(Some(report.window.1)),
        )?,
        ResultScalar::new(
            "efficiency",
            "Efficiency",
            Some(SignalUnit::Dimensionless),
            real(report.efficiency),
        )?,
        ResultScalar::new(
            "input_power",
            named("Input power", report.input.device()),
            Some(SignalUnit::Watt),
            real(report.input_power),
        )?,
        ResultScalar::new(
            "output_power",
            named("Output power", report.load.device()),
            Some(SignalUnit::Watt),
            real(report.output_power),
        )?,
        ResultScalar::new(
            "drive_power",
            "Drive power",
            Some(SignalUnit::Watt),
            real(Some(report.drive_power)),
        )?,
        ResultScalar::new(
            "stored_energy_change",
            "Stored energy change",
            Some(joule()),
            real(Some(report.stored_energy_change)),
        )?,
        ResultScalar::new(
            "energy_checksum",
            "Energy checksum",
            Some(joule()),
            real(Some(report.checksum)),
        )?,
        ResultScalar::new(
            "energy_checksum_tolerance",
            "Energy checksum tolerance",
            Some(joule()),
            real(Some(report.checksum_tolerance)),
        )?,
    ];
    for device in &report.devices {
        let name = &device.name;
        for (quantity, label, unit, value) in [
            (
                "dissipation",
                "Dissipation",
                SignalUnit::Watt,
                device.dissipation,
            ),
            ("irms", "Irms", SignalUnit::Ampere, device.irms),
            ("ipeak", "Ipeak", SignalUnit::Ampere, device.ipeak),
        ] {
            scalars.push(ResultScalar::new(
                format!("{quantity}({name})"),
                format!("{label}({name})"),
                Some(unit),
                real(Some(value)),
            )?);
        }
    }
    Ok(scalars)
}
