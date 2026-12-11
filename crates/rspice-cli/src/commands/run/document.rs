//! Publication of one analysis result in the representation its format
//! declares.
//!
//! Two representations, one result:
//!
//! - `json` publishes the shared [`AnalysisResultDocument`]. Its shape, its
//!   per-family payload, and every unit and descriptor in it are decided by
//!   `rspice-core`; this module only supplies the identity the run assigned —
//!   the canonical analysis instance, the coordinate, the topology
//!   fingerprint, and the artifact namespaces — and serializes the result.
//!   The document is the complete typed result: a channel the authored output
//!   projection did not retain keeps its descriptor and declares that it was
//!   not retained, instead of vanishing from the artifact.
//! - `csv`, `tsv`, `raw`, and `ascii` publish the flat, authored tabular
//!   projection, because those formats have no representation for absence,
//!   for a per-family payload, or for a nested identity.
//!
//! Both register the coordinate-local [`SignalSchema`] of the artifact they
//! wrote, so an axis deck can union the schemas of its coordinates and publish
//! a validity manifest naming what each coordinate did and did not carry.

use std::path::Path;

use rspice_core::execution::result_document::ScalarValue;
use rspice_core::execution::{
    AnalysisInstanceId, AnalysisResultDocument, AnalysisResultDocumentBuilder, ResultCoordinate,
    ResultDocumentError, ResultNamespaces, ResultScalar, SignalSchema, SignalUnit,
};

use super::RunContext;
use crate::cli::{CliError, OutputFormat, map_atomic_output_error};
use crate::commands::export_table::ExportTable;
use crate::commands::publish;

/// A result the run published, recorded as it was written.
#[derive(Debug, Clone)]
pub(crate) struct PublishedResult {
    /// Canonical analysis identity the artifact was namespaced by.
    pub(crate) analysis_id: String,
    /// Typed family distinguishes sibling results of one card, such as the
    /// scattering and port-noise documents produced by `.SP DONOISE`.
    pub(crate) result_kind: Option<rspice_core::execution::AnalysisResultKind>,
    /// Complete signal schema of the coordinate-local artifact.
    pub(crate) schema: SignalSchema,
    /// Path the artifact was staged at.
    pub(crate) artifact: std::path::PathBuf,
    /// For typed JSON, one bit per source document series. The schema keeps
    /// their order, including descriptors whose samples were not retained.
    pub(crate) source_sample_presence: Option<Vec<bool>>,
}

pub(super) fn typed_publication(
    path: &Path,
    document: &AnalysisResultDocument,
) -> Result<PublishedResult, CliError> {
    publication(
        path,
        document.analysis(),
        document.result_kind(),
        document.signals(),
        document
            .signals()
            .iter()
            .map(|signal| signal.has_any_sample())
            .collect(),
    )
}

/// What a transient document written from its rows publishes: its signals, each one that
/// carries samples marked so before a row is read.
pub(super) fn stream_publication(
    path: &Path,
    stream: &rspice_core::execution::TransientDocumentStream,
) -> Result<PublishedResult, CliError> {
    publication(
        path,
        stream.analysis(),
        rspice_core::execution::AnalysisResultKind::Transient,
        stream.signals(),
        stream.sample_presence(),
    )
}

fn publication(
    path: &Path,
    analysis: AnalysisInstanceId,
    result_kind: rspice_core::execution::AnalysisResultKind,
    signals: &[rspice_core::execution::ResultSignal],
    presence: Vec<bool>,
) -> Result<PublishedResult, CliError> {
    let descriptors = signals
        .iter()
        .map(crate::commands::result_signal::point_descriptor)
        .collect::<Result<Vec<_>, _>>()
        .map_err(schema_error)?;
    Ok(PublishedResult {
        analysis_id: analysis.tag(),
        result_kind: Some(result_kind),
        schema: SignalSchema::new(descriptors).map_err(schema_error)?,
        artifact: path.to_path_buf(),
        source_sample_presence: Some(presence),
    })
}

