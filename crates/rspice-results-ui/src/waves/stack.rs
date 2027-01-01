//! Waveform stack layout and local viewer interaction over host-qualified sources.
use super::{
    CursorDomain, ReadoutPolicy, SHARED_X_SLOT, StripCurves, StripModel, StripTrace, UnitPane,
    anchor_key, cursor_interpolation,
    cursor_values::marker_x,
    dock::{marker_color, marker_label},
    extent::{self, FamilyEnvelopePlan},
    header::{self as pane_header, WAVE_PANE_HEADER_HEIGHT, elide},
    navigation::{self, WAVE_SHARED_X_HEIGHT},
    no_level,
    pane::{self as pane_view, ResolvedExpr, pane_auto_y},
    trace_key,
};
use crate::{
    derived::{DerivedSeries, Extremes, FRAME_EXTENTS, StoredExtent},
    presentation::well_hint,
    selection::SelectedResultTrace,
    session::{ExprEditor, ResultViewerState, XyStrip},
};
use egui::Ui;
use rspice_results::result_presentation::{
    AnalysisPresentationKey, ExprTrace, ResultViewer, WavePanePresentationKey,
};
use rspice_ui_kit::arranged::Noted as _;
use rspice_ui_kit::{
    plot::{self, CursorId, CursorPair, XScale, sample::sample_at_with_shape},
    tokens::Tokens,
};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;
use std::sync::Arc;

/// Display preferences captured for one stack frame.
#[derive(Clone, Copy)]
pub struct StackOptions {
    /// Whether the stack is the Results sheet, with each strip's header row
    /// and the controls that arrange panes. Without it the stack is the
    /// dock's Plot page: each strip is its panes alone.
    pub pane_chrome: bool,
    /// The one analysis the stack shows, fitted to its height: the dock's
    /// Plot page. Its panes share the height down to the least a pane reads
    /// at, and the ones that do not fit are counted on a line above the
    /// ruler that opens Results. Digital lanes scroll within their own band. `None` is
    /// the Results sheet: every analysis, stacked, scrolling once the
    /// strips outgrow it.
    pub fitted: Option<AnalysisPresentationKey>,
    pub readout: ReadoutPolicy,
    pub quantity: QuantityPresentationPolicy,
    /// Stroke of the active run's traces, in points.
    pub trace_width: f32,
}

/// Source qualification, expression evaluation and persistent transactions stay
/// with the host. Calls occur in painting order, so later panes observe edits
/// made by earlier panes without copying or replacing the viewer session.
pub trait StackHost {
    fn session(&self) -> &ResultViewerState;
    fn session_mut(&mut self) -> &mut ResultViewerState;
    fn expression_is_complex(&self, analysis: AnalysisPresentationKey, text: &str) -> bool;
    /// Whether the expression is still being evaluated off the frame with no
    /// curve drawn yet, so its pane and strip name it as pending rather than
    /// leaving it out or showing a swatch for a curve that is not there.
    fn expression_pending(&self, _analysis: AnalysisPresentationKey, _text: &str) -> bool {
        false
    }
    /// Why the expression draws nothing, when its last evaluation failed:
    /// the evaluator's own message, which its legend entry gives on hover.
    fn expression_failure(
        &self,
        _analysis: AnalysisPresentationKey,
        _text: &str,
    ) -> Option<String> {
        None
    }
    fn edit_expression(&mut self, ui: &mut Ui, model: &StripModel);
    fn resolve_expressions(&mut self, model: &StripModel, tokens: &Tokens) -> Vec<ResolvedExpr>;
    fn forget_expression(&mut self, analysis: AnalysisPresentationKey, text: String);
    /// A trace's name as the strip's legend shows it.
    fn shown_name<'n>(&self, name: &'n str) -> std::borrow::Cow<'n, str> {
        super::as_returned(name)
    }
    /// Add an expression to the strip, as a conversion from an expression's
    /// own menu asks.
    fn add_expression(&mut self, _model: &StripModel, _text: String) {}
    fn specification_limits(
        &self,
        model: &StripModel,
        pane: &UnitPane,
        tokens: &Tokens,
    ) -> Vec<plot::LimitLine>;
    /// What the comparison that last answered marks on `pane`, whose
    /// expressions are `expressions`. A host that compares nothing marks
    /// nothing.
    fn comparison_marks(
        &mut self,
        _model: &StripModel,
        _pane: &UnitPane,
        _expressions: &[ResolvedExpr],
        _tokens: &Tokens,
    ) -> pane_view::ComparisonMarks {
        pane_view::ComparisonMarks::default()
    }
    /// What a loop's stability margins mark on `pane`. A host that measures
    /// no margins of a curve the pane draws marks nothing.
    fn margin_marks(
        &mut self,
        _model: &StripModel,
        _pane: &UnitPane,
        _tokens: &Tokens,
    ) -> crate::bode::margins::MarginMarks {
        crate::bode::margins::MarginMarks::default()
    }
    fn pane_header(
        &mut self,
        ui: &mut Ui,
        model: &StripModel,
        pane: &UnitPane,
        input: pane_header::PaneHeader,
    ) -> pane_header::UnitPaneHeaderResponse;
    fn family_envelopes(&mut self, model: &StripModel, pane: &UnitPane) -> Arc<FamilyEnvelopePlan>;
    fn place_marker(&mut self, model: &StripModel, trace: &StripTrace, x: f64);
    fn note_sample_reads(&mut self, overview: usize, extrema: usize);
    /// Draw the rows of the menu a right click on the box that reads the
    /// cursors opens, and carry out what the reader picks.
    fn cursor_menu(&mut self, _ui: &mut Ui) {}
    /// Say why an arrangement of the strips the reader asked for cannot be
    /// made: a fifth unit on a strip, say.
    fn refuse(&mut self, _reason: String) {}
    /// The line under "Nothing plotted" on a strip whose signals are all off
    /// the plot: where the reader plots one.
    fn nothing_plotted_hint(&self) -> &'static str {
        NOTHING_PLOTTED_HINT
    }
    /// Whether the host keeps notes on `model`'s plots, which the plot's
    /// menu then offers to add.
    fn offers_notes(&self, _model: &StripModel) -> bool {
        false
    }
    /// Keep what the reader did to a note on `model`'s plot.
    fn edit_note(&mut self, _model: &StripModel, _edit: super::notes::NoteEdit) {}
    /// Hand `trace` to the waveform calculator, as the plot's menu asks.
    fn send_to_calculator(&mut self, _model: &StripModel, _trace: &StripTrace) {}
    /// Open Results on `model`'s analysis: what a fitted stack's line of
    /// panes it had no room for asks.
    fn open_in_results(&mut self, _model: &StripModel) {}
    /// Evaluate `text` as the abscissa a pane is drawn against, once per
    /// member of the strip. A host without a calculator has none to offer.
    fn resolve_abscissa_expression(
        &mut self,
        _model: &StripModel,
        text: &str,
    ) -> Result<super::xy::ResolvedAbscissa, String> {
        Err(format!("{text} cannot be evaluated here"))
    }
    /// Height of the logic and bus lanes this strip shows above its panes;
    /// zero when it shows none.
    fn event_lane_height(&self, _model: &StripModel) -> f32 {
        0.0
    }
    /// Draw the strip's logic and bus lanes ([`super::logic::show_lanes`])
    /// on the panes' own time axis.
    fn show_event_lanes(&mut self, _ui: &mut Ui, _model: &StripModel, _frame: EventLaneFrame) {}
    /// Height of the event-marker strip above this strip's lanes and panes;
    /// zero when the run has no marker, so the strip takes no room.
    fn event_marker_height(&self, _model: &StripModel) -> f32 {
        0.0
    }
    /// Draw the strip's HDL records and assertion violations
    /// ([`super::logic::show_marker_strip`]) on the panes' time axis.
    fn show_event_markers(&mut self, _ui: &mut Ui, _model: &StripModel, _frame: EventLaneFrame) {}
    /// The real event lanes (`E()`) placed in `pane`, as step traces
    /// ([`super::logic::real_step_trace`]) that share its unit axis.
    ///
    /// `view` is the strip's visible time window, which a stored run's lanes are read over.
    fn real_step_traces(
        &mut self,
        _model: &StripModel,
        _pane: &UnitPane,
        _tokens: &Tokens,
        _view: (f64, f64),
    ) -> Vec<ResolvedExpr> {
        Vec::new()
    }
}

/// The time axis an event-lane host draws its lanes on, aligned with the
/// strip's panes to the pixel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EventLaneFrame {
    /// Scale for every logic row and expanded bus member.
    pub row_scale: f32,
    pub x_range: (f64, f64),
    pub left_margin: f32,
    /// The gutter's name column; its value column is the rest of the margin.
    pub name_width: f32,
    pub right_margin: f32,
}

/// The shares of the strip the name column keeps between until the reader
/// drags it: it fits the longest name, but never takes more than a quarter
/// of the strip from the time axis, nor less than a twelfth.
const LANE_NAME_SHARE: (f32, f32) = (1.0 / 12.0, 0.25);
const LANE_NAME_MIN: f32 = 28.0;
const LANE_NAME_MAX: f32 = 420.0;
/// The value column's floor: the panes' Y tick labels sit in it too.
const LANE_VALUE_MIN: f32 = 44.0;

/// A name column width the reader dragged to, kept to what the strip can
/// give it.
pub fn clamp_name_width(width: f32) -> f32 {
    width.clamp(LANE_NAME_MIN, LANE_NAME_MAX)
}

/// A strip's left gutter, as EZwave and Verdi lay it out: a name column the
/// reader sizes, then a value column wide enough for any value the lanes can
/// read out, then the time axis. The panes' plot area starts where the lanes'
/// time axis does, so a strip with lanes is aligned to the pixel. A strip
/// without lanes keeps the plain Y-axis margin and no name column.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gutter {
    pub name: f32,
    /// What an axis standing outside the first axis' labels takes beyond
    /// the first axis' own column: as wide on every strip of the analysis
    /// as on the strip that needs most, so every plot starts on one rule.
    pub axes: f32,
    pub value: f32,
    /// What the axes standing right of the plot take, on the same terms.
    pub right: f32,
    /// How many of a strip's added axes have room beside its plot, in the
    /// order they take it, and how many have been measured: those between
    /// wait in the strip's trace list for room.
    pub kept: usize,
    pub measured: usize,
}

impl Gutter {
    /// A gutter of `name` and `value` columns with no added axis.
    pub fn plain(name: f32, value: f32) -> Self {
        Self {
            name,
            axes: 0.0,
            value,
            right: 0.0,
            kept: 0,
            measured: 0,
        }
    }

    pub fn width(self) -> f32 {
        self.name + self.axes + self.value
    }

    /// What every plot of the strip keeps right of its area: the axes
    /// standing there, the same on every strip of the stack so the plots
    /// share one X, and nothing when none does. The X axis' last label is
    /// held inside the plot rather than given a gutter of its own.
    pub fn right_margin(self) -> f32 {
        self.right
    }
}

fn strip_gutter(ui: &Ui, host: &impl StackHost, model: &StripModel) -> Gutter {
    let (name, value) = gutter_columns(ui, host, model);
    let room = super::axes::remembered_room(ui.ctx(), model.analysis_key);
    // Every strip of the analysis keeps the room the widest labels among
    // them need, so a strip whose labels run long ("+20.769066 mW") starts
    // its plot on the same rule as the others, and the cursors and the
    // time axis under them line up.
    let value = value.max(room.label_margin - name);
    let fit = super::axes::fit_axes(ui.available_width(), (name, value), room);
    Gutter {
        name,
        axes: fit.left,
        value,
        right: fit.right,
        kept: fit.kept,
        measured: fit.measured,
    }
}

/// The name and value columns of a strip's left gutter.
fn gutter_columns(ui: &Ui, host: &impl StackHost, model: &StripModel) -> (f32, f32) {
    let axis = wave_left_margin(host.session());
    if host.event_lane_height(model) <= 0.0 {
        return (0.0, axis);
    }
    let specs =
        super::lanes::lane_specs(model, host.session().event_lanes.get(&model.analysis_key));
    let advance = ui
        .painter()
        .layout_no_wrap(
            "0".to_owned(),
            rspice_ui_kit::theme::mono(
                rspice_ui_kit::tokens::FS_1,
                rspice_ui_kit::theme::FontWeight::Regular,
            ),
            egui::Color32::WHITE,
        )
        .size()
        .x;
    let chars = super::lanes::value_column_chars(&specs).min(16);
    let fit = || {
        let strip = ui.available_width();
        super::logic::name_column_fit(ui, &specs).clamp(
            strip * LANE_NAME_SHARE.0,
            (strip * LANE_NAME_SHARE.1).max(strip * LANE_NAME_SHARE.0),
        )
    };
    (
        clamp_name_width(host.session().lane_name_width.unwrap_or_else(fit)),
        (chars as f32).mul_add(advance, 8.0).max(LANE_VALUE_MIN),
    )
}

// The left gutter every plot keeps carries the Y ticks and the X ruler's
// caption.
const WAVE_SHARED_LEFT_MARGIN: f32 = plot::PLOT_GUTTER;

/// The mockup's per-sheet left gutter: the noise sheet's nV/√Hz tick
/// labels need 88 px where the shared 64 px gutter suffices elsewhere.
fn wave_left_margin(results: &ResultViewerState) -> f32 {
    match results.viewer {
        ResultViewer::NoiseContrib => 88.0,
        _ => WAVE_SHARED_LEFT_MARGIN,
    }
}
const WAVE_MIN_PLOT_HEIGHT: f32 = 24.0;
/// The least height a strip's plot is given: room for two clear labels on
/// its axis wherever its ladder falls, so a strip is never a blank well or
/// a scale of one value.
const LEAST_PLOT_HEIGHT: f32 = 40.0;

/// Between two strips: a hairline in border ink on top of the next strip's
/// header. The ruler ends just under its overview track, so the track plainly
/// ends its own strip and the next header plainly starts a new one; a band of
/// canvas between them read as a gap in the sheet, not as a seam.
const STRIP_DIVIDER: f32 = 1.0;
/// What an analysis' block takes beside its strips: its header and the
/// shared X axis under them.
const STRIP_BLOCK_CHROME: f32 = 76.0;
/// The least height a strip of an analysis' block is given before the
/// stack scrolls rather than squeeze it further: its legend row and the
/// least plot.
const STRIP_MIN_HEIGHT: f32 = WAVE_PANE_HEADER_HEIGHT + LEAST_PLOT_HEIGHT;
/// The least height of an analysis' block, or of a strip drawn against a
/// signal.
const BLOCK_MIN_HEIGHT: f32 = 140.0;

/// The extremes a pane's traces draw: in the X `window`, or over the whole
/// record when there is none. Each trace's block extremes are built once per
/// data version, and a window reads them in time logarithmic in its length,
/// so a pan or a zoom never rescans the samples.
///
/// The fit is per pane because each pane carries its own unit: fitting
/// volts and amps to one range would flatten whichever is smaller.
pub fn pane_trace_extremes(
    derived: &mut DerivedSeries,
    model: &StripModel,
    indices: &[usize],
    window: Option<(f64, f64)>,
    mut note_samples: impl FnMut(usize),
) -> Extremes {
    // A window that holds every sample the strip's visible traces hold, as an
    // unzoomed strip's does, measures what the whole record measures: each
    // such trace answers from its whole-record extent, read once a data
    // version, rather than measuring the same samples again as a window.
    let whole_record = window.is_some_and(|(x0, x1)| {
        model
            .x_bounds
            .is_some_and(|(low, high)| x0.min(x1) <= low && x0.max(x1) >= high)
    });
    derived.keep_measured_extents();
    // A pane of the same strip revision and traces, over the same window,
    // draws what it drew: the frame reads its answer rather than every trace
    // again.
    let pane = pane_of(model, indices);
    if let Some(extremes) = derived.pane_extremes(pane, window) {
        derived.measure_asked_extents();
        return extremes;
    }
    super::extent::note_pane_summary();
    let mut extremes = Extremes::default();
    // A trace whose measurement is on its way has not said all it will: the
    // answer stands only until measurements arrive. One whose read is on its
    // way keeps the answer from being kept at all.
    let mut measuring = false;
    let mut reading = false;
    let mut here = FRAME_EXTENTS;
    for trace in indices.iter().filter_map(|index| model.traces.get(*index)) {
        let window = if whole_record && trace.visible {
            None
        } else {
            window
        };
        match trace_extremes(
            derived,
            model,
            trace,
            (window, &mut here),
            &mut note_samples,
        ) {
            TraceExtremes::Measured(drawn) => extremes.absorb(drawn),
            TraceExtremes::Measuring(drawn) => {
                extremes.absorb(drawn);
                measuring = true;
            }
            TraceExtremes::Reading => reading = true,
        }
    }
    derived.measure_asked_extents();
    if !reading {
        derived.keep_pane_extremes(pane, window, (extremes, measuring));
    }
    extremes
}

