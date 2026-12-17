//! Resolve control output against immutable, named analysis datasets.

use super::*;
mod batch;
mod compose;
mod dcmatch;
mod device_state;
mod distortion;
mod events;
mod functions;
mod linear;
mod measure;
mod noise;
mod pole_zero;
mod rawfile;
mod sensitivity;
mod sparam;
mod spectrum;
mod stability;
mod transfer;
mod vectors;
mod wrdata;
use crate::ComplexValue;
use crate::engine::SensitivityCardResult;
use crate::netlist::expr::{
    BinOpKind, Expr, ParseExpressionWithAbortError, UnaryOpKind,
    parse_control_expression_prefix_with_abort,
};
use crate::signal_unit::SignalUnit;
pub(super) use device_state::DeviceState;
pub(super) use pole_zero::resolve_function as resolve_root_function;
pub(super) use vectors::{VectorStore, VectorValue};

pub(super) fn resolve_scalar(
    circuit: &ControlCircuit,
    name: &str,
) -> Result<Option<ComplexValue>, crate::netlist::expr::ExprError> {
    match transfer::resolve_scalar(circuit, name)? {
        Some(value) => Ok(Some(value)),
        None => match pole_zero::resolve_scalar(circuit, name)? {
            Some(value) => Ok(Some(value)),
            None => match sensitivity::resolve_scalar(circuit, name)? {
                Some(value) => Ok(Some(value)),
                None => match stability::resolve_scalar(circuit, name)? {
                    Some(value) => Ok(Some(value)),
                    None => dcmatch::resolve_scalar(circuit, name),
                },
            },
        },
    }
}

/// A canonical vector identity. Dataset names remain stable for the session.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ControlVectorId {
    pub dataset: String,
    pub signal: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlCurrentSource {
    pub dataset: String,
    pub owner: crate::CurrentImpulseOwner,
}

