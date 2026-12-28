//! A result-document pane, read as print lays it out.
//!
//! A printed pane is laid out as a printed sheet is: one strip per unit under
//! one abscissa, ruled, valued and keyed. So it is read here with every
//! vertical axis it has, and each trace with the axis it reads against and the
//! unit its source states for it.

use rspice_vocabulary::product::{ContentDigest, DatasetBinding, DatasetId};

use crate::analysis_type::AnalysisType;
use crate::sweep_axis::SweepAxis;
use crate::visualization_document::{
    AnnotationAnchor, Axis, AxisOrientation, ColumnRole, MarkerId, PageId, PaneId, PaneKind,
    PlotMarkerKind, RunSourceAnalysis, SourceDataset, Trace, TraceId, TypedValue, ValueType,
    VisualizationDocument,
};

/// The sheets whose panes draw each trace as a line over one abscissa.
pub const LINE_VIEWERS: [&str; 2] = ["viewer-waveform", "viewer-bode"];

/// The most traces a printed pane draws.
const MAX_PANE_TRACES: usize = 256;
/// The most cursors a printed pane stands.
const MAX_PANE_CURSORS: usize = 256;

/// The largest integer an `f64` holds exactly.
const MAX_EXACT_F64_INTEGER: i64 = 9_007_199_254_740_992;

/// Why a pane does not print.
#[derive(Debug, thiserror::Error)]
pub enum PaneFigureError {
    #[error("page {0} is not present in the selected document revision")]
    PageNotFound(u64),
    #[error("pane {0} is not present in the selected document revision")]
    PaneNotFound(u64),
    #[error("pane {pane_id} belongs to page {actual_page_id}, not requested page {page_id}")]
    PanePageMismatch {
        pane_id: u64,
        page_id: u64,
        actual_page_id: u64,
    },
    #[error("pane kind {0:?} does not print")]
    UnsupportedPaneKind(PaneKind),
    #[error("viewer `{0}` does not print")]
    UnsupportedViewer(String),
    #[error("unsupported pane style mode: {0}")]
    UnsupportedStyleMode(&'static str),
    #[error("unsupported pane overlay: {0}")]
    UnsupportedOverlay(&'static str),
    #[error("unsupported axis configuration: {0}")]
    UnsupportedAxisConfiguration(String),
    #[error("trace {trace_id} column `{column}` uses unsupported value type {value_type:?}")]
    UnsupportedValueType {
        trace_id: u64,
        column: String,
        value_type: ValueType,
    },
    #[error(
        "trace {trace_id} column `{column}` integer {value} is not exactly representable as f64"
    )]
    InexactInteger {
        trace_id: u64,
        column: String,
        value: i64,
    },
    #[error("dataset {0} is not attached to the selected document revision")]
    DatasetNotFound(DatasetId),
    #[error(
        "dataset {dataset_id} digest mismatch: trace binds {requested}, document contains {actual}"
    )]
    DatasetDigestMismatch {
        dataset_id: DatasetId,
        requested: ContentDigest,
        actual: ContentDigest,
    },
    #[error("trace {trace_id} references missing column `{column}`")]
    ColumnNotFound { trace_id: u64, column: String },
    #[error("trace {0} has no immutable source samples")]
    EmptyTrace(u64),
    #[error("the selected pane has no visible line traces")]
    NoVisibleTraces,
    #[error("{resource} exceeds the limit of {maximum}; received {actual}")]
    ResourceLimit {
        resource: &'static str,
        maximum: usize,
        actual: usize,
    },
}