/// Which pane of `model` the answers for its traces `indices` are kept for.
fn pane_of(model: &StripModel, indices: &[usize]) -> crate::derived::PaneOf {
    crate::derived::PaneOf {
        strip: super::stable_hash(&model.analysis_key),
        revision: model.revision(),
        traces: super::indices_digest(indices.iter().copied()),
    }
}

/// What a trace draws, as a frame has it.
enum TraceExtremes {
    Measured(Extremes),
    /// Being measured away from the frame: what is known of it meanwhile.
    Measuring(Extremes),
    /// Its samples are being read away from the frame.
    Reading,
}

/// What `trace` draws in the X `window`, or over its whole record when there
/// is none. `here` is what is left of the traces this frame measures itself.
fn trace_extremes(
    derived: &mut DerivedSeries,
    model: &StripModel,
    trace: &StripTrace,
    (window, here): (Option<(f64, f64)>, &mut usize),
    note_samples: impl FnMut(usize),
) -> TraceExtremes {
    // A stored trace's extent comes from its tiles, never its whole column;
    // past the frame's share, from tiles read away from it.
    if trace.y.is_stored() {
        let drawn = |extent: rspice_results::waveform::ValueExtent| Extremes {
            min: extent.min,
            max: extent.max,
            min_positive: extent.min_positive,
        };
        let key = trace_key(model, trace).value();
        match derived.stored_extent(key, window, (&trace.x, &trace.y), here) {
            StoredExtent::Measured(Some(extent)) => return TraceExtremes::Measured(drawn(extent)),
            // One not measured at all yet arrives on a later frame; reading it
            // whole meanwhile reads what the measurement does.
            StoredExtent::Measuring(extent) => {
                return TraceExtremes::Measuring(extent.map_or_else(Extremes::default, drawn));
            }
            StoredExtent::Measured(None) => {}
        }
    }
    // Held in memory, or held once its read has arrived.
    let Some((x, y)) = trace.held() else {
        return TraceExtremes::Reading;
    };
    let index = derived.extrema_or(trace_key(model, trace).value(), &y, note_samples);
    TraceExtremes::Measured(match window {
        Some(window) => index.window(&x, &y, &trace.shape, window),
        None => index.whole(),
    })
}

/// How the traces `indices` of `model` stand among one another in a plot,
/// with the signals of the strip's analysis that `session` holds selected
/// over the others. Worked out once for the strip's revision and the
/// selection.
fn pane_standing(
    session: &mut ResultViewerState,
    model: &StripModel,
    indices: &[usize],
) -> super::standing::Standing {
    let ResultViewerState {
        derived,
        selected_trace,
        also_selected_traces,
        ..
    } = session;
    let selected: Vec<&str> = selected_trace
        .iter()
        .chain(also_selected_traces.iter())
        .filter(|selected| selected.analysis_key() == model.analysis_key)
        .map(SelectedResultTrace::source_name)
        .collect();
    let of = super::stable_hash(&selected);
    let pane = pane_of(model, indices);
    if let Some(standing) = derived.pane_standing(pane, of) {
        return standing;
    }
    let (mut measuring, mut reading) = (false, false);
    let mut here = FRAME_EXTENTS;
    let spans = indices
        .iter()
        .map(|index| {
            let trace = model.traces.get(*index)?;
            match trace_extremes(derived, model, trace, (None, &mut here), |_| {}) {
                TraceExtremes::Measured(drawn) => drawn.range(),
                TraceExtremes::Measuring(drawn) => {
                    measuring = true;
                    drawn.range()
                }
                TraceExtremes::Reading => {
                    reading = true;
                    None
                }
            }
        })
        .collect();
    derived.measure_asked_extents();
    let standing = super::standing::Standing::new(model, indices, spans, &selected);
    if !reading {
        derived.keep_pane_standing(pane, (of, measuring), standing.clone());
    }
    standing
}

/// The extremes an expression draws in the X `window`, or over its whole
/// series when there is none.
pub(super) fn expression_extremes(
    derived: &mut DerivedSeries,
    expression: &ResolvedExpr,
    window: Option<(f64, f64)>,
) -> Extremes {
    let Some((x, y)) = super::held_pair(&expression.x, &expression.y) else {
        return Extremes::default();
    };
    let index = derived.extrema_or(expression.cache_key.value(), &y, |_| {});
    match window {
        Some(window) => index.window(&x, &y, &expression.shape, window),
        None => index.whole(),
    }
}

/// The whole-series extremes of the expressions a pane draws.
fn expressions_range(exprs: &[ResolvedExpr]) -> Option<(f64, f64)> {
    exprs
        .iter()
        .filter_map(|expression| expression.y_extremes)
        .reduce(|(lo, hi), (a, b)| (lo.min(a), hi.max(b)))
}

/// A linear fit's span on `model`'s strip, padded as a printed page pads it.
fn padded(model: &StripModel) -> impl Fn((f64, f64)) -> (f64, f64) + use<> {
    let over_frequency = model.x_unit == "Hz";
    move |range| plot::strip_fit(over_frequency, range)
}

/// Y range of one pane's traces over the whole record, padded by
/// [`plot::FIT_HEADROOM`].
pub fn pane_y_range(
    derived: &mut DerivedSeries,
    model: &StripModel,
    indices: &[usize],
    note_samples: impl FnMut(usize),
) -> Option<(f64, f64)> {
    pane_trace_extremes(derived, model, indices, None, note_samples)
        .range()
        .map(padded(model))
}

/// What one pane's automatic Y fit is taken over.
pub struct PaneFit<'a> {
    /// The pane's traces, as indices into the strip model's.
    pub traces: &'a [usize],
    /// The expressions the pane draws.
    pub expressions: &'a [ResolvedExpr],
    /// The specification limits the pane draws, which must stay on it.
    pub limits: &'a [plot::LimitLine],
    /// The X window the pane shows.
    pub window: (f64, f64),
    /// Whether the axis is logarithmic, which fits the positive values.
    pub log: bool,
}

/// The Y interval a pane shows when the reader has not pinned one: what its
/// curves draw in the X window it shows, as ViVA and EZwave refit a strip on
/// an X zoom, padded by the same rule a whole-record fit is.
///
/// A window that holds none of the pane's values, past the end of its data,
/// fits the whole record instead, so panning there leaves the pane its axis.
pub fn pane_fit(
    derived: &mut DerivedSeries,
    model: &StripModel,
    fit: &PaneFit<'_>,
    mut note_samples: impl FnMut(usize),
) -> Option<(f64, f64)> {
    let mut measure = |window: Option<(f64, f64)>| {
        let mut all = pane_trace_extremes(derived, model, fit.traces, window, &mut note_samples);
        for expression in fit.expressions {
            all.absorb(expression_extremes(derived, expression, window));
        }
        all
    };
    let mut all = measure(Some(fit.window));
    if all.range().is_none() {
        all = measure(None);
    }
    if fit.log {
        pane_view::pane_auto_log_y(all.positive_range(), fit.limits)
    } else {
        // An expression takes the headroom a trace takes: one that sets an
        // edge of the axis is drawn inside the plot, never on its frame.
        pane_auto_y(all.range().map(padded(model)), None, fit.limits)
    }
}

pub fn model_is_visible(
    model: &StripModel,
    models: &[StripModel],
    results: &ResultViewerState,
) -> bool {
    match results.maximized_strip {
        Some(maximized) if models.iter().any(|item| item.analysis_key == maximized) => {
            model.analysis_key == maximized
        }
        _ => !results.hidden_strips.contains(&model.analysis_key),
    }
}

/// A strip of the sheet: the analysis it is of and, for one that plots a pane of it against a
/// signal, its place among the session's.
pub(super) type StripRow<'m> = (&'m StripModel, Option<usize>);

/// The strips of the analyses `shown`, top to bottom: each one's own, then those drawn against a
/// signal.
pub(super) fn strips_of<'m>(
    shown: &[&'m StripModel],
    session: &ResultViewerState,
) -> Vec<StripRow<'m>> {
    let against = |model: &StripModel| {
        let key = model.analysis_key;
        let strips = session.xy_strips.iter().enumerate();
        strips
            .filter(move |(_, strip)| strip.analysis == key)
            .map(|(index, _)| Some(index))
    };
    shown
        .iter()
        .flat_map(|model| {
            std::iter::once(None)
                .chain(against(model))
                .map(|xy| (*model, xy))
        })
        .collect()
}

/// `rows`, or the one that stands maximized. A strip drawn against a signal
/// that stands maximized stands alone: its analysis' strip is maximized with
/// it, and gives it the sheet. An analysis' strip that stands maximized
/// stands alone too: the strips that plot its panes against a signal step
/// aside with the rest.
pub(super) fn maximized_or_all<'m>(
    rows: Vec<StripRow<'m>>,
    session: &ResultViewerState,
) -> Vec<StripRow<'m>> {
    match session.maximized_xy_strip() {
        Some(index) if rows.iter().any(|(_, xy)| *xy == Some(index)) => rows
            .into_iter()
            .filter(|(_, xy)| *xy == Some(index))
            .collect(),
        None if session.maximized_strip.is_some() => {
            rows.into_iter().filter(|(_, xy)| xy.is_none()).collect()
        }
        _ => rows,
    }
}

/// How many strips the Results sheet stands, as [`show`] lays them out: each
/// analysis' strip it shows and the strips drawn against a signal after it,
/// or the one strip drawn against a signal that stands maximized.
pub fn sheet_strip_count(models: &[StripModel], results: &ResultViewerState) -> usize {
    let shown: Vec<&StripModel> = models
        .iter()
        .filter(|model| model_is_visible(model, models, results))
        .collect();
    let alone = results
        .maximized_xy_strip()
        .and_then(|index| results.xy_strips.get(index))
        .is_some_and(|strip| {
            shown
                .iter()
                .any(|model| model.analysis_key == strip.analysis)
        });
    if alone {
        return 1;
    }
    shown
        .iter()
        .map(|model| {
            1 + results
                .xy_strips
                .iter()
                .filter(|strip| strip.analysis == model.analysis_key)
                .count()
        })
        .sum()
}

/// What draws the strips a tool acts on, which decides whether a strip is
/// there to act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StripSurface {
    /// The Results sheet: it draws the strips it does not hide, or the one
    /// it maximizes.
    Sheet,
    /// A stack fitted to one analysis, as the dock's Plot page: it draws
    /// that analysis' strip, none while it has nothing to draw, whatever the
    /// sheet hides or maximizes, and no strip drawn against a signal.
    Fitted(Option<AnalysisPresentationKey>),
}

impl StripSurface {
    /// Whether this surface draws `model`'s strip, one of `models`.
    pub fn draws(
        self,
        model: &StripModel,
        models: &[StripModel],
        results: &ResultViewerState,
    ) -> bool {
        match self {
            Self::Sheet => model_is_visible(model, models, results),
            Self::Fitted(drawn) => drawn == Some(model.analysis_key),
        }
    }
}

/// The active pane, while `surface` draws its strip: its strip model, its
/// place among the strip's panes and the pane.
pub fn active_pane<'a>(
    models: &'a [StripModel],
    results: &ResultViewerState,
    surface: StripSurface,
) -> Option<(&'a StripModel, usize, UnitPane<'a>)> {
    let active = results.active_wave_pane.as_ref()?;
    let model = models
        .iter()
        .find(|model| model.analysis_key == active.analysis)
        .filter(|model| surface.draws(model, models, results))?;
    model
        .unit_panes()
        .into_iter()
        .enumerate()
        .find(|(_, pane)| pane.unit == active.unit)
        .map(|(ordinal, pane)| (model, ordinal, pane))
}

/// What a control that acts on one strip calls it: its curve, its two
/// curves, or its first curve and how many more it draws, as the legend's
/// trace list counts them; its unit when it draws no signal.
pub fn pane_name(model: &StripModel, pane: &UnitPane) -> Option<String> {
    // A strip can draw a hundred thousand curves and this is read every
    // frame, so each pane's name is found once a revision of the strip.
    let names = model.pane_names.get_or_init(|| {
        model
            .unit_panes()
            .iter()
            .map(|pane| ((pane.slot, pane.unit.to_owned()), named(model, pane)))
            .collect()
    });
    names
        .iter()
        .find(|((slot, unit), _)| *slot == pane.slot && unit == pane.unit)
        .map_or_else(|| named(model, pane), |(_, name)| name.clone())
}

/// [`pane_name`], found from the pane's curves.
fn named(model: &StripModel, pane: &UnitPane) -> Option<String> {
    // Each name once, in the order its first curve comes, a name not found
    // by searching the others.
    let mut names: Vec<&str> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for trace in pane
        .all_traces()
        .filter(|index| *index < model.signal_trace_count)
        .filter_map(|index| model.traces.get(index))
    {
        if seen.insert(trace.name.as_str()) {
            names.push(&trace.name);
        }
    }
    match names.as_slice() {
        [] => Some(model.pane_axis_unit(pane.unit)).filter(|unit| !unit.is_empty() && unit != "1"),
        [one] => Some((*one).to_owned()),
        [first, second] => Some(format!("{first} and {second}")),
        [first, rest @ ..] => Some(format!("{first} +{}", rest.len())),
    }
}

fn pane_log_y_key(model: &StripModel, pane: &UnitPane) -> WavePanePresentationKey {
    WavePanePresentationKey {
        analysis: model.analysis_key,
        unit: pane.quantity_unit().to_owned(),
    }
}

pub fn pane_log_y(results: &ResultViewerState, model: &StripModel, pane: &UnitPane) -> bool {
    results.log_y_panes.contains(&pane_log_y_key(model, pane))
}

/// Whether a pane in `unit` opens on decades: a noise spectrum, a power or
/// an amplitude density, spans more decades than a linear axis can show.
/// A decibel unit is logarithmic already.
pub fn log_y_by_default(unit: &str) -> bool {
    !unit.starts_with("dB") && (unit.ends_with("/Hz") || unit.ends_with("/\u{221a}Hz"))
}

/// Open `pane` on its default scale the first time it draws something a
/// logarithmic axis can show: decades for a noise spectrum. A pane the
/// reader set, or the view restored, is settled and keeps its scale.
pub fn settle_pane_log_y(
    results: &mut ResultViewerState,
    model: &StripModel,
    pane: &UnitPane,
    available: bool,
) {
    let key = pane_log_y_key(model, pane);
    if available && !results.log_y_settled.contains(&key) {
        if log_y_by_default(&key.unit) {
            results.log_y_panes.insert(key.clone());
        }
        results.log_y_settled.insert(key);
    }
}

pub fn set_pane_log_y(
    results: &mut ResultViewerState,
    model: &StripModel,
    pane: &UnitPane,
    enabled: bool,
) {
    let key = pane_log_y_key(model, pane);
    results.log_y_settled.insert(key.clone());
    if enabled {
        results.log_y_panes.insert(key);
    } else {
        results.log_y_panes.remove(&key);
    }
}