/// A transient node whose singular history accompanies finite control samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlVoltageSource {
    pub dataset: String,
    pub node_name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ControlVector {
    pub expression: String,
    /// Dataset supplying the sample grid. Other operands must have the exact
    /// same physical grid; this resolver never interpolates between runs.
    pub dataset: String,
    pub unit: SignalUnit,
    /// Finite waveform samples, preserving complex AC values.
    pub samples: Vec<ComplexValue>,
    /// Transient current inputs to this expression. Their independent charge
    /// events and coverage remain in the named datasets' `current_impulses`.
    /// A renderer must accompany these samples with that information. These
    /// identities do not assert that a nonlinear expression has a defined
    /// impulse transform, or that unrecorded impulses are absent.
    pub current_sources: Vec<ControlCurrentSource>,
    /// Source node histories remain in the named datasets' voltage_impulses.
    /// These are provenance, not a definition of a nonlinear impulse transform.
    pub voltage_sources: Vec<ControlVoltageSource>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ControlTrace {
    pub x: ControlVector,
    pub y: ControlVector,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ControlPlotOptions {
    pub title: Option<String>,
    pub x_limits: Option<[Value; 2]>,
    pub y_limits: Option<[Value; 2]>,
    pub x_logarithmic: bool,
    pub y_logarithmic: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ControlPresentationKind {
    Plot {
        traces: Vec<ControlTrace>,
        options: ControlPlotOptions,
    },
    Print(Vec<ControlTrace>),
    /// Metadata has already been updated atomically by the circuit host.
    UnitsChanged {
        vectors: Vec<ControlVectorId>,
        unit: SignalUnit,
    },
    /// Text the script prints on standard output, exactly as given:
    /// `echo`, `display` and the plot list of a bare `setplot`.
    Text(String),
    /// `listing`: the presentation host prints the deck source.
    Listing,
    /// `rusage`: the presentation host reports its own resource use.
    ResourceUsage,
    /// A command ngspice -b accepts with no batch effect. The host reports
    /// this reason and the script continues.
    Ignored(String),
    /// Text a command sends to a file instead of standard output (ngspice
    /// `> path` and `>> path`). The presentation host writes it, replacing
    /// the file or appending to it; this host never writes a file.
    File {
        path: String,
        text: String,
        append: bool,
    },
    /// A raw file `write` made, which the presentation host writes as it
    /// writes `File`; a binary one is not text.
    RawFile {
        path: String,
        bytes: Vec<u8>,
        append: bool,
    },
}

#[derive(Debug, Clone)]
pub struct ControlPresentation {
    pub command: ControlCommand,
    pub kind: ControlPresentationKind,
    /// Scalar determinations accompanying PRINT, such as exact infinite impedance.
    /// Finite vector samples remain in `kind`; these values are never clamped.
    pub scalars: Vec<ControlScalar>,
    /// The file a `print`'s `> path` or `>> path` sends its table to instead
    /// of standard output (ngspice cp_redirect, frontend/streams.c:47). The
    /// presentation host writes it as it writes `File`.
    pub redirect: Option<ControlRedirect>,
}

/// Where a redirected command's output goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlRedirect {
    pub path: String,
    /// `>>`: the output is appended to the file.
    pub append: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ControlScalar {
    /// Position among the print's scalar entries and vector traces.
    pub position: usize,
    pub dataset: String,
    pub scalar: crate::result_scalar::ResultScalar,
}

#[derive(Clone, Copy)]
enum Column {
    Ground,
    Node(usize),
    Branch(usize),
    Scale,
    DcAxis(usize),
    TableCoordinate(usize),
    Noise(noise::NoiseColumn),
    NoiseContribution,
    Transfer(transfer::TransferColumn),
    PoleZero(pole_zero::PoleZeroColumn),
    Sensitivity(sensitivity::SensitivityColumn),
    Distortion(distortion::DistortionColumn),
    Stability(stability::StabilityColumn),
    SParameter(sparam::SParameterColumn),
    DcMatch(dcmatch::DcMatchColumn),
    /// One value a device holds.
    DeviceState {
        value: Value,
        complex: bool,
    },
    /// A saved quantity across a DC sweep, by its place in each point's report.
    DeviceSweep {
        entry: usize,
        parameter: usize,
    },
    /// A saved quantity's transient trace.
    DeviceTrace(usize),
}

struct Selected<'a> {
    dataset: &'a ControlNamedDataset,
    id: ControlVectorId,
    column: Column,
    unit: SignalUnit,
    noise_probe: Option<crate::analysis::noise::NoiseContributionProbe>,
}

impl ControlNamedDataset {
    fn table_columns(&self) -> Option<&[super::super::FrequencyDataColumn]> {
        match &self.result {
            ControlAnalysisResult::AcTable(FrequencyDataResult { columns, .. })
            | ControlAnalysisResult::NoiseTable(FrequencyDataResult { columns, .. }) => {
                Some(columns)
            }
            _ => None,
        }
    }

    fn length(&self) -> usize {
        match &self.result {
            ControlAnalysisResult::Sensitivity(result) => match result.as_ref() {
                SensitivityCardResult::Dc(_) => 1,
                SensitivityCardResult::Ac(result) => result.frequencies.len(),
            },
            ControlAnalysisResult::OperatingPoint(_)
            | ControlAnalysisResult::TransferFunction(_)
            | ControlAnalysisResult::PoleZero(_) => 1,
            ControlAnalysisResult::Ac(points)
            | ControlAnalysisResult::AcTable(FrequencyDataResult { points, .. }) => points.len(),
            ControlAnalysisResult::Noise(points)
            | ControlAnalysisResult::NoiseTable(FrequencyDataResult { points, .. }) => points.len(),
            ControlAnalysisResult::Distortion(result) => result.points.len(),
            ControlAnalysisResult::Stability(result) => result.frequencies.len(),
            ControlAnalysisResult::SParameters(run) => run.scattering.data.len(),
            ControlAnalysisResult::DcMatch(result) => result.contributors.len(),
            ControlAnalysisResult::DcSweep(result) => result.points.len(),
            ControlAnalysisResult::Transient(result) => result.time.len(),
        }
    }

    fn scale_unit(&self) -> SignalUnit {
        match &self.result {
            ControlAnalysisResult::Sensitivity(result) => match result.as_ref() {
                SensitivityCardResult::Dc(_) => SignalUnit::Dimensionless,
                SensitivityCardResult::Ac(_) => SignalUnit::Hertz,
            },
            ControlAnalysisResult::OperatingPoint(_)
            | ControlAnalysisResult::TransferFunction(_)
            | ControlAnalysisResult::PoleZero(_)
            | ControlAnalysisResult::DcMatch(_) => SignalUnit::Dimensionless,
            ControlAnalysisResult::Ac(_)
            | ControlAnalysisResult::AcTable(_)
            | ControlAnalysisResult::Noise(_)
            | ControlAnalysisResult::NoiseTable(_)
            | ControlAnalysisResult::Distortion(_)
            | ControlAnalysisResult::Stability(_)
            | ControlAnalysisResult::SParameters(_) => SignalUnit::Hertz,
            ControlAnalysisResult::DcSweep(result) => result
                .axes
                .last()
                .map_or(SignalUnit::Unspecified, |a| a.unit.clone()),
            ControlAnalysisResult::Transient(_) => SignalUnit::Second,
        }
    }

    fn scale_name(&self) -> &str {
        match &self.result {
            ControlAnalysisResult::DcMatch(_) => "contributor_index",
            ControlAnalysisResult::Sensitivity(result) => match result.as_ref() {
                SensitivityCardResult::Dc(_) => "index",
                SensitivityCardResult::Ac(_) => "frequency",
            },
            ControlAnalysisResult::OperatingPoint(_)
            | ControlAnalysisResult::TransferFunction(_)
            | ControlAnalysisResult::PoleZero(_) => "index",
            ControlAnalysisResult::Ac(_)
            | ControlAnalysisResult::AcTable(_)
            | ControlAnalysisResult::Noise(_)
            | ControlAnalysisResult::NoiseTable(_)
            | ControlAnalysisResult::Distortion(_)
            | ControlAnalysisResult::Stability(_)
            | ControlAnalysisResult::SParameters(_) => "frequency",
            ControlAnalysisResult::DcSweep(result) => {
                result.axes.last().map_or("sweep", |a| a.name.as_str())
            }
            ControlAnalysisResult::Transient(_) => "time",
        }
    }

    fn scale_value(&self, row: usize) -> Option<Value> {
        match &self.result {
            ControlAnalysisResult::DcMatch(result) => {
                (row < result.contributors.len()).then_some(row as Value)
            }
            ControlAnalysisResult::Sensitivity(result) => match result.as_ref() {
                SensitivityCardResult::Dc(_) => (row == 0).then_some(0.0),
                SensitivityCardResult::Ac(result) => result.frequencies.get(row).copied(),
            },
            ControlAnalysisResult::OperatingPoint(_)
            | ControlAnalysisResult::TransferFunction(_)
            | ControlAnalysisResult::PoleZero(_) => (row == 0).then_some(0.0),
            ControlAnalysisResult::Ac(points)
            | ControlAnalysisResult::AcTable(FrequencyDataResult { points, .. }) => {
                points.get(row).map(|point| point.frequency)
            }
            ControlAnalysisResult::Noise(points)
            | ControlAnalysisResult::NoiseTable(FrequencyDataResult { points, .. }) => {
                points.get(row).map(|point| point.frequency)
            }
            ControlAnalysisResult::Distortion(result) => result
                .points
                .get(row)
                .map(|point| point.fundamental_f1.frequency),
            ControlAnalysisResult::Stability(result) => result.frequencies.get(row).copied(),
            ControlAnalysisResult::SParameters(run) => {
                run.scattering.data.get(row).map(|matrix| matrix.frequency)
            }
            ControlAnalysisResult::DcSweep(result) => result.points.get(row).map(|p| p.sweep_value),
            ControlAnalysisResult::Transient(result) => result.time.get(row).copied(),
        }
    }

    fn branch_names(&self) -> &[String] {
        match &self.result {
            ControlAnalysisResult::TransferFunction(_)
            | ControlAnalysisResult::PoleZero(_)
            | ControlAnalysisResult::Sensitivity(_)
            | ControlAnalysisResult::Stability(_)
            | ControlAnalysisResult::SParameters(_)
            | ControlAnalysisResult::DcMatch(_) => &[],
            ControlAnalysisResult::Distortion(result) => result
                .points
                .first()
                .map_or(&[], |point| &point.fundamental_f1.branch_names),
            ControlAnalysisResult::OperatingPoint(result) => &result.branch_names,
            ControlAnalysisResult::Ac(points)
            | ControlAnalysisResult::AcTable(FrequencyDataResult { points, .. }) => {
                points.first().map_or(&[], |p| &p.branch_names)
            }
            ControlAnalysisResult::Noise(points)
            | ControlAnalysisResult::NoiseTable(FrequencyDataResult { points, .. }) => {
                points.first().map_or(&[], |p| &p.branch_names)
            }
            ControlAnalysisResult::DcSweep(result) => result
                .points
                .first()
                .map_or(&[], |p| &p.result.branch_names),
            ControlAnalysisResult::Transient(result) => &result.branch_names,
        }
    }
}

impl Selected<'_> {
    fn is_scalar(&self) -> bool {
        match self.column {
            Column::DcMatch(column) => column.is_scalar(),
            Column::DeviceState { .. } => true,
            _ => false,
        }
    }

    fn sample(&self, row: usize) -> Option<ComplexValue> {
        if let (Column::DcMatch(column), ControlAnalysisResult::DcMatch(result)) =
            (self.column, &self.dataset.result)
        {
            return column.sample(result, row);
        }
        if let Column::DeviceState { value, .. } = self.column {
            return Some(value.into());
        }
        if row >= self.dataset.length() {
            return None;
        }
        match (self.column, &self.dataset.result) {
            (Column::DeviceState { .. }, _) => None,
            (Column::DeviceSweep { entry, parameter }, ControlAnalysisResult::DcSweep(result)) => {
                let report = &result.points.get(row)?.device_op_report;
                let (_, value) = report.entries.get(entry)?.params.get(parameter)?;
                Some((*value).into())
            }
            (Column::DeviceTrace(index), ControlAnalysisResult::Transient(result)) => result
                .device_op_traces
                .get(index)?
                .values
                .get(row)
                .copied()
                .map(Into::into),
            (Column::DeviceSweep { .. } | Column::DeviceTrace(_), _) => None,
            (Column::DcMatch(_), _)
            | (Column::Node(_) | Column::Branch(_), ControlAnalysisResult::DcMatch(_)) => None,
            (Column::Stability(column), ControlAnalysisResult::Stability(result)) => {
                column.sample(result, row)
            }
            (Column::Stability(_), _)
            | (Column::Node(_) | Column::Branch(_), ControlAnalysisResult::Stability(_)) => None,
            (Column::SParameter(column), ControlAnalysisResult::SParameters(run)) => {
                column.sample(run, row)
            }
            (Column::SParameter(_), _)
            | (Column::Node(_) | Column::Branch(_), ControlAnalysisResult::SParameters(_)) => None,
            (Column::Distortion(column), ControlAnalysisResult::Distortion(result)) => {
                column.sample(result, row)
            }
            (Column::Distortion(_), _) => None,
            (Column::Node(index), ControlAnalysisResult::Distortion(result)) => {
                let point = &result.points.get(row)?.fundamental_f1;
                (point.node_names == result.points.first()?.fundamental_f1.node_names)
                    .then(|| point.voltages.get(index).copied())
                    .flatten()
            }
            (Column::Branch(index), ControlAnalysisResult::Distortion(result)) => {
                let point = &result.points.get(row)?.fundamental_f1;
                (point.branch_names == result.points.first()?.fundamental_f1.branch_names)
                    .then(|| point.currents.get(index).copied())
                    .flatten()
            }
            (Column::Sensitivity(column), ControlAnalysisResult::Sensitivity(result)) => {
                column.sample(result, row)
            }
            (Column::Sensitivity(_), _)
            | (Column::Node(_) | Column::Branch(_), ControlAnalysisResult::Sensitivity(_)) => None,
            (Column::PoleZero(column), ControlAnalysisResult::PoleZero(result)) => {
                column.sample(result)
            }
            (Column::PoleZero(_), _)
            | (Column::Node(_) | Column::Branch(_), ControlAnalysisResult::PoleZero(_)) => None,
            (Column::Transfer(column), ControlAnalysisResult::TransferFunction(result)) => {
                Some(column.sample(result).into())
            }
            (Column::Transfer(_), _)
            | (Column::Node(_) | Column::Branch(_), ControlAnalysisResult::TransferFunction(_)) => {
                None
            }
            (Column::TableCoordinate(index), _) => self
                .dataset
                .table_columns()?
                .get(index)?
                .values
                .get(row)
                .copied()
                .map(Into::into),
            (
                Column::Noise(column),
                ControlAnalysisResult::Noise(points)
                | ControlAnalysisResult::NoiseTable(FrequencyDataResult { points, .. }),
            ) => {
                let point = points.get(row)?;
                (point.input_quantity == points.first()?.input_quantity)
                    .then(|| column.sample(point).into())
            }
            (
                Column::NoiseContribution,
                ControlAnalysisResult::Noise(points)
                | ControlAnalysisResult::NoiseTable(FrequencyDataResult { points, .. }),
            ) => points
                .get(row)?
                .contribution(self.noise_probe.as_ref()?)
                .ok()
                .map(Into::into),
            (Column::Noise(_) | Column::NoiseContribution, _) => None,
            (
                Column::Node(index),
                ControlAnalysisResult::Noise(points)
                | ControlAnalysisResult::NoiseTable(FrequencyDataResult { points, .. }),
            ) => {
                let point = points.get(row)?;
                (point.node_names == points.first()?.node_names)
                    .then(|| point.voltages.get(index).copied())
                    .flatten()
            }
            (
                Column::Branch(index),
                ControlAnalysisResult::Noise(points)
                | ControlAnalysisResult::NoiseTable(FrequencyDataResult { points, .. }),
            ) => {
                let point = points.get(row)?;
                (point.branch_names == points.first()?.branch_names)
                    .then(|| point.currents.get(index).copied())
                    .flatten()
            }
            (Column::Ground, _) => Some(0.0.into()),
            (Column::Scale, _) => self.dataset.scale_value(row).map(Into::into),
            (Column::DcAxis(axis), ControlAnalysisResult::DcSweep(result)) => {
                result.axis_value(axis, row).map(Into::into)
            }
            (Column::DcAxis(_), _) => None,
            (Column::Node(index), ControlAnalysisResult::DcSweep(result)) => {
                let point = result.points.get(row)?;
                (point.result.node_names == result.points.first()?.result.node_names)
                    .then(|| point.result.try_voltage(index).map(Into::into))
                    .flatten()
            }
            (Column::Branch(index), ControlAnalysisResult::DcSweep(result)) => {
                let point = result.points.get(row)?;
                (point.result.branch_names == result.points.first()?.result.branch_names)
                    .then(|| point.result.branch_current(index).map(Into::into))
                    .flatten()
            }
            (Column::Node(index), ControlAnalysisResult::OperatingPoint(result)) => {
                result.try_voltage(index).map(Into::into)
            }
            (Column::Branch(index), ControlAnalysisResult::OperatingPoint(result)) => {
                result.branch_current(index).map(Into::into)
            }
            (
                Column::Node(index),
                ControlAnalysisResult::Ac(points)
                | ControlAnalysisResult::AcTable(FrequencyDataResult { points, .. }),
            ) => {
                let point = points.get(row)?;
                (point.node_names == points.first()?.node_names)
                    .then(|| point.voltages.get(index).copied())
                    .flatten()
            }
            (
                Column::Branch(index),
                ControlAnalysisResult::Ac(points)
                | ControlAnalysisResult::AcTable(FrequencyDataResult { points, .. }),
            ) => {
                let point = points.get(row)?;
                (point.branch_names == points.first()?.branch_names)
                    .then(|| point.currents.get(index).copied())
                    .flatten()
            }
            (Column::Node(index), ControlAnalysisResult::Transient(result)) => {
                let waveform = result.voltages.get(index)?;
                (waveform.len() == result.time.len())
                    .then(|| waveform.get(row).copied().map(Into::into))
                    .flatten()
            }
            (Column::Branch(index), ControlAnalysisResult::Transient(result)) => {
                let waveform = result.branch_currents.get(index)?;
                (waveform.len() == result.time.len())
                    .then(|| waveform.get(row).copied().map(Into::into))
                    .flatten()
            }
        }
    }
}

impl ControlCircuit {
    fn dataset(&self, name: &str) -> Option<&ControlNamedDataset> {
        self.dataset_index(name).map(|index| &self.datasets[index])
    }

    /// The dataset of this plot name, unless `destroy` removed it.
    pub(super) fn dataset_index(&self, name: &str) -> Option<usize> {
        (0..self.datasets.len()).find(|index| {
            !self.destroyed.contains(index) && self.datasets[*index].name.eq_ignore_ascii_case(name)
        })
    }

    fn qualified<'a, 'b>(
        &'a self,
        name: &'b str,
        line: usize,
    ) -> Result<(&'a ControlNamedDataset, &'b str), ControlError> {
        if let Some((prefix, rest)) = name.split_once('.')
            && let Some(dataset) = self.dataset(prefix)
        {
            return Ok((dataset, rest));
        }
        self.current_dataset()
            .map(|dataset| (dataset, name))
            .ok_or_else(|| command_error(line, "output requires a completed analysis dataset"))
    }

    fn select<'a>(
        &'a self,
        dataset: &'a ControlNamedDataset,
        name: &str,
        probe: Option<&str>,
        line: usize,
    ) -> Result<Selected<'a>, ControlError> {
        if probe.is_none() && name.starts_with('@') {
            return self.device_quantity(dataset, name, line);
        }
        if probe.is_none()
            && let Some(mut selected) = transfer::select(dataset, name)
                .or(pole_zero::select_gain(dataset, name))
                .or(sensitivity::select(dataset, name))
                .or(stability::select(dataset, name))
                .or(sparam::select(dataset, name))
                .or(dcmatch::select(dataset, name))
                .or(noise::select(dataset, name, line)?)
        {
            if let Some(unit) = self.vector_units.get(&selected.id) {
                selected.unit = unit.clone();
            }
            return Ok(selected);
        }
        let lower = name.to_ascii_lowercase();
        let branch = probe == Some("I") || (probe.is_none() && lower.ends_with("#branch"));
        let (column, signal, unit) = if branch {
            let name = if probe.is_none() {
                &lower[..lower.len() - 7]
            } else {
                &lower
            };
            let path = crate::netlist::flat_instance_path(name);
            let index = dataset
                .branch_names()
                .iter()
                .position(|item| {
                    item.eq_ignore_ascii_case(name)
                        || path.is_some_and(|path| item.eq_ignore_ascii_case(path))
                })
                .ok_or_else(|| unavailable(line, dataset, name))?;
            (
                Column::Branch(index),
                format!("i({name})"),
                SignalUnit::Ampere,
            )
        } else if probe.is_none()
            && (lower == dataset.scale_name() || lower == wrdata::plot_scale_name(dataset))
        {
            // A DC sweep's scale also answers to the name ngspice gives it,
            // `v-sweep`, `temp-sweep` and so on (dctrcurv.c:181).
            (Column::Scale, lower, dataset.scale_unit())
        } else if probe.is_none()
            && let ControlAnalysisResult::DcSweep(result) = &dataset.result
            && let Some((index, axis)) = result
                .axes
                .iter()
                .enumerate()
                .find(|(_, a)| a.name == lower)
        {
            (Column::DcAxis(index), lower, axis.unit.clone())
        } else if probe.is_none()
            && let Some(columns) = dataset.table_columns()
            && let Some((index, column)) = columns
                .iter()
                .enumerate()
                .find(|(_, c)| c.name.eq_ignore_ascii_case(name))
        {
            let unit = column.target.unit();
            (Column::TableCoordinate(index), lower, unit)
        } else if self.netlist.ground_policy().is_ground(&lower) {
            // Node 0 as this deck's dialect names it, and nothing else: to
            // ngspice `gnd!` is a node of its own and has a voltage.
            (Column::Ground, "v(0)".into(), SignalUnit::Volt)
        } else {
            let names: &[String] = match &dataset.result {
                ControlAnalysisResult::TransferFunction(_)
                | ControlAnalysisResult::PoleZero(_)
                | ControlAnalysisResult::Sensitivity(_)
                | ControlAnalysisResult::Stability(_)
                | ControlAnalysisResult::SParameters(_)
                | ControlAnalysisResult::DcMatch(_) => {
                    return Err(unavailable(line, dataset, name));
                }
                ControlAnalysisResult::DcSweep(result) => {
                    &result
                        .points
                        .first()
                        .ok_or_else(|| unavailable(line, dataset, name))?
                        .result
                        .node_names
                }
                ControlAnalysisResult::Noise(points)
                | ControlAnalysisResult::NoiseTable(FrequencyDataResult { points, .. }) => {
                    &points
                        .first()
                        .ok_or_else(|| unavailable(line, dataset, name))?
                        .node_names
                }
                ControlAnalysisResult::Distortion(result) => {
                    &result
                        .points
                        .first()
                        .ok_or_else(|| unavailable(line, dataset, name))?
                        .fundamental_f1
                        .node_names
                }
                ControlAnalysisResult::OperatingPoint(result) => &result.node_names,
                ControlAnalysisResult::Ac(points)
                | ControlAnalysisResult::AcTable(FrequencyDataResult { points, .. }) => {
                    &points
                        .first()
                        .ok_or_else(|| unavailable(line, dataset, name))?
                        .node_names
                }
                ControlAnalysisResult::Transient(result) => &result.node_names,
            };
            let index = names
                .iter()
                .position(|item| item.eq_ignore_ascii_case(name))
                .ok_or_else(|| unavailable(line, dataset, name))?;
            (Column::Node(index), format!("v({lower})"), SignalUnit::Volt)
        };
        let id = ControlVectorId {
            dataset: dataset.name.clone(),
            signal,
        };
        let unit = self.vector_units.get(&id).cloned().unwrap_or(unit);
        Ok(Selected {
            dataset,
            id,
            column,
            unit,
            noise_probe: None,
        })
    }

    fn direct<'a>(
        &'a self,
        expression: &Expr,
        variables: &ParamContext,
        line: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Selected<'a>, ControlError> {
        match expression {
            Expr::Param(name) => {
                let (dataset, name) = self.qualified(name, line)?;
                self.select(dataset, name, None, line)
            }
            Expr::FnCall { name, args } => {
                let (dataset, probe) = self.qualified(name, line)?;
                if probe == "DISTO" {
                    if name != "DISTO" {
                        return Err(command_error(
                            line,
                            "qualify the signal inside DISTO, for example disto(\"2f1\",disto1.v(out))",
                        ));
                    }
                    if args.len() != 2 {
                        return Err(command_error(
                            line,
                            "DISTO requires a spectral label and vector",
                        ));
                    }
                    let band = distortion::Band::parse(&args[0], line)?;
                    let mut selected = distortion::select_band(
                        self.direct(&args[1], variables, line, abort)?,
                        band,
                        line,
                    )?;
                    if let Some(unit) = self.vector_units.get(&selected.id) {
                        selected.unit = unit.clone();
                    }
                    return Ok(selected);
                }
                if matches!(probe, "POLE" | "ZERO") {
                    if args.len() != 1 {
                        return Err(command_error(line, "a root reference requires one index"));
                    }
                    let index = evaluate_complex_with_functions_and_abort(
                        &args[0],
                        variables,
                        &mut |name| resolve_scalar(self, name),
                        &mut |name, args| resolve_root_function(self, name, args),
                        abort,
                    )
                    .map_err(|error| ControlError::evaluation(line, error))?;
                    let mut selected = pole_zero::select_root(dataset, probe, &[index])
                        .map_err(|error| command_error(line, error.to_string()))?;
                    if let Some(unit) = self.vector_units.get(&selected.id) {
                        selected.unit = unit.clone();
                    }
                    return Ok(selected);
                }
                if probe == "OUTPUT_IMPEDANCE_AT_V" {
                    let mut selected = transfer::output_probe(dataset, args, line)?;
                    if let Some(unit) = self.vector_units.get(&selected.id) {
                        selected.unit = unit.clone();
                    }
                    return Ok(selected);
                }
                if matches!(probe, "DNO" | "DNI") {
                    let mut selected = noise::contribution(dataset, probe, args, line)?;
                    if let Some(unit) = self.vector_units.get(&selected.id) {
                        selected.unit = unit.clone();
                    }
                    return Ok(selected);
                }
                if !matches!(probe, "V" | "N" | "I") {
                    return Err(command_error(
                        line,
                        "a vector reference must name V, N, I or a retained raw vector",
                    ));
                }
                let [Expr::Param(name)] = args.as_slice() else {
                    return Err(command_error(
                        line,
                        "a direct vector reference requires one raw name",
                    ));
                };
                self.select(dataset, name, Some(probe), line)
            }
            _ => Err(command_error(
                line,
                "settype requires direct vector references",
            )),
        }
    }

    pub(super) fn present(
        &mut self,
        engine: &Engine,
        command: &ControlCommand,
        variables: &ParamContext,
        abort: &dyn AbortSignal,
    ) -> Result<ControlPresentation, ControlExecutionError> {
        let line = command.line;
        let mut input = command.arguments.trim();
        let mut scalars = Vec::new();
        let kind = if command.name == "settype" {
            let type_name = word(&mut input, line)?;
            let unit = match type_name.to_ascii_lowercase().as_str() {
                "voltage" => SignalUnit::Volt,
                "current" => SignalUnit::Ampere,
                "impedance" | "resistance" | "res-sweep" => SignalUnit::Ohm,
                "admittance" | "conductance" => SignalUnit::Siemens,
                "frequency" => SignalUnit::Hertz,
                "time" => SignalUnit::Second,
                "notype" => SignalUnit::Unspecified,
                // The rest of ngspice's vector types (frontend/typesdef.c:38),
                // in the units this host spells them with.
                "power" => SignalUnit::Watt,
                "phase" => SignalUnit::Radian,
                "decibel" => SignalUnit::decibel(),
                "s-param" => SignalUnit::Dimensionless,
                "pole" | "zero" => SignalUnit::RadianPerSecond,
                "temperature" | "temp-sweep" => SignalUnit::Custom("degC".into()),
                "capacitance" => SignalUnit::Custom("F".into()),
                "charge" => SignalUnit::Custom("C".into()),
                "voltage-density" => SignalUnit::Custom("V/sqrt(Hz)".into()),
                "current-density" => SignalUnit::Custom("A/sqrt(Hz)".into()),
                "voltage^2-density" => SignalUnit::Custom("V^2/Hz".into()),
                "current^2-density" => SignalUnit::Custom("A^2/Hz".into()),
                "voltage^2" => SignalUnit::Custom("V^2".into()),
                "current^2" => SignalUnit::Custom("A^2".into()),
                _ => {
                    return Err(command_error(
                        line,
                        format!("unsupported vector type '{type_name}'"),
                    )
                    .into());
                }
            };
            let mut vectors = Vec::new();
            let mut user = Vec::new();
            while !input.is_empty() {
                let (expression, _) = expression(&mut input, line, abort)?;
                let expressions = match self.plot_group(&expression, line)? {
                    Some(names) => names.into_iter().map(Expr::Param).collect(),
                    None => vec![expression],
                };
                for expression in expressions {
                    if let Expr::Param(name) = &expression
                        && let Some((index, id)) = self.user_vector_id(name)
                    {
                        user.push(index);
                        vectors.push(id);
                        continue;
                    }
                    let selected = self.direct(&expression, variables, line, abort)?;
                    if selected.sample(0).is_none() {
                        return Err(unavailable(line, selected.dataset, &selected.id.signal).into());
                    }
                    vectors.push(selected.id);
                }
                engine
                    .ensure_result_values(self.retained_values.saturating_add(vectors.len()))
                    .map_err(|error| simulation_error(line, error))?;
            }
            if vectors.is_empty() {
                return Err(command_error(line, "settype requires at least one vector").into());
            }
            check_abort(abort, line)?;
            for id in &vectors {
                self.vector_units.insert(id.clone(), unit.clone());
            }
            for index in user {
                self.set_user_vector_unit(index, &unit);
            }
            ControlPresentationKind::UnitsChanged { vectors, unit }
        } else {
            let mut resolver = Resolver {
                circuit: self,
                engine,
                variables,
                abort,
                line,
                used_values: self.retained_values,
            };
            let mut traces = Vec::new();
            let mut options = ControlPlotOptions::default();
            // The vectors an `all`, `allv`, `alli` or `ally` names, each read
            // as if the script had named it.
            let mut group = std::collections::VecDeque::<String>::new();
            while !input.is_empty() || !group.is_empty() {
                check_abort(abort, line)?;
                let (y, label, x) = if let Some(name) = group.pop_front() {
                    (Expr::Param(name.clone()), name, None)
                } else {
                    if command.name == "plot"
                        && parse_option(&mut input, &mut options, variables, line, abort)?
                    {
                        continue;
                    }
                    let (y, label) = expression(&mut input, line, abort)?;
                    let x = if first_word(input).eq_ignore_ascii_case("vs") {
                        word(&mut input, line)?;
                        Some(expression(&mut input, line, abort)?)
                    } else {
                        None
                    };
                    if x.is_none()
                        && let Some(names) = self.plot_group(&y, line)?
                    {
                        group.extend(names);
                        continue;
                    }
                    (y, label, x)
                };
                if self.needs_vector_path(&y, variables)
                    || x.as_ref()
                        .is_some_and(|(x, _)| self.needs_vector_path(x, variables))
                {
                    let trace = self.vector_trace(
                        (&y, &label),
                        x.as_ref().map(|(x, label)| (x, label.as_str())),
                        variables,
                        line,
                        abort,
                    )?;
                    resolver.charge(
                        trace
                            .x
                            .samples
                            .len()
                            .saturating_add(trace.y.samples.len())
                            .saturating_mul(2),
                    )?;
                    traces.push(trace);
                    continue;
                }
                if command.name == "print"
                    && x.is_none()
                    // Preserve scalar determinations without broadcasting a
                    // margin over the sweep. Root indices are evaluated once.
                    && match &y {
                        Expr::Param(_) => true,
                        Expr::FnCall { name, .. } => name.rsplit('.').next() == Some("OUTPUT_IMPEDANCE_AT_V"),
                        _ => false,
                    }
                    && let Ok(selected) = self.direct(&y, variables, line, abort)
                    && let Some(scalar) =
                        stability::printed_scalar(&selected, &label, traces.len() + scalars.len(), line)?
                            .or(transfer::unbounded(&selected, &label, traces.len() + scalars.len(), line)?)
                {
                    resolver.charge(2)?;
                    scalars.push(scalar);
                    continue;
                }
                if command.name == "print"
                    && x.is_none()
                    && let Some(scalar) = dcmatch::printed_expression(
                        &mut resolver,
                        &y,
                        &label,
                        traces.len() + scalars.len(),
                    )?
                {
                    scalars.push(scalar);
                    continue;
                }
                let y = resolver.evaluate(y, label, None)?;
                let dataset = self.dataset(&y.dataset).expect("resolved dataset exists");
                let x = if let Some((expression, label)) = &x {
                    resolver.evaluate(expression.clone(), label.clone(), Some(dataset))?
                } else {
                    resolver.charge(dataset.length().saturating_mul(2))?;
                    let mut samples = Vec::with_capacity(dataset.length());
                    for row in 0..dataset.length() {
                        check_abort(abort, line)?;
                        let value = dataset
                            .scale_value(row)
                            .filter(|v| v.is_finite())
                            .ok_or_else(|| {
                                command_error(line, "dataset scale is unavailable or nonfinite")
                            })?;
                        samples.push(value.into());
                    }
                    ControlVector {
                        expression: dataset.scale_name().into(),
                        dataset: dataset.name.clone(),
                        unit: dataset.scale_unit(),
                        samples,
                        current_sources: Vec::new(),
                        voltage_sources: Vec::new(),
                    }
                };
                resolver.same_grid(
                    dataset,
                    self.dataset(&x.dataset).expect("resolved dataset exists"),
                )?;
                traces.push(ControlTrace { x, y });
            }
            if traces.is_empty() && scalars.is_empty() {
                return Err(
                    command_error(line, "output requires at least one vector expression").into(),
                );
            }
            if command.name == "plot" {
                validate_log_limits(&options, line)?;
                ControlPresentationKind::Plot { traces, options }
            } else {
                ControlPresentationKind::Print(traces)
            }
        };
        Ok(ControlPresentation {
            command: command.clone(),
            kind,
            scalars,
            redirect: None,
        })
    }
}