/// One pane of a result document, as print reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct PaneFigure {
    /// The sheet the pane is drawn by.
    pub viewer_id: String,
    /// The kind of analysis the pane draws, when it draws one of a run.
    pub analysis: Option<AnalysisType>,
    /// What that analysis was swept over.
    pub sweep: Option<SweepAxis>,
    /// The pane's abscissa, as it names, scales and pins it.
    pub x_axis: Axis,
    /// Every vertical axis of the pane, a trace reading against it or not:
    /// a pane keeps the scale of each unit's strip on an axis of that unit.
    pub y_axes: Vec<Axis>,
    /// The traces the pane shows, in its order.
    pub traces: Vec<PaneFigureTrace>,
    /// The pane's cursors, each a full-height line at its abscissa.
    pub cursors: Vec<FigureCursor>,
    /// The markers that ride the traces it shows.
    pub markers: Vec<PaneFigureMarker>,
    /// The notes the reader pinned on the pane: to the traces it shows, to
    /// places in its plot, and to points of its data.
    pub notes: Vec<PaneFigureNote>,
}

/// One cursor of a printed pane.
#[derive(Debug, Clone, PartialEq)]
pub struct FigureCursor {
    pub label: String,
    pub x: f64,
}

/// A note pinned on a printed pane, lettered with what the reader wrote.
#[derive(Debug, Clone, PartialEq)]
pub struct PaneFigureNote {
    /// The annotation's id, which names it on every page it prints on.
    pub id: u64,
    pub text: String,
    pub anchor: PaneFigureNoteAnchor,
}

/// Where a note of a printed pane stands.
#[derive(Debug, Clone, PartialEq)]
pub enum PaneFigureNoteAnchor {
    /// The point of a trace the pane shows at the abscissa `x`.
    Trace { trace_id: TraceId, x: f64 },
    /// A place in the plot of the strip whose unit is `unit`, the first
    /// strip where it names none: shares of the plot's width and height
    /// from its top left.
    Place {
        unit: Option<String>,
        x_fraction: f32,
        y_fraction: f32,
    },
    /// A point of the data: `x` on the abscissa, `y` on the axis of `unit`,
    /// empty for a plain number.
    Point { unit: String, x: f64, y: f64 },
}

/// One trace of a printed pane.
#[derive(Debug, Clone, PartialEq)]
pub struct PaneFigureTrace {
    pub trace_id: TraceId,
    /// What the reader sees it called.
    pub label: String,
    /// The signal it reads, by the name its source gives it.
    pub signal: String,
    /// The unit its source states its values in; `None` where it states none.
    pub unit: Option<String>,
    /// The vertical axis it reads against.
    pub y_axis: Axis,
    /// Its samples in source values; a `NaN` value breaks the line.
    pub points: Vec<(f64, f64)>,
}

/// One marker of a printed pane, on the trace it rides.
#[derive(Debug, Clone, PartialEq)]
pub struct PaneFigureMarker {
    pub marker_id: MarkerId,
    pub trace_id: TraceId,
    pub label: String,
    pub kind: PlotMarkerKind,
    pub x: f64,
}