/// The X window the reader put the analysis' strips in: one for all of
/// them, kept on [`SHARED_X_SLOT`].
pub fn shared_x_view(
    results: &ResultViewerState,
    analysis: AnalysisPresentationKey,
) -> Option<(f64, f64)> {
    results
        .analysis_plot_view_pane(ResultViewer::Waves, analysis, SHARED_X_SLOT)
        .x
}

/// Set the strip's X window, as the reader zoomed, panned or fitted it: which ends following
/// its run's newest rows.
pub fn set_shared_x_view(
    results: &mut ResultViewerState,
    analysis: AnalysisPresentationKey,
    range: Option<(f64, f64)>,
) {
    results.live_extent.follow.remove(&analysis);
    results
        .analysis_plot_view_pane_mut(ResultViewer::Waves, analysis, SHARED_X_SLOT)
        .x = range;
}

/// How a strip's height is shared out.
///
/// Its panes split what the shared X axis leaves equally, as ViVA's and
/// EZwave's strips do: no pane's quantity is secondary to another's, and a
/// pane weighted down was left too short to label its own axis.
/// Two strips meet on the upper one's frame line, so no row goes to a seam.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WaveStackGeometry {
    pane_height: f32,
    shared_x_height: f32,
}

/// Each strip's share of `total` by its weight, `None` for a strip that
/// keeps only its header. None is given less than `least` while `total`
/// holds that much for each: a strip the reader sized down keeps room for
/// its plot and two labels on its axis, and the others give it that room.
fn weighted_heights(total: f32, weights: &[Option<f32>], least: f32) -> Vec<f32> {
    let expanded = weights.iter().flatten().count();
    let mut heights = vec![0.0; weights.len()];
    if expanded == 0 {
        return heights;
    }
    let least = least.min(total / expanded as f32);
    let mut floored = vec![false; weights.len()];
    loop {
        let held = floored.iter().filter(|floored| **floored).count();
        let left = total - held as f32 * least;
        let shared: Vec<(usize, f32)> = weights
            .iter()
            .enumerate()
            .filter(|(index, _)| !floored[*index])
            .filter_map(|(index, weight)| weight.map(|weight| (index, weight.max(0.0))))
            .collect();
        let weight_sum: f32 = shared.iter().map(|(_, weight)| weight).sum();
        let mut changed = false;
        for &(index, weight) in &shared {
            heights[index] = if weight_sum > 0.0 {
                left * weight / weight_sum
            } else {
                left / shared.len() as f32
            };
            if heights[index] < least {
                floored[index] = true;
                changed = true;
            }
        }
        for (index, floored) in floored.iter().enumerate() {
            if *floored {
                heights[index] = least;
            }
        }
        if !changed {
            return heights;
        }
    }
}

fn wave_stack_geometry(available_height: f32, pane_count: usize) -> WaveStackGeometry {
    if pane_count == 0 || !available_height.is_finite() {
        return WaveStackGeometry {
            pane_height: 0.0,
            shared_x_height: 0.0,
        };
    }
    let content = available_height.max(0.0);
    // The normal 50 px navigator is retained when space permits and shrinks
    // proportionally in constrained multi-pane/multi-strip arrangements.
    // The sum is exact: this function never asks the parent to grow.
    let shared_x_height = (content * RULER_SHARE).min(WAVE_SHARED_X_HEIGHT);
    let pane_height = ((content - shared_x_height) / pane_count as f32).max(0.0);
    WaveStackGeometry {
        pane_height,
        shared_x_height,
    }
}

/// Palette color for the i-th trace slot of a strip (waveforms, then
/// expressions).
pub fn expr_color(tokens: &Tokens, slot: usize) -> egui::Color32 {
    tokens.color.traces[slot % tokens.color.traces.len()]
}

/// The palette slot the strip's `slot`-th expression draws in.
///
/// Waveform traces take the leading slots and expressions the ones after —
/// and "the ones after" has to be counted the same way wherever the colour is
/// asked for. The legend counted only the active run's traces while the
/// canvas counted every trace it held, overlays included, so the moment a
/// strip carried a second run the chip beside an expression was a different
/// colour from the curve it named.
pub fn expr_palette_slot(model: &StripModel, slot: usize) -> usize {
    model.traces.len() + slot
}

/// What an analysis' strip header says beside its kind tag.
pub(crate) fn strip_subtitle(model: &StripModel) -> &str {
    beside_the_tag(model.analysis_type, &model.subtitle)
}

/// The tag a plot's header names an analysis of `kind` by, whose run calls
/// it `label`: its kind, `STB`, and with it the number that tells it from
/// the run's others of that kind, `STB 2`.
#[must_use]
pub fn header_tag(kind: rspice_results::analysis_type::AnalysisType, label: &str) -> String {
    let tag = kind.short_label().to_uppercase();
    match number_of_the_kind(kind, name_in(label)) {
        Some(number) if !number.is_empty() => format!("{tag} {number}"),
        _ => tag,
    }
}

/// What a plot's header says of an analysis beside its [`header_tag`]: the
/// run's `label` for it and what follows, less a label that only names the
/// kind again ("SP" beside SP, "TRAN" or "Transient" beside TR, "STB 2"
/// beside STB 2), which would read twice.
#[must_use]
pub fn beside_the_tag(kind: rspice_results::analysis_type::AnalysisType, label: &str) -> &str {
    if number_of_the_kind(kind, name_in(label)).is_some() {
        label.split_once(" · ").map_or("", |(_, rest)| rest)
    } else {
        label
    }
}

/// The analysis' own name in a label that says more after it.
fn name_in(label: &str) -> &str {
    label.split_once(" · ").map_or(label, |(name, _)| name)
}

/// The number after a `name` that only names the `kind`, by its tag, its
/// command or its name: "2" of "STB 2", and nothing of "PZ", "pz" or
/// "Pole-Zero". `None` of a name of its own.
fn number_of_the_kind(
    kind: rspice_results::analysis_type::AnalysisType,
    name: &str,
) -> Option<&str> {
    let name = name.trim();
    let names_the_kind = |name: &str| {
        [
            kind.short_label(),
            kind.spice_command().trim_start_matches('.'),
            kind.display_name(),
        ]
        .iter()
        .any(|known| name.eq_ignore_ascii_case(known))
    };
    if names_the_kind(name) {
        return Some("");
    }
    let (kind_name, number) = name.rsplit_once(' ')?;
    (number.bytes().all(|digit| digit.is_ascii_digit()) && names_the_kind(kind_name))
        .then_some(number)
}

/// What a strip says when every trace it holds is hidden.
pub const NO_VISIBLE_TRACE: &str = "Nothing plotted — show a trace in the legend";

/// What a strip says when its analysis holds no samples to plot.
const NO_SAMPLES: &str = "Nothing plotted — the analysis has no samples";

/// Shown by a plot whose samples are still on their way from the results
/// store.
const SAMPLES_BEING_READ: &str = "The samples of this plot are still being read";

/// The title of a plot that has nothing to draw because its samples could not
/// be read.
const SAMPLES_NOT_READ: &str = "The samples of this plot could not be read";

/// The least height of a plot that also says why: below it the reason would
/// run out of the plot, and the title stands alone.
const UNREAD_REASON_HEIGHT: f32 = 140.0;

/// Why the curves of `model` on the plot show nothing, when it is that their
/// samples could not be read.
fn unread_samples(model: &StripModel) -> Option<&str> {
    let mut plotted = model.traces.iter().filter(|trace| trace.visible).peekable();
    plotted.peek()?;
    plotted
        .flat_map(|trace| [&trace.x, &trace.y])
        .find_map(|values| values.read_failure())
        .map(|failure| failure.cause.as_str())
        .or(model.unread.as_deref())
}

/// The plot of `model` says that its samples could not be read, and why, when
/// that is why it has nothing to draw. Whether it did.
fn says_unread(ui: &mut Ui, model: &StripModel) -> bool {
    let Some(reason) = unread_samples(model) else {
        return false;
    };
    if ui.available_height() < UNREAD_REASON_HEIGHT {
        well_hint(ui, SAMPLES_NOT_READ);
        return true;
    }
    rspice_ui_kit::panels::empty_state(
        ui,
        rspice_ui_kit::panels::WorkbenchIcon::Warning,
        SAMPLES_NOT_READ,
        &format!("{}.", crate::chrome::instrument::capitalized(reason)),
    );
    true
}

/// What stands on a plot of `model` when none of its traces has a value to
/// draw.
fn no_value_to_draw(ui: &mut Ui, host: &impl StackHost, model: &StripModel) {
    if model.reading || host.session().derived.measuring_extents() {
        well_hint(ui, SAMPLES_BEING_READ);
    } else if !says_unread(ui, model) {
        well_hint(ui, NO_VISIBLE_TRACE);
    }
}

/// The title of a strip whose signals are all off the plot.
pub const NOTHING_PLOTTED: &str = "Nothing plotted";

/// Where the reader plots a signal of a strip that plots none.
pub const NOTHING_PLOTTED_HINT: &str = "Tick signals in the Data browser to plot them.";

/// A strip whose signals are all off the plot, as the kit's empty state: they
/// wait in the Data browser.
fn nothing_plotted(ui: &mut Ui, host: &impl StackHost) {
    rspice_ui_kit::panels::empty_state(
        ui,
        rspice_ui_kit::panels::WorkbenchIcon::Results,
        NOTHING_PLOTTED,
        host.nothing_plotted_hint(),
    );
}

/// What stands in the place of a strip that has nothing of `model` to draw.
fn nothing_to_draw(ui: &mut Ui, host: &mut impl StackHost, model: &StripModel) {
    if model.reading {
        well_hint(ui, SAMPLES_BEING_READ);
    } else if !says_unread(ui, model) && !says_not_calculated(ui, host, model) {
        nothing_plotted(ui, host);
    }
}

/// The plot of `model`, which draws nothing, says why the first expression
/// plotted on it has no curve. Whether it did.
fn says_not_calculated(ui: &mut Ui, host: &mut impl StackHost, model: &StripModel) -> bool {
    let analysis = model.analysis_key;
    let listed = host.session().analysis_exprs.get(&analysis);
    let shown = listed.into_iter().flatten().filter(|expr| expr.visible);
    let texts: Vec<String> = shown.map(|expr| expr.text.clone()).collect();
    if texts.is_empty() {
        return false;
    }
    // It is calculated again once what it reads has changed.
    host.resolve_expressions(model, &Tokens::get(ui.ctx()));
    for text in &texts {
        if host.expression_pending(analysis, text) {
            well_hint(ui, &format!("Evaluating {}\u{2026}", elide(text, 40)));
            return true;
        }
        let Some(reason) = host.expression_failure(analysis, text) else {
            continue;
        };
        let title = format!("{} could not be calculated", elide(text, 40));
        if ui.available_height() < UNREAD_REASON_HEIGHT {
            well_hint(ui, &title);
        } else {
            rspice_ui_kit::panels::empty_state(
                ui,
                rspice_ui_kit::panels::WorkbenchIcon::Warning,
                &title,
                &format!("{}.", crate::chrome::instrument::capitalized(&reason)),
            );
        }
        return true;
    }
    false
}

/// A complex expression is drawn as its magnitude, and says so.
pub fn expression_label(expr: &ExprTrace, complex: bool) -> String {
    if complex || expr.complex_policy.reads_magnitudes() {
        format!("mag({})", elide(&expr.text, 24))
    } else {
        elide(&expr.text, 24)
    }
}

fn strip_area_id() -> egui::Id {
    egui::Id::new("rspice.results.strip-area")
}

/// Where the strip last lay on the screen, for a prompt that must sit over
/// it without covering a trace the reader is about to click.
pub(crate) fn last_strip_area(ctx: &egui::Context) -> Option<egui::Rect> {
    ctx.data(|data| data.get_temp(strip_area_id()))
}

/// One pane as the pass drew it: where its plot stood and the X window it
/// showed, so a place on its strip can be found on the screen.
#[derive(Debug, Clone)]
struct PaneFrame {
    analysis: AnalysisPresentationKey,
    unit: String,
    plot: egui::Rect,
    x: (f64, f64),
    x_scale: XScale,
}

fn pane_frames_id() -> egui::Id {
    egui::Id::new("rspice.results.pane-frames")
}

/// Keep where `frame`'s pane was drawn this pass, in place of where it was
/// drawn before.
fn note_pane_frame(ctx: &egui::Context, frame: PaneFrame) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|data| {
        let frames = data.get_temp_mut_or_default::<(u64, Vec<PaneFrame>)>(pane_frames_id());
        if frames.0 != pass {
            *frames = (pass, Vec::new());
        }
        frames
            .1
            .retain(|held| held.analysis != frame.analysis || held.unit != frame.unit);
        frames.1.push(frame);
    });
}

/// Where `x` on the strip of `analysis` stands on the screen, as the last
/// pass that drew the strip drew it: half way down the pane of `unit` when
/// that pane was drawn, else the strip's first pane. A place the window
/// does not show, or a strip not drawn, has none.
#[must_use]
pub fn strip_point(
    ctx: &egui::Context,
    analysis: AnalysisPresentationKey,
    unit: Option<&str>,
    x: f64,
) -> Option<egui::Pos2> {
    ctx.data(|data| {
        let (_, frames) = data.get_temp::<(u64, Vec<PaneFrame>)>(pane_frames_id())?;
        let mut strip = frames.iter().filter(|frame| frame.analysis == analysis);
        let frame = unit
            .and_then(|unit| strip.clone().find(|frame| frame.unit == unit))
            .or_else(|| strip.next())?;
        let along = frame.x_scale.normalize(x, frame.x.0, frame.x.1);
        if !(0.0..=1.0).contains(&along) {
            return None;
        }
        Some(egui::pos2(
            frame.plot.left() + along as f32 * frame.plot.width(),
            frame.plot.center().y,
        ))
    })
}