struct Resolver<'a> {
    circuit: &'a ControlCircuit,
    engine: &'a Engine,
    variables: &'a ParamContext,
    abort: &'a dyn AbortSignal,
    line: usize,
    used_values: usize,
}

impl<'a> Resolver<'a> {
    fn charge(&mut self, count: usize) -> Result<(), ControlExecutionError> {
        self.used_values = self.used_values.saturating_add(count);
        self.engine
            .ensure_result_values(self.used_values)
            .map_err(|error| simulation_error(self.line, error))
    }

    fn same_grid(
        &self,
        a: &ControlNamedDataset,
        b: &ControlNamedDataset,
    ) -> Result<(), ControlExecutionError> {
        if std::ptr::eq(a, b) {
            return Ok(());
        }
        let same_table = match (a.table_columns(), b.table_columns()) {
            (None, None) => true,
            (Some(a), Some(b)) if a.len() == b.len() => {
                let mut columns = BTreeMap::new();
                for column in b {
                    check_abort(self.abort, self.line)?;
                    columns.insert(&column.target, column);
                }
                let mut same = true;
                for a in a {
                    check_abort(self.abort, self.line)?;
                    let Some(b) = columns.get(&a.target) else {
                        same = false;
                        break;
                    };
                    if a.values.len() != b.values.len() {
                        same = false;
                        break;
                    }
                    for (a, b) in a.values.iter().zip(&b.values) {
                        check_abort(self.abort, self.line)?;
                        if a != b {
                            same = false;
                            break;
                        }
                    }
                    if !same {
                        break;
                    }
                }
                same
            }
            _ => false,
        };
        let same_axes = match (&a.result, &b.result) {
            (ControlAnalysisResult::DcMatch(a), ControlAnalysisResult::DcMatch(b)) => {
                let mut same = a.contributors.len() == b.contributors.len();
                for (a, b) in a.contributors.iter().zip(&b.contributors) {
                    check_abort(self.abort, self.line)?;
                    same &= a.scope == b.scope
                        && a.instance == b.instance
                        && a.parameter == b.parameter;
                    if !same {
                        break;
                    }
                }
                same
            }
            (ControlAnalysisResult::DcMatch(_), _) | (_, ControlAnalysisResult::DcMatch(_)) => {
                false
            }
            (ControlAnalysisResult::DcSweep(a), ControlAnalysisResult::DcSweep(b)) => {
                a.axes == b.axes
            }
            (ControlAnalysisResult::DcSweep(_), _) | (_, ControlAnalysisResult::DcSweep(_)) => {
                false
            }
            _ => true,
        };
        if !same_table || !same_axes || a.scale_unit() != b.scale_unit() || a.length() != b.length()
        {
            return Err(command_error(
                self.line,
                format!("{} and {} have different sample grids", a.name, b.name),
            )
            .into());
        }
        for row in 0..a.length() {
            check_abort(self.abort, self.line)?;
            if a.scale_value(row) != b.scale_value(row) {
                return Err(command_error(
                    self.line,
                    format!("{} and {} have different sample grids", a.name, b.name),
                )
                .into());
            }
        }
        Ok(())
    }