/// Publish one analysis result and record its coordinate-local schema.
///
/// `document` is only invoked for a format that publishes a typed document, so
/// a flat run never pays to project a result it will not serialize; `flat` is
/// only invoked for the formats that have no typed representation.
pub(super) fn publish_analysis_result(
    ctx: &RunContext<'_>,
    path: &Path,
    analysis_id: AnalysisInstanceId,
    schema: SignalSchema,
    document: impl FnOnce() -> Result<AnalysisResultDocumentBuilder, ResultDocumentError>,
    flat: impl FnOnce(&Path, OutputFormat) -> Result<(), CliError>,
) -> Result<(), CliError> {
    let timings = ctx.args.phase_timings.as_deref();
    let published = crate::timings::time(timings, crate::timings::Phase::Output, || {
        Ok::<_, CliError>(match ctx.format {
            OutputFormat::Json => {
                let builder =
                    document().map_err(|error| document_error(ctx, analysis_id, error))?;
                let built = finish(ctx, analysis_id, builder)?;
                let published = typed_publication(path, &built)?;
                write_document(ctx, path, &built)?;
                published
            }
            format => {
                flat(path, format)?;
                PublishedResult {
                    analysis_id: analysis_id.tag(),
                    result_kind: None,
                    schema,
                    artifact: path.to_path_buf(),
                    source_sample_presence: None,
                }
            }
        })
    })?;
    ctx.record_published(published);
    Ok(())
}

/// Publish one analysis result whose flat rendering is an [`ExportTable`].
pub(super) fn publish_table_result(
    ctx: &RunContext<'_>,
    path: &Path,
    analysis_id: AnalysisInstanceId,
    schema: SignalSchema,
    table: &ExportTable,
    document: impl FnOnce() -> Result<AnalysisResultDocumentBuilder, ResultDocumentError>,
) -> Result<(), CliError> {
    publish_analysis_result(ctx, path, analysis_id, schema, document, |path, format| {
        if format == OutputFormat::Hdf5 {
            crate::hdf5::write_table(path, table, Some(hdf5_identity(ctx, analysis_id)?))
        } else {
            table.write(path, format)
        }
    })
}

/// Attach the identity this run assigned and validate the finished document.
///
/// The coordinate, topology fingerprint, and namespaces are the run's own
/// contribution; everything else in the document came from the core builder
/// for that result family.
pub(super) fn finish(
    ctx: &RunContext<'_>,
    analysis_id: AnalysisInstanceId,
    builder: AnalysisResultDocumentBuilder,
) -> Result<AnalysisResultDocument, CliError> {
    let builder = identify(ctx, analysis_id, builder)?;
    build(ctx, analysis_id, builder)
}

/// Attach the run's identity to `builder`, as [`finish`] does, leaving it to be built.
pub(super) fn identify(
    ctx: &RunContext<'_>,
    analysis_id: AnalysisInstanceId,
    mut builder: AnalysisResultDocumentBuilder,
) -> Result<AnalysisResultDocumentBuilder, CliError> {
    if let Some(coordinate) = ctx.run_coordinate() {
        builder = builder.coordinate(ResultCoordinate::from_run_coordinate(coordinate));
    }
    if let Some(topology) = ctx.topology_fingerprint()? {
        builder = builder.topology_fingerprint(topology);
    }
    attach(ctx, analysis_id, builder)
}

/// Attach an identity the caller resolved per coordinate, for an executor that
/// publishes several coordinates through one context.
pub(super) fn finish_at_coordinate(
    ctx: &RunContext<'_>,
    analysis_id: AnalysisInstanceId,
    coordinate: &rspice_core::execution::RunCoordinate,
    topology: rspice_core::execution::TopologyFingerprint,
    builder: AnalysisResultDocumentBuilder,
) -> Result<AnalysisResultDocument, CliError> {
    let builder = attach(
        ctx,
        analysis_id,
        builder
            .coordinate(ResultCoordinate::from_run_coordinate(coordinate))
            .topology_fingerprint(topology),
    )?;
    build(ctx, analysis_id, builder)
}

