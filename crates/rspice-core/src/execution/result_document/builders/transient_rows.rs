//! A transient document written from wherever its rows are kept.
//!
//! A long transient keeps its rows in a results store, not in memory, and an output that
//! publishes them reads them from there as it writes. [`TransientRows`] names the rows a
//! document covers and where each per-row series is read; [`TransientColumns`] reads them; and
//! [`TransientDocumentStream`] writes the document: the run's own part serialized as every
//! document is, and each per-row series a column at a time from the reader, straight into the
//! output. What it writes is what the same document held in memory serializes to, byte for byte.

use std::collections::HashSet;
use std::io::Write;

use super::super::{check_abort, impulses_within};
use super::*;
use crate::abort_signal::AbortSignal;
use crate::execution::result_document::FftChildReference;
use crate::execution::{EventProjectionError, EventSource};

/// The rows a transient document covers, and the reader's column of each per-row series.
#[derive(Debug, Clone, PartialEq)]
pub struct TransientRows {
    /// How many rows the document has.
    pub count: usize,
    /// The column of the rows' times.
    pub time: usize,
    /// The column of the step that reached each row.
    pub step_sizes: usize,
    /// The signals the output keeps, in its column order, each with its column. A signal the
    /// result has and this list leaves out is named in the document with no samples.
    pub saved: Vec<(SignalDescriptor, usize)>,
    /// The column of each of the result's device traces, in the result's order.
    pub device_traces: Vec<usize>,
    /// The column of each of the result's store traces, in the result's order.
    pub store_traces: Vec<usize>,
    /// The units each Verilog-A instance's module states for its variables,
    /// which a device trace that reads one is in.
    pub module_units: ModuleVariableUnits,
}

/// Reads the values of a transient document's columns.
pub trait TransientColumns {
    /// Row `row` of column `column`. A column's rows are asked for in increasing order. A reader
    /// that cannot give the value returns NaN, and keeps why for its caller.
    fn value(&mut self, column: usize, row: usize) -> f64;
}

/// Columns held in memory, numbered by their place in the list.
#[derive(Debug, Clone, Copy)]
pub struct HeldColumns<'c>(pub &'c [&'c [f64]]);

impl TransientColumns for HeldColumns<'_> {
    fn value(&mut self, column: usize, row: usize) -> f64 {
        self.0
            .get(column)
            .and_then(|values| values.get(row))
            .copied()
            .unwrap_or(f64::NAN)
    }
}

/// Why a transient document was not written whole.
#[derive(Debug)]
pub enum TransientStreamError {
    /// The document is not valid, or exceeds the caller's limits.
    Document(ResultDocumentError),
    /// Row `row` of `series`, read from column `column`, is `value`, which is not finite: either
    /// the value itself, or a read the reader could not make, which it then knows the reason for.
    NotFinite {
        series: String,
        column: usize,
        row: usize,
        value: f64,
    },
    /// An event history could not be read, or has a time or value that is not finite.
    Events(EventProjectionError),
    /// The output could not be written.
    Io(std::io::Error),
}

impl From<ResultDocumentError> for TransientStreamError {
    fn from(error: ResultDocumentError) -> Self {
        Self::Document(error)
    }
}

impl From<std::io::Error> for TransientStreamError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for TransientStreamError {
    fn from(error: serde_json::Error) -> Self {
        if error.is_io() {
            Self::Io(error.into())
        } else {
            Self::Document(ResultDocumentError::Json(error.to_string()))
        }
    }
}

/// What fills a per-row series or an event history as the document is written.
#[derive(Debug, Clone, PartialEq)]
enum Fill {
    /// A column's values, named for a refusal.
    Column { column: usize, series: String },
    /// The points of the digital event history at this index.
    Digital(usize),
    /// The points of the real event history at this index.
    Real(usize),
}

/// A place in the document a [`Fill`] goes: the one array that holds `sentinel`.
#[derive(Debug, Clone, PartialEq)]
struct Marker {
    sentinel: f64,
    fill: Fill,
}