    fn evaluate(
        &mut self,
        mut expression: Expr,
        label: String,
        preferred: Option<&'a ControlNamedDataset>,
    ) -> Result<ControlVector, ControlExecutionError> {
        let mut inputs = Vec::new();
        let unit = self.bind(&mut expression, &mut inputs)?;
        expression
            .ensure_stack_safe_depth()
            .map_err(|error| command_error(self.line, error.to_string()))?;
        let mut result = self.materialize(expression, inputs, label, preferred)?;
        result.unit = unit;
        Ok(result)
    }

    fn bind(
        &self,
        expression: &mut Expr,
        inputs: &mut Vec<Selected<'a>>,
    ) -> Result<SignalUnit, ControlExecutionError> {
        self.bind_spectrum(expression, inputs, None)
    }

    fn bind_spectrum(
        &self,
        expression: &mut Expr,
        inputs: &mut Vec<Selected<'a>>,
        band: Option<distortion::Band>,
    ) -> Result<SignalUnit, ControlExecutionError> {
        check_abort(self.abort, self.line)?;
        let unit = match expression {
            Expr::Number(_) | Expr::ComplexNumber(_) => SignalUnit::Dimensionless,
            Expr::Param(name) => {
                let (dataset, raw) = self.circuit.qualified(name, self.line)?;
                if let Ok(selected) = self.circuit.select(dataset, raw, None, self.line) {
                    let selected = self.spectrum(selected, band)?;
                    return Ok(bind_selected(expression, selected, inputs));
                }
                let value = self.variables.get_complex(name).ok_or_else(|| {
                    command_error(
                        self.line,
                        format!("vector or scalar '{name}' is unavailable"),
                    )
                })?;
                *expression = Expr::ComplexNumber(value);
                SignalUnit::Unspecified
            }
            Expr::FnCall { name, args } => {
                if name == "DISTO" {
                    if args.len() != 2 || band.is_some() {
                        return Err(command_error(self.line, "DISTO requires one spectral label and vector expression; spectral selectors cannot be nested").into());
                    }
                    let selected_band = distortion::Band::parse(&args[0], self.line)?;
                    let mut inner = args[1].clone();
                    let before = inputs.len();
                    let unit = self.bind_spectrum(&mut inner, inputs, Some(selected_band))?;
                    if inputs.len() == before {
                        return Err(command_error(
                            self.line,
                            "DISTO requires a distortion result vector",
                        )
                        .into());
                    }
                    *expression = inner;
                    return Ok(unit);
                }
                let probe = name.rsplit('.').next().unwrap_or(name);
                if matches!(
                    probe,
                    "V" | "N" | "I" | "DNO" | "DNI" | "OUTPUT_IMPEDANCE_AT_V" | "POLE" | "ZERO"
                ) {
                    if matches!(probe, "V" | "N") && args.len() == 2 {
                        let mut first = Expr::FnCall {
                            name: name.clone(),
                            args: vec![args[0].clone()],
                        };
                        let mut second = Expr::FnCall {
                            name: name.clone(),
                            args: vec![args[1].clone()],
                        };
                        let a = self.bind_spectrum(&mut first, inputs, band)?;
                        let b = self.bind_spectrum(&mut second, inputs, band)?;
                        *expression = Expr::BinOp {
                            op: BinOpKind::Sub,
                            left: Box::new(first),
                            right: Box::new(second),
                        };
                        return Ok(binary_unit(BinOpKind::Sub, a, b));
                    }
                    let selected =
                        self.circuit
                            .direct(expression, self.variables, self.line, self.abort)?;
                    let selected = self.spectrum(selected, band)?;
                    return Ok(bind_selected(expression, selected, inputs));
                }
                // Only functions whose control-vector semantics are implemented
                // here are accepted. In particular, scalar PH uses degrees and
                // cannot stand in for the control language's phase policy.
                let canonical = match name.as_str() {
                    "ABS" | "MAG" | "MAGNITUDE" => "ABS",
                    "REAL" | "RE" => "REAL",
                    "IMAG" | "IMG" | "IM" => "IMAG",
                    _ => {
                        return Err(command_error(
                            self.line,
                            format!("control vector function '{name}' is not supported"),
                        )
                        .into());
                    }
                };
                if args.len() != 1 {
                    return Err(command_error(
                        self.line,
                        format!("{name} requires one vector expression"),
                    )
                    .into());
                }
                let unit = self.bind_spectrum(&mut args[0], inputs, band)?;
                *name = canonical.into();
                unit
            }
            Expr::BinOp { op, left, right } => binary_unit(
                *op,
                self.bind_spectrum(left, inputs, band)?,
                self.bind_spectrum(right, inputs, band)?,
            ),
            Expr::UnaryOp { op, operand } => {
                let unit = self.bind_spectrum(operand, inputs, band)?;
                if *op == UnaryOpKind::Not {
                    SignalUnit::Dimensionless
                } else {
                    unit
                }
            }
            Expr::StringLiteral(_) => {
                return Err(command_error(self.line, "a string is not a numeric vector").into());
            }
        };
        Ok(unit)
    }