pub fn show(
    ui: &mut Ui,
    host: &mut impl StackHost,
    models: &Arc<Vec<StripModel>>,
    options: StackOptions,
) {
    let t = Tokens::get(ui.ctx());
    let pane_chrome = options.pane_chrome;
    // The plot the pointer hovers says so as it is drawn.
    host.session_mut().plot_pointer = None;
    // Apply hide/maximize strip state. A fitted stack shows the analysis it
    // was given, which the Results sheet's arrangement does not decide.
    let results = host.session();
    let visible: Vec<&StripModel> = match (options.fitted, results.maximized_strip) {
        (Some(fitted), _) => {
            let only: Vec<&StripModel> = models
                .iter()
                .filter(|model| model.analysis_key == fitted)
                .collect();
            if only.is_empty() {
                nothing_plotted(ui, host);
                return;
            }
            only
        }
        (None, Some(max_key)) if models.iter().any(|m| m.analysis_key == max_key) => models
            .iter()
            .filter(|m| m.analysis_key == max_key)
            .collect(),
        (None, _) => models
            .iter()
            .filter(|m| !results.hidden_strips.contains(&m.analysis_key))
            .collect(),
    };
    if visible.is_empty() {
        well_hint(
            ui,
            "Nothing plotted — every strip is closed; restore them with Hidden above",
        );
        return;
    }

    // Deferred state mutations (collected while iterating immutably).
    let mut toggle_expr: Vec<(AnalysisPresentationKey, usize)> = Vec::new();
    let mut remove_expr: Option<(AnalysisPresentationKey, usize)> = None;
    let avail = ui.available_rect_before_wrap();
    ui.ctx()
        .data_mut(|data| data.insert_temp(strip_area_id(), avail));
    let n = visible.len();
    // Each analysis' strip is followed by the strips that plot its panes
    // against a signal, in the order the reader made them, and every strip
    // takes an equal share of the height.
    let rows = strips_of(&visible, host.session());
    // A fitted stack draws the analysis' own strip; the strips that plot its
    // panes against a signal are counted with the panes it has no room for.
    let (rows, unseen_xy) = if options.fitted.is_some() {
        let unseen = rows.iter().filter(|(_, xy)| xy.is_some()).count();
        let own: Vec<_> = rows.into_iter().filter(|(_, xy)| xy.is_none()).collect();
        (own, unseen)
    } else {
        (rows, 0)
    };
    let rows = maximized_or_all(rows, host.session());
    let separators = rows.len().saturating_sub(1) as f32 * STRIP_DIVIDER;
    let share = (avail.height() - separators) / rows.len() as f32;
    // An analysis' block grows with its strips, each kept readable, and the
    // stack scrolls once the blocks outgrow the window. A fitted stack's one
    // block is the height it is given.
    let row_heights: Vec<f32> = rows
        .iter()
        .map(|(model, xy)| {
            if options.fitted.is_some() {
                return avail.height();
            }
            let needed = if xy.is_some() {
                BLOCK_MIN_HEIGHT
            } else {
                // Its logic lanes and event markers stand above its strips
                // and take their height first.
                let strips = model.unit_panes().len() as f32;
                // A digital-only strip already scrolls its own rows. Giving the
                // outer scroll area their full height scrolls its ruler away.
                let lanes = host.event_marker_height(model)
                    + if strips > 0.0 {
                        host.event_lane_height(model)
                    } else {
                        0.0
                    };
                BLOCK_MIN_HEIGHT.max(strips.mul_add(STRIP_MIN_HEIGHT, STRIP_BLOCK_CHROME + lanes))
            };
            share.max(needed)
        })
        .collect();
    let mut close_xy: Option<usize> = None;
    // With one strip there is nothing to tell apart.
    let several = rows
        .iter()
        .map(|(model, xy)| match xy {
            Some(_) => 1,
            None => model.unit_panes().len().max(1),
        })
        .sum::<usize>()
        > 1;
    let maximized = host.session().maximized_strip.is_some();
    let linked_cursor_domain = host
        .session()
        .cursor_strip
        .and_then(|owner| models.iter().find(|model| model.analysis_index == owner))
        .map(|model| model.cursor_domain());

    let mut strips = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
        for (position, &(model, xy)) in rows.iter().enumerate() {
            if position > 0 {
                let (divider, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), STRIP_DIVIDER),
                    egui::Sense::hover(),
                );
                ui.painter().rect_filled(divider, 0.0, t.color.border);
            }
            let strip_height = row_heights[position];
            if let Some(index) = xy {
                // The expression editor opens over the analysis' own strip;
                // where that is not drawn, as while this strip stands
                // maximized, over this one.
                let editor_here = !rows
                    .iter()
                    .any(|(own, xy)| xy.is_none() && own.analysis_key == model.analysis_key);
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), strip_height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_min_height(strip_height);
                        if editor_here {
                            host.edit_expression(ui, model);
                        }
                        let mut edits = ExpressionEdits::default();
                        if show_xy_strip(
                            ui,
                            host,
                            model,
                            (index, several),
                            linked_cursor_domain.as_ref(),
                            options,
                            &mut edits,
                        ) {
                            close_xy = Some(index);
                        }
                        toggle_expr
                            .extend(edits.toggle.iter().map(|slot| (model.analysis_key, *slot)));
                        if let Some(slot) = edits.remove {
                            remove_expr = Some((model.analysis_key, slot));
                        }
                    },
                );
                continue;
            }
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), strip_height),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_min_height(strip_height);
                    // A press in it hands the bar's tools back from a strip
                    // drawn against a signal.
                    if pressed_within(ui, ui.max_rect()) {
                        host.session_mut().xy_focus.active = None;
                    }
                    // The strip may be closed, from its rows' menu, while
                    // several strips are shown and none is maximized.
                    let closable = pane_chrome && !maximized && n > 1;
                    let window_slots = 1 + usize::from(closable);
                    // No row of its own stands over a strip: its analysis
                    // tag starts its top pane's legend row, and its tools,
                    // + Trace, log X and maximize, stand on the bar,
                    // where they act on the active strip. The expression
                    // editor opens over the strip it adds to.
                    host.edit_expression(ui, model);

                    // Strips scrolled out of view skip the plot body
                    // entirely (range lookups, envelope mapping, shape
                    // building) — only the space is reserved.
                    let plot_rect = ui.available_rect_before_wrap();
                    if ui.is_rect_visible(plot_rect) {
                        let mut edits = ExpressionEdits::default();
                        show_strip_plot(
                            ui,
                            host,
                            (models, model, window_slots, several, unseen_xy),
                            linked_cursor_domain.as_ref(),
                            options,
                            &mut edits,
                        );
                        toggle_expr
                            .extend(edits.toggle.iter().map(|slot| (model.analysis_key, *slot)));
                        if let Some(slot) = edits.remove {
                            remove_expr = Some((model.analysis_key, slot));
                        }
                    } else {
                        ui.allocate_exact_size(plot_rect.size(), egui::Sense::hover());
                    }
                },
            );
        }
    };
    // Only the lanes scroll in a fitted stack. The wheel over an analog pane zooms it.
    if options.fitted.is_some() {
        ui.scope(|ui| strips(ui));
    } else {
        egui::ScrollArea::vertical()
            .id_salt("rspice.results.strips")
            .auto_shrink([false, false])
            .show(ui, |ui| strips(ui))
            .noted(ui.ctx());
    }

    // Apply deferred mutations.
    let results = host.session_mut();
    if let Some(index) = close_xy {
        remove_xy_strip(results, index);
    }
    for (analysis, index) in toggle_expr {
        let Some(expr) = results
            .analysis_exprs
            .get_mut(&analysis)
            .and_then(|list| list.get_mut(index))
        else {
            continue;
        };
        expr.visible = !expr.visible;
        if let Some(model) = models.iter().find(|model| model.analysis_key == analysis) {
            results.sync_expression_projection(analysis, model.analysis_index);
        }
    }
    if let Some((analysis, index)) = remove_expr
        && let Some(list) = host.session_mut().analysis_exprs.get_mut(&analysis)
    {
        let removed = (index < list.len()).then(|| list.remove(index));
        if let Some(removed) = removed {
            host.session_mut()
                .expression_units
                .remove(&(analysis, removed.text.clone()));
            host.forget_expression(analysis, removed.text);
        }
        let results = host.session_mut();
        if results
            .analysis_exprs
            .get(&analysis)
            .is_some_and(Vec::is_empty)
        {
            results.analysis_exprs.remove(&analysis);
        }
        if let Some(model) = models.iter().find(|model| model.analysis_key == analysis) {
            results.sync_expression_projection(analysis, model.analysis_index);
        }
    }
}

/// Open the expression editor on `analysis`' strip, empty and taking the
/// keys: the bar's "+ Trace" does, for the active strip.
pub fn open_expression_editor(session: &mut ResultViewerState, analysis: AnalysisPresentationKey) {
    session.expr_editor = Some(ExprEditor {
        analysis,
        text: String::new(),
        error: None,
        want_focus: true,
    });
    session.expr_editor_unit.clear();
}

/// Maximize `analysis`' strip, or, when it stands maximized, restore every
/// strip: the bar's maximize does, for the active strip.
pub fn toggle_maximized_strip(session: &mut ResultViewerState, analysis: AnalysisPresentationKey) {
    session.maximized_strip = (session.maximized_strip != Some(analysis)).then_some(analysis);
    session.xy_focus.maximized = None;
    // Standing alone, it is the strip worked in: the strips drawn against a
    // signal have stepped aside.
    if session.maximized_strip.is_some() {
        session.xy_focus.active = None;
    }
}

/// Maximize the strip drawn against a signal at `index`, alone on the
/// sheet, or, when a strip stands maximized, restore every strip: the bar's
/// maximize does, for the active strip.
pub fn toggle_maximized_xy_strip(session: &mut ResultViewerState, index: usize) {
    if session.maximized_strip.is_some() {
        session.maximized_strip = None;
        session.xy_focus.maximized = None;
        return;
    }
    if let Some(strip) = session.xy_strips.get(index) {
        session.maximized_strip = Some(strip.analysis);
        session.xy_focus.maximized = Some(strip.key());
    }
}

/// Take away the strip drawn against a signal at `index`: the bar's tools
/// go back to the strips drawn against the sweep, and while it stood
/// maximized every strip is restored.
pub(crate) fn remove_xy_strip(session: &mut ResultViewerState, index: usize) {
    if index >= session.xy_strips.len() {
        return;
    }
    let key = session.xy_strips.remove(index).key();
    if session.xy_focus.active.as_ref() == Some(&key) {
        session.xy_focus.active = None;
    }
    if session.xy_focus.maximized.as_ref() == Some(&key) {
        session.xy_focus.maximized = None;
        session.maximized_strip = None;
    }
    session.xy_focus.drawn.remove(&key);
    session.xy_focus.waiting.remove(&key);
}

/// Whether a press of any button landed on `rect` this frame, on the layer
/// drawn here rather than on a menu over it.
fn pressed_within(ui: &Ui, rect: egui::Rect) -> bool {
    ui.input(|input| input.pointer.any_pressed()) && ui.rect_contains_pointer(rect)
}

/// Close `model`'s strip, which the bar's "N hidden" restores; its cursors
/// go with it.
pub fn close_strip(session: &mut ResultViewerState, model: &StripModel) {
    session.hidden_strips.insert(model.analysis_key);
    if session.cursor_strip == Some(model.analysis_index) {
        session.clear_cursors();
    }
}

#[derive(Clone, Copy)]
pub(crate) struct StripFrame<'a> {
    pub(crate) model: &'a StripModel,
    pub(crate) x_domain: (f64, f64),
    pub(crate) linked_cursor_domain: Option<&'a CursorDomain>,
    pub(crate) options: StackOptions,
    pub(crate) gutter: Gutter,
    /// How many window controls the strip header keeps, so each pane's row
    /// ends under them on the same rule.
    pub(crate) window_slots: usize,
    /// Whether the sheet shows more than one strip, so the one the bar's
    /// actions reach is told from the others.
    pub(crate) several: bool,
    /// The strips the sheet shows, this one among them, when it is one of
    /// them.
    pub(crate) strips: Option<&'a Arc<Vec<StripModel>>>,
    /// The strip's expressions no pane or lane of it names, which this
    /// pane's legend names: the top pane's, and no other's.
    pub(crate) unplaced: &'a [usize],
    /// The strip's expressions as their readouts read them, on whichever
    /// pane each is drawn: what a marker on one stands on.
    pub(crate) expression_rows: &'a [StripTrace],
    /// Whether this is the strip's top pane, whose legend row starts with
    /// the strip's analysis tag.
    pub(crate) top: bool,
}

/// The share of a strip its ruler takes, up to the ruler's own height.
pub(crate) const RULER_SHARE: f32 = 0.28;

/// Why a strip's X axis cannot be logarithmic, when it cannot: some X it
/// shows is negative, or none is positive. A domain that starts at zero, as
/// time does, is shown from its first positive sample.
///
///
/// It reads the bounds the model keeps ([`StripModel::x_bounds`]), never a
/// column: the chip asks on every frame.
pub fn log_x_refusal(model: &StripModel) -> Option<String> {
    let name = if model.x_label.is_empty() {
        "the X axis"
    } else {
        model.x_label.as_str()
    };
    let Some((minimum, maximum)) = model.x_bounds else {
        return Some("the strip shows no X values".to_owned());
    };
    if minimum < 0.0 {
        return Some(format!(
            "{name} reaches {}, and a logarithmic axis shows positive values only",
            rspice_ui_kit::plot::fmt_si_significant(minimum, &model.x_unit, 4)
        ));
    }
    (maximum <= 0.0).then(|| format!("{name} has no positive value"))
}

/// The least and greatest finite X the strip's visible traces and
/// expressions hold; `None` when they hold none. Each axis they share is
/// read once. A stored
/// run's time axis ascends, so its ends bound it and only they are read, as
/// are the ends of any axis its curves' shape finds monotone; any other axis
/// is held in memory, or read off the frame by the reader service and taken
/// once it has arrived.
pub(crate) fn visible_x_bounds(
    model: &StripModel,
    derived: &mut crate::derived::DerivedSeries,
) -> Option<(f64, f64)> {
    use rspice_results::sampling::SweepClass;
    let (mut minimum, mut maximum) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut take = |x: f64| {
        if x.is_finite() {
            minimum = minimum.min(x);
            maximum = maximum.max(x);
        }
    };
    let mut seen = std::collections::HashSet::new();
    for trace in model.traces.iter().filter(|trace| trace.visible) {
        let x = &trace.x;
        if !seen.insert(x.sharing_key()) {
            continue;
        }
        if x.is_ascending_axis()
            && let Some((first, last)) = x.ends()
        {
            take(first);
            take(last);
            continue;
        }
        // A curve's shape already holds where its axis runs: a monotone axis
        // spans its one run's ends, and an axis with no position, or one
        // whose shape is still on its way, spans nothing yet.
        let shape = &trace.shape;
        match (shape.class(), shape.runs()) {
            (SweepClass::Empty, _) => continue,
            (SweepClass::Ascending | SweepClass::Descending, [run]) => {
                for end in [run.start, run.end.saturating_sub(1)] {
                    x.sample(end).into_iter().for_each(&mut take);
                }
                continue;
            }
            _ => {}
        }
        if let Some(x) = derived.whole(x) {
            x.iter().copied().for_each(&mut take);
        }
    }
    for x in model.expression_axes() {
        if !seen.insert(x.sharing_key()) {
            continue;
        }
        if x.is_ascending_axis()
            && let Some((first, last)) = x.ends()
        {
            take(first);
            take(last);
        } else if let Some(x) = derived.whole(x) {
            x.iter().copied().for_each(&mut take);
        }
    }
    maximum.is_finite().then_some((minimum, maximum))
}

/// Follow a running transient's newest rows: its window keeps the width it has and ends at the
/// newest time. A strip of anything else has nothing to follow.
pub fn start_following(results: &mut ResultViewerState, model: &StripModel) {
    if model.live_frame.is_some() {
        results.live_extent.follow.insert(model.analysis_key);
        follow_leading_edge(results, model);
    }
}

/// Keep a following strip's window on its run's newest rows. Once the run ended its strip has
/// no live frame, and following ends with the window where it was.
pub fn follow_leading_edge(results: &mut ResultViewerState, model: &StripModel) {
    if !results.live_extent.follow.contains(&model.analysis_key) {
        return;
    }
    let (Some(frame), Some((_, leading))) = (model.live_frame, model.x_bounds) else {
        results.live_extent.follow.remove(&model.analysis_key);
        return;
    };
    let view = shared_x_view(results, model.analysis_key).unwrap_or(frame);
    let followed = super::extent::LiveExtent::followed(view, leading);
    if followed != view {
        results
            .analysis_plot_view_pane_mut(ResultViewer::Waves, model.analysis_key, SHARED_X_SLOT)
            .x = Some(followed);
    }
}