/// Hands out the stand-in values the document holds where a series is written later.
///
/// Each is a finite value no result produces, distinct from every other one, so the array that
/// holds it is found in the serialized document by its text alone.
#[derive(Debug, Default)]
struct Sentinels {
    markers: Vec<Marker>,
}

impl Sentinels {
    fn next(&mut self, fill: Fill) -> f64 {
        let index = u64::try_from(self.markers.len()).unwrap_or(u64::MAX) & 0xFFFF_FFFF;
        let sentinel = f64::from_bits(0x7FE5_EED0_0000_0000 | index);
        self.markers.push(Marker { sentinel, fill });
        sentinel
    }
}

/// A transient document ready to be written from a [`TransientColumns`] reader.
#[derive(Debug, Clone, PartialEq)]
pub struct TransientDocumentStream {
    /// Everything but the per-row series and the event histories, which hold one stand-in each.
    document: AnalysisResultDocument,
    markers: Vec<Marker>,
    time: usize,
}

/// The plan a transient's rows were laid out by, until its identity is attached.
#[derive(Debug, Clone, PartialEq)]
pub struct TransientRowPlan {
    rows: usize,
    time: usize,
    markers: Vec<Marker>,
}

impl AnalysisResultDocument {
    /// Lay out one transient's document over `rows`: its axis, the signals the output keeps, its
    /// device and store traces and its step sizes are read as it is written, and its event
    /// histories with them.
    ///
    /// Attach the caller's identity to the builder, then finish it with
    /// [`AnalysisResultDocumentBuilder::into_transient_stream`]; it cannot be built in memory.
    pub fn from_transient_rows(
        analysis: AnalysisInstanceId,
        result: &TransientResult,
        rows: TransientRows,
        compression: Option<&TransientCompressionReport>,
        fft_children: Vec<FftChildReference>,
    ) -> Result<(AnalysisResultDocumentBuilder, TransientRowPlan), ResultDocumentError> {
        const LOCATION: &str = "transient result";
        if rows.count == 0 {
            return Err(source_error(LOCATION, "a transient needs at least one row"));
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
        if rows.device_traces.len() != result.device_op_traces.len()
            || rows.store_traces.len() != result.store_traces.len()
        {
            return Err(source_error(
                LOCATION,
                "every device and store trace needs a column",
            ));
        }
        let mut sentinels = Sentinels::default();
        let time = sentinels.next(Fill::Column {
            column: rows.time,
            series: "time".to_owned(),
        });
        let axis = ResultAxis::new(
            "time",
            "Time",
            ResultAxisKind::Time,
            SignalUnit::Second,
            AxisValues::Real { values: vec![time] },
        )?;

        let mut signals = Vec::with_capacity(rows.saved.len());
        let mut saved = HashSet::new();
        for (descriptor, column) in rows.saved {
            if descriptor.value_type() != SignalValueType::Real {
                return Err(source_error(
                    LOCATION,
                    format!(
                        "'{}' is not a real-valued signal",
                        descriptor.canonical_name()
                    ),
                ));
            }
            // A table may print a column twice; the document names a signal once.
            if !saved.insert(descriptor.canonical_name().to_owned()) {
                continue;
            }
            let sentinel = sentinels.next(Fill::Column {
                column,
                series: descriptor.display_name().to_owned(),
            });
            signals.push(ResultSignal::new(
                descriptor,
                None,
                SeriesAvailability::Available,
                SeriesValues::Real {
                    samples: vec![Some(sentinel)],
                },
            )?);
        }
        // What the output leaves out keeps its name, as an unsaved device value does.
        for named in transient_inventory(LOCATION, result, rows.count)? {
            if saved.contains(named.descriptor.canonical_name()) {
                continue;
            }
            signals.push(ResultSignal::new(
                named.descriptor,
                None,
                SeriesAvailability::NotProjected,
                SeriesValues::Real {
                    samples: Vec::new(),
                },
            )?);
        }

        let mut store_traces = Vec::with_capacity(result.store_traces.len());
        for (trace, &column) in result.store_traces.iter().zip(&rows.store_traces) {
            if trace.limit_probe().is_some() {
                continue;
            }
            let sentinel = sentinels.next(Fill::Column {
                column,
                series: trace.name.clone(),
            });
            store_traces.push(NamedObservableSeries {
                name: trace.name.clone(),
                unit: None,
                values: vec![Some(sentinel)],
            });
        }
        let mut device_columns = rows.device_traces.iter();
        let device_states =
            transient_device_states(LOCATION, result, &rows.module_units, |trace| {
                let column = device_columns.next().copied().unwrap_or(usize::MAX);
                Ok(vec![Some(sentinels.next(Fill::Column {
                    column,
                    series: format!("{}:{}", trace.device_name, trace.parameter),
                }))])
            })?;
        let step_sizes = vec![sentinels.next(Fill::Column {
            column: rows.step_sizes,
            series: "step size".to_owned(),
        })];
        let digital_traces = result
            .digital_traces
            .iter()
            .enumerate()
            .map(|(index, trace)| DigitalEventTrace {
                node_name: trace.node_name.clone(),
                points: vec![DigitalEventPoint {
                    time: sentinels.next(Fill::Digital(index)),
                    state: crate::xspice::DigitalState::Zero.into(),
                    strength: crate::xspice::DigitalStrength::Strong.into(),
                }],
                hdl_time_precision: trace.hdl_time_precision,
            })
            .collect();
        let real_traces = result
            .real_traces
            .iter()
            .enumerate()
            .map(|(index, trace)| {
                let sentinel = sentinels.next(Fill::Real(index));
                RealEventTrace {
                    node_name: trace.node_name.clone(),
                    points: vec![RealEventPoint {
                        time: sentinel,
                        value: sentinel,
                    }],
                }
            })
            .collect();
        let payload = TransientPayload {
            voltage_impulses: result.voltage_impulses.clone(),
            current_impulses: result.current_impulses.clone(),
            step_sizes,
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
        let builder = Self::builder(analysis, ResultPayload::Tran(payload), rows.count)
            .axis(axis)
            .signals(signals)
            .device_states(device_states)
            .scalars(transient_scalars(result)?);
        Ok((
            builder,
            TransientRowPlan {
                rows: rows.count,
                time: rows.time,
                markers: sentinels.markers,
            },
        ))
    }
}

impl AnalysisResultDocumentBuilder {
    /// Finish a transient laid out by [`AnalysisResultDocument::from_transient_rows`] into the
    /// stream that writes it, checking it as a built document is checked, and its value count,
    /// the per-row series counted over every row, against `limits`.
    pub fn into_transient_stream(
        self,
        plan: TransientRowPlan,
        limits: &crate::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<TransientDocumentStream, ResultDocumentError> {
        let TransientRowPlan {
            rows,
            time,
            markers,
        } = plan;
        // Checked as the one-row document its stand-ins make it, impulses aside: they are
        // checked against the rows' own times as the document is written.
        let mut probe = AnalysisResultDocumentBuilder {
            point_count: 1,
            ..self
        };
        let impulses = match &mut probe.payload {
            ResultPayload::Tran(payload) => (
                payload.voltage_impulses.take(),
                payload.current_impulses.take(),
            ),
            _ => {
                return Err(ResultDocumentError::Malformed {
                    location: "transient stream",
                    detail: "only a transient is written from its rows".to_owned(),
                });
            }
        };
        let mut document =
            probe.build_with_limits_and_abort(&crate::ResourceLimits::unlimited(), abort)?;
        // Counted with each per-row series a value per row, and the event histories, which the
        // run's store bounds, left out.
        let mut fixed = document.clone();
        if let ResultPayload::Tran(payload) = &mut fixed.payload {
            payload
                .digital_traces
                .iter_mut()
                .for_each(|trace| trace.points.clear());
            payload
                .real_traces
                .iter_mut()
                .for_each(|trace| trace.points.clear());
        }
        let per_row = markers
            .iter()
            .filter(|marker| matches!(marker.fill, Fill::Column { .. }))
            .count();
        let values = fixed
            .total_value_count()
            .saturating_sub(per_row)
            .saturating_add(per_row.saturating_mul(rows));
        if let ResultPayload::Tran(payload) = &mut document.payload {
            (payload.voltage_impulses, payload.current_impulses) = impulses;
        }
        crate::ResourceLimitError::ensure(
            crate::ResourceKind::ResultValues,
            values,
            limits.max_result_values,
        )
        .map_err(ResultDocumentError::ResourceLimit)?;
        document.point_count = rows;
        Ok(TransientDocumentStream {
            document,
            markers,
            time,
        })
    }
}

impl TransientDocumentStream {
    /// The analysis the document is the result of.
    pub const fn analysis(&self) -> AnalysisInstanceId {
        self.document.analysis
    }

    /// The document's signals, each saved one holding a stand-in for its samples.
    pub fn signals(&self) -> &[ResultSignal] {
        &self.document.signals
    }

    /// Whether each of [`Self::signals`] carries samples.
    pub fn sample_presence(&self) -> Vec<bool> {
        self.document
            .signals
            .iter()
            .map(|signal| signal.availability == SeriesAvailability::Available)
            .collect()
    }

    /// Write the document as JSON to `out`, each per-row series read from `columns` a column at
    /// a time and each event history from `events`, the histories at the indexes of the result's
    /// traces. The impulses kept are those within the rows' times.
    pub fn write_json(
        &self,
        columns: &mut dyn TransientColumns,
        events: &dyn EventSource,
        out: &mut dyn Write,
        abort: &dyn AbortSignal,
    ) -> Result<(), TransientStreamError> {
        let rows = self.document.point_count;
        let first = time_at(columns, self.time, 0)?;
        let last = time_at(columns, self.time, rows.saturating_sub(1))?;
        let mut document = self.document.clone();
        if let ResultPayload::Tran(payload) = &mut document.payload {
            keep_impulses_within(payload, first, last);
            impulses_within(payload, Some(first), Some(last))?;
        }
        let text = serde_json::to_string(&document)?;
        let mut places = Vec::with_capacity(self.markers.len());
        for marker in &self.markers {
            let pattern = marker_text(marker)?;
            let mut found = text.match_indices(&pattern);
            let (Some((at, _)), None) = (found.next(), found.next()) else {
                return Err(ResultDocumentError::Json(format!(
                    "a stand-in for {} is not in the document exactly once",
                    marker.fill.name()
                ))
                .into());
            };
            places.push((at, pattern.len(), &marker.fill));
        }
        places.sort_by_key(|(at, _, _)| *at);
        let mut out = std::io::BufWriter::with_capacity(1 << 16, out);
        let mut written = 0;
        for (at, length, fill) in places {
            let between = text.as_bytes().get(written..at).ok_or_else(|| {
                ResultDocumentError::Json("two stand-ins in the document overlap".to_owned())
            })?;
            out.write_all(between)?;
            out.write_all(b"[")?;
            match fill {
                Fill::Column { column, series } => {
                    write_column(&mut out, columns, *column, series, rows, abort)?;
                }
                Fill::Digital(index) => write_digital(&mut out, events, *index, abort)?,
                Fill::Real(index) => write_real(&mut out, events, *index, abort)?,
            }
            out.write_all(b"]")?;
            written = at + length;
        }
        out.write_all(text.as_bytes().get(written..).unwrap_or_default())?;
        out.flush()?;
        check_abort(abort)?;
        Ok(())
    }
}

/// Keep the impulses at times `first ..= last`, the span the rows cover.
fn keep_impulses_within(payload: &mut TransientPayload, first: f64, last: f64) {
    let within = |time: f64| (first..=last).contains(&time);
    for trace in payload.voltage_impulses.iter_mut().flatten() {
        trace.points.retain(|point| within(point.time));
        trace
            .derivatives
            .retain(|derivative| within(derivative.time));
    }
    for trace in payload.current_impulses.iter_mut().flatten() {
        trace.points.retain(|point| within(point.time));
        trace
            .derivatives
            .retain(|derivative| within(derivative.time));
    }
}

impl Fill {
    fn name(&self) -> String {
        match self {
            Self::Column { series, .. } => format!("'{series}'"),
            Self::Digital(index) => format!("digital event history {index}"),
            Self::Real(index) => format!("real event history {index}"),
        }
    }
}

/// The text of the array that holds `marker`'s stand-in.
fn marker_text(marker: &Marker) -> Result<String, serde_json::Error> {
    let inner = match marker.fill {
        Fill::Column { .. } => serde_json::to_string(&marker.sentinel)?,
        Fill::Digital(_) => serde_json::to_string(&DigitalEventPoint {
            time: marker.sentinel,
            state: crate::xspice::DigitalState::Zero.into(),
            strength: crate::xspice::DigitalStrength::Strong.into(),
        })?,
        Fill::Real(_) => serde_json::to_string(&RealEventPoint {
            time: marker.sentinel,
            value: marker.sentinel,
        })?,
    };
    Ok(format!("[{inner}]"))
}

const ABORT_STRIDE: usize = 4096;

/// The time of row `row`, which bounds the impulses the document keeps.
fn time_at(
    columns: &mut dyn TransientColumns,
    column: usize,
    row: usize,
) -> Result<f64, TransientStreamError> {
    let time = columns.value(column, row);
    if time.is_finite() {
        Ok(time)
    } else {
        Err(TransientStreamError::NotFinite {
            series: "time".to_owned(),
            column,
            row,
            value: time,
        })
    }
}

fn write_column(
    out: &mut dyn Write,
    columns: &mut dyn TransientColumns,
    column: usize,
    series: &str,
    rows: usize,
    abort: &dyn AbortSignal,
) -> Result<(), TransientStreamError> {
    for row in 0..rows {
        if row % ABORT_STRIDE == 0 {
            check_abort(abort)?;
        }
        let value = columns.value(column, row);
        if !value.is_finite() {
            return Err(TransientStreamError::NotFinite {
                series: series.to_owned(),
                column,
                row,
                value,
            });
        }
        if row > 0 {
            out.write_all(b",")?;
        }
        serde_json::to_writer(&mut *out, &value)?;
    }
    Ok(())
}

fn write_digital(
    out: &mut dyn Write,
    events: &dyn EventSource,
    index: usize,
    abort: &dyn AbortSignal,
) -> Result<(), TransientStreamError> {
    for (count, point) in events.digital(index).enumerate() {
        if count % ABORT_STRIDE == 0 {
            check_abort(abort)?;
        }
        let (time, value) = point.map_err(TransientStreamError::Events)?;
        if !time.is_finite() {
            return Err(ResultDocumentError::NonFinite {
                location: "digital event time".to_owned(),
                value: time,
            }
            .into());
        }
        if count > 0 {
            out.write_all(b",")?;
        }
        serde_json::to_writer(
            &mut *out,
            &DigitalEventPoint {
                time,
                state: value.state.into(),
                strength: value.strength.into(),
            },
        )?;
    }
    Ok(())
}

fn write_real(
    out: &mut dyn Write,
    events: &dyn EventSource,
    index: usize,
    abort: &dyn AbortSignal,
) -> Result<(), TransientStreamError> {
    for (count, point) in events.real(index).enumerate() {
        if count % ABORT_STRIDE == 0 {
            check_abort(abort)?;
        }
        let (time, value) = point.map_err(TransientStreamError::Events)?;
        for (location, number) in [("real event time", time), ("real event value", value)] {
            if !number.is_finite() {
                return Err(ResultDocumentError::NonFinite {
                    location: location.to_owned(),
                    value: number,
                }
                .into());
            }
        }
        if count > 0 {
            out.write_all(b",")?;
        }
        serde_json::to_writer(&mut *out, &RealEventPoint { time, value })?;
    }
    Ok(())
}