    fn spectrum(
        &self,
        selected: Selected<'a>,
        band: Option<distortion::Band>,
    ) -> Result<Selected<'a>, ControlError> {
        let Some(band) = band else {
            return Ok(selected);
        };
        let mut selected = distortion::select_band(selected, band, self.line)?;
        if let Some(unit) = self.circuit.vector_units.get(&selected.id) {
            selected.unit = unit.clone();
        }
        Ok(selected)
    }

    fn materialize(
        &mut self,
        expression: Expr,
        inputs: Vec<Selected<'a>>,
        label: String,
        preferred: Option<&'a ControlNamedDataset>,
    ) -> Result<ControlVector, ControlExecutionError> {
        let dataset = inputs
            .iter()
            .find(|input| !input.is_scalar())
            .or(inputs.first())
            .map(|input| input.dataset)
            .or(preferred)
            .or_else(|| self.circuit.current_dataset())
            .ok_or_else(|| {
                command_error(self.line, "output requires a completed analysis dataset")
            })?;
        for input in &inputs {
            if !input.is_scalar() {
                self.same_grid(dataset, input.dataset)?;
            }
        }
        self.charge(
            dataset
                .length()
                .saturating_mul(2)
                .saturating_add(inputs.len().saturating_mul(2)),
        )?;
        let keys: Vec<_> = (0..inputs.len())
            .map(|index| format!("\0V{index}"))
            .collect();
        let mut context = ParamContext::new();
        let mut samples = Vec::with_capacity(dataset.length());
        for row in 0..dataset.length() {
            check_abort(self.abort, self.line)?;
            for (input, key) in inputs.iter().zip(&keys) {
                let value = input
                    .sample(row)
                    .filter(|v| v.re.is_finite() && v.im.is_finite())
                    .ok_or_else(|| unavailable(self.line, input.dataset, &input.id.signal))?;
                context.set_complex(key, value);
            }
            let value = evaluate_complex_with_functions_and_abort(
                &expression,
                &context,
                &mut |_| Ok(None),
                &mut |_, _| Ok(None),
                self.abort,
            )
            .map_err(|error| ControlError::evaluation(self.line, error))?;
            if !value.re.is_finite() || !value.im.is_finite() {
                return Err(command_error(
                    self.line,
                    format!("'{label}' is nonfinite at sample {row}"),
                )
                .into());
            }
            samples.push(value);
        }
        let mut current_sources = Vec::new();
        let mut voltage_sources = Vec::new();
        for input in &inputs {
            if let Column::Node(index) = input.column
                && let ControlAnalysisResult::Transient(result) = &input.dataset.result
            {
                let source = ControlVoltageSource {
                    dataset: input.dataset.name.clone(),
                    node_name: result.node_names[index].to_ascii_lowercase(),
                };
                if !voltage_sources.contains(&source) {
                    voltage_sources.push(source);
                }
            }
            if let Column::Branch(index) = input.column
                && matches!(input.dataset.result, ControlAnalysisResult::Transient(_))
            {
                let source = ControlCurrentSource {
                    dataset: input.dataset.name.clone(),
                    owner: crate::CurrentImpulseOwner::Branch {
                        branch_name: input.dataset.branch_names()[index].to_ascii_lowercase(),
                    },
                };
                if !current_sources.contains(&source) {
                    current_sources.push(source);
                }
            }
        }
        Ok(ControlVector {
            expression: label,
            dataset: dataset.name.clone(),
            unit: inputs
                .first()
                .map_or(SignalUnit::Dimensionless, |input| input.unit.clone()),
            samples,
            current_sources,
            voltage_sources,
        })
    }
}

