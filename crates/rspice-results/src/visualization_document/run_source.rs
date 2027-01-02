//! Datasets a document reads from the run store instead of holding.
//!
//! A run source names one retained run by identity and content digest and
//! the analyses of it the document reads. It holds neither the run's samples
//! nor its list of signals: a trace names the signal it draws by analysis,
//! name and component, and the host reads that signal from the run when it
//! draws it. A view of a million-signal run is as small as a view of a
//! ten-signal one, and following another run of the same plan moves each
//! trace onto the signal of the same name there without reading either run's
//! list of signals. A trace whose run has no signal by its name draws nothing.

use std::sync::OnceLock;

use super::*;
use crate::analysis_type::AnalysisType;
use crate::sweep_axis::SweepAxis;

pub(super) const TRACE_INDEX_COLUMN: &str = "trace-index";
pub(super) const COMPONENT_COLUMN: &str = "component";
pub(super) const ANALYSIS_ID_COLUMN: &str = "analysis-id";
const SAMPLE_COLUMN: &str = "sample";
const X_COLUMN: &str = "x";
const Y_COLUMN: &str = "y";

/// The columns a run source exposes to the traces that address it: one row
/// per sample of one component of one signal of one analysis.
pub(super) fn run_source_columns() -> Vec<SourceColumn> {
    let column = |key: &str, label: &str, value_type, role| SourceColumn {
        key: key.to_owned(),
        label: label.to_owned(),
        value_type,
        role,
        unit: None,
    };
    vec![
        column(
            TRACE_NAME_COLUMN,
            "Trace",
            ValueType::Text,
            ColumnRole::Coordinate,
        ),
        column(
            COMPONENT_COLUMN,
            "Component",
            ValueType::Text,
            ColumnRole::Coordinate,
        ),
        column(
            SAMPLE_COLUMN,
            "Sample",
            ValueType::Integer,
            ColumnRole::Coordinate,
        ),
        column(X_COLUMN, "X", ValueType::Real, ColumnRole::Coordinate),
        column(Y_COLUMN, "Y", ValueType::Real, ColumnRole::Signal),
        column(
            ANALYSIS_ID_COLUMN,
            "Analysis identity",
            ValueType::Text,
            ColumnRole::Coordinate,
        ),
    ]
}

/// Which samples of a signal a series holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignalComponent {
    /// The values the signal is plotted with.
    Display,
    /// The real part of a complex signal.
    Real,
    /// The imaginary part of a complex signal.
    Imag,
}

impl SignalComponent {
    /// The `component` coordinate value that selects this series.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Display => "display",
            Self::Real => "real",
            Self::Imag => "imag",
        }
    }
}

/// One analysis of a referenced run: which it is, what kind, and what it was
/// swept over. Its signals stay in the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSourceAnalysis {
    id: AnalysisInstanceId,
    analysis_type: AnalysisType,
    /// What its samples are laid out against, where its kind does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    axis: Option<SweepAxis>,
}

impl RunSourceAnalysis {
    #[must_use]
    pub const fn new(id: AnalysisInstanceId, analysis_type: AnalysisType) -> Self {
        Self {
            id,
            analysis_type,
            axis: None,
        }
    }

    /// The same analysis, its samples laid out against `axis`.
    #[must_use]
    pub fn over(mut self, axis: SweepAxis) -> Self {
        self.axis = (axis != self.analysis_type.sweep_axis()).then_some(axis);
        self
    }

    /// What its samples are laid out against.
    #[must_use]
    pub fn axis(&self) -> SweepAxis {
        self.axis
            .clone()
            .unwrap_or_else(|| self.analysis_type.sweep_axis())
    }

    #[must_use]
    pub const fn id(&self) -> AnalysisInstanceId {
        self.id
    }

    /// What kind of analysis it is, so another run's analysis can stand in
    /// for it only when it is the same kind.
    #[must_use]
    pub const fn analysis_type(&self) -> AnalysisType {
        self.analysis_type
    }
}