/// Attach what the run adds to every document it publishes: the transient state a result
/// around one is taken at, the code that ran it, and its namespaces.
fn attach(
    ctx: &RunContext<'_>,
    analysis_id: AnalysisInstanceId,
    mut builder: AnalysisResultDocumentBuilder,
) -> Result<AnalysisResultDocumentBuilder, CliError> {
    // A result around a transient state names the `.TRAN` analysis whose
    // trajectory holds the state as its parent, and the state's time as the
    // `state_time` scalar in seconds, and is written in its own dataset.
    let mut output = analysis_id.tag();
    if let Some(state) = ctx.transient_state() {
        let state_time = ResultScalar::new(
            "state_time",
            "State time",
            Some(SignalUnit::Second),
            ScalarValue::Real {
                value: Some(state.time),
            },
        )
        .map_err(|error| document_error(ctx, analysis_id, error.into()))?;
        builder = builder.parent_analysis(state.transient).scalar(state_time);
        output = state.dataset();
    }
    if let Some(backends) = rspice_core::backends::recorded() {
        builder = builder.backends(backends);
    }
    Ok(builder.namespaces(ResultNamespaces {
        output,
        checkpoint: analysis_id.tag(),
    }))
}

fn build(
    ctx: &RunContext<'_>,
    analysis_id: AnalysisInstanceId,
    builder: AnalysisResultDocumentBuilder,
) -> Result<AnalysisResultDocument, CliError> {
    builder
        .build_with_limits_and_abort(
            &ctx.engine.config().resource_limits,
            &crate::abort::ProcessAbort,
        )
        .map_err(|error| document_error(ctx, analysis_id, error))
}

/// Byte budget for one serialized document.
///
/// The engine's own artifact policy bounds it, so a pathological result fails
/// before it fills a disk.
pub(super) fn json_byte_limit(ctx: &RunContext<'_>) -> u64 {
    u64::try_from(ctx.engine.config().resource_limits.max_external_data_bytes).unwrap_or(u64::MAX)
}

/// Serialize one finished document into a staged artifact.
pub(super) fn write_document(
    ctx: &RunContext<'_>,
    path: &Path,
    document: &AnalysisResultDocument,
) -> Result<(), CliError> {
    let json = document
        .to_json_with_limits_and_abort(
            &ctx.engine.config().resource_limits,
            &crate::abort::ProcessAbort,
            json_byte_limit(ctx),
        )
        .map_err(|error| document_error(ctx, document.analysis(), error))?;
    publish::artifact(path, |writer: &mut dyn std::io::Write| {
        writer
            .write_all(json.as_bytes())
            .and_then(|()| writer.write_all(b"\n"))
            .map_err(|error| CliError::output_error(path, error))
    })
    .map_err(|error| map_atomic_output_error(path, error))
}

/// The identity an HDF5 document publishes under: the canonical analysis
/// instance, the coordinate that produced it, and its topology fingerprint.
///
/// HDF5 has one group per analysis, keyed by the instance rather than by the
/// result family, so two `.AC` cards in one deck cannot collide and a reader
/// can tell which card a group came from.
pub(super) fn hdf5_identity(
    ctx: &RunContext<'_>,
    analysis_id: AnalysisInstanceId,
) -> Result<crate::hdf5::Hdf5ResultIdentity, CliError> {
    Ok(crate::hdf5::Hdf5ResultIdentity {
        analysis_id: analysis_id.tag(),
        coordinate_id: ctx.coordinate.as_ref().map(|value| value.id.clone()),
        coordinate_tag: ctx.coordinate.as_ref().map(|value| value.tag.clone()),
        coordinate_assignment: ctx
            .coordinate
            .as_ref()
            .map(|value| value.assignment.clone()),
        topology_fingerprint: ctx
            .topology_fingerprint()?
            .map(|fingerprint| fingerprint.to_string()),
    })
}

