//! A transient's typed document: the rows its table formats write, read as it is written.
//!
//! The document carries the rows a rawfile or a delimited table of the same run carries: the
//! signals the deck saves (or `--save` names), over the `.tran` start-to-stop window or the
//! `.OPTIONS OUTPUT` schedule, with each row's step size and the run's device and store traces
//! over the same rows, and its event histories over the same window. A signal the run has and
//! the output leaves out keeps its name with no samples. A run whose rows are in its store is
//! written from there a column at a time, as its HDF5 file is; one held in memory is written
//! from its projected rows.

use std::path::Path;

use rspice_core::analysis::transient::{TransientOutputProjection, TransientResult};
use rspice_core::execution::result_document::FftChildReference;
use rspice_core::execution::{
    AnalysisInstanceId, AnalysisResultDocument, HeldColumns, ResultDocumentError, SignalDescriptor,
    TransientColumns, TransientDocumentStream, TransientRows, TransientStreamError, WindowedEvents,
};

use super::RunContext;
use super::stored_transient::RunEvents;
use crate::cli::CliError;
use crate::commands::run_signals::{ScalarSignal, SignalKind};

/// Where a transient document's rows are.
pub(super) enum Rows<'a> {
    /// In the run's store: `count` rows, read by a cursor over the stream plan's `columns`
    /// columns, then the step sizes, the device traces and the store traces.
    Stored { count: usize, columns: usize },
    /// In memory, projected onto the output's rows by `projection`.
    Held {
        projection: &'a TransientOutputProjection,
    },
}

/// A transient's typed document, with its rows when they are held in memory.
pub(super) struct TransientJson<'r> {
    stream: TransientDocumentStream,
    /// The rows' times, step sizes, kept signals, device traces and store traces, in the
    /// columns the stream reads; none when the rows are read from the run's store.
    held: Option<Vec<Vec<f64>>>,
    /// The run's event histories over the output's window.
    events: WindowedEvents<RunEvents<'r>>,
}

/// Lay out `result`'s typed document over `rows`, with `signals` the output's columns (their
/// values, projected onto the rows when they are held, taken into the document) and `events` the
/// run's histories over the output's window.
#[allow(clippy::too_many_arguments)]
pub(super) fn layout<'r>(
    ctx: &RunContext<'_>,
    analysis_id: AnalysisInstanceId,
    result: &TransientResult,
    signals: &mut [ScalarSignal],
    rows: Rows<'_>,
    compression: Option<&rspice_core::engine::TransientCompressionReport>,
    children: Vec<FftChildReference>,
    events: WindowedEvents<RunEvents<'r>>,
) -> Result<TransientJson<'r>, CliError> {
    let devices = result.device_op_traces.len();
    // Each layout numbers its columns: a store cursor's variable 0 is the time and variable
    // `n + 1` its column `n`; the held rows are listed time, step sizes, then the rest.
    let (count, first_signal, step_sizes, first_device, held) = match rows {
        Rows::Stored { count, columns } => (count, 1, columns + 1, columns + 2, None),
        Rows::Held { projection } => {
            let project = |values: &[f64]| {
                projection
                    .project(values)
                    .map_err(|message| CliError::simulation_error_in(message, "Transient"))
            };
            let mut held = Vec::with_capacity(2 + signals.len() + devices);
            held.push(projection.times().to_vec());
            held.push(project(&result.step_sizes)?);
            held.extend(
                signals
                    .iter_mut()
                    .map(|signal| std::mem::take(&mut signal.values)),
            );
            for trace in &result.device_op_traces {
                held.push(project(&trace.values)?);
            }
            for trace in &result.store_traces {
                held.push(project(&trace.values)?);
            }
            (
                projection.times().len(),
                2,
                1,
                2 + signals.len(),
                Some(held),
            )
        }
    };
    // A `D(node)` column's levels stand for logic states; the document carries the node's
    // history itself, in its digital traces.
    let saved = signals
        .iter()
        .enumerate()
        .filter(|(_, signal)| signal.kind != SignalKind::Digital)
        .map(|(index, signal)| Ok((descriptor(signal)?, first_signal + index)))
        .collect::<Result<Vec<_>, CliError>>()?;
    let layout = TransientRows {
        count,
        time: 0,
        step_sizes,
        saved,
        device_traces: (0..devices).map(|index| first_device + index).collect(),
        store_traces: (0..result.store_traces.len())
            .map(|index| first_device + devices + index)
            .collect(),
        module_units: ctx.engine.module_variable_units(),
    };
    let failed = |error| super::document::document_error(ctx, analysis_id, error);
    let (builder, plan) = AnalysisResultDocument::from_transient_rows(
        analysis_id,
        result,
        layout,
        compression,
        children,
    )
    .map_err(failed)?;
    let stream = super::document::identify(ctx, analysis_id, builder)?
        .into_transient_stream(plan, &ctx.transient_limits(), &crate::abort::ProcessAbort)
        .map_err(failed)?;
    Ok(TransientJson {
        stream,
        held,
        events,
    })
}