/// The points a figure draws of a tile over x in `x0 ..= x1`: a sample tile's rows with the
/// nearest row either side, or each touched column's least and greatest value at its centre,
/// in the order that leaves the line nearest the previous column, the first and last columns
/// at the ends of the span so its extent stays the series'. A column with no available value
/// breaks the line.
#[cfg(feature = "engine-evidence")]
pub fn tile_points(tile: crate::waveform::ColumnTile, x0: f64, x1: f64) -> (Vec<f64>, Vec<f64>) {
    use crate::waveform::ColumnTile;
    match tile {
        ColumnTile::Samples {
            x,
            y,
            before,
            after,
        } => {
            let mut points: Vec<(f64, f64)> = Vec::with_capacity(x.len() + 2);
            points.extend(before);
            points.extend(x.into_iter().zip(y));
            points.extend(after);
            points.into_iter().unzip()
        }
        ColumnTile::Envelope { min, max, touched } => {
            let columns = min.len();
            let first = touched.iter().position(|&touched| touched);
            let last = touched.iter().rposition(|&touched| touched);
            let width = (x1 - x0) / columns as f64;
            crate::waveform::envelope_points(&min, &max, &touched, |column| {
                if Some(column) == first {
                    x0
                } else if Some(column) == last {
                    x1
                } else {
                    x0 + (column as f64 + 0.5) * width
                }
            })
            .into_iter()
            .unzip()
        }
    }
}

/// `y` over `x` as a figure `columns` wide over x in `range` draws it: from the store's tiles
/// for a stored window, and from the samples for one in memory. An axis that falls or turns
/// round is drawn row by row in the order it was swept.
#[cfg(feature = "engine-evidence")]
pub fn figure_points(
    x: &crate::waveform::WaveformValues,
    y: &crate::waveform::WaveformValues,
    range: Option<(f64, f64)>,
    columns: usize,
) -> Option<(Vec<f64>, Vec<f64>)> {
    if x.len() != y.len() || columns == 0 {
        return None;
    }
    let range = range.map(|(from, to)| (from.min(to), from.max(to)));
    if !x.ascends() {
        return Some(swept_points(x, y, range, columns));
    }
    let (x0, x1) = match range {
        Some(range) => range,
        None => x.ends()?,
    };
    if let Some(tile) = y.tile_over(x, x0, x1, columns) {
        return Some(tile_points(tile, x0, x1));
    }
    let first = x.partition_point(|value| value < x0);
    let end = x.partition_point(|value| value <= x1);
    let row = |row: usize| x.sample(row).zip(y.sample(row));
    let before = first.checked_sub(1).and_then(row);
    let after = (end < x.len()).then(|| row(end)).flatten();
    let tile = if end.saturating_sub(first) <= 2 * columns {
        crate::waveform::ColumnTile::Samples {
            x: x.samples(first..end).collect(),
            y: y.samples(first..end).collect(),
            before,
            after,
        }
    } else {
        let mut min = vec![f64::NAN; columns];
        let mut max = vec![f64::NAN; columns];
        let mut touched = vec![false; columns];
        let scale = columns as f64 / (x1 - x0);
        for (at, value) in x.samples(first..end).zip(y.samples(first..end)) {
            let column = (((at - x0) * scale) as usize).min(columns - 1);
            touched[column] = true;
            if !value.is_nan() {
                min[column] = if min[column].is_nan() {
                    value
                } else {
                    min[column].min(value)
                };
                max[column] = if max[column].is_nan() {
                    value
                } else {
                    max[column].max(value)
                };
            }
        }
        crate::waveform::ColumnTile::Envelope { min, max, touched }
    };
    Some(tile_points(tile, x0, x1))
}

/// The points a figure draws of a sweep whose axis does not rise throughout: every row inside
/// `range` in the order it was swept, with the row before and after each stretch, so the line
/// reaches the figure's edge; then, where there are more of them than two to a column, the rows
/// each column shows of every pass through it.
#[cfg(feature = "engine-evidence")]
fn swept_points(
    x: &crate::waveform::WaveformValues,
    y: &crate::waveform::WaveformValues,
    range: Option<(f64, f64)>,
    columns: usize,
) -> (Vec<f64>, Vec<f64>) {
    let side = |at: f64| match range {
        Some((x0, _)) if at < x0 => -1_i8,
        Some((_, x1)) if at > x1 => 1,
        _ => 0,
    };
    let mut rows = Vec::new();
    let mut before: Option<i8> = None;
    let mut passed_over = None;
    let placed = x
        .samples(..)
        .zip(y.samples(..))
        .filter(|(at, _)| !at.is_nan());
    for row in placed {
        let here = side(row.0);
        let crossed = before.is_some_and(|before| before != here);
        if crossed {
            rows.extend(passed_over.take());
        }
        if here == 0 || crossed {
            rows.push(row);
            passed_over = None;
        } else {
            passed_over = Some(row);
        }
        before = Some(here);
    }
    if rows.len() <= 2 * columns {
        return rows.into_iter().unzip();
    }
    let (x0, x1) = range.unwrap_or_else(|| {
        rows.iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), row| {
                (low.min(row.0), high.max(row.0))
            })
    });
    crate::waveform::column_extremes(&rows, x0, x1, columns)
        .into_iter()
        .map(|kept| rows[kept])
        .unzip()
}