fn bind_selected<'a>(
    expression: &mut Expr,
    selected: Selected<'a>,
    inputs: &mut Vec<Selected<'a>>,
) -> SignalUnit {
    // NUL cannot occur in an authored identifier. Scalars are snapshotted into
    // literals, so neither user bindings nor function scopes can capture this.
    *expression = Expr::Param(format!("\0V{}", inputs.len()));
    let unit = selected.unit.clone();
    inputs.push(selected);
    unit
}

fn binary_unit(op: BinOpKind, a: SignalUnit, b: SignalUnit) -> SignalUnit {
    use BinOpKind::{Add, And, Div, Eq, Ge, Gt, Le, Lt, Mul, Ne, Or, Sub};
    use SignalUnit::{Ampere, Dimensionless, Ohm, Siemens, Unspecified, Volt, Watt};
    match op {
        Gt | Lt | Ge | Le | Eq | Ne | And | Or => Dimensionless,
        Add | Sub if a == b => a,
        Mul if a == Dimensionless => b,
        Mul | Div if b == Dimensionless => a,
        Div if a == b && a != Unspecified => Dimensionless,
        Div if a == Volt && b == Ampere => Ohm,
        Div if a == Ampere && b == Volt => Siemens,
        Mul if (a == Volt && b == Ampere) || (a == Ampere && b == Volt) => Watt,
        _ => Unspecified,
    }
}