/// Resolve source ownership, then apply the navigator's actions to the app.
fn show_shared_x_axis(ui: &mut Ui, host: &mut impl StackHost, height: f32, frame: StripFrame<'_>) {
    let StripFrame {
        model,
        x_domain: full_domain,
        linked_cursor_domain,
        options,
        gutter,
        ..
    } = frame;
    if height <= 1.0 {
        return;
    }
    follow_leading_edge(host.session_mut(), model);
    let current = shared_x_view(host.session(), model.analysis_key).unwrap_or(full_domain);
    let cursor_owner = host.session().cursor_strip == Some(model.analysis_index);
    let linked_cursor =
        host.session().linked_cursors && linked_cursor_domain == Some(&model.cursor_domain());
    let input = navigation::SharedXAxis {
        full_domain,
        current,
        height,
        left_margin: gutter.width(),
        right_margin: gutter.right_margin(),
        quantity_policy: options.quantity,
        significant_digits: usize::from(options.readout.displayed_significant_digits().get()),
        cursors: (cursor_owner || linked_cursor).then_some(host.session().cursors),
    };
    let output = navigation::show_shared_x_axis(ui, &mut host.session_mut().derived, model, input);
    host.note_sample_reads(output.overview_samples_read, output.extrema_samples_read);
    if let Some(viewport) = output.viewport {
        match viewport {
            navigation::SharedXViewChange::Fit => {
                set_shared_x_view(host.session_mut(), model.analysis_key, None);
            }
            navigation::SharedXViewChange::Range(range) => {
                // A window that takes in the whole run is the fit.
                let range = plot::bounded_x(range, full_domain, model.x_scale, plot::XBound::Slide);
                set_shared_x_view(host.session_mut(), model.analysis_key, range);
            }
            navigation::SharedXViewChange::Follow => {
                start_following(host.session_mut(), model);
            }
        }
    }
    if let Some(cursor) = output.cursor {
        if !cursor_owner && !linked_cursor {
            host.session_mut().clear_cursors();
            host.session_mut().cursor_strip = Some(model.analysis_index);
        }
        let session = host.session_mut();
        match cursor {
            navigation::CursorMove::A(x) => {
                session.cursors.a = Some(x);
                session.cursor_a_anchor = None;
                session.stepping_cursor = CursorId::A;
            }
            navigation::CursorMove::B(x) => {
                session.cursors.b = Some(x);
                session.stepping_cursor = CursorId::B;
            }
        }
    }
}

/// One strip, drawn as one pane per unit.
///
/// Signals route to the pane that owns their unit; the panes stack and
/// share the strip's X domain, so a strip stays one measurement read
/// against as many scales as it genuinely needs.
/// What a pane's legend asked of the strip's expressions this frame,
/// applied with the strip header's own once every strip is drawn, so no
/// pane drawn after it reads a list it has changed.
#[derive(Default)]
struct ExpressionEdits {
    /// Each expression once, by its place in the strip's list.
    toggle: Vec<usize>,
    remove: Option<usize>,
}

/// Forget the window of `model`'s strip when its X axis cannot show it. A
/// window is kept from run to run, and a run draws on a scale of its own: a
/// logarithmic axis has no place for one that starts at zero or below.
pub fn forget_unreadable_window(session: &mut ResultViewerState, model: &StripModel) {
    if model.x_scale == XScale::Log10
        && shared_x_view(session, model.analysis_key).is_some_and(|(start, _)| start <= 0.0)
    {
        set_shared_x_view(session, model.analysis_key, None);
    }
}

/// Turn the strip's X axis between linear and logarithmic, forgetting the
/// range read on the other scale.
pub fn toggle_x_scale(session: &mut ResultViewerState, model: &StripModel) {
    let scale = match model.x_scale {
        XScale::Log10 => XScale::Linear,
        XScale::Linear => XScale::Log10,
    };
    session.x_scales.insert(model.analysis_key, scale);
    // A range read on one scale is no viewport on the other.
    set_shared_x_view(session, model.analysis_key, None);
}

fn show_strip_plot(
    ui: &mut Ui,
    host: &mut impl StackHost,
    (strips, model, window_slots, several, unseen_xy): (
        &Arc<Vec<StripModel>>,
        &StripModel,
        usize,
        bool,
        usize,
    ),
    linked_cursor_domain: Option<&CursorDomain>,
    options: StackOptions,
    edits: &mut ExpressionEdits,
) {
    let t = Tokens::get(ui.ctx());
    // A strip with no pane to draw has no legend row to start with its
    // analysis tag: it stands on a row of its own.
    let tag_row = |ui: &mut Ui| {
        if options.pane_chrome {
            pane_header::tag_row(ui, model);
        }
    };
    // A strip with signals and nothing of them plotted has no pane, and so
    // no legend to enable one in: they wait in the Data browser.
    let Some(x_domain) = model.x_range else {
        tag_row(ui);
        if model.signal_columns > 0 || !model.traces.is_empty() || !model.lane_traces.is_empty() {
            nothing_to_draw(ui, host, model);
        } else {
            well_hint(ui, NO_SAMPLES);
        }
        return;
    };
    let panes = model.unit_panes();
    let wanted_lanes = host.event_lane_height(model).max(0.0);
    if panes.is_empty() && wanted_lanes == 0.0 {
        tag_row(ui);
        nothing_to_draw(ui, host, model);
        return;
    }

    // A real event lane is placed in a pane, and joins that pane's traces on
    // its unit axis.
    let mut pane_exprs = route_expressions(host, model, &panes, &t);
    let view = shared_x_view(host.session(), model.analysis_key).unwrap_or(x_domain);
    for (pane, exprs) in panes.iter().zip(&mut pane_exprs) {
        exprs.extend(host.real_step_traces(model, pane, &t, view));
    }
    let unplaced = unplaced_expressions(host.session(), model, &panes, &pane_exprs);
    let expression_rows = marked_expressions(ui, host.session(), model, &pane_exprs);
    // A pane with nothing to show keeps its header row, where its hidden
    // traces wait to be shown again and its plotted ones are named, and gives
    // its height to the others: nothing is plotted on it, or nothing plotted
    // on it holds a finite value to draw. One whose curves have no level in
    // decibels keeps its plot, which says so.
    let mut extrema_samples = 0;
    let collapsed: Vec<bool> = panes
        .iter()
        .zip(&pane_exprs)
        .map(|(pane, exprs)| {
            let range = pane_y_range(
                &mut host.session_mut().derived,
                model,
                &pane.traces,
                |count| extrema_samples += count,
            );
            pane_auto_y(range, expressions_range(exprs), &[]).is_none()
                && no_level::of_pane(model, &pane.traces, super::as_returned).is_none()
        })
        .collect();
    host.note_sample_reads(0, extrema_samples);
    let available = ui.available_rect_before_wrap();
    let count = panes.len();
    let gutter = strip_gutter(ui, host, model);
    let marker_height = event_marker_band(ui, host, model, (x_domain, gutter));
    let lanes_height = event_lane_band(
        ui,
        host,
        model,
        (x_domain, gutter),
        (count, wanted_lanes),
        &t,
    );
    let lane_height = marker_height + lanes_height;
    let least = WAVE_PANE_HEADER_HEIGHT + LEAST_PLOT_HEIGHT;
    // A fitted strip draws the panes that fit at the least a pane reads at,
    // and counts the others on a line above its ruler.
    let shown: Vec<bool> = if options.fitted.is_some() {
        let active = host
            .session()
            .active_wave_pane
            .as_ref()
            .filter(|active| active.analysis == model.analysis_key)
            .and_then(|active| panes.iter().position(|pane| pane.unit == active.unit));
        let needs: Vec<f32> = collapsed
            .iter()
            .map(|collapsed| {
                if *collapsed {
                    WAVE_PANE_HEADER_HEIGHT + 1.0
                } else {
                    least
                }
            })
            .collect();
        fitted_panes(
            available.height() - lane_height - WAVE_SHARED_X_HEIGHT,
            &needs,
            active,
            unseen_xy,
        )
    } else {
        vec![true; count]
    };
    let unseen = shown.iter().filter(|shown| !**shown).count() + unseen_xy;
    let overflow_height = if unseen > 0 {
        FITTED_OVERFLOW_HEIGHT
    } else {
        0.0
    };
    let collapsed_count = (0..count)
        .filter(|ordinal| shown[*ordinal] && collapsed[*ordinal])
        .count();
    let expanded_count = (0..count)
        .filter(|ordinal| shown[*ordinal] && !collapsed[*ordinal])
        .count();
    let content = available.height()
        - lane_height
        - overflow_height
        - collapsed_count as f32 * (WAVE_PANE_HEADER_HEIGHT + 1.0);
    // A fitted strip keeps its whole ruler while its panes have the room
    // they read in; a stack's ruler gives way to its panes first.
    let geometry = if options.fitted.is_some()
        && expanded_count > 0
        && content >= (expanded_count as f32).mul_add(least, WAVE_SHARED_X_HEIGHT)
    {
        WaveStackGeometry {
            pane_height: (content - WAVE_SHARED_X_HEIGHT) / expanded_count as f32,
            shared_x_height: WAVE_SHARED_X_HEIGHT,
        }
    } else {
        wave_stack_geometry(content, expanded_count)
    };
    let frame = StripFrame {
        model,
        x_domain,
        linked_cursor_domain,
        options,
        gutter,
        window_slots,
        several,
        strips: Some(strips),
        unplaced: &unplaced,
        expression_rows: &expression_rows,
        top: false,
    };
    // The strips share what is left by their weights, as the reader sized
    // them; a divider being dragged moves the line between two of them
    // until it is let go.
    let expanded_total = geometry.pane_height * expanded_count as f32;
    let mut heights = weighted_heights(
        expanded_total,
        &panes
            .iter()
            .enumerate()
            .map(|(ordinal, pane)| (shown[ordinal] && !collapsed[ordinal]).then_some(pane.weight))
            .collect::<Vec<_>>(),
        least,
    );
    // Only two strips drawn one on the other have a divider between them.
    let joined = |index: usize| {
        shown[index] && shown[index + 1] && !collapsed[index] && !collapsed[index + 1]
    };
    for index in 0..count.saturating_sub(1) {
        let offset = super::strip_drag::divider_offset(ui, model, index);
        if offset != 0.0 && joined(index) {
            // A divider dragged stops where either strip would lose the
            // room its plot needs.
            let floor = least.min(heights[index]).min(heights[index + 1]);
            let offset = offset.clamp(floor - heights[index], heights[index + 1] - floor);
            heights[index] += offset;
            heights[index + 1] -= offset;
        }
    }
    let mut rects = Vec::with_capacity(count);
    // The ruler's boxes name the cursors; the panes draw their lines plain,
    // one cursor read as one line down the strip. Only the top open pane
    // drawn marks a cursor scrolled out of view, by a chevron on the edge it
    // left by.
    let top_open = (0..count)
        .find(|ordinal| shown[*ordinal] && !collapsed[*ordinal])
        .unwrap_or(0);
    let top_shown = (0..count).find(|ordinal| shown[*ordinal]);
    let mut above: Option<usize> = None;
    for (ordinal, pane) in panes.iter().enumerate() {
        if !shown[ordinal] {
            continue;
        }
        if let Some(upper) = above {
            if collapsed[upper] || collapsed[ordinal] {
                let (seam, _) = ui.allocate_exact_size(
                    egui::vec2(
                        ui.available_width(),
                        1.0_f32.min(ui.available_height().max(0.0)),
                    ),
                    egui::Sense::hover(),
                );
                ui.painter().rect_filled(seam, 0.0, t.color.canvas_grid);
            } else if joined(upper) {
                super::strip_drag::divider(
                    ui,
                    host,
                    model,
                    upper,
                    (heights[upper], heights[ordinal]),
                    panes[upper].locked || pane.locked,
                );
            }
        }
        above = Some(ordinal);
        let pane_height = if collapsed[ordinal] {
            WAVE_PANE_HEADER_HEIGHT.min(ui.available_height())
        } else {
            heights[ordinal]
        };
        let pane_exprs = std::mem::take(&mut pane_exprs[ordinal]);
        let drawn = ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), pane_height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_height(pane_height);
                show_unit_pane(
                    ui,
                    host,
                    pane,
                    &pane_exprs,
                    StripFrame {
                        unplaced: if top_shown == Some(ordinal) {
                            frame.unplaced
                        } else {
                            &[]
                        },
                        top: top_shown == Some(ordinal),
                        ..frame
                    },
                    edits,
                    if ordinal == top_open {
                        plot::CursorTabs::OutOfView
                    } else {
                        plot::CursorTabs::Never
                    },
                );
            },
        );
        rects.push(drawn.response.rect);
    }
    // A drop lands by the panes' places in the strip, which only a strip
    // drawing every pane shows.
    if rects.len() == count {
        super::strip_drag::drops(ui, host, model, &rects);
    }
    if unseen > 0 {
        fitted_overflow(ui, host, model, unseen, gutter, &t);
    }
    let shared_x_height = if expanded_count == 0 {
        WAVE_SHARED_X_HEIGHT.min((available.height() - lane_height - overflow_height).max(0.0))
    } else {
        geometry.shared_x_height
    };
    show_shared_x_axis(ui, host, shared_x_height, frame);
}

/// The height of a fitted strip's line counting the panes it has no room
/// for: its link's.
const FITTED_OVERFLOW_HEIGHT: f32 = rspice_ui_kit::widgets::notice::OFFER_HEIGHT;

/// Which of a fitted strip's panes it draws in `room`, by their place in the
/// stack: every one while all fit with `unseen` other strips counted, else
/// as many as leave room for the line that counts the rest. The active pane
/// is taken first, so it is never the one counted, then the others in the
/// stack's order. A dock too short for one pane draws none: a pane cut below
/// the least it reads at reads as a fault.
fn fitted_panes(room: f32, needs: &[f32], active: Option<usize>, unseen: usize) -> Vec<bool> {
    let total: f32 = needs.iter().sum();
    if unseen == 0 && total <= room {
        return vec![true; needs.len()];
    }
    let room = room - FITTED_OVERFLOW_HEIGHT;
    let mut shown = vec![false; needs.len()];
    let mut used = 0.0;
    let order = active
        .into_iter()
        .chain((0..needs.len()).filter(|ordinal| Some(*ordinal) != active));
    for ordinal in order {
        if used + needs[ordinal] > room {
            break;
        }
        used += needs[ordinal];
        shown[ordinal] = true;
    }
    shown
}

/// Count unfitted analog and XY panes. Digital rows stay in their scroll area.
fn fitted_overflow(
    ui: &mut Ui,
    host: &mut impl StackHost,
    model: &StripModel,
    unseen: usize,
    gutter: Gutter,
    t: &Tokens,
) {
    let height = FITTED_OVERFLOW_HEIGHT.min(ui.available_height().max(0.0));
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::hover(),
    );
    ui.painter().hline(
        rect.x_range(),
        rect.top(),
        egui::Stroke::new(1.0, t.color.canvas_grid),
    );
    let count = format!("+{unseen} pane{}", if unseen == 1 { "" } else { "s" });
    let mut line = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(egui::Rect::from_min_max(
                egui::pos2(rect.left() + gutter.width(), rect.top()),
                rect.right_bottom(),
            ))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    line.spacing_mut().item_spacing.x = 6.0;
    line.label(
        egui::RichText::new(format!("{count} \u{b7}"))
            .font(rspice_ui_kit::theme::sans(
                rspice_ui_kit::tokens::FS_0,
                rspice_ui_kit::theme::FontWeight::Regular,
            ))
            .color(t.color.text_dim),
    );
    if rspice_ui_kit::widgets::notice::offer_link(&mut line, "Open in Results", &count, false)
        .clicked()
    {
        host.open_in_results(model);
    }
}

/// The strip's expressions that no pane or lane of it names: one that
/// failed to evaluate, which opens no pane, a hidden one whose unit no pane
/// shows, and a `digital()` conversion that draws no lane. With the strip
/// header naming none, the top pane's legend names these, so none drops out
/// of sight where it can be neither shown nor removed.
fn unplaced_expressions(
    session: &ResultViewerState,
    model: &StripModel,
    panes: &[UnitPane],
    pane_exprs: &[Vec<ResolvedExpr>],
) -> Vec<usize> {
    let Some(list) = session.analysis_exprs.get(&model.analysis_key) else {
        return Vec::new();
    };
    list.iter()
        .enumerate()
        .filter(|(slot, expr)| {
            let listed = panes.iter().any(|pane| {
                pane.all_expressions().any(|listed| listed == *slot)
                    || pane.hidden_expressions.contains(slot)
            });
            let lane = expr.visible
                && model.lane_traces.iter().any(|lane| {
                    lane.kind == super::LaneTraceKind::Logic
                        && lane.source_waveform_name == expr.text
                });
            // The curves are looked at last, for one listed nowhere: a
            // family draws one for each member.
            !listed && !lane && !pane_exprs.iter().flatten().any(|drawn| drawn.slot == *slot)
        })
        .map(|(slot, _)| slot)
        .collect()
}