/// A retained run a document reads, named without its samples or its list
/// of signals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSource {
    /// How the run was named when the document was bound to it, so the
    /// document can say which run it misses once the run is gone.
    #[serde(deserialize_with = "deserialize_label_string")]
    run_label: String,
    analyses: SourceAnalyses,
}

/// The analyses a document reads of a run, in the run's order, each found by
/// its identity without a walk of the others: every pane and every trace of a
/// view names one, and a stepped run has thousands.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
struct SourceAnalyses {
    list: Vec<RunSourceAnalysis>,
    /// Where each stands in the list, once one was asked for.
    #[serde(skip)]
    places: OnceLock<HashMap<AnalysisInstanceId, usize>>,
}

impl SourceAnalyses {
    const fn new(list: Vec<RunSourceAnalysis>) -> Self {
        Self {
            list,
            places: OnceLock::new(),
        }
    }

    fn get(&self, id: AnalysisInstanceId) -> Option<&RunSourceAnalysis> {
        let places = self.places.get_or_init(|| {
            let places = self.list.iter().enumerate();
            places.map(|(at, analysis)| (analysis.id, at)).collect()
        });
        places.get(&id).map(|&at| &self.list[at])
    }

    fn push(&mut self, analysis: RunSourceAnalysis) {
        if let Some(places) = self.places.get_mut() {
            places.insert(analysis.id, self.list.len());
        }
        self.list.push(analysis);
    }

    #[cfg(feature = "engine-evidence")]
    fn retain(&mut self, kept: impl FnMut(&RunSourceAnalysis) -> bool) {
        self.list.retain(kept);
        self.places = OnceLock::new();
    }
}

impl PartialEq for SourceAnalyses {
    fn eq(&self, other: &Self) -> bool {
        self.list == other.list
    }
}

impl RunSource {
    /// The run's name when the document was bound to it.
    #[must_use]
    pub fn run_label(&self) -> &str {
        &self.run_label
    }

    /// Leaves the other analyses out.
    #[cfg(feature = "engine-evidence")]
    pub(super) fn keep_analyses(&mut self, kept: &HashSet<AnalysisInstanceId>) {
        self.analyses.retain(|analysis| kept.contains(&analysis.id));
    }

    #[must_use]
    pub fn analyses(&self) -> &[RunSourceAnalysis] {
        &self.analyses.list
    }

    #[must_use]
    pub fn analysis(&self, id: AnalysisInstanceId) -> Option<&RunSourceAnalysis> {
        self.analyses.get(id)
    }

    pub(super) fn validate(&self) -> Result<(), VisualizationError> {
        validate_label("run-source.run-label", &self.run_label)?;
        let list = self.analyses();
        if list.is_empty() {
            return Err(VisualizationError::InvalidValue {
                field: "run-source.analyses",
                message: "a run reference reads at least one of its run's analyses".to_owned(),
            });
        }
        let mut analyses = HashSet::with_capacity(list.len());
        for analysis in list {
            if !analyses.insert(analysis.id) {
                return Err(VisualizationError::InvalidValue {
                    field: "run-source.analyses",
                    message: format!("analysis {} is listed twice", analysis.id),
                });
            }
        }
        Ok(())
    }

    /// Add one analysis this run source does not read yet; reading it again
    /// is accepted only when it lists the same signals.
    pub(super) fn merge(&mut self, projection: Self) -> Result<(), VisualizationError> {
        for analysis in projection.analyses.list {
            match self.analysis(analysis.id) {
                Some(existing) if *existing == analysis => {}
                Some(_) => {
                    return Err(VisualizationError::InvalidValue {
                        field: "visualization-document.datasets",
                        message: "a run already in this document cannot be changed in place"
                            .to_owned(),
                    });
                }
                None => self.analyses.push(analysis),
            }
        }
        self.validate()
    }