/// Read one pane of `document` for print.
pub fn resolve_pane_figure(
    document: &VisualizationDocument,
    page_id: PageId,
    pane_id: PaneId,
) -> Result<PaneFigure, PaneFigureError> {
    document
        .pages()
        .iter()
        .find(|page| page.id == page_id)
        .ok_or(PaneFigureError::PageNotFound(page_id.get()))?;
    let pane = document
        .panes()
        .iter()
        .find(|pane| pane.id == pane_id)
        .ok_or(PaneFigureError::PaneNotFound(pane_id.get()))?;
    if pane.page_id != page_id {
        return Err(PaneFigureError::PanePageMismatch {
            pane_id: pane_id.get(),
            page_id: page_id.get(),
            actual_page_id: pane.page_id.get(),
        });
    }
    if pane.kind != PaneKind::Cartesian {
        return Err(PaneFigureError::UnsupportedPaneKind(pane.kind));
    }
    if !LINE_VIEWERS.contains(&pane.viewer_id.as_str()) {
        return Err(PaneFigureError::UnsupportedViewer(pane.viewer_id.clone()));
    }
    if pane.family_policy.is_some() {
        return Err(PaneFigureError::UnsupportedStyleMode("family presentation"));
    }
    if document
        .measurements()
        .iter()
        .any(|measurement| measurement.pane_id == pane_id)
    {
        return Err(PaneFigureError::UnsupportedOverlay("measurement"));
    }

    let axes = document
        .axes()
        .iter()
        .filter(|axis| axis.pane_id == pane_id)
        .collect::<Vec<_>>();
    let mut horizontal = axes
        .iter()
        .filter(|axis| axis.orientation == AxisOrientation::Horizontal);
    let (Some(x_axis), None) = (horizontal.next(), horizontal.next()) else {
        return Err(PaneFigureError::UnsupportedAxisConfiguration(
            "a printed pane reads against one horizontal axis".to_owned(),
        ));
    };
    if axes.iter().any(|axis| {
        matches!(
            axis.orientation,
            AxisOrientation::Radial | AxisOrientation::Angular
        )
    }) {
        return Err(PaneFigureError::UnsupportedAxisConfiguration(
            "a printed pane has no polar axis".to_owned(),
        ));
    }

    if let Some(binding) = pane.binding {
        pane_dataset(document, binding.dataset)?;
    }
    let drawn = pane.binding.and_then(|binding| {
        let dataset = document
            .datasets()
            .iter()
            .find(|dataset| dataset.binding() == binding.dataset)?;
        dataset.run_source()?.analysis(binding.analysis_id)
    });

    let shown = document
        .traces()
        .iter()
        // A trace whose run lacks its signal draws nothing.
        .filter(|trace| trace.pane_id == pane_id && trace.visible && !trace.missing)
        .collect::<Vec<_>>();
    if shown.len() > MAX_PANE_TRACES {
        return Err(PaneFigureError::ResourceLimit {
            resource: "printed pane traces",
            maximum: MAX_PANE_TRACES,
            actual: shown.len(),
        });
    }
    let mut traces = Vec::with_capacity(shown.len());
    for trace in shown {
        let y_axis = axes
            .iter()
            .find(|axis| {
                axis.id == trace.y_axis_id
                    && matches!(
                        axis.orientation,
                        AxisOrientation::VerticalLeft | AxisOrientation::VerticalRight
                    )
            })
            .filter(|_| trace.x_axis_id == x_axis.id)
            .ok_or_else(|| {
                PaneFigureError::UnsupportedAxisConfiguration(format!(
                    "trace {} reads against the pane's horizontal axis and one of its vertical axes",
                    trace.id.get()
                ))
            })?;
        let dataset = pane_dataset(document, trace.binding)?;
        let Some((points, unit)) = trace_points(dataset, trace)? else {
            continue;
        };
        traces.push(PaneFigureTrace {
            trace_id: trace.id,
            label: trace.label.clone(),
            signal: trace.source_signal().unwrap_or(&trace.label).to_owned(),
            unit,
            y_axis: (*y_axis).clone(),
            points,
        });
    }
    if traces.is_empty() {
        return Err(PaneFigureError::NoVisibleTraces);
    }

    let pane_cursors = document
        .cursors()
        .iter()
        .filter(|cursor| cursor.pane_id == pane_id)
        .collect::<Vec<_>>();
    if pane_cursors.len() > MAX_PANE_CURSORS {
        return Err(PaneFigureError::ResourceLimit {
            resource: "printed pane cursors",
            maximum: MAX_PANE_CURSORS,
            actual: pane_cursors.len(),
        });
    }
    let mut cursors = Vec::with_capacity(pane_cursors.len());
    for cursor in pane_cursors {
        if cursor.axis_id != x_axis.id {
            return Err(PaneFigureError::UnsupportedAxisConfiguration(format!(
                "cursor {} stands on the pane's horizontal axis",
                cursor.id.get()
            )));
        }
        let x = exact_position(&cursor.position).ok_or(PaneFigureError::UnsupportedOverlay(
            "non-numeric or inexact cursor",
        ))?;
        cursors.push(FigureCursor {
            label: cursor.label.clone(),
            x,
        });
    }
    // A marker on a trace the pane does not show has nothing to ride.
    let markers = document
        .markers()
        .iter()
        .filter(|marker| marker.pane_id == pane_id)
        .filter(|marker| traces.iter().any(|trace| trace.trace_id == marker.trace_id))
        .filter_map(|marker| {
            Some(PaneFigureMarker {
                marker_id: marker.id,
                trace_id: marker.trace_id,
                label: marker.label.clone(),
                kind: marker.kind,
                x: exact_position(&marker.coordinate)?,
            })
        })
        .collect();
    let notes = document
        .annotations()
        .iter()
        .filter(|annotation| annotation.pane_id == pane_id)
        .filter_map(|annotation| {
            let anchor = match &annotation.anchor {
                AnnotationAnchor::Trace {
                    trace_id,
                    coordinate,
                } => {
                    // A note on a trace the pane does not show has nothing
                    // to stand on.
                    traces.iter().find(|trace| trace.trace_id == *trace_id)?;
                    PaneFigureNoteAnchor::Trace {
                        trace_id: *trace_id,
                        x: exact_position(coordinate)?,
                    }
                }
                AnnotationAnchor::Pane {
                    x_fraction,
                    y_fraction,
                    unit,
                } => PaneFigureNoteAnchor::Place {
                    unit: unit.clone(),
                    x_fraction: *x_fraction,
                    y_fraction: *y_fraction,
                },
                AnnotationAnchor::Data { x, y, unit } => PaneFigureNoteAnchor::Point {
                    unit: unit.clone(),
                    x: *x,
                    y: *y,
                },
            };
            Some(PaneFigureNote {
                id: annotation.id.get(),
                text: annotation.text.clone(),
                anchor,
            })
        })
        .collect();

    Ok(PaneFigure {
        viewer_id: pane.viewer_id.clone(),
        analysis: drawn.map(RunSourceAnalysis::analysis_type),
        sweep: drawn.map(RunSourceAnalysis::axis),
        x_axis: (*x_axis).clone(),
        y_axes: axes
            .iter()
            .filter(|axis| {
                matches!(
                    axis.orientation,
                    AxisOrientation::VerticalLeft | AxisOrientation::VerticalRight
                )
            })
            .map(|axis| (*axis).clone())
            .collect(),
        traces,
        cursors,
        markers,
        notes,
    })
}