/// The legend entries of the strip's expressions on `pane`: one for each
/// expression it draws, standing for all the curves of a family, one for
/// each still being evaluated, one for each of the strip's `unplaced`
/// expressions, then one for each hidden expression it would draw.
fn pane_expressions(
    host: &impl StackHost,
    model: &StripModel,
    (pane, unplaced): (&UnitPane, &[usize]),
    exprs: &[ResolvedExpr],
    cursor_a: Option<(f64, ReadoutPolicy, QuantityPresentationPolicy)>,
    t: &Tokens,
) -> Vec<pane_header::PaneExpression> {
    let Some(list) = host.session().analysis_exprs.get(&model.analysis_key) else {
        return Vec::new();
    };
    let label = |expr: &ExprTrace| {
        expression_label(
            expr,
            host.expression_is_complex(model.analysis_key, &expr.text),
        )
    };
    let swatch = |slot: usize, family_style| pane_view::SwatchStyle {
        palette_slot: Some(expression_hue_slot(model, slot)),
        family_style,
        ordinal: 0,
        style: Default::default(),
    };
    let mut slots: Vec<usize> = Vec::new();
    for expr in exprs {
        // A real lane's step trace has no place in the expression list.
        if expr.slot != usize::MAX && !slots.contains(&expr.slot) {
            slots.push(expr.slot);
        }
    }
    let drawn = slots.into_iter().filter_map(|slot| {
        let expr = list.get(slot)?;
        let members: Vec<&ResolvedExpr> = exprs.iter().filter(|e| e.slot == slot).collect();
        let first = members.first()?;
        let at_cursor = cursor_a.map(|(x, presentation, _)| {
            let value = super::held_pair(&first.x, &first.y).map_or(f64::NAN, |(xs, ys)| {
                sample_at_with_shape(
                    &xs,
                    &ys,
                    &first.shape,
                    x,
                    cursor_interpolation(presentation.cursor_interpolation()),
                )
            });
            rspice_ui_kit::plot::fmt_column_reading(
                value,
                pane.axis_unit(),
                usize::from(presentation.displayed_significant_digits().get()),
            )
        });
        // A signal read from another run says which run and how.
        let label = match &first.reading {
            Some(reading) => format!("{} · {reading}", label(expr)),
            None => label(expr),
        };
        Some(pane_header::PaneExpression {
            slot,
            text: expr.text.clone(),
            label,
            color: first.color,
            swatch: swatch(slot, first.family_style),
            visible: true,
            at_cursor,
            curves: members.len(),
            values: first.y.clone(),
            note: None,
        })
    });
    // One still being evaluated off the frame draws nothing yet; its entry
    // says so.
    let pending = pane
        .expressions
        .iter()
        .chain(
            pane.secondary
                .iter()
                .flat_map(|axis| axis.expressions.iter()),
        )
        .filter(|&&slot| !exprs.iter().any(|drawn| drawn.slot == slot))
        .filter_map(|&slot| {
            let expr = list.get(slot)?;
            host.expression_pending(model.analysis_key, &expr.text)
                .then(|| pane_header::PaneExpression {
                    slot,
                    text: expr.text.clone(),
                    label: format!("{} \u{b7} evaluating\u{2026}", label(expr)),
                    color: expr_color(t, expr_palette_slot(model, slot)),
                    swatch: swatch(slot, None),
                    visible: true,
                    at_cursor: None,
                    curves: 0,
                    values: Default::default(),
                    note: None,
                })
        })
        .collect::<Vec<_>>();
    // One no pane or lane names: still being evaluated, or failed, which
    // its entry says, with the evaluator's reason on hover; a hidden one
    // waits in the trace list.
    let unplaced = unplaced.iter().filter_map(|&slot| {
        let expr = list.get(slot)?;
        let (label, note) = if !expr.visible {
            (label(expr), None)
        } else if host.expression_pending(model.analysis_key, &expr.text) {
            (format!("{} \u{b7} evaluating\u{2026}", label(expr)), None)
        } else {
            (
                format!("{} \u{b7} failed", label(expr)),
                host.expression_failure(model.analysis_key, &expr.text),
            )
        };
        Some(pane_header::PaneExpression {
            slot,
            text: expr.text.clone(),
            label,
            color: expr_color(t, expr_palette_slot(model, slot)),
            swatch: swatch(slot, None),
            visible: expr.visible,
            at_cursor: None,
            curves: 0,
            values: Default::default(),
            note,
        })
    });
    let hidden = pane.hidden_expressions.iter().filter_map(|&slot| {
        let expr = list.get(slot)?;
        Some(pane_header::PaneExpression {
            slot,
            text: expr.text.clone(),
            label: label(expr),
            color: expr_color(t, expr_palette_slot(model, slot)),
            swatch: swatch(slot, None),
            visible: false,
            at_cursor: None,
            curves: 0,
            values: Default::default(),
            note: None,
        })
    });
    drawn.chain(pending).chain(unplaced).chain(hidden).collect()
}

/// The hue an expression's curve takes among the palette's, which also
/// picks its dash and marker when traces are drawn colour-safe, as a
/// signal's hue picks its own.
pub(crate) fn expression_hue_slot(model: &StripModel, slot: usize) -> usize {
    expr_palette_slot(model, slot) % rspice_ui_kit::palette::TRACE_HUES
}

/// The strip's expressions, each in the pane its unit routed it to, where it
/// joins that pane's automatic fit; one whose unit cannot be stated has a
/// pane of its own. A host that routes no expression keeps them in the first
/// pane.
fn route_expressions(
    host: &mut impl StackHost,
    model: &StripModel,
    panes: &[UnitPane],
    t: &Tokens,
) -> Vec<Vec<ResolvedExpr>> {
    by_pane(model, panes, host.resolve_expressions(model, t))
}

/// `expressions` of `model`, each with the others of its pane.
pub(super) fn by_pane(
    model: &StripModel,
    panes: &[UnitPane],
    expressions: Vec<ResolvedExpr>,
) -> Vec<Vec<ResolvedExpr>> {
    let routed = !model.expression_panes.is_empty();
    let mut pane_exprs: Vec<Vec<ResolvedExpr>> = panes.iter().map(|_| Vec::new()).collect();
    for expr in expressions {
        let ordinal = panes
            .iter()
            .position(|pane| pane.all_expressions().any(|slot| slot == expr.slot))
            .or((!routed).then_some(0));
        if let Some(exprs) = ordinal.and_then(|ordinal| pane_exprs.get_mut(ordinal)) {
            exprs.push(expr);
        }
    }
    pane_exprs
}

/// One strip plotting a unit pane's curves against a signal or an
/// expression: the pane's legend row, which starts with the analysis tag and
/// what the curves are drawn against, and whose menu chooses again or closes
/// the strip; and the plot, whose one horizontal axis is the abscissa's
/// ruler, without the overview track the sweep's has. No row of its own
/// stands over it: while the reader works in it, its tools, the span of the
/// sweep it draws among them, stand on the sheet's bar. True when the reader
/// closed it.
fn show_xy_strip(
    ui: &mut Ui,
    host: &mut impl StackHost,
    model: &StripModel,
    (index, several): (usize, bool),
    linked_cursor_domain: Option<&CursorDomain>,
    options: StackOptions,
    edits: &mut ExpressionEdits,
) -> bool {
    let Some(strip) = host.session().xy_strips.get(index).cloned() else {
        return false;
    };
    let t = Tokens::get(ui.ctx());
    let identity = super::stable_hash(&(strip.analysis, &strip.unit, &strip.abscissa));
    let against = super::xy::abscissa_label(&strip.abscissa).to_owned();
    let panes = model.unit_panes();
    let ordinal = panes.iter().position(|pane| pane.axis == strip.unit);
    // A press anywhere on the strip makes it the one worked in, whose tools
    // the bar carries; the pane it plots is the active pane.
    if let Some(ordinal) = ordinal
        && pressed_within(ui, ui.max_rect())
    {
        host.session_mut().activate_xy_strip(
            index,
            WavePanePresentationKey {
                analysis: model.analysis_key,
                unit: panes[ordinal].unit.to_owned(),
            },
        );
    }
    let active = host.session().active_xy_strip() == Some(index);
    if ui
        .ctx()
        .data_mut(|data| data.get_temp::<u64>(xy_reveal_id()))
        == Some(identity)
    {
        ui.ctx().data_mut(|data| data.remove::<u64>(xy_reveal_id()));
        ui.scroll_to_rect(ui.max_rect(), None);
    }
    // With nothing to draw, the strip still names its analysis and what it
    // is drawn against, on a row that closes it.
    let (Some(x_domain), Some(ordinal)) = (model.x_range, ordinal) else {
        if pane_header::against_tag_row(ui, model, &against, options.pane_chrome) {
            return true;
        }
        if model.x_range.is_none() && !model.reading && says_unread(ui, model) {
            return false;
        }
        let hint = match model.x_range {
            None if model.reading => SAMPLES_BEING_READ.to_owned(),
            None => NO_SAMPLES.to_owned(),
            Some(_) => format!("This analysis has no {} curves to plot", strip.unit),
        };
        well_hint(ui, &hint);
        return false;
    };
    let mut pane_exprs = route_expressions(host, model, &panes, &t);
    let exprs = std::mem::take(&mut pane_exprs[ordinal]);
    let pane = &panes[ordinal];
    let gutter = strip_gutter(ui, host, model);
    let frame = StripFrame {
        model,
        x_domain,
        linked_cursor_domain,
        options,
        gutter,
        window_slots: 1,
        several,
        strips: None,
        unplaced: &[],
        expression_rows: &[],
        top: false,
    };

    // The pane's legend row: its names and its scale, which the strip shares
    // with the pane it plots.
    let pane_range = pane_y_range(&mut host.session_mut().derived, model, &pane.traces, |_| {});
    let auto_y = pane_auto_y(pane_range, expressions_range(&exprs), &[]);
    let log_y_available = auto_y.is_some_and(|(minimum, maximum)| minimum > 0.0 && maximum > 0.0);
    let log_y = pane_log_y(host.session(), model, pane) && log_y_available;
    let cursor_a = (host.session().cursor_readout_active()
        && host.session().cursor_strip == Some(model.analysis_index))
    .then(|| {
        host.session()
            .cursors
            .a
            .map(|x| (x, options.readout, options.quantity))
    })
    .flatten();
    let input = pane_header::PaneHeader {
        height: WAVE_PANE_HEADER_HEIGHT.min(ui.available_height()),
        active,
        dimmed: several && !active,
        cursor_a,
        expressions: pane_expressions(host, model, (pane, &[]), &exprs, cursor_a, &t),
        abscissa: options
            .pane_chrome
            .then(|| abscissa_menu(host.session(), model, pane, Some(strip.abscissa.clone()))),
        arrange: false,
        folded_axes: Vec::new(),
        tag: true,
        against: Some(against),
        closable: options.pane_chrome,
    };
    let header = ui
        .push_id(("xy-strip-pane", identity), |ui| {
            host.pane_header(ui, model, pane, input)
        })
        .inner;
    if header.close_strip {
        return true;
    }
    for slot in header.toggle_expression {
        if !edits.toggle.contains(&slot) {
            edits.toggle.push(slot);
        }
    }
    edits.remove = edits.remove.or(header.remove_expression);
    if let Some(abscissa) = header.abscissa {
        repoint_xy_strip(host.session_mut(), index, abscissa);
        return false;
    }
    if ui.available_height() >= WAVE_MIN_PLOT_HEIGHT && (auto_y.is_some() || !exprs.is_empty()) {
        ui.push_id(("xy-strip-plot", identity), |ui| {
            super::xy::show(
                ui,
                host,
                super::xy::XyInput {
                    pane,
                    exprs: &exprs,
                    frame,
                    strip: index,
                    log_y: (log_y, log_y_available),
                },
            );
        });
    } else if ui.available_height() >= WAVE_MIN_PLOT_HEIGHT {
        no_value_to_draw(ui, host, model);
    }
    false
}

/// Plot the strip at `index` against `abscissa` instead. A strip that would
/// repeat another plot of the same curves gives way to it.
pub(crate) fn repoint_xy_strip(
    session: &mut ResultViewerState,
    index: usize,
    abscissa: rspice_results::visualization_document::Abscissa,
) {
    let Some(strip) = session.xy_strips.get(index) else {
        return;
    };
    let (analysis, unit) = (strip.analysis, strip.unit.clone());
    // The strip the reader worked in, or maximized, is still that strip.
    let (was, now) = (
        strip.key(),
        crate::session::XyStripKey {
            analysis,
            unit: unit.clone(),
            abscissa: abscissa.clone(),
        },
    );
    let focus = &mut session.xy_focus;
    for held in [&mut focus.active, &mut focus.maximized] {
        if held.as_ref() == Some(&was) {
            *held = Some(now.clone());
        }
    }
    if session
        .xy_strips
        .iter()
        .any(|held| held.is(analysis, &unit, &abscissa))
    {
        remove_xy_strip(session, index);
        return;
    }
    let strip = &mut session.xy_strips[index];
    strip.abscissa = abscissa;
    strip.x_view = None;
    // Another quantity is read on a linear axis until the reader asks.
    strip.log_x = false;
}

/// At most this share of a strip goes to event lanes when it also has panes;
/// more lanes than fit scroll within it.
const EVENT_LANE_SHARE: f32 = 0.5;

/// The strip's axes with no room beside its plot, each named by its unit
/// and its curves, for its trace list.
fn folded_axes(model: &StripModel, pane: &UnitPane, gutter: Gutter) -> Vec<String> {
    pane.secondary
        .iter()
        .take(gutter.measured)
        .skip(gutter.kept)
        .map(|axis| {
            let unit = if axis.unit.is_empty() {
                pane_view::NO_UNIT
            } else {
                axis.unit
            };
            let names: Vec<&str> = axis
                .traces
                .iter()
                .filter_map(|index| model.traces.get(*index).map(|trace| trace.name.as_str()))
                .collect();
            format!("{unit} axis: {}", names.join(", "))
        })
        .collect()
}

/// The time axis the strip's panes are drawn on, for the bands above them.
fn event_frame(
    host: &impl StackHost,
    model: &StripModel,
    (x_domain, gutter): ((f64, f64), Gutter),
) -> EventLaneFrame {
    EventLaneFrame {
        row_scale: 1.0,
        x_range: shared_x_view(host.session(), model.analysis_key).unwrap_or(x_domain),
        left_margin: gutter.width(),
        name_width: gutter.name,
        right_margin: gutter.right_margin(),
    }
}

/// Draw the strip's event-marker strip at its top, when the run has any
/// marker, and return the height it took.
fn event_marker_band(
    ui: &mut Ui,
    host: &mut impl StackHost,
    model: &StripModel,
    domain: ((f64, f64), Gutter),
) -> f32 {
    let available = ui.available_rect_before_wrap().height().max(0.0);
    let height = host.event_marker_height(model).max(0.0).min(available);
    if height <= 0.0 {
        return 0.0;
    }
    let frame = event_frame(host, model, domain);
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), height),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_height(height);
            host.show_event_markers(ui, model, frame);
        },
    );
    height
}