    /// Whether a trace's exact predicates name one series: an analysis this
    /// reference reads, a signal by name and a component. Whether the run
    /// holds that signal is the run's to say when the trace is drawn.
    pub(crate) fn require_one_series(
        &self,
        predicates: &[QueryCoordinate],
    ) -> Result<(), VisualizationError> {
        let mut analysis = None::<&str>;
        let mut name = None::<&str>;
        let mut component = None::<&str>;
        for predicate in predicates {
            match (predicate.column.as_str(), &predicate.value) {
                (ANALYSIS_ID_COLUMN, TypedValue::Text(value)) => analysis = Some(value),
                (TRACE_NAME_COLUMN, TypedValue::Text(value)) => name = Some(value),
                (COMPONENT_COLUMN, TypedValue::Text(value)) => component = Some(value),
                (column, _) => {
                    return Err(VisualizationError::InvalidValue {
                        field: "trace.row-predicates",
                        message: format!(
                            "a run reference selects whole signals by analysis, name and component; a predicate on '{column}' needs the samples"
                        ),
                    });
                }
            }
        }
        let refused = |message: &str| VisualizationError::InvalidValue {
            field: "trace.row-predicates",
            message: message.to_owned(),
        };
        analysis
            .and_then(|spelled| {
                let analysis = self.analysis(spelled.parse().ok()?)?;
                (analysis.id.to_string() == spelled).then_some(analysis)
            })
            .ok_or_else(|| {
                refused("a trace on a run names an analysis of that run the document reads")
            })?;
        let name = name.ok_or_else(|| refused("a trace on a run names the signal it draws"))?;
        validate_signal_name(name)?;
        let known = [
            SignalComponent::Display,
            SignalComponent::Real,
            SignalComponent::Imag,
        ]
        .into_iter()
        .any(|each| component == Some(each.key()));
        if known {
            Ok(())
        } else {
            Err(refused(
                "a trace on a run draws its signal's display, real or imaginary part",
            ))
        }
    }
}

impl SourceDataset {
    /// A dataset that references analyses of a retained run: the run is named
    /// by identity and content digest, and its samples stay in the run.
    pub fn run_reference(
        binding: DatasetBinding,
        run_label: impl Into<String>,
        analyses: Vec<RunSourceAnalysis>,
    ) -> Result<Self, VisualizationError> {
        let dataset = Self {
            binding,
            columns: run_source_columns(),
            rows: Vec::new(),
            run: Some(RunSource {
                run_label: run_label.into(),
                analyses: SourceAnalyses::new(analyses),
            }),
        };
        dataset.validate()?;
        Ok(dataset)
    }

    /// The run this dataset references, when its samples stay in the run.
    #[must_use]
    pub const fn run_source(&self) -> Option<&RunSource> {
        self.run.as_ref()
    }
}

/// A signal name a trace names: what the run calls it, one line of
/// at most [`MAX_VISUALIZATION_LABEL_BYTES`] bytes, so it can be a label too.
pub(super) fn validate_signal_name(name: &str) -> Result<(), VisualizationError> {
    if name.is_empty()
        || name.len() > MAX_VISUALIZATION_LABEL_BYTES
        || name.chars().any(char::is_control)
    {
        return Err(VisualizationError::InvalidValue {
            field: "run-source.signal.name",
            message: format!(
                "a signal name holds 1 to {MAX_VISUALIZATION_LABEL_BYTES} bytes and no control characters"
            ),
        });
    }
    Ok(())
}

/// The exact predicates that name the `component` of the signal `name` of
/// `analysis`, on a run reference.
pub(super) fn run_signal_predicates(
    analysis: AnalysisInstanceId,
    name: &str,
    component: SignalComponent,
) -> Vec<QueryCoordinate> {
    run_signal_predicates_of(&analysis.to_string(), name, component)
}

/// Whether `predicates` are [`run_signal_predicates_of`] `analysis`, `name`
/// and `component`, read without making them.
pub(super) fn are_run_signal_predicates(
    predicates: &[QueryCoordinate],
    analysis: &str,
    name: &str,
    component: SignalComponent,
) -> bool {
    let text = |coordinate: &QueryCoordinate, column: &str, value: &str| {
        coordinate.column == column
            && matches!(&coordinate.value, TypedValue::Text(text) if text == value)
    };
    matches!(predicates, [named, part, of]
        if text(named, TRACE_NAME_COLUMN, name)
            && text(part, COMPONENT_COLUMN, component.key())
            && text(of, ANALYSIS_ID_COLUMN, analysis))
}

/// [`run_signal_predicates`] with the analysis already spelled out.
pub(super) fn run_signal_predicates_of(
    analysis: &str,
    name: &str,
    component: SignalComponent,
) -> Vec<QueryCoordinate> {
    vec![
        QueryCoordinate {
            column: TRACE_NAME_COLUMN.to_owned(),
            value: TypedValue::Text(name.to_owned()),
        },
        QueryCoordinate {
            column: COMPONENT_COLUMN.to_owned(),
            value: TypedValue::Text(component.key().to_owned()),
        },
        QueryCoordinate {
            column: ANALYSIS_ID_COLUMN.to_owned(),
            value: TypedValue::Text(analysis.to_owned()),
        },
    ]
}