fn check_abort(abort: &dyn AbortSignal, line: usize) -> Result<(), ControlExecutionError> {
    if abort.is_aborted() {
        Err(simulation_error(line, SimulationError::Aborted))
    } else {
        Ok(())
    }
}

fn unavailable(line: usize, dataset: &ControlNamedDataset, name: &str) -> ControlError {
    command_error(
        line,
        format!(
            "vector '{}.{name}' is unavailable in the retained result",
            dataset.name
        ),
    )
}

fn expression(
    input: &mut &str,
    line: usize,
    abort: &dyn AbortSignal,
) -> Result<(Expr, String), ControlExecutionError> {
    let (expression, length) =
        parse_control_expression_prefix_with_abort(input, abort).map_err(|error| match error {
            ParseExpressionWithAbortError::Aborted => {
                simulation_error(line, SimulationError::Aborted)
            }
            ParseExpressionWithAbortError::Parse(error) => {
                ControlError::new(line, ControlErrorKind::Expression, error.to_string()).into()
            }
        })?;
    let label = input[..length].trim().to_string();
    *input = input[length..].trim_start();
    Ok((expression, label))
}

fn first_word(input: &str) -> &str {
    input.split_whitespace().next().unwrap_or_default()
}

fn word<'a>(input: &mut &'a str, line: usize) -> Result<&'a str, ControlError> {
    let token = first_word(input);
    if token.is_empty() {
        return Err(command_error(line, "missing command argument"));
    }
    *input = input[token.len()..].trim_start();
    Ok(token)
}