/// The dataset `binding` names, held by the document under that digest.
fn pane_dataset(
    document: &VisualizationDocument,
    binding: DatasetBinding,
) -> Result<&SourceDataset, PaneFigureError> {
    let dataset = document
        .datasets()
        .iter()
        .find(|dataset| dataset.binding().dataset_id == binding.dataset_id)
        .ok_or(PaneFigureError::DatasetNotFound(binding.dataset_id))?;
    if dataset.binding().content_digest != binding.content_digest {
        return Err(PaneFigureError::DatasetDigestMismatch {
            dataset_id: binding.dataset_id,
            requested: binding.content_digest,
            actual: dataset.binding().content_digest,
        });
    }
    Ok(dataset)
}

/// A trace's samples in source values and the unit its source states them
/// in, where it states one.
type TraceSamples = (Vec<(f64, f64)>, Option<String>);

/// The samples one trace draws from `dataset`, and the unit its source
/// states them in. `None` for a run signal a print copy carries no samples
/// of, since the run has no signal by that name.
fn trace_points(
    dataset: &SourceDataset,
    trace: &Trace,
) -> Result<Option<TraceSamples>, PaneFigureError> {
    let empty = || PaneFigureError::EmptyTrace(trace.id.get());
    if let Some(run) = dataset.run_source() {
        // A run reference draws only from the samples a print copy of the
        // document carries; the run store is not consulted here.
        let carried = run
            .select_one(&trace.row_predicates)
            .ok()
            .and_then(|series| run.figure_samples(&series));
        return match carried {
            Some(samples) if !samples.x().is_empty() => Ok(Some((
                samples
                    .x()
                    .iter()
                    .copied()
                    .zip(samples.y().iter().copied())
                    .collect(),
                samples.unit().map(str::to_owned),
            ))),
            None if run.carries_figure_samples() => Ok(None),
            _ => Err(empty()),
        };
    }
    let column = |key: &str| {
        dataset
            .columns()
            .iter()
            .position(|column| column.key() == key)
            .ok_or_else(|| PaneFigureError::ColumnNotFound {
                trace_id: trace.id.get(),
                column: key.to_owned(),
            })
    };
    let (x_index, y_index) = (column(&trace.coordinate_key)?, column(&trace.signal_key)?);
    let predicates = trace
        .row_predicates
        .iter()
        .map(|predicate| Ok((column(&predicate.column)?, &predicate.value)))
        .collect::<Result<Vec<_>, PaneFigureError>>()?;
    let (x_column, y_column) = (&dataset.columns()[x_index], &dataset.columns()[y_index]);
    // A trace may be drawn against another of its dataset's signals, row by
    // row, as a transfer curve is.
    let signal_abscissa = x_column.role() == ColumnRole::Signal && x_index != y_index;
    if !(x_column.role() == ColumnRole::Coordinate || signal_abscissa)
        || y_column.role() != ColumnRole::Signal
    {
        return Err(PaneFigureError::UnsupportedStyleMode(
            "trace source-column role",
        ));
    }
    for column in [x_column, y_column] {
        if !matches!(column.value_type(), ValueType::Real | ValueType::Integer) {
            return Err(PaneFigureError::UnsupportedValueType {
                trace_id: trace.id.get(),
                column: column.key().to_owned(),
                value_type: column.value_type(),
            });
        }
    }
    let number = |value: &TypedValue, column: &str| match value {
        TypedValue::Real(value) if value.is_finite() => Ok(*value),
        TypedValue::Integer(value)
            if (-MAX_EXACT_F64_INTEGER..=MAX_EXACT_F64_INTEGER).contains(value) =>
        {
            Ok(*value as f64)
        }
        TypedValue::Integer(value) => Err(PaneFigureError::InexactInteger {
            trace_id: trace.id.get(),
            column: column.to_owned(),
            value: *value,
        }),
        other => Err(PaneFigureError::UnsupportedValueType {
            trace_id: trace.id.get(),
            column: column.to_owned(),
            value_type: other.value_type(),
        }),
    };
    let mut points = Vec::new();
    for row in dataset.rows() {
        let values = row.values();
        if !predicates
            .iter()
            .all(|(index, expected)| values[*index].exact_eq(expected))
        {
            continue;
        }
        // A sample the source does not have breaks the line where the line
        // has reached.
        if signal_abscissa && values[x_index].is_missing() {
            if let Some(&(x, _)) = points.last() {
                points.push((x, f64::NAN));
            }
            continue;
        }
        let x = number(&values[x_index], x_column.key())?;
        let y = if values[y_index].is_missing() {
            f64::NAN
        } else {
            number(&values[y_index], y_column.key())?
        };
        points.push((x, y));
    }
    if points.is_empty() {
        return Err(empty());
    }
    Ok(Some((points, y_column.unit().map(str::to_owned))))
}

/// A cursor's or marker's position as an exact abscissa.
fn exact_position(value: &TypedValue) -> Option<f64> {
    let x = match value {
        TypedValue::Real(value) => *value,
        TypedValue::Integer(value) if value.abs() <= MAX_EXACT_F64_INTEGER => *value as f64,
        _ => return None,
    };
    x.is_finite().then_some(x)
}