/// Draw the logic and bus lanes on the panes' time axis. Return their height including the seam.
fn event_lane_band(
    ui: &mut Ui,
    host: &mut impl StackHost,
    model: &StripModel,
    domain: ((f64, f64), Gutter),
    (pane_count, wanted): (usize, f32),
    t: &Tokens,
) -> f32 {
    if wanted <= 0.0 {
        return 0.0;
    }
    let available = ui.available_rect_before_wrap().height().max(0.0);
    let cap = if pane_count == 0 {
        (available - WAVE_SHARED_X_HEIGHT).max(0.0)
    } else {
        available * EVENT_LANE_SHARE
    };
    if cap <= 0.0 {
        return 0.0;
    }
    // The bus header and its bits share a scroll area in both workspaces.
    // Keep the ruler outside it even when the last bus expands past the bottom.
    let row_scale = host
        .session()
        .lane_spacing
        .scale(wanted, cap, pane_count == 0);
    let height = if pane_count == 0 {
        cap
    } else {
        (wanted * row_scale).min(cap)
    };
    let frame = EventLaneFrame {
        row_scale,
        ..event_frame(host, model, domain)
    };
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), height),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_height(height);
            egui::ScrollArea::vertical()
                .id_salt(("event-lanes", model.analysis_index))
                .max_height(height)
                .min_scrolled_height(height)
                .auto_shrink([false, false])
                .show(ui, |ui| host.show_event_lanes(ui, model, frame))
                .noted(ui.ctx());
        },
    );
    if pane_count == 0 {
        return height;
    }
    let (seam, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().rect_filled(seam, 0.0, t.color.canvas_grid);
    height + 1.0
}

/// Whether `expression` reads on an axis of `pane` after its first. The others, and any real
/// lane's steps, read against the first.
pub(super) fn reads_on_another_axis(pane: &UnitPane, expression: &ResolvedExpr) -> bool {
    expression.slot != usize::MAX
        && pane
            .secondary
            .iter()
            .any(|axis| axis.expressions.contains(&expression.slot))
}

/// Whether `pane`, whose curves hold a value above zero where `available`, is drawn over
/// decades: a logarithmic axis draws a pane's positive values, and one with none has nothing to
/// draw on it.
pub(super) fn log_y_drawn(
    session: &mut ResultViewerState,
    model: &StripModel,
    pane: &UnitPane,
    available: bool,
) -> bool {
    settle_pane_log_y(session, model, pane, available);
    pane_log_y(session, model, pane) && available
}

/// The expressions `drawn` on `model`'s panes as the rows their readouts
/// read, while something asks for them: a marker stands on one, or the
/// pointer is over the strip and may place one. Empty otherwise.
fn marked_expressions(
    ui: &Ui,
    session: &ResultViewerState,
    model: &StripModel,
    drawn: &[Vec<ResolvedExpr>],
) -> Vec<StripTrace> {
    let Some(list) = session.analysis_exprs.get(&model.analysis_key) else {
        return Vec::new();
    };
    let asked = ui.rect_contains_pointer(ui.max_rect())
        || session
            .strip_markers(model.analysis_key)
            .any(|marker| marker.anchor().trace.is_expression());
    if list.is_empty() || !asked {
        return Vec::new();
    }
    // A digital signal drawn as a step has no expression of its own.
    let drawn = drawn
        .iter()
        .flatten()
        .filter(|drawn| drawn.slot < list.len());
    model.expression_rows(list, drawn.cloned())
}

fn show_unit_pane(
    ui: &mut Ui,
    host: &mut impl StackHost,
    pane: &UnitPane,
    exprs: &[ResolvedExpr],
    frame: StripFrame<'_>,
    edits: &mut ExpressionEdits,
    cursor_tabs: plot::CursorTabs,
) {
    let StripFrame {
        model,
        x_domain,
        linked_cursor_domain,
        options,
        gutter,
        window_slots,
        several,
        strips,
        unplaced,
        expression_rows,
        top,
    } = frame;
    let t = Tokens::get(ui.ctx());
    let presentation = options.readout;
    let quantity_policy = options.quantity;
    let interpolation = cursor_interpolation(presentation.cursor_interpolation());
    let all_exprs = exprs;
    let (secondary_exprs, exprs): (Vec<&ResolvedExpr>, Vec<&ResolvedExpr>) = exprs
        .iter()
        .partition(|expr| reads_on_another_axis(pane, expr));
    let exprs: Vec<ResolvedExpr> = exprs.into_iter().cloned().collect();
    let exprs = exprs.as_slice();

    // Over the whole record: whether the pane draws anything at all, and
    // whether anything it draws could stand on a logarithmic axis.
    let mut extrema_samples = 0;
    host.session_mut()
        .derived
        .wake_on_measured_extents(ui.ctx());
    let mut whole = pane_trace_extremes(
        &mut host.session_mut().derived,
        model,
        &pane.traces,
        None,
        |count| extrema_samples += count,
    );
    for expression in exprs {
        whole.absorb(expression_extremes(
            &mut host.session_mut().derived,
            expression,
            None,
        ));
    }
    let specification_limits = if host.session().show_spec_limits {
        host.specification_limits(model, pane, &t)
    } else {
        Vec::new()
    };
    let comparison = host.comparison_marks(model, pane, exprs, &t);
    let log_y_available = whole.positive_range().is_some();
    let log_y = log_y_drawn(host.session_mut(), model, pane, log_y_available);
    let pane_key = WavePanePresentationKey {
        analysis: model.analysis_key,
        unit: pane.unit.to_owned(),
    };
    // A strip drawn against a signal shares its pane's key: while the reader
    // works in it, this pane is not the active one.
    let active = host.session().active_wave_pane.as_ref() == Some(&pane_key)
        && host.session().active_xy_strip().is_none();
    let cursor_a = (host.session().cursor_readout_active()
        && host.session().cursor_strip == Some(model.analysis_index))
    .then(|| {
        host.session()
            .cursors
            .a
            .map(|x| (x, options.readout, options.quantity))
    })
    .flatten();
    let input = pane_header::PaneHeader {
        height: WAVE_PANE_HEADER_HEIGHT.min(ui.available_height()),
        active,
        dimmed: several && !active,
        cursor_a,
        expressions: pane_expressions(host, model, (pane, unplaced), all_exprs, cursor_a, &t),
        abscissa: options
            .pane_chrome
            .then(|| abscissa_menu(host.session(), model, pane, None)),
        arrange: options.pane_chrome,
        folded_axes: folded_axes(model, pane, gutter),
        tag: options.pane_chrome && top,
        against: None,
        closable: options.pane_chrome && window_slots > 1,
    };
    let header = host.pane_header(ui, model, pane, input);
    if let Some(strips) = header.arrange {
        super::strip_drag::arrange(host, model, Ok(strips));
    }
    if header.close_strip {
        close_strip(host.session_mut(), model);
    }
    for slot in header.toggle_expression {
        if !edits.toggle.contains(&slot) {
            edits.toggle.push(slot);
        }
    }
    edits.remove = edits.remove.or(header.remove_expression);
    if let Some(abscissa) = header.abscissa {
        open_xy_strip(ui.ctx(), host.session_mut(), model, pane, abscissa);
    }

    // The automatic fit follows the X window: a zoom in time refits Y to
    // what the window shows, until the reader pins a Y range of their own.
    let window = shared_x_view(host.session(), model.analysis_key).unwrap_or(x_domain);
    let auto_y = pane_fit(
        &mut host.session_mut().derived,
        model,
        &PaneFit {
            traces: &pane.traces,
            expressions: exprs,
            limits: &specification_limits,
            window,
            log: log_y,
        },
        |count| extrema_samples += count,
    );
    host.note_sample_reads(0, extrema_samples);
    // A difference's tolerance band stays in view with the difference.
    let auto_y = match (auto_y, comparison.tolerance.as_ref().filter(|_| !log_y)) {
        (Some((low, high)), Some(band)) => {
            Some(band.extremes().map_or((low, high), |(bottom, top)| {
                (low.min(bottom), high.max(top))
            }))
        }
        (auto_y, _) => auto_y,
    };
    let no_level = whole
        .range()
        .is_none()
        .then(|| no_level::of_pane(model, &pane.traces, |name| host.shown_name(name)))
        .flatten();
    let auto_y = auto_y.or(no_level.as_ref().map(|_| no_level::RULED_LEVELS));
    let Some((auto_y0, auto_y1)) = auto_y else {
        // A pane with nothing plotted is its header alone; the hint is for a
        // pane whose plotted traces hold no finite value to fit.
        if ui.available_height() >= WAVE_MIN_PLOT_HEIGHT {
            no_value_to_draw(ui, host, model);
        }
        return;
    };
    if ui.available_height() < WAVE_MIN_PLOT_HEIGHT {
        return;
    }

    // User zoom/pan overrides the automatic fit per axis, per pane.
    let pane_view =
        host.session()
            .analysis_plot_view_pane(ResultViewer::Waves, model.analysis_key, pane.slot);
    let (x0, x1) = window;
    let family_envelopes = host
        .session()
        .show_family_envelope
        .then(|| host.family_envelopes(model, pane));
    let family_envelopes: &[extent::FamilyEnvelopeSeries] = family_envelopes
        .as_deref()
        .map_or(&[], FamilyEnvelopePlan::series);
    let pane_key = WavePanePresentationKey {
        analysis: model.analysis_key,
        unit: pane.unit.to_owned(),
    };
    let model_cursor_domain = model.cursor_domain();
    let cursor_domain_matches = linked_cursor_domain == Some(&model_cursor_domain);
    let cursors = (host.session().cursor_strip == Some(model.analysis_index)
        || (host.session().linked_cursors && cursor_domain_matches))
        .then_some(host.session().cursors);
    // A click on a strip the pair does not stand on starts the pair afresh
    // there, so it places A however many cursors stood elsewhere.
    let places_a = cursors.is_none() || host.session().cursor_a_is_next();
    let margins = host.margin_marks(model, pane, &t);
    let curves = StripCurves {
        model,
        expressions: expression_rows,
    };
    let presented: Vec<pane_view::MarkerPresentation<'_>> = host
        .session()
        .strip_markers(model.analysis_key)
        .map(|marker| pane_view::MarkerPresentation {
            anchor: marker.anchor(),
            x: marker_x(curves, host.session(), marker).unwrap_or_else(|seed| seed),
            kind: marker.kind(),
            color: marker_color(marker.kind(), &t),
            label: marker_label(marker),
        })
        .collect();
    let mut markers = pane_view::plot_markers(
        model,
        (&pane.traces, expression_rows, exprs),
        interpolation,
        presented.iter().cloned(),
        true,
    );
    let secondary_axis_exprs: Vec<Vec<ResolvedExpr>> = pane
        .secondary
        .iter()
        .map(|axis| {
            secondary_exprs
                .iter()
                .filter(|expr| axis.expressions.contains(&expr.slot))
                .map(|expr| (*expr).clone())
                .collect()
        })
        .collect();
    // The markers on the curves of the strip's other axes, each at its value
    // on its own axis.
    let secondary_markers: Vec<Vec<plot::Marker>> = pane
        .secondary
        .iter()
        .zip(&secondary_axis_exprs)
        .map(|(axis, drawn)| {
            pane_view::plot_markers(
                model,
                (&axis.traces, expression_rows, drawn),
                interpolation,
                presented.iter().cloned(),
                false,
            )
        })
        .collect();
    markers.extend(margins.markers);
    // Each axis after the first fits the curves it reads, over the same
    // window, until the reader pins a range of its own on it.
    let mut secondary_samples = 0;
    let secondary: Vec<pane_view::SecondaryPlot<'_>> = pane
        .secondary
        .iter()
        .zip(&secondary_axis_exprs)
        .zip(secondary_markers)
        .filter_map(|((axis, axis_exprs), markers)| {
            let fitted = pane_fit(
                &mut host.session_mut().derived,
                model,
                &PaneFit {
                    traces: &axis.traces,
                    expressions: axis_exprs,
                    limits: &[],
                    window,
                    log: false,
                },
                |count| secondary_samples += count,
            );
            let pinned = host
                .session()
                .analysis_plot_view_pane(ResultViewer::Waves, model.analysis_key, axis.slot)
                .y;
            Some(pane_view::SecondaryPlot {
                unit: axis.unit,
                traces: &axis.traces,
                standing: pane_standing(host.session_mut(), model, &axis.traces),
                expressions: axis_exprs,
                range: pinned.or(fitted)?,
                slot: axis.slot,
                markers,
            })
        })
        .collect();
    host.note_sample_reads(0, secondary_samples);
    // With more than one axis, each says whose it is: the first sets its
    // labels in its curves' colour when they share one, and otherwise
    // carries a swatch of each beside its unit.
    let primary_colours = if secondary.is_empty() {
        Vec::new()
    } else {
        super::axes::axis_colours(
            pane.traces
                .iter()
                .filter_map(|index| model.traces.get(*index).map(|trace| trace.color))
                .chain(exprs.iter().map(|expr| expr.color)),
        )
    };
    let y_ink = match primary_colours.as_slice() {
        [only] => Some(*only),
        _ => None,
    };
    let input = pane_view::PanePlot {
        x_range: (x0, x1),
        x_bounds: Some(x_domain),
        auto_y: (auto_y0, auto_y1),
        y_view: pane_view.y,
        log_y,
        left_margin: gutter.width(),
        readout: presentation,
        quantity: quantity_policy,
        minor_grid: host.session().show_minor_grid,
        trace_width: options.trace_width,
        horizontal_cursors: host.session().pane_horizontal_cursors(&pane_key),
        horizontal_cursor_interactive: host.session().horizontal_cursor_placement_enabled(),
        cursors,
        cursor_tabs,
        specification_limits,
        markers,
        references: margins.references,
        comparison,
        expressions: exprs,
        expression_rows,
        family_envelopes,
        find_nearest: host.session().marker_tool.is_armed()
            || host.session().trace_pick.is_armed()
            || (host.session().cursor_placement_enabled() && places_a),
        secondary: &secondary,
        right_margin: gutter.right_margin(),
        y_ink,
        strips,
        standing: pane_standing(host.session_mut(), model, &pane.traces),
    };
    let drawn = pane_view::show_plot(ui, &mut host.session_mut().cache, model, pane, input);
    let y_labels_width = drawn.y_labels_width;
    let response = drawn.response;
    if let Some(why) = &no_level {
        no_level::show(ui, response.plot_rect, why);
    }
    note_plot_stop(ui.ctx(), response.response.id);
    let plot_choice = plot_menu(
        ui,
        host,
        model,
        pane,
        (&response.response, drawn.context.as_ref()),
        (options.pane_chrome, window),
        (log_y, log_y_available),
    );
    // The first axis names its unit on its top label; with curves of
    // several colours, their swatches stand beside it.
    if primary_colours.len() > 1
        && let Some(caption) = response.y_caption
    {
        // As many swatches as the first axis' column has room for beside
        // its unit.
        let room = caption.left() - (response.plot_rect.left() - gutter.value);
        let fit = primary_colours
            .len()
            .min((room / super::axes::swatches_width(1)).floor().max(0.0) as usize);
        super::axes::paint_swatches(
            ui.painter(),
            &primary_colours[..fit],
            (caption.left(), false),
            caption.center().y,
        );
    }
    let axes_response = super::axes::secondary_axes(
        ui,
        model,
        &secondary,
        (response.plot_rect, gutter, y_labels_width),
        &t,
    );
    let room = super::axes::AxisRoom {
        label_margin: response.label_margin,
        ..if secondary.is_empty() {
            super::axes::AxisRoom::default()
        } else {
            axes_response.room
        }
    };
    super::axes::note_room(ui.ctx(), model.analysis_key, room);
    let secondary_views = axes_response.ranges;
    note_pane_frame(
        ui.ctx(),
        PaneFrame {
            analysis: model.analysis_key,
            unit: pane.unit.to_owned(),
            plot: response.plot_rect,
            x: response.axes.0,
            x_scale: response.scales.0,
        },
    );
    if let Some(hover) = &drawn.hover {
        host.session_mut().plot_pointer = Some(crate::session::PlotPointer {
            analysis: model.analysis_key,
            unit: pane.unit.to_owned(),
            x: hover.x,
            y: hover.y,
            trace: hover.trace.map(|trace| anchor_key(model, trace)),
            marked: hover.marked.map(|trace| anchor_key(model, trace)),
        });
    }
    super::notes::show(
        ui,
        host,
        model,
        pane,
        &super::notes::NoteFrame::of(&response, model, log_y, &secondary, interpolation),
    );
    // A pane becomes the active one when the reader acts on it: a click, a
    // drag, a cursor placed. Pointing at it is not acting on it, and a pane
    // that took the instrument's actions as the pointer crossed it handed
    // them to whichever pane lay between the reader's pane and the toolbar.
    if response.response.clicked()
        || response.response.secondary_clicked()
        || response.response.drag_started()
        || response.response.dragged()
        || response.clicked_x.is_some()
        || response.horizontal_cursor.is_some()
    {
        host.session_mut().active_wave_pane = Some(pane_key.clone());
    }
    if let Some((slot, y)) = response.horizontal_cursor {
        host.session_mut().set_horizontal_cursor(pane_key, slot, y);
    }

    // A form waiting for a trace takes the click first: the reader asked to
    // pick a curve, and a cursor moving under it would be a second answer.
    if host.session().trace_pick.is_armed() {
        if response.response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        // The pane finds the nearest curve only for a click.
        if let Some(trace) = drawn.nearest_trace {
            host.session_mut().trace_pick.take(trace);
        }
    } else if let Some(clicked_x) = response.clicked_x
        && host.session().marker_tool.is_armed()
    {
        // The marker tool takes the click when armed: one click cannot both
        // annotate and move a cursor, and the armed chip says which it will do.
        if let Some(trace) = drawn.nearest_marked {
            // The pane being drawn owns the marker, and placing one is the
            // first half of saying what it means, so the dialog opens on it.
            host.place_marker(model, trace, clicked_x);
        }
    } else if let Some(clicked_x) = response.clicked_x
        && host.session().cursor_placement_enabled()
    {
        let nearest_anchor =
            places_a.then(|| drawn.nearest_trace.map(|trace| anchor_key(model, trace)));
        let results = host.session_mut();
        if cursors.is_none() {
            results.cursors = CursorPair::default();
        }
        results.cursor_strip = Some(model.analysis_index);
        if places_a {
            results.cursor_a_anchor = nearest_anchor.flatten();
        }
        if let Some(placed) = results.cursors.place(clicked_x) {
            results.stepping_cursor = placed;
        }
    }
    // A cursor dragged by its line moves as one dragged by its ruler box.
    if let Some((cursor, x)) = response.cursor_drag {
        let session = host.session_mut();
        session.cursors.set(cursor, x);
        if cursor == CursorId::A {
            session.cursor_a_anchor = None;
        }
        session.stepping_cursor = cursor;
    }

    // The pane's Y scale turns from its plot's menu, its Y axis' included,
    // and the automatic fit is read again on the other scale.
    if plot_choice == Some(super::plot_menu::PlotChoice::LogY) {
        host.session_mut()
            .analysis_plot_view_pane_mut(ResultViewer::Waves, model.analysis_key, pane.slot)
            .y = None;
        set_pane_log_y(host.session_mut(), model, pane, !log_y);
        ui.ctx().request_repaint();
    }
    let fit = plot_choice == Some(super::plot_menu::PlotChoice::Fit);
    if let Some(choice) = plot_choice.filter(|_| !fit) {
        act_on_plot_choice(ui, host, model, pane, choice);
    }
    if response.view.reset || fit {
        // A fit reaches every axis the strip reads: its first and the
        // columns beside it.
        set_shared_x_view(host.session_mut(), model.analysis_key, None);
        for slot in std::iter::once(pane.slot).chain(secondary.iter().map(|axis| axis.slot)) {
            host.session_mut()
                .analysis_plot_view_pane_mut(ResultViewer::Waves, model.analysis_key, slot)
                .y = None;
        }
    } else if response.view.any() {
        if response.view.x_fitted {
            set_shared_x_view(host.session_mut(), model.analysis_key, None);
        } else if let Some(x) = response.view.x {
            set_shared_x_view(host.session_mut(), model.analysis_key, Some(x));
        }
        let view = host.session_mut().analysis_plot_view_pane_mut(
            ResultViewer::Waves,
            model.analysis_key,
            pane.slot,
        );
        if let Some(y) = response.view.y {
            view.y = Some(y);
        }
    }

    for (slot, range) in secondary_views {
        host.session_mut()
            .analysis_plot_view_pane_mut(ResultViewer::Waves, model.analysis_key, slot)
            .y = range;
    }

    // Drawn last, over everything of the pane, so a cursor placed this frame
    // is read on it.
    if options.pane_chrome {
        super::cursor_box::show(
            ui,
            host,
            &super::cursor_box::BoxFrame {
                model,
                pane,
                expressions: all_exprs,
                strips: strips.map_or(std::slice::from_ref(model), |strips| strips.as_slice()),
                plot: &response,
                readout: presentation,
                quantity: quantity_policy,
            },
        );
    }
}