fn parse_option(
    input: &mut &str,
    options: &mut ControlPlotOptions,
    variables: &ParamContext,
    line: usize,
    abort: &dyn AbortSignal,
) -> Result<bool, ControlError> {
    let name = first_word(input).to_ascii_lowercase();
    match name.as_str() {
        "title" => {
            word(input, line)?;
            options.title = Some(label(input, &name, line)?);
        }
        // ngspice plotit.c reads these for its window and grid only; they
        // select neither the plotted vectors nor their values.
        "xlabel" | "ylabel" => {
            word(input, line)?;
            label(input, &name, line)?;
        }
        "xdelta" | "xdel" | "ydelta" | "ydel" | "xcompress" | "xcomp" | "sgraphid" => {
            word(input, line)?;
            word(input, line)?;
        }
        "xindices" | "xind" => {
            word(input, line)?;
            word(input, line)?;
            word(input, line)?;
        }
        "combplot" | "digitop" | "kicad" | "lingrid" | "linplot" | "nogrid" | "nointerp"
        | "plainplot" | "pointplot" | "polar" | "retraceplot" | "samep" | "smith" | "smithgrid"
        | "xycontour" => {
            word(input, line)?;
        }
        "xlimit" | "xl" | "ylimit" | "yl" => {
            word(input, line)?;
            let low = scalar(word(input, line)?, variables, line, abort)?;
            let high = scalar(word(input, line)?, variables, line, abort)?;
            if low >= high {
                return Err(command_error(line, "plot limits must be increasing"));
            }
            if name.starts_with('x') {
                options.x_limits = Some([low, high])
            } else {
                options.y_limits = Some([low, high])
            }
        }
        "loglog" | "xlog" | "ylog" | "linear" => {
            word(input, line)?;
            options.x_logarithmic = matches!(name.as_str(), "loglog" | "xlog");
            options.y_logarithmic = matches!(name.as_str(), "loglog" | "ylog");
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// A plot `title`, `xlabel` or `ylabel` value: one word, or a quoted string.
fn label(input: &mut &str, name: &str, line: usize) -> Result<String, ControlError> {
    if let Some(quote @ ('\'' | '"')) = input.chars().next() {
        let rest = &input[1..];
        let end = rest
            .find(quote)
            .ok_or_else(|| command_error(line, format!("unterminated plot {name}")))?;
        let text = rest[..end].to_string();
        let remaining = &rest[end + 1..];
        if !remaining.is_empty() && !remaining.starts_with(char::is_whitespace) {
            return Err(command_error(
                line,
                format!("plot {name} must end at an argument boundary"),
            ));
        }
        *input = remaining.trim_start();
        Ok(text)
    } else {
        Ok(word(input, line)?.to_string())
    }
}

fn validate_log_limits(options: &ControlPlotOptions, line: usize) -> Result<(), ControlError> {
    for (log, limits) in [
        (options.x_logarithmic, options.x_limits),
        (options.y_logarithmic, options.y_limits),
    ] {
        if log && limits.is_some_and(|limits| limits[0] <= 0.0) {
            return Err(command_error(
                line,
                "logarithmic plot limits must be positive",
            ));
        }
    }
    Ok(())
}