/// The document's descriptor of an output column: the table's, in the units the column states.
fn descriptor(signal: &ScalarSignal) -> Result<SignalDescriptor, CliError> {
    let descriptor = crate::commands::run_signals::scalar_descriptor(signal)
        .map_err(super::document::schema_error)?;
    let Some(units) = &signal.units else {
        return Ok(descriptor);
    };
    SignalDescriptor::new(
        descriptor.canonical_name(),
        descriptor.display_name(),
        descriptor.kind(),
        units.clone(),
        descriptor.value_type(),
        descriptor.shape(),
        descriptor.owner().clone(),
    )
    .map_err(super::document::schema_error)
}

impl TransientJson<'_> {
    /// What the run publishes for this document: its signals, and which carry samples.
    pub(super) fn publication(&self, path: &Path) -> Result<super::PublishedResult, CliError> {
        super::document::stream_publication(path, &self.stream)
    }

    /// Write the document from its rows held in memory.
    pub(super) fn write_held(
        &self,
        writer: &mut dyn std::io::Write,
        path: &Path,
        timeout_seconds: Option<f64>,
    ) -> Result<(), CliError> {
        let held = self.held.as_ref().ok_or_else(|| CliError::InternalError {
            message: "a transient document whose rows are in its store was written from memory"
                .to_owned(),
        })?;
        let columns = held.iter().map(Vec::as_slice).collect::<Vec<_>>();
        self.write(&mut HeldColumns(&columns), writer, path, timeout_seconds)
    }

    /// Write the document, its rows read from `columns`. A read `columns` could not make is
    /// refused as the value it gave, not a number; a reader that knows why says so first.
    pub(super) fn write(
        &self,
        columns: &mut dyn TransientColumns,
        writer: &mut dyn std::io::Write,
        path: &Path,
        timeout_seconds: Option<f64>,
    ) -> Result<(), CliError> {
        self.stream
            .write_json(columns, &self.events, writer, &crate::abort::ProcessAbort)
            .map_err(|error| self.failure(error, path, timeout_seconds))?;
        writer
            .write_all(b"\n")
            .map_err(|error| CliError::output_error(path, error))
    }

    fn failure(
        &self,
        error: TransientStreamError,
        path: &Path,
        timeout_seconds: Option<f64>,
    ) -> CliError {
        let document = |error| {
            super::document::document_error_with_timeout(
                self.stream.analysis(),
                error,
                timeout_seconds,
            )
        };
        match error {
            TransientStreamError::Document(error) => document(error),
            // The refusal a document built in memory gives.
            TransientStreamError::NotFinite { series, value, .. } => {
                document(ResultDocumentError::NonFinite {
                    location: format!("signal '{series}'"),
                    value,
                })
            }
            TransientStreamError::Events(error) => CliError::ConversionError {
                message: format!("{}: {error}", path.display()),
            },
            TransientStreamError::Io(error) => CliError::output_error(path, error),
        }
    }
}