/// The coordinate-local schema of a real-valued flat artifact.
pub(super) fn scalar_schema(
    signals: &[crate::commands::run_signals::ScalarSignal],
) -> Result<SignalSchema, CliError> {
    distinct_schema(
        signals
            .iter()
            .map(crate::commands::run_signals::scalar_descriptor),
    )
}

/// The coordinate-local schema of a complex-valued flat artifact.
pub(super) fn complex_schema(
    signals: &[crate::commands::run_signals::ComplexSignal],
) -> Result<SignalSchema, CliError> {
    distinct_schema(
        signals
            .iter()
            .map(crate::commands::run_signals::complex_descriptor),
    )
}

/// Build the schema of one artifact from its exported columns.
///
/// A schema names the distinct signals a coordinate carries. An authored
/// `.PRINT` card may legitimately repeat a column — `.print dc V(out) V(out)`
/// prints it twice — and the flat artifact reproduces that faithfully, but the
/// schema records the signal once. Repetition is a display contract; the
/// schema is what a union across coordinates is taken over.
pub(super) fn distinct_schema(
    descriptors: impl IntoIterator<
        Item = Result<
            rspice_core::execution::SignalDescriptor,
            rspice_core::execution::SignalSchemaError,
        >,
    >,
) -> Result<SignalSchema, CliError> {
    let mut seen = std::collections::HashSet::new();
    let mut distinct = Vec::new();
    for descriptor in descriptors {
        let descriptor = descriptor.map_err(schema_error)?;
        if seen.insert((descriptor.kind(), descriptor.canonical_name().to_string())) {
            distinct.push(descriptor);
        }
    }
    SignalSchema::new(distinct).map_err(schema_error)
}

/// The schema of a result that exports no per-signal series — a scalar-only
/// family such as `.TF` or pole-zero, whose values live in the document's
/// typed payload rather than in named columns.
pub(super) fn empty_schema() -> SignalSchema {
    SignalSchema::default()
}

pub(super) fn schema_error(error: rspice_core::execution::SignalSchemaError) -> CliError {
    CliError::CoreSimulationError {
        source: rspice_core::SimulationError::Circuit(format!(
            "published artifact has an invalid signal schema: {error}"
        )),
        analysis: Some("Result schema".to_string()),
    }
}

/// A typed result document could not be built or serialized.
///
/// This is never a reason to publish the untyped table instead: a consumer that
/// asked for the typed representation would silently receive something else.
pub(super) fn document_error(
    ctx: &RunContext<'_>,
    analysis: AnalysisInstanceId,
    error: ResultDocumentError,
) -> CliError {
    document_error_with_timeout(analysis, error, ctx.args.timeout)
}

/// The same mapping for serializers that run inside an atomic writer without
/// borrowing the run context, including transient/FFT pairs.
pub(super) fn document_error_with_timeout(
    analysis: AnalysisInstanceId,
    error: ResultDocumentError,
    timeout_seconds: Option<f64>,
) -> CliError {
    if matches!(error, ResultDocumentError::Aborted) {
        return super::cancellation_cli_error(timeout_seconds);
    }
    let source = match error {
        ResultDocumentError::ResourceLimit(source) => {
            rspice_core::SimulationError::ResourceLimit(source)
        }
        ResultDocumentError::ArtifactTooLarge { limit_bytes } => {
            let limit = usize::try_from(limit_bytes).unwrap_or(usize::MAX);
            rspice_core::SimulationError::ResourceLimit(rspice_core::ResourceLimitError {
                resource: rspice_core::ResourceKind::ExternalDataBytes,
                // Serialization stops at the boundary; the full encoded size
                // is intentionally unknown. Report the first refused byte.
                requested: limit.saturating_add(1),
                limit,
            })
        }
        error => rspice_core::SimulationError::Circuit(format!(
            "{} cannot publish a typed result document: {error}",
            analysis.tag()
        )),
    };
    CliError::CoreSimulationError {
        source,
        analysis: Some(analysis.tag()),
    }
}