/// Draw the plot's menu over `plot`, kept where the right click that opened
/// it landed, and return what the reader chose from it. Opened from the
/// keyboard, it acts on the middle of `window`.
fn plot_menu(
    ui: &mut Ui,
    host: &mut impl StackHost,
    model: &StripModel,
    pane: &UnitPane,
    (plot, context): (&egui::Response, Option<&pane_view::PlotContext<'_>>),
    (chrome, window): (bool, (f64, f64)),
    log_y: (bool, bool),
) -> Option<super::plot_menu::PlotChoice> {
    use super::plot_menu::{MenuOffers, MenuPlace};
    let place_id = plot.id.with("plot-menu-place");
    if let Some(context) = context {
        let place = MenuPlace {
            x: context.x,
            y: context.y,
            trace: context.trace.and_then(|trace| {
                model
                    .traces
                    .iter()
                    .position(|held| std::ptr::eq(held, trace))
            }),
            values: context.values.clone(),
        };
        ui.data_mut(|data| data.insert_temp(place_id, place));
    }
    let place = ui
        .data(|data| data.get_temp::<MenuPlace>(place_id))
        .unwrap_or(MenuPlace {
            x: 0.5 * (window.0 + window.1),
            y: f64::NAN,
            trace: None,
            values: Vec::new(),
        });
    let against = chrome.then(|| abscissa_menu(host.session(), model, pane, None));
    let offers = MenuOffers {
        notes: host.offers_notes(model),
        cursors: host.session().any_cursor_placed(),
        cursor_values: chrome.then(|| {
            let session = host.session();
            (
                session
                    .cursor_box
                    .is_open(super::cursor_box::document_drawn(session)),
                session.cursor_readout_active(),
            )
        }),
        log_y: Some(log_y),
        forms_of: chrome
            .then(|| {
                let panes = model.unit_panes();
                panes.iter().position(|held| held.unit == pane.unit)
            })
            .flatten(),
        against: against.as_ref().map(|menu| {
            (
                menu,
                pane.quantity_unit(),
                plot.id.with("plot-against-draft"),
            )
        }),
    };
    let choice = crate::context_menu::context_menu(plot, |ui| {
        super::plot_menu::show(ui, model, &place, &offers)
    })
    .and_then(|inner| inner.inner);
    // "Plot against" from the command list opens the choices over the pane
    // it was asked for.
    let against_id = plot.id.with("plot-against-menu");
    let pane_key = WavePanePresentationKey {
        analysis: model.analysis_key,
        unit: pane.unit.to_owned(),
    };
    if host.session().plot_against_request.as_ref() == Some(&pane_key) {
        host.session_mut().plot_against_request = None;
        egui::Popup::open_id(ui.ctx(), against_id);
    }
    let against_choice = offers.against.and_then(|(menu, unit, draft_id)| {
        rspice_ui_kit::widgets::menu_popup_at(against_id, ui.ctx().clone(), plot, ui.layer_id())
            .layout(egui::Layout::top_down_justified(egui::Align::Min))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .open_memory(None)
            .show(|ui| {
                pane_header::abscissa_choices(
                    ui,
                    unit,
                    menu,
                    &|name: &str| name.to_owned(),
                    draft_id,
                )
            })
            .and_then(|inner| inner.inner)
    });
    if against_choice.is_some() {
        egui::Popup::close_id(ui.ctx(), against_id);
    }
    let choice = choice.or(against_choice.map(super::plot_menu::PlotChoice::PlotAgainst));
    choice.map(|choice| match choice {
        super::plot_menu::PlotChoice::CopyValues => {
            ui.ctx()
                .copy_text(super::plot_menu::copied_values(&place.values));
            super::plot_menu::PlotChoice::CopyValues
        }
        super::plot_menu::PlotChoice::Note(on_curve) => {
            let trace = on_curve.and_then(|index| model.traces.get(index));
            super::notes::begin(
                ui,
                host.session_mut(),
                model,
                pane,
                (place.x, place.y),
                trace,
            );
            super::plot_menu::PlotChoice::Note(on_curve)
        }
        super::plot_menu::PlotChoice::Cursor(cursor) => {
            place_cursor(host, model, cursor, place.x, place.trace);
            super::plot_menu::PlotChoice::Cursor(cursor)
        }
        super::plot_menu::PlotChoice::RemoveCursors => {
            host.session_mut().remove_all_cursors();
            super::plot_menu::PlotChoice::RemoveCursors
        }
        super::plot_menu::PlotChoice::CursorValues(open) => {
            let session = host.session_mut();
            let document = super::cursor_box::document_drawn(session);
            session.cursor_box.set_open(document, open);
            super::plot_menu::PlotChoice::CursorValues(open)
        }
        super::plot_menu::PlotChoice::Marker(index) => {
            if let Some(trace) = model.traces.get(index) {
                host.place_marker(model, trace, place.x);
            }
            super::plot_menu::PlotChoice::Marker(index)
        }
        other => other,
    })
}

/// Do what the plot's menu was asked beyond what [`plot_menu`] does itself.
fn act_on_plot_choice(
    ui: &Ui,
    host: &mut impl StackHost,
    model: &StripModel,
    pane: &UnitPane,
    choice: super::plot_menu::PlotChoice,
) {
    match choice {
        super::plot_menu::PlotChoice::Calculator(index) => {
            if let Some(trace) = model.traces.get(index) {
                host.send_to_calculator(model, trace);
            }
        }
        super::plot_menu::PlotChoice::PlotAgainst(abscissa) => {
            open_xy_strip(ui.ctx(), host.session_mut(), model, pane, abscissa);
        }
        super::plot_menu::PlotChoice::ShowAs(strips) => {
            super::strip_drag::arrange(host, model, Ok(strips));
        }
        _ => {}
    }
}

/// Put `cursor` at `x` on `model`'s strip, as a click there places one: a
/// pair standing on another strip starts afresh here, and A rides the
/// curve nearest the click.
fn place_cursor(
    host: &mut impl StackHost,
    model: &StripModel,
    cursor: CursorId,
    x: f64,
    nearest: Option<usize>,
) {
    let anchor = nearest
        .and_then(|index| model.traces.get(index))
        .map(|trace| anchor_key(model, trace));
    let session = host.session_mut();
    if session.cursor_strip != Some(model.analysis_index) {
        session.cursors = CursorPair::default();
    }
    session.cursor_strip = Some(model.analysis_index);
    session.cursors.set(cursor, x);
    if cursor == CursorId::A {
        session.cursor_a_anchor = anchor;
    }
    session.stepping_cursor = cursor;
}

/// Plot the `unit` pane's curves of `model` against `abscissa` in a strip of
/// their own after `model`'s, as ViVA's YvsY makes a new graph; the strip
/// drawn against the sweep stays as it was. A plot the stack already shows
/// is brought into view rather than made twice. Either way it is the strip
/// the reader works in.
pub(crate) fn open_xy_strip(
    ctx: &egui::Context,
    session: &mut ResultViewerState,
    model: &StripModel,
    pane: &UnitPane,
    abscissa: rspice_results::visualization_document::Abscissa,
) {
    let analysis = model.analysis_key;
    let unit = pane.axis;
    let index = match session
        .xy_strips
        .iter()
        .position(|strip| strip.is(analysis, unit, &abscissa))
    {
        Some(index) => index,
        None => {
            session
                .xy_strips
                .push(XyStrip::new(analysis, unit, abscissa.clone()));
            session.xy_strips.len() - 1
        }
    };
    session.activate_xy_strip(
        index,
        WavePanePresentationKey {
            analysis,
            unit: pane.unit.to_owned(),
        },
    );
    ctx.data_mut(|data| {
        data.insert_temp(
            xy_reveal_id(),
            super::stable_hash(&(analysis, unit, &abscissa)),
        );
    });
    ctx.request_repaint();
}

/// Where the stack notes the strip it was asked to bring into view.
fn xy_reveal_id() -> egui::Id {
    egui::Id::new("rspice.results.xy-strip.reveal")
}

/// What a pane's curves may be plotted against: any of the strip's signals
/// (the pane's own first) or its expressions.
pub(crate) fn abscissa_menu(
    session: &ResultViewerState,
    model: &StripModel,
    pane: &UnitPane,
    current: Option<rspice_results::visualization_document::Abscissa>,
) -> pane_header::AbscissaMenu {
    // A strip can hold a hundred thousand signals and this is asked on
    // every frame, so each unit's list is found once a revision of the
    // strip and shared.
    let unit = pane.quantity_unit();
    let held = model.abscissa_signals.get_or_init(|| {
        let mut units: Vec<String> = model
            .unit_panes()
            .iter()
            .map(|pane| pane.quantity_unit().to_owned())
            .collect();
        units.sort_unstable();
        units.dedup();
        units
            .into_iter()
            .map(|unit| {
                let signals = signals_against(model, &unit);
                (unit, signals)
            })
            .collect()
    });
    let signals = held.iter().find(|(held, _)| held == unit).map_or_else(
        || signals_against(model, unit),
        |(_, signals)| Arc::clone(signals),
    );
    pane_header::AbscissaMenu {
        current,
        signals,
        expressions: session
            .analysis_exprs
            .get(&model.analysis_key)
            .into_iter()
            .flatten()
            .map(|expr| expr.text.clone())
            .collect(),
    }
}

/// The strip's signals by source name, each once, those in `unit` first.
fn signals_against(model: &StripModel, unit: &str) -> Arc<[String]> {
    let mut own = Vec::new();
    let mut others = Vec::new();
    // Each signal once, by its source name, a name not found by searching
    // the others.
    let mut seen = std::collections::HashSet::new();
    for trace in model.traces.iter().take(model.signal_trace_count) {
        if !matches!(
            trace.kind,
            super::TraceKind::Value | super::TraceKind::Real | super::TraceKind::Imaginary
        ) || !seen.insert(trace.source_waveform_name.as_str())
        {
            continue;
        }
        if model.trace_unit(trace) == unit {
            own.push(trace.source_waveform_name.clone());
        } else {
            others.push(trace.source_waveform_name.clone());
        }
    }
    own.extend(others);
    own.into()
}

#[cfg(test)]
mod tests;

/// The plots the stack drew in one pass, top to bottom.
#[derive(Clone, Default)]
struct PlotStops {
    pass: u64,
    plots: Vec<egui::Id>,
}

fn plot_stops_id() -> egui::Id {
    egui::Id::new("rspice.results.plot-stops")
}

/// Note a plot the stack drew this pass, after the ones above it.
pub(crate) fn note_plot_stop(ctx: &egui::Context, plot: egui::Id) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|data| {
        let stops = data.get_temp_mut_or_default::<PlotStops>(plot_stops_id());
        if stops.pass != pass {
            *stops = PlotStops {
                pass,
                plots: Vec::new(),
            };
        }
        stops.plots.push(plot);
    });
}

/// The plots of every strip and pane the stack drew this pass, top to
/// bottom: where F6 and Shift+F6 step inside the Results document before
/// they go on to the next part of the workbench. Empty in a pass that drew
/// no stack.
pub fn plot_stops(ctx: &egui::Context) -> Vec<egui::Id> {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|data| data.get_temp::<PlotStops>(plot_stops_id()))
        .filter(|stops| stops.pass == pass)
        .map(|stops| stops.plots)
        .unwrap_or_default()
}
