//! Unit-scoped waveform plot construction, retained readout and curve hit testing.

use super::navigation::model_x_axis;
use super::readout::{MAX_READOUT_BRANCHES, branch_tag};
use super::standing::{self, Rank, Standing};
use super::{
    ReadoutPolicy, StripModel, StripTrace, UnitPane, anchor_key, cursor_interpolation, stable_hash,
    trace_key,
};
use egui::Ui;
use rspice_results::family_projection::{FamilyPart, FamilyTraceStyle};
use rspice_results::result_presentation::{MarkerKind, ResultPart, WaveformPresentationKey};
use rspice_results::visualization_document::TraceStyle;
use rspice_results::waveform::SharedWaveformValues;
use rspice_ui_kit::palette::TRACE_HUES;
use rspice_ui_kit::plot::sample::{
    BranchSample, SweepShape, sample_at_with_shape, sample_branches_into,
};
use rspice_ui_kit::plot::{
    self, Axis, CursorPair, PlotSpec, SampleInterpolation, Trace, TraceLook, XScale,
};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;
use std::sync::Arc;

/// One expression trace resolved for plotting.
#[derive(Clone)]
pub struct ResolvedExpr {
    /// The expression's place in the strip's expression list, which is how
    /// it finds the pane its unit routed it to.
    pub slot: usize,
    pub x: SharedWaveformValues,
    pub y: SharedWaveformValues,
    /// What the expression's abscissa is, on the same terms as a waveform
    /// trace's: an expression over a reverse sweep is still a reverse sweep.
    pub shape: Arc<SweepShape>,
    pub color: egui::Color32,
    pub cache_key: ResultPart,
    pub label: String,
    pub y_extremes: Option<(f64, f64)>,
    pub family_style: Option<FamilyTraceStyle>,
    /// The family group it was evaluated on, as a trace's
    /// [`StripTrace::presentation_key`]; 0 outside a family.
    pub presentation_key: u64,
    /// How the signals it reads from other runs are read onto its axis,
    /// which its legend entry states: `Run 2, linear X`.
    pub reading: Option<String>,
}

/// The envelope of one family of curves in a pane: its members, folded per
/// screen column when the pane draws, into the band a large family draws as.
///
/// A family's members need not share a single abscissa: two Monte Carlo
/// trials of an adaptive transient step at different instants, so an
/// envelope read only where their samples coincide is a scatter of points
/// rather than a boundary. The fold reads each member's own stroke in every
/// column instead; see [`plot::DecimationCache::band`].
#[derive(Debug)]
pub struct FamilyEnvelopeSeries {
    /// The family's members, as indices into the strip model's traces.
    pub members: Vec<usize>,
}

pub fn apply_family_trace_style<'a>(
    mut trace: Trace<'a>,
    style: Option<FamilyTraceStyle>,
) -> Trace<'a> {
    let Some(style) = style else {
        return trace;
    };
    trace = trace.show_single_point();
    if let Some(ordinal) = style.dash_ordinal {
        trace = trace.dash_style(ordinal);
    }
    if let Some(ordinal) = style.marker_ordinal {
        trace = trace.marker_style(ordinal);
    }
    if let Some(width) = style.width_points {
        trace = trace.width(width);
    }
    trace
}

/// What a swatch needs to draw a strip trace the way its pane draws it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwatchStyle {
    pub palette_slot: Option<usize>,
    pub family_style: Option<FamilyTraceStyle>,
    pub ordinal: usize,
    /// The style the view gives the curve.
    pub style: TraceStyle,
}

impl SwatchStyle {
    pub fn of(trace: &StripTrace) -> Self {
        Self {
            palette_slot: trace.palette_slot,
            family_style: trace.family_style,
            ordinal: trace.waveform_index,
            style: trace.style,
        }
    }

    /// The curve's dash and marker, exactly as its pane resolves them, so a
    /// legend or readout swatch is the curve.
    pub fn look(&self, color_safe: bool) -> TraceLook {
        styled(
            strip_trace_cues(
                Trace::new(&[], &[], egui::Color32::PLACEHOLDER),
                self.palette_slot,
                self.family_style,
                self.ordinal,
            ),
            self.style,
        )
        .look(self.ordinal, color_safe)
    }
}

/// `plot` as the reader styled it: their width, dash, symbol and joining
/// where they chose one, its cues elsewhere.
pub(crate) fn styled(plot: Trace<'_>, style: TraceStyle) -> Trace<'_> {
    use rspice_results::visualization_document::{TraceDraw, TraceSymbol};
    use rspice_ui_kit::plot::{DrawMode, TraceMarkerShape};
    let plot = match style.width {
        Some(width) => plot.width(width.points()),
        None => plot,
    };
    let marker = style.symbol.map(|symbol| match symbol {
        TraceSymbol::None => None,
        TraceSymbol::Circle => Some(TraceMarkerShape::Circle),
        TraceSymbol::Square => Some(TraceMarkerShape::Square),
        TraceSymbol::Diamond => Some(TraceMarkerShape::Diamond),
        TraceSymbol::Triangle => Some(TraceMarkerShape::Triangle),
        TraceSymbol::Cross => Some(TraceMarkerShape::Cross),
        TraceSymbol::Plus => Some(TraceMarkerShape::Plus),
    });
    plot.chosen_look(style.dash.map(|dash| dash.pattern()), marker)
        .draw(match style.draw {
            TraceDraw::Line => DrawMode::Line,
            TraceDraw::Points => DrawMode::Points,
            TraceDraw::Steps => DrawMode::Steps,
            TraceDraw::Stems => DrawMode::Stems,
        })
}

/// A strip trace's plot curve with the cues its swatch reads: its family
/// style and a palette slot.
///
/// A curve whose colour came from its family's own policy has no slot in the
/// palette, and its colour-safe marker would otherwise come from its place in
/// the pane's draw order, which its legend chip cannot know: the curve drew
/// one symbol and its chip another. It takes its waveform's place in the hue
/// cycle instead, inside the first pass, so it draws solid when color-safe
/// traces are off.
fn strip_trace_cues(
    plot: Trace<'_>,
    palette_slot: Option<usize>,
    family_style: Option<FamilyTraceStyle>,
    waveform_index: usize,
) -> Trace<'_> {
    apply_family_trace_style(plot, family_style)
        .palette_slot(palette_slot.unwrap_or(waveform_index % TRACE_HUES))
}

/// The samples the curve of `trace`, the strip's `index`th, draws in
/// `color`: a stored trace's from its store's tiles, never its columns; one
/// held in memory from its columns; one in memory over a stored axis from the
/// read of that axis in `held`. `None` while that read is on its way.
fn curve_samples<'t>(
    trace: &'t StripTrace,
    index: usize,
    held: &'t std::collections::HashMap<
        usize,
        (
            rspice_results::waveform::HeldColumn,
            rspice_results::waveform::HeldColumn,
        ),
    >,
    color: egui::Color32,
) -> Option<Trace<'t>> {
    if trace.y.is_stored() {
        return Some(Trace::stored(&trace.x, &trace.y, color).show_single_point());
    }
    let (xs, ys): (&[f64], &[f64]) = match (trace.x.in_memory(), trace.y.in_memory()) {
        (Some(xs), Some(ys)) => (xs, ys),
        _ => {
            let (xs, ys) = held.get(&index)?;
            (xs, ys)
        }
    };
    Some(
        Trace::new(xs, ys, color)
            .shared(&trace.x, &trace.y)
            .show_single_point(),
    )
}

/// What `trace` is among its family's curves; a plain member outside one.
pub(crate) fn family_part(trace: &StripTrace) -> FamilyPart {
    trace.family_style.unwrap_or_default().part
}

/// `traces`, by their places among `model`'s, in the order they are stroked
/// over one another: a Monte Carlo study's nominals over its trials.
pub(crate) fn nominals_last(model: &StripModel, traces: &[usize]) -> Vec<usize> {
    let (nominals, mut others): (Vec<usize>, Vec<usize>) = traces.iter().partition(|index| {
        model
            .traces
            .get(**index)
            .is_some_and(|trace| family_part(trace) == FamilyPart::Nominal)
    });
    others.extend(nominals);
    others
}

/// The ink of `trace` before its place among others steps it back: a trial
/// beside its nominal is drawn fainter than its signal.
pub(crate) fn full_ink(trace: &StripTrace) -> egui::Color32 {
    match family_part(trace) {
        FamilyPart::Trial { .. } => trace.signal_color,
        FamilyPart::Member | FamilyPart::Nominal => trace.color,
    }
}

/// The ink of the band that stands for `members`: their quantity's own hue,
/// not the one a family encoding happened to colour the first; stepped back
/// as the trials are where a nominal is drawn over them.
fn band_ink(members: &[(usize, &StripTrace)]) -> egui::Color32 {
    let trial = members
        .iter()
        .find(|(_, trace)| matches!(family_part(trace), FamilyPart::Trial { .. }));
    match trial {
        Some((_, trial)) => trial.color,
        None => members[0].1.signal_color,
    }
}

/// The curves of `traces`, `model`'s, each with its place among those the
/// pane strokes, as they stand on `axis`. Run owns weight: overlay traces
/// keep the signal hue at reduced alpha and stroke, painted first so the
/// active run draws at full strength on top. One of a family `banded` is left
/// to its band unless it is `highlighted`.
fn pane_curves<'m>(
    model: &'m StripModel,
    traces: &[(usize, &'m StripTrace)],
    (standing, axis): (&Standing, plot::TraceAxis),
    (highlighted, banded): (&[usize], &std::collections::HashSet<usize>),
    held: &'m std::collections::HashMap<
        usize,
        (
            rspice_results::waveform::HeldColumn,
            rspice_results::waveform::HeldColumn,
        ),
    >,
    trace_width: f32,
) -> Vec<(Rank, Trace<'m>)> {
    let highlighted_members: Vec<&StripTrace> = highlighted
        .iter()
        .filter(|index| !banded.contains(*index))
        .filter_map(|index| model.traces.get(*index))
        .collect();
    // A member of the family a highlighted member belongs to.
    let sibling_of_highlight = |trace: &StripTrace| {
        trace.family_group_ordinal.is_some()
            && highlighted_members
                .iter()
                .any(|member| same_family(member, trace))
    };
    let mut curves = Vec::new();
    let drawn = traces
        .iter()
        .enumerate()
        .filter(|(_, (index, _))| !banded.contains(index) || highlighted.contains(index));
    for (at, (index, trace)) in drawn {
        // While one member of a family that is stroked member by member is
        // highlighted, its siblings step back to an overlay's weight: members
        // of one quantity share its hue, and a wider stroke alone is lost
        // among them. A nominal stays as it is, for a trial to be read
        // against, and its trials have stepped back already.
        let lifted = highlighted.contains(index) && !banded.contains(index);
        let sibling = !lifted
            && matches!(
                family_part(trace),
                FamilyPart::Member
                    | FamilyPart::Trial {
                        beside_nominal: false
                    }
            )
            && sibling_of_highlight(trace);
        let color = if trace.overlay || sibling {
            full_ink(trace).gamma_multiply(OVERLAY_ALPHA)
        } else if highlighted.contains(index) {
            full_ink(trace)
        } else {
            trace.color
        };
        // The reduction has to be told what the abscissa is. Without it a
        // reverse sweep vanished the moment it was zoomed — every window it
        // was asked for came back empty — and a hysteresis loop lost whichever
        // branch fell outside one contiguous index window.
        // A stored trace draws from its store's tiles, never its columns.
        let Some(samples) = curve_samples(trace, *index, held, color) else {
            continue;
        };
        let mut plot_trace = strip_trace_cues(
            samples
                .width(trace_width)
                .cache_key(trace_key(model, trace))
                .shape(&trace.shape),
            trace.palette_slot,
            trace.family_style,
            trace.waveform_index,
        );
        let width = trace
            .style
            .width
            .map_or(trace_width, |width| width.points());
        plot_trace = styled(plot_trace, trace.style);
        if trace.overlay {
            plot_trace = plot_trace.width(width * SECONDARY_TRACE_RATIO);
        }
        if lifted {
            plot_trace = plot_trace.width(width);
        }
        let rank = standing.rank((at, *index, trace), axis, highlighted.contains(index));
        curves.push((rank, plot_trace));
    }
    curves
}

/// How far apart, relative to their size, a fit's extremes may be and still
/// be one level: a node held steady differs from itself only in the rounding
/// of its solution, far below any tolerance a solver converges to.
pub(super) const FLAT_FIT_RELATIVE_SPAN: f64 = 1.0e-9;

/// The Y interval a pane fits itself to when the reader has not pinned one.
///
/// Everything the pane draws widens it: the traces, whatever expressions the
/// strip carries, and the specification limits — a bound drawn off the top of
/// the axis is a bound the reader cannot check against.
pub fn pane_auto_y(
    pane_range: Option<(f64, f64)>,
    expressions: Option<(f64, f64)>,
    limits: &[plot::LimitLine],
) -> Option<(f64, f64)> {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for (a, b) in pane_range.into_iter().chain(expressions) {
        lo = lo.min(a);
        hi = hi.max(b);
    }
    for limit in limits {
        lo = lo.min(limit.y);
        hi = hi.max(limit.y);
    }
    if !lo.is_finite() || !hi.is_finite() {
        None
    } else if hi - lo > FLAT_FIT_RELATIVE_SPAN * lo.abs().max(hi.abs()) {
        Some((lo, hi))
    } else if lo > 0.0 {
        Some((lo / 1.1, hi * 1.1))
    } else {
        Some((lo - 1.0, hi + 1.0))
    }
}

/// The Y interval a logarithmic pane fits itself to: the positive values its
/// curves draw, and its positive specification limits, padded by the same
/// share of the axis a linear fit is, in decades. A value at or below zero
/// has no place on the axis and leaves the fit alone.
pub fn pane_auto_log_y(
    positive: Option<(f64, f64)>,
    limits: &[plot::LimitLine],
) -> Option<(f64, f64)> {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for value in positive
        .into_iter()
        .flat_map(|(a, b)| [a, b])
        .chain(limits.iter().map(|limit| limit.y))
        .filter(|value| value.is_finite() && *value > 0.0)
    {
        lo = lo.min(value);
        hi = hi.max(value);
    }
    if lo > hi {
        return None;
    }
    let pad = (hi / lo).log10() * plot::FIT_HEADROOM;
    if !(pad > 0.0 && pad.is_finite()) || hi - lo <= FLAT_FIT_RELATIVE_SPAN * hi {
        return Some((lo / 1.1, hi * 1.1));
    }
    let factor = 10f64.powf(pad);
    Some((lo / factor, hi * factor))
}

/// The trace of `pane_traces` whose drawn curve passes closest to the pointer,
/// and how far from the pointer it passes on screen.
///
/// Two things make this the trace the reader is pointing at rather than an
/// approximation of it. The value is mapped to the screen through the pane's
/// own scale, which is the mapping the painter used — a linear guess on a
/// decade pane picks a curve the pointer is nowhere near. And a loop is
/// measured on every branch that reaches this abscissa, so clicking the return
/// leg of a hysteresis curve anchors to that curve rather than to whichever
/// neighbour happened to sit near its forward leg.
fn nearest_with_distance<'a>(
    pane_traces: impl IntoIterator<Item = &'a StripTrace>,
    x: f64,
    pointer_y: Option<f32>,
    plot_rect: egui::Rect,
    y_scale: XScale,
    (y0, y1): (f64, f64),
    interpolation: SampleInterpolation,
) -> Option<(&'a StripTrace, f32)> {
    let screen_y = |value: f64| -> Option<f32> {
        let fraction = y_scale.normalize(value, y0, y1);
        (value.is_finite() && fraction.is_finite())
            .then(|| plot_rect.bottom() - fraction as f32 * plot_rect.height())
    };
    let mut samples: Vec<BranchSample> = Vec::new();
    let mut best: Option<(&StripTrace, f32)> = None;
    for trace in pane_traces {
        // The ordinary sweep has one answer here and is spared the branch
        // walk; anything else is measured on every leg that reaches this
        // abscissa, so clicking the return leg of a loop finds that curve.
        let mut values: Vec<f64> = if trace.shape.is_single_ascending() {
            Vec::new()
        } else if let Some((xs, ys)) = trace.held() {
            sample_branches_into(&xs, &ys, &trace.shape, x, interpolation, &mut samples);
            samples.iter().map(|sample| sample.value).collect()
        } else {
            Vec::new()
        };
        if values.is_empty() {
            values.push(super::trace_value_at(trace, x, interpolation));
        }
        for value in values {
            let Some(y) = screen_y(value) else { continue };
            let distance = pointer_y.map_or(0.0, |pointer| (pointer - y).abs());
            if best.is_none_or(|(_, closest)| distance < closest) {
                best = Some((trace, distance));
            }
        }
    }
    best
}

/// The active-run trace whose drawn curve passes closest to the pointer, on
/// an axis of `y_scale` over `y0..y1` ([`nearest_with_distance`]).
pub fn nearest_drawn_trace<'a>(
    pane_traces: &[(usize, &'a StripTrace)],
    x: f64,
    pointer_y: Option<f32>,
    plot_rect: egui::Rect,
    y_scale: XScale,
    range: (f64, f64),
    interpolation: SampleInterpolation,
) -> Option<&'a StripTrace> {
    nearest_with_distance(
        own(pane_traces),
        x,
        pointer_y,
        plot_rect,
        y_scale,
        range,
        interpolation,
    )
    .map(|(trace, _)| trace)
}

/// Those of `traces` the run shown gave.
fn own<'a>(traces: &[(usize, &'a StripTrace)]) -> impl Iterator<Item = &'a StripTrace> {
    let traces = traces.iter().map(|(_, trace)| *trace);
    traces.filter(|trace| !trace.overlay)
}

/// The curves read on one added axis of a pane, by their index in the strip,
/// and the range that axis spans.
pub(crate) type AxisCurves<'a> = (Vec<(usize, &'a StripTrace)>, (f64, f64));

/// The curve nearest the pointer over every axis of a pane: the first on
/// its own scale, and each axis after it over its range, as each is drawn.
pub(crate) fn nearest_on_axes<'a>(
    first: &[(usize, &'a StripTrace)],
    others: &[AxisCurves<'a>],
    (x, pointer_y): (f64, Option<f32>),
    plot_rect: egui::Rect,
    (y_scale, range): (XScale, (f64, f64)),
    interpolation: SampleInterpolation,
) -> Option<&'a StripTrace> {
    std::iter::once(nearest_with_distance(
        own(first),
        x,
        pointer_y,
        plot_rect,
        y_scale,
        range,
        interpolation,
    ))
    .chain(others.iter().map(|(traces, range)| {
        nearest_with_distance(
            own(traces),
            x,
            pointer_y,
            plot_rect,
            XScale::Linear,
            *range,
            interpolation,
        )
    }))
    .flatten()
    .min_by(|a, b| a.1.total_cmp(&b.1))
    .map(|(trace, _)| trace)
}

/// One axis a marker can be read on: the traces and the expressions drawn on
/// it, its range and its scale.
type MarkedAxis<'a> = (&'a [usize], &'a [ResolvedExpr], (f64, f64), XScale);

/// The curve nearest the pointer of everything a pane draws, which is what a
/// marker can stand on: the traces of the run shown and of the others, and
/// the expressions, each on the axis it is read on. `rows` are the strip's
/// expressions.
fn nearest_marked<'a>(
    model: &'a StripModel,
    rows: &'a [StripTrace],
    axes: &[MarkedAxis<'_>],
    (x, pointer_y): (f64, Option<f32>),
    plot_rect: egui::Rect,
    interpolation: SampleInterpolation,
) -> Option<&'a StripTrace> {
    axes.iter()
        .filter_map(|&(traces, expressions, range, scale)| {
            nearest_with_distance(
                axis_curves(model, traces, rows, expressions).filter(|trace| trace.visible),
                x,
                pointer_y,
                plot_rect,
                scale,
                range,
                interpolation,
            )
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(trace, _)| trace)
}

/// The curves one axis of a pane reads: the strip's `traces`, and those of
/// `rows`, the strip's expressions, that are among the `expressions` drawn on
/// it.
fn axis_curves<'a, 'b>(
    model: &'a StripModel,
    traces: &'b [usize],
    rows: &'a [StripTrace],
    expressions: &'b [ResolvedExpr],
) -> impl Iterator<Item = &'a StripTrace> + use<'a, 'b> {
    let drawn = |row: &&StripTrace| {
        let mut drawn = expressions.iter();
        drawn.any(|expression| expression.cache_key.value() == row.presentation_key)
    };
    traces
        .iter()
        .filter_map(|&index| model.traces.get(index))
        .chain(rows.iter().filter(drawn))
}

/// A marker already selected by the host from its quick or retained store.
#[derive(Clone)]
pub struct MarkerPresentation<'a> {
    pub anchor: &'a WaveformPresentationKey,
    pub x: f64,
    pub kind: MarkerKind,
    pub color: egui::Color32,
    pub label: String,
}

/// Project source-anchored marker positions onto the exact sweep branches of
/// the curves one axis of a pane reads, its `traces` and its `expressions`,
/// each at its value on that axis. `rows` are the strip's expressions as
/// their readouts read them. The limit lines of markers that ride no curve
/// come with them when `limits` asks.
pub fn plot_markers<'a>(
    model: &StripModel,
    (traces, rows, expressions): (&[usize], &[StripTrace], &[ResolvedExpr]),
    interpolation: SampleInterpolation,
    markers: impl IntoIterator<Item = MarkerPresentation<'a>>,
    limits: bool,
) -> Vec<plot::Marker> {
    let mut projected = Vec::new();
    // Markers ride their anchored trace: Y is resampled here rather than
    // stored, so zoom, pan, and a re-run all leave the tag on the curve.
    for marker in markers {
        let color = marker.color;
        let label = marker.label;
        if !marker.kind.rides_a_trace() {
            // A spec constrains the X position, which every pane of the
            // strip shares — so it draws on all of them.
            if limits {
                projected.push(plot::Marker::limit_line(marker.x, color, label));
            }
            continue;
        }
        // A marker belongs to the pane that owns its trace's unit; the
        // other panes are a different scale and would misplace it.
        let Some(trace) = axis_curves(model, traces, rows, expressions)
            .find(|trace| anchor_key(model, trace) == *marker.anchor)
        else {
            continue;
        };
        // A loop has a value on each branch that reaches this X, and a tag on
        // only one of them points at half the evidence.
        let mut samples = Vec::new();
        if !trace.shape.is_single_ascending()
            && let Some((xs, ys)) = trace.held()
        {
            sample_branches_into(
                &xs,
                &ys,
                &trace.shape,
                marker.x,
                interpolation,
                &mut samples,
            );
        }
        if trace.shape.branch_count() <= 1 || samples.is_empty() {
            let y = model.trace_value(trace, marker.x, interpolation);
            if y.is_finite() {
                projected.push(plot::Marker::point(marker.x, y, color, label));
            }
            continue;
        }
        for sample in &samples {
            if !sample.value.is_finite() {
                continue;
            }
            projected.push(plot::Marker::point(
                marker.x,
                sample.value,
                color,
                format!("{label} {}", branch_tag(&trace.shape, sample.run)),
            ));
        }
    }

    projected
}

/// The stroke a run trace is drawn with unless the reader chose another.
pub const DEFAULT_TRACE_WIDTH: f32 = 1.8;

/// How much of its hue another run's curve keeps over the active run's.
pub(super) const OVERLAY_ALPHA: f32 = 0.40;

/// Overlays and expressions keep the shipped 1.4 : 1.8 proportion to the
/// active run's traces whatever width those are drawn at.
const SECONDARY_TRACE_RATIO: f32 = 1.4 / 1.8;

/// A family with more members than this in one pane draws them as the band
/// they occupy, with the member under the pointer stroked over it.
///
/// Past this many, overlapping members of one quantity stop reading one by
/// one, while each still costs a stroke of two points per pixel column on
/// every frame: five hundred Monte Carlo trials were 6.6 million vertices and
/// 80 ms a frame to tessellate before a single one of them could be told
/// apart. Sixty-four curves still stroke inside one 60 Hz frame on a laptop.
pub(crate) const FAMILY_BAND_MEMBERS: usize = 64;

/// The members of one family in a pane, when there are too many to stroke one
/// by one.
pub(crate) struct FamilyBand<'a> {
    pub(crate) members: Vec<(usize, &'a StripTrace)>,
    pub(crate) overlay: bool,
}

/// Whether two curves are members of one family: the same quantity of the
/// same run across the family's members (its Monte Carlo trials, `.step`
/// points or corners), drawn at the same weight.
pub(crate) fn same_family(member: &StripTrace, trace: &StripTrace) -> bool {
    member.run_id == trace.run_id
        && member.overlay == trace.overlay
        && member.kind == trace.kind
        && member.source_waveform_name == trace.source_waveform_name
}

/// Group a pane's family members by their family and keep the families too
/// large to stroke one by one. The active run and each overlay are judged on
/// their own, because each is drawn at its own weight.
///
/// Only a family folds into a band. Curves of different quantities are never
/// one band however many share a pane: a band says its members are one
/// quantity spread by what varied between them, which is false of unrelated
/// node voltages, so they are always stroked one by one. The nominal of a
/// band of trials is stroked over it, and is no part of it.
pub(crate) fn family_bands<'a>(pane_traces: &[(usize, &'a StripTrace)]) -> Vec<FamilyBand<'a>> {
    let mut families: Vec<FamilyBand<'a>> = Vec::new();
    for &(index, trace) in pane_traces {
        if trace.family_group_ordinal.is_none() || family_part(trace) == FamilyPart::Nominal {
            continue;
        }
        match families
            .iter_mut()
            .find(|family| same_family(family.members[0].1, trace))
        {
            Some(family) => family.members.push((index, trace)),
            None => families.push(FamilyBand {
                members: vec![(index, trace)],
                overlay: trace.overlay,
            }),
        }
    }
    families.retain(|family| family.members.len() > FAMILY_BAND_MEMBERS);
    families
}

/// Paint each family's band under the curves, through the same projection the
/// renderer strokes curves with.
pub(crate) fn paint_family_bands(
    painter: &egui::Painter,
    rect: egui::Rect,
    bands: &[(Arc<[[f64; 2]]>, egui::Color32)],
    y_scale: XScale,
    (y0, y1): (f64, f64),
) {
    let screen_y =
        |value: f64| rect.bottom() - (y_scale.normalize(value, y0, y1) as f32) * rect.height();
    for (band, color) in bands {
        let columns = band.len() as f32;
        let mut run: Vec<(egui::Pos2, egui::Pos2)> = Vec::new();
        for (column, [minimum, maximum]) in band.iter().enumerate() {
            let x = rect.left() + ((column as f32 + 0.5) / columns) * rect.width();
            let (top, bottom) = (screen_y(*maximum), screen_y(*minimum));
            if top.is_finite() && bottom.is_finite() {
                run.push((egui::pos2(x, top), egui::pos2(x, bottom)));
                continue;
            }
            if run.len() >= 2 {
                plot::paint_min_max_band(painter, &run, *color, 1.0);
            }
            run.clear();
        }
        if run.len() >= 2 {
            plot::paint_min_max_band(painter, &run, *color, 1.0);
        }
    }
}

/// How far apart, in device pixels, two members' strokes may stand in every
/// column of the window and still be one curve.
///
/// Strokes less than a device pixel apart land on the same pixels: the last
/// one drawn covers the others and no reader can tell them apart, so the
/// legend naming them apart would name colours the plot does not show.
pub(crate) const COINCIDENT_DEVICE_PIXELS: f32 = 1.0;

/// The families among `traces` whose drawn members all coincide with the
/// first of them in the window: each family's members by their places among
/// the strip's traces, the one the legend names first leading. A family of
/// one drawn member is no such family. `envelope` gives a member's span in
/// each column of the window, and `apart` how many device pixels two values
/// stand apart on the pane's axis.
pub(crate) fn coincident_families(
    traces: &[(usize, &StripTrace)],
    skip: &std::collections::HashSet<usize>,
    mut envelope: impl FnMut(&[(usize, &StripTrace)]) -> Arc<[[f64; 2]]>,
    apart: impl Fn(f64, f64) -> f32,
) -> Vec<Vec<usize>> {
    let mut families: Vec<Vec<(usize, &StripTrace)>> = Vec::new();
    for &(index, trace) in traces {
        if !trace.visible
            || trace.overlay
            || trace.family_group_ordinal.is_none()
            || skip.contains(&index)
        {
            continue;
        }
        match families
            .iter_mut()
            .find(|family| same_family(family[0].1, trace))
        {
            Some(family) => family.push((index, trace)),
            None => families.push(vec![(index, trace)]),
        }
    }
    families
        .into_iter()
        .filter(|family| family.len() >= 2)
        .filter_map(|mut family| {
            super::header::sweep_members_in_value_order(&mut family, |(_, trace)| {
                trace.source_waveform_name.as_str()
            });
            let lead = envelope(&family[..1]);
            family[1..]
                .iter()
                .all(|member| {
                    envelopes_coincide(&lead, &envelope(std::slice::from_ref(member)), &apart)
                })
                .then(|| family.iter().map(|(index, _)| *index).collect())
        })
        .collect()
}

/// Whether two curves' spans over the same columns stand under
/// [`COINCIDENT_DEVICE_PIXELS`] apart in every column, both ends of each,
/// with nothing drawn by one where the other draws nothing.
pub(crate) fn envelopes_coincide(
    a: &[[f64; 2]],
    b: &[[f64; 2]],
    apart: impl Fn(f64, f64) -> f32,
) -> bool {
    let drawn = |column: &[f64; 2]| column[0].is_finite() && column[1].is_finite();
    a.len() == b.len()
        && a.iter().any(drawn)
        && a.iter().zip(b).all(|(p, q)| match (drawn(p), drawn(q)) {
            (true, true) => {
                apart(p[0], q[0]) < COINCIDENT_DEVICE_PIXELS
                    && apart(p[1], q[1]) < COINCIDENT_DEVICE_PIXELS
            }
            (false, false) => true,
            _ => false,
        })
}

/// Where a pane keeps the families it last found coinciding, for its legend
/// and its trace list to name as one.
fn coincident_id(analysis: super::AnalysisPresentationKey, unit: &str) -> egui::Id {
    egui::Id::new(("coincident family members", analysis, unit))
}

/// The families the pane of `unit` last found coinciding, each by its
/// members' places among the strip's traces, the lead first.
pub(crate) fn coincident_members(
    ctx: &egui::Context,
    analysis: super::AnalysisPresentationKey,
    unit: &str,
) -> Arc<Vec<Vec<usize>>> {
    ctx.data(|data| data.get_temp::<Arc<Vec<Vec<usize>>>>(coincident_id(analysis, unit)))
        .unwrap_or_default()
}

/// Keep what the pane found, and draw again when it changed: the legend,
/// drawn before the plot, names what the plot found on the frame before.
fn publish_coincident(
    ctx: &egui::Context,
    analysis: super::AnalysisPresentationKey,
    unit: &str,
    families: Vec<Vec<usize>>,
) {
    let id = coincident_id(analysis, unit);
    let held = ctx.data(|data| data.get_temp::<Arc<Vec<Vec<usize>>>>(id));
    if held.as_deref() != Some(&families) {
        ctx.data_mut(|data| data.insert_temp(id, Arc::new(families)));
        ctx.request_repaint();
    }
}

/// How near the pointer, in points, a family member's stroke must pass for
/// the member to be highlighted.
const HIGHLIGHT_REACH: f32 = 8.0;

/// What the Y axis of a pane whose unit cannot be stated says in its place.
pub(crate) const UNKNOWN_UNIT: &str = "unit unknown";

/// How a pane of plain numbers, a ratio say, is named.
pub(crate) const NO_UNIT: &str = "no unit";

/// A pane's plot as its axes read: an expression whose unit cannot be
/// stated says so at the head of its column, while a plain number's axis
/// goes unmarked.
fn pane_spec<'a>(spec: PlotSpec<'a>, pane: &UnitPane) -> PlotSpec<'a> {
    let spec = spec.without_x_axis_chrome();
    if pane.unlabeled {
        spec.with_y_without_unit(UNKNOWN_UNIT)
    } else {
        spec
    }
}

/// The ladder an added axis reading `range` labels along `column`, as dense
/// as the strip's first axis would be.
pub(crate) fn secondary_ticks(column: plot::LabelColumn, range: (f64, f64)) -> Axis {
    labelled_y_axis(column, |target| {
        Axis::linear_with(range.0, range.1, "", target)
    })
}

/// The steps a tall pane's linear Y ladder aims for.
const DENSEST_Y_LADDER: usize = 6;

/// The densest Y ladder, [`DENSEST_Y_LADDER`] steps at most, whose every
/// label stands clear along `column`, the labels of ticks on the frame
/// nudged inside it as they are drawn. A pane too short even for the
/// sparsest coarsens a linear ladder further, to two ticks, and names what
/// still crowds at even strides from the top: a short pane reads even steps,
/// never a scale with a value missing from its middle. A ladder of one tick
/// names no scale at all, so it is never taken while a ladder of two is to
/// be had.
pub(crate) fn labelled_y_axis(
    column: plot::LabelColumn,
    axis_with: impl Fn(usize) -> Axis,
) -> Axis {
    const SPARSEST: usize = 2;
    let fits = |axis: &Axis| {
        axis.ticks.len() >= 2
            && column.holds(
                axis.ticks
                    .iter()
                    .map(|(value, _)| (value - axis.min) / (axis.max - axis.min)),
            )
    };
    (SPARSEST..=DENSEST_Y_LADDER)
        .rev()
        .map(&axis_with)
        .find(fits)
        .unwrap_or_else(|| {
            let sparsest = axis_with(SPARSEST);
            sparsest.fitted(column).unwrap_or(sparsest)
        })
}

/// Display inputs resolved by the host for one unit-scoped pane.
pub struct PanePlot<'a> {
    pub x_range: (f64, f64),
    /// The strip's X domain, what every strip sharing its X plots: the
    /// plot's X bounds, where a pan or a zoom out stops.
    pub x_bounds: Option<(f64, f64)>,
    pub auto_y: (f64, f64),
    pub y_view: Option<(f64, f64)>,
    pub log_y: bool,
    pub left_margin: f32,
    pub readout: ReadoutPolicy,
    pub quantity: QuantityPresentationPolicy,
    pub minor_grid: bool,
    /// Stroke of the active run's traces, in points. Overlays and
    /// expressions are drawn proportionally thinner.
    pub trace_width: f32,
    pub horizontal_cursors: [Option<f64>; 2],
    pub horizontal_cursor_interactive: bool,
    pub cursors: Option<CursorPair>,
    /// What names the cursors on this pane: the chevron of one out of view
    /// on a strip's top pane, nothing on the panes under it. The ruler's
    /// boxes name the cursors in view.
    pub cursor_tabs: plot::CursorTabs,
    pub specification_limits: Vec<plot::LimitLine>,
    pub markers: Vec<plot::Marker>,
    /// The levels a loop's margins are read against on this pane, drawn as
    /// reference lines.
    pub references: Vec<f64>,
    /// What the comparison that last answered marks on the pane.
    pub comparison: ComparisonMarks,
    pub expressions: &'a [ResolvedExpr],
    /// The strip's expressions as their readouts read them, which a marker
    /// can be placed on.
    pub expression_rows: &'a [StripTrace],
    pub family_envelopes: &'a [FamilyEnvelopeSeries],
    /// Hit testing is only needed for marker placement or a newly anchored cursor A.
    pub find_nearest: bool,
    /// The strip's Y axes after its first, each with the curves read against
    /// it and the range it shows.
    pub secondary: &'a [SecondaryPlot<'a>],
    /// What the plot keeps right of its area: the axes standing there.
    pub right_margin: f32,
    /// The ink of the first axis' labels, when it says whose axis it is by
    /// its curves' one colour.
    pub y_ink: Option<egui::Color32>,
    /// The strips the sheet shows, the pane's among them, which a pane of
    /// many curves draws from where the frame is not.
    pub strips: Option<&'a Arc<Vec<StripModel>>>,
    /// How the pane's traces stand among one another, which says which is
    /// stroked over which.
    pub standing: Standing,
}

/// One Y axis of a strip after its first, as its plot draws it: the curves
/// read against it, over the range it shows.
pub struct SecondaryPlot<'a> {
    pub unit: &'a str,
    pub traces: &'a [usize],
    pub expressions: &'a [ResolvedExpr],
    pub range: (f64, f64),
    /// The markers on its curves, each at its value on this axis.
    pub markers: Vec<plot::Marker>,
    /// The key its range is pinned by in the session's viewports.
    pub slot: usize,
    /// How its traces stand among one another.
    pub standing: Standing,
}

/// The tolerance a difference is judged against, drawn as the band about
/// zero the difference may stay inside: at each X, the absolute tolerance
/// and the relative one's share of the baseline there.
#[derive(Debug, Clone, PartialEq)]
pub struct ToleranceBand {
    pub x: Vec<f64>,
    /// How far from zero the difference may stand at each X.
    pub half_width: Vec<f64>,
    pub fill: egui::Color32,
    /// The band's two edges.
    pub edge: egui::Color32,
}

impl ToleranceBand {
    /// The Y interval the band spans.
    #[must_use]
    pub fn extremes(&self) -> Option<(f64, f64)> {
        let widest = self
            .half_width
            .iter()
            .copied()
            .filter(|width| width.is_finite())
            .fold(None, |widest: Option<f64>, width| {
                Some(widest.map_or(width, |widest| widest.max(width)))
            })?;
        Some((-widest, widest))
    }
}

/// What a comparison marks on a pane: the places its runs part by more than
/// the tolerance, and the tolerance band of a difference drawn there.
#[derive(Debug, Clone, Default)]
pub struct ComparisonMarks {
    /// The X span of each place, a list per compared signal the pane draws.
    pub places: Vec<Arc<[(f64, f64)]>>,
    pub place_color: egui::Color32,
    pub tolerance: Option<Arc<ToleranceBand>>,
}

impl ComparisonMarks {
    fn is_empty(&self) -> bool {
        self.places.iter().all(|places| places.is_empty()) && self.tolerance.is_none()
    }
}

/// Shade each place across the plot, at least a few points wide so a place
/// of one sample shows at any zoom.
fn paint_places(
    painter: &egui::Painter,
    mapper: &plot::PlotMapper,
    places: &[Arc<[(f64, f64)]>],
    color: egui::Color32,
) {
    const NARROWEST: f32 = 3.0;
    let rect = mapper.rect;
    for &(first, last) in places.iter().flat_map(|places| places.iter()) {
        let (left, right) = (mapper.x(first), mapper.x(last));
        let (left, right) = (left.min(right), left.max(right));
        let grow = ((NARROWEST - (right - left)) * 0.5).max(0.0);
        let (left, right) = (
            (left - grow).max(rect.left()),
            (right + grow).min(rect.right()),
        );
        if left < right {
            painter.rect_filled(
                egui::Rect::from_x_y_ranges(left..=right, rect.y_range()),
                0.0,
                color,
            );
        }
    }
}

/// Fill the band between `-half_width` and `half_width`, a quad per pair of
/// samples a point or more apart on screen, and stroke its two edges over
/// the fill.
fn paint_tolerance(painter: &egui::Painter, mapper: &plot::PlotMapper, band: &ToleranceBand) {
    let mut mesh = egui::Mesh::default();
    // Each unbroken run of the band: its top and bottom edges on screen.
    let mut runs: Vec<(Vec<egui::Pos2>, Vec<egui::Pos2>)> = vec![(Vec::new(), Vec::new())];
    for (&x, &width) in band.x.iter().zip(&band.half_width) {
        let Some((tops, bottoms)) = runs.last_mut() else {
            break;
        };
        if !(x.is_finite() && width.is_finite()) {
            if !tops.is_empty() {
                runs.push((Vec::new(), Vec::new()));
            }
            continue;
        }
        let (sx, top, bottom) = (mapper.x(x), mapper.y(width), mapper.y(-width));
        if let (Some(&previous_top), Some(&previous_bottom)) = (tops.last(), bottoms.last()) {
            if sx - previous_top.x < 1.0 && sx >= previous_top.x {
                continue;
            }
            let base = mesh.vertices.len() as u32;
            for vertex in [
                previous_top,
                egui::pos2(sx, top),
                egui::pos2(sx, bottom),
                previous_bottom,
            ] {
                mesh.colored_vertex(vertex, band.fill);
            }
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base, base + 2, base + 3);
        }
        tops.push(egui::pos2(sx, top));
        bottoms.push(egui::pos2(sx, bottom));
    }
    if !mesh.is_empty() {
        painter.add(egui::Shape::mesh(mesh));
    }
    for edge in runs.into_iter().flat_map(|(tops, bottoms)| [tops, bottoms]) {
        if edge.len() > 1 {
            painter.add(egui::Shape::line(edge, egui::Stroke::new(1.0, band.edge)));
        }
    }
}

pub struct PanePlotResponse<'a> {
    pub response: plot::PlotResponse,
    /// The width the first axis' labels and unit take left of the plot,
    /// outside which an axis on the left stands.
    pub y_labels_width: f32,
    pub nearest_trace: Option<&'a StripTrace>,
    /// What a click placed a marker on: the nearest of every curve drawn, of
    /// another run and of an expression too.
    pub nearest_marked: Option<&'a StripTrace>,
    /// What a right click on the plot found this frame.
    pub context: Option<PlotContext<'a>>,
    /// Where the pointer stands over the plot this frame, if it does.
    pub hover: Option<PlotHover<'a>>,
}

/// Where the pointer stands over the plot: the X under it, the first axis'
/// value at its height, and the curve nearest it.
pub struct PlotHover<'a> {
    pub x: f64,
    pub y: f64,
    pub trace: Option<&'a StripTrace>,
    /// The nearest of every curve drawn, which a marker placed here stands
    /// on.
    pub marked: Option<&'a StripTrace>,
}

/// Where a right click on the plot landed and what it found there: what the
/// plot's menu acts on.
pub struct PlotContext<'a> {
    pub x: f64,
    /// The value of the pane's first axis at the height clicked.
    pub y: f64,
    /// The curve nearest the click.
    pub trace: Option<&'a StripTrace>,
    /// What the hover readout reads at `x`.
    pub values: Vec<(String, String)>,
}

/// Draw source curves, envelopes, expressions and markers with the exact retained readout.
pub fn show_plot<'a>(
    ui: &mut Ui,
    cache: &mut plot::DecimationCache,
    model: &'a StripModel,
    pane: &UnitPane,
    input: PanePlot<'a>,
) -> PanePlotResponse<'a> {
    let (x0, x1) = input.x_range;
    let (auto_y0, auto_y1) = input.auto_y;
    let log_y = input.log_y;
    let presentation = input.readout;
    let quantity_policy = input.quantity;
    let significant_digits = usize::from(presentation.displayed_significant_digits().get());
    let interpolation = cursor_interpolation(presentation.cursor_interpolation());
    let exprs = input.expressions;
    let (y0, y1) = input
        .y_view
        .filter(|(minimum, maximum)| !log_y || (*minimum > 0.0 && *maximum > 0.0))
        .unwrap_or((auto_y0, auto_y1));

    let x_axis = model_x_axis(model, x0, x1, quantity_policy);
    // An unzoomed degree pane fits its data as any pane does and is ruled
    // on the degree steps a phase is read at, 45° where they serve; a zoom,
    // or a window too narrow for them, takes plain linear ticks.
    let lattice = !log_y && pane.axis_unit() == "°" && input.y_view.is_none();
    let y_axis_with = |density: usize| {
        let degrees = lattice
            .then(|| rspice_results::plot_axis::degree_ticks((y0, y1), density))
            .filter(|ticks| !ticks.is_empty());
        let y_axis = if log_y {
            Axis::log_decades(y0, y1, pane.axis_unit())
        } else if let Some(ticks) = degrees {
            Axis::with_ticks(y0, y1, "°", &ticks)
        } else {
            Axis::linear_with(y0, y1, pane.axis_unit(), density)
        };
        if pane.axis_unit() == "rad" {
            match quantity_policy.angle_display {
                rspice_vocabulary::quantity::AngleDisplay::Degrees => {
                    y_axis.with_display_transform(180.0 / std::f64::consts::PI, 0.0, "°")
                }
                rspice_vocabulary::quantity::AngleDisplay::Radians => y_axis,
            }
        } else if pane.axis_unit() == "°" {
            let (scale, offset, unit) = quantity_policy.degree_axis_transform();
            y_axis.with_display_transform(scale, offset, unit)
        } else {
            y_axis
        }
    };
    // The Y ladder is as dense as the pane has room to label: a short pane
    // carries fewer ticks, each labelled, rather than the tall pane's six
    // with every other label dropped where they would collide. A decade
    // ladder has one density.
    let densest = y_axis_with(DENSEST_Y_LADDER);
    let y_axis = if log_y {
        densest
    } else {
        let plot_height = plot::plot_rect(
            ui,
            &pane_spec(
                PlotSpec::new(Axis::linear(0.0, 1.0, ""), model.x_scale, densest),
                pane,
            ),
        )
        .height();
        labelled_y_axis(plot::y_label_column(ui.painter(), plot_height), y_axis_with)
    };
    // The scale the pane is actually drawn on. Every hit test below maps
    // through it rather than assuming a linear ordinate, because "nearest"
    // has to mean nearest on screen — and on a decade pane a linear guess is
    // wrong by most of the window.
    let y_scale = if log_y { XScale::Log10 } else { XScale::Linear };
    // A strip of no families draws its curves from one picture named by the
    // strip's revision: a frame that shows the picture it holds lists none of
    // them, and a hover or a click lists them when it needs them.
    let lazy = !model.trace_facts().families && input.family_envelopes.is_empty();
    let listed = std::cell::OnceCell::new();
    let pane_traces = || {
        listed
            .get_or_init(|| {
                pane.traces
                    .iter()
                    .copied()
                    .filter_map(|index| model.traces.get(index).map(|trace| (index, trace)))
                    .collect::<Vec<(usize, &StripTrace)>>()
            })
            .as_slice()
    };
    let families = if lazy {
        Vec::new()
    } else {
        family_bands(pane_traces())
    };
    // The plot's own description is where the caution has to live as words.
    // The kind tag carries it as colour and a glyph, and neither of those
    // reaches a reader who cannot see the strip. A band says which family it
    // stands for, and how many members, for the same reason.
    let detail = families
        .iter()
        .map(|family| {
            format!(
                "{} members of {} drawn as the band they occupy",
                family.members.len(),
                family.members[0].1.base_name
            )
        })
        .chain(model.incomplete.map(str::to_owned))
        .collect::<Vec<_>>()
        .join(". ");
    // A trace held in memory over an axis a results store keeps (a magnitude in dB, an
    // expression, over a stored run) strokes its axis from a read made off the frame, and is
    // not drawn until that read has arrived. Only such traces are read here.
    let held_traces: std::collections::HashMap<usize, _> = model
        .trace_facts()
        .over_stored_axes
        .iter()
        .filter_map(|index| Some((*index, model.traces.get(*index)?.held()?)))
        .collect();
    let held_exprs: Vec<_> = exprs
        .iter()
        .map(|expr| super::held_pair(&expr.x, &expr.y))
        .collect();
    let held_secondary: Vec<Vec<_>> = input
        .secondary
        .iter()
        .map(|axis| {
            axis.expressions
                .iter()
                .map(|expr| super::held_pair(&expr.x, &expr.y))
                .collect()
        })
        .collect();
    // What the first axis' labels take, its unit riding on the top one, so
    // an axis on the left stands just outside them.
    let y_labels_width = y_axis
        .ticks
        .iter()
        .map(|(_, label)| label.clone())
        .chain(y_axis.ticks.last().map(|(_, label)| {
            plot::caption_with_note(
                plot::tick_with_unit(label, pane.axis_unit()),
                log_y.then_some(plot::LOG_CAPTION_NOTE),
            )
        }))
        .map(|text| {
            ui.painter()
                .layout_no_wrap(text, plot::y_tick_font(), egui::Color32::PLACEHOLDER)
                .size()
                .x
        })
        .fold(0.0, f32::max);
    // A large family is drawn as the band it occupies, with the member the
    // reader points at stroked over it; see `FAMILY_BAND_MEMBERS`. Declared
    // before the spec, whose curves are made from them.
    let mut banded = std::collections::HashSet::new();
    let mut highlighted: Vec<usize> = Vec::new();
    let first_axis = plot::TraceAxis {
        min: y_axis.min,
        max: y_axis.max,
        scale: if log_y { XScale::Log10 } else { XScale::Linear },
    };
    let mut spec = pane_spec(PlotSpec::new(x_axis, model.x_scale, y_axis), pane)
        .accessible_name("Waveform plot")
        .with_right_margin(input.right_margin)
        .with_significant_digits(significant_digits);
    if !detail.is_empty() {
        spec = spec.accessible_detail(&detail);
    }
    spec.left_margin = input.left_margin;
    if log_y {
        // The axis says it is logarithmic on its unit, "V · log".
        spec = spec
            .with_log_y()
            .with_y_caption_note(plot::LOG_CAPTION_NOTE);
    }
    spec.limit_lines = input.specification_limits;
    spec.minor_grid = input.minor_grid;
    spec.x_bounds = input.x_bounds;
    spec.y_ink = input.y_ink;
    spec.horizontal_cursors = input.horizontal_cursors;
    spec.horizontal_cursor_interactive = input.horizontal_cursor_interactive;
    spec.cursor_tabs = input.cursor_tabs;
    spec.markers = input.markers;
    // A marker on a curve of an added axis stands where the curve is drawn:
    // its value read on that axis, put on the first axis' scale.
    for axis in input.secondary {
        for marker in &axis.markers {
            let share = XScale::Linear.normalize(marker.y, axis.range.0, axis.range.1);
            let mut placed = marker.clone();
            placed.y = y_scale.denormalize(share, y0, y1);
            spec.markers.push(placed);
        }
    }

    // 0 dB reference on a log-magnitude pane.
    if pane.axis_unit() == "dB" && y0 < 0.0 && y1 > 0.0 {
        spec.ref_lines.push(plot::RefLine { y: 0.0 });
    }
    // A two-port's stability factor reads against the level that parts
    // stable from unstable: K = 1 and μ = 1.
    for level in exprs
        .iter()
        .filter_map(|expr| crate::s_parameters::reference_level(&expr.label))
    {
        if y0 < level && level < y1 && !spec.ref_lines.iter().any(|line| line.y == level) {
            spec.ref_lines.push(plot::RefLine { y: level });
        }
    }
    // The levels a loop’s margins are read against.
    for &y in &input.references {
        if y0.min(y1) < y && y < y0.max(y1) && spec.ref_lines.iter().all(|line| line.y != y) {
            spec.ref_lines.push(plot::RefLine { y });
        }
    }

    // A family's envelope is the band a large family is drawn as, drawn
    // under its members.
    let enveloped: Vec<Vec<(usize, &StripTrace)>> = input
        .family_envelopes
        .iter()
        .map(|envelope| {
            envelope
                .members
                .iter()
                .filter_map(|index| model.traces.get(*index).map(|trace| (*index, trace)))
                .collect::<Vec<_>>()
        })
        .filter(|members| members.len() >= 2)
        .collect();
    let family_in_pane = !lazy
        && pane_traces()
            .iter()
            .any(|(_, trace)| trace.family_group_ordinal.is_some());
    if !families.is_empty() || !enveloped.is_empty() || family_in_pane {
        let plot_rect = plot::plot_rect(ui, &spec);
        // The renderer's own column count, so a band is quantized as its
        // members' envelopes would have been.
        let columns = plot::display_columns(plot_rect.width(), ui.ctx().pixels_per_point());
        let view = plot::TraceView {
            x0: spec.x.min,
            x1: spec.x.max,
            y0: spec.y.min,
            y1: spec.y.max,
            x_scale: spec.x_scale,
            y_scale: spec.y_scale,
            columns,
            rows: 0,
        };
        let pointer = ui
            .input(|input| input.pointer.hover_pos())
            .filter(|position| {
                plot_rect.contains(*position) && ui.rect_contains_pointer(plot_rect)
            });
        let mut unread = None;
        let mut band = |members: &[(usize, &StripTrace)]| {
            let identity = stable_hash(
                &members
                    .iter()
                    .map(|(_, trace)| trace_key(model, trace))
                    .collect::<Vec<_>>(),
            );
            if let Some(held) = cache.held_band(identity, view) {
                unread = unread.take().or_else(|| cache.band_unread(identity, view));
                return held;
            }
            // A stored member is folded from its tile of the view, never read.
            let members: Vec<plot::BandMember<'_>> = members
                .iter()
                .map(|(_, trace)| {
                    let memory = trace.x.in_memory().zip(trace.y.in_memory());
                    plot::BandMember {
                        x: memory.map_or(&[], |(x, _)| x),
                        y: memory.map_or(&[], |(_, y)| y),
                        parametric: false,
                        shape: Some(trace.shape.as_ref()),
                        stored: memory.is_none().then_some(plot::StoredSamples {
                            x: &trace.x,
                            y: &trace.y,
                        }),
                    }
                })
                .collect();
            let band = cache.band(identity, &members, view);
            unread = unread.take().or_else(|| cache.band_unread(identity, view));
            band
        };
        let mut bands = Vec::with_capacity(families.len() + enveloped.len());
        for family in &families {
            let color = if family.overlay {
                family.members[0]
                    .1
                    .signal_color
                    .gamma_multiply(OVERLAY_ALPHA)
            } else {
                band_ink(&family.members)
            };
            bands.push((band(&family.members), color));
            banded.extend(family.members.iter().map(|(index, _)| *index));
            if let Some(position) = pointer.filter(|_| !family.overlay) {
                let x = spec.x_scale.denormalize(
                    f64::from((position.x - plot_rect.left()) / plot_rect.width()),
                    spec.x.min,
                    spec.x.max,
                );
                let nearest = nearest_drawn_trace(
                    &family.members,
                    x,
                    Some(position.y),
                    plot_rect,
                    y_scale,
                    (spec.y.min, spec.y.max),
                    interpolation,
                );
                highlighted.extend(
                    family
                        .members
                        .iter()
                        .filter(|(_, trace)| nearest.is_some_and(|near| std::ptr::eq(near, *trace)))
                        .map(|(index, _)| *index),
                );
            }
        }
        // A family whose drawn members coincide in this window is one curve:
        // the member the legend names first is drawn, and the legend and the
        // trace list name the family once.
        let device_pixels = plot_rect.height() * ui.ctx().pixels_per_point();
        let (y_min, y_max) = (spec.y.min, spec.y.max);
        let coincident = coincident_families(
            pane_traces(),
            &banded,
            |members| band(members),
            |a, b| {
                ((y_scale.normalize(a, y_min, y_max) - y_scale.normalize(b, y_min, y_max)).abs()
                    as f32)
                    * device_pixels
            },
        );
        banded.extend(
            coincident
                .iter()
                .flat_map(|family| family[1..].iter().copied()),
        );
        publish_coincident(ui.ctx(), model.analysis_key, pane.unit, coincident);
        // An envelope over a family already drawn as its band would be the
        // same band twice.
        for members in &enveloped {
            if members.iter().all(|(index, _)| banded.contains(index)) {
                continue;
            }
            bands.push((band(members), band_ink(members)));
        }
        // The member of a family the pointer is on is the one the reader is
        // reading: it strokes over its siblings at the active run's width and
        // the readout names it first.
        if let Some(position) = pointer.filter(|_| highlighted.is_empty()) {
            let members: Vec<(usize, &StripTrace)> = pane_traces()
                .iter()
                .copied()
                .filter(|(index, trace)| {
                    trace.visible
                        && !trace.overlay
                        && trace.family_group_ordinal.is_some()
                        && !banded.contains(index)
                })
                .collect();
            let x = spec.x_scale.denormalize(
                f64::from((position.x - plot_rect.left()) / plot_rect.width()),
                spec.x.min,
                spec.x.max,
            );
            let nearest = nearest_drawn_trace(
                &members,
                x,
                Some(position.y),
                plot_rect,
                y_scale,
                (spec.y.min, spec.y.max),
                interpolation,
            )
            .filter(|nearest| {
                // Only a member the pointer is on: a pointer anywhere else in
                // the plot is placing a cursor or reading the axis.
                let value = model.trace_value(nearest, x, interpolation);
                let y = plot_rect.bottom()
                    - (y_scale.normalize(value, spec.y.min, spec.y.max) as f32)
                        * plot_rect.height();
                (y - position.y).abs() <= HIGHLIGHT_REACH
            });
            highlighted.extend(
                members
                    .iter()
                    .filter(|(_, trace)| nearest.is_some_and(|near| std::ptr::eq(near, *trace)))
                    .map(|(index, _)| *index),
            );
        }
        spec.unread = unread;
        let (band_scale, band_range) = (spec.y_scale, (spec.y.min, spec.y.max));
        spec.underlay = Some(Box::new(move |painter, mapper| {
            paint_family_bands(painter, mapper.rect, &bands, band_scale, band_range);
        }));
    } else {
        publish_coincident(ui.ctx(), model.analysis_key, pane.unit, Vec::new());
    }
    // The places the runs part and the tolerance band of a difference lie
    // under every curve; the band only on a linear axis, where zero and the
    // band about it can be drawn.
    if !input.comparison.is_empty() {
        let marks = input.comparison;
        let under = spec.underlay.take();
        spec.underlay = Some(Box::new(move |painter, mapper| {
            paint_places(painter, mapper, &marks.places, marks.place_color);
            if let Some(tolerance) = marks.tolerance.as_deref().filter(|_| !log_y) {
                paint_tolerance(painter, mapper, tolerance);
            }
            if let Some(under) = &under {
                under(painter, mapper);
            }
        }));
    }

    let highlighted_members: Vec<&StripTrace> = highlighted
        .iter()
        .filter(|index| !banded.contains(*index))
        .filter_map(|index| model.traces.get(*index))
        .collect();
    // A member of the family a highlighted member belongs to.
    let sibling_of_highlight = |trace: &StripTrace| {
        trace.family_group_ordinal.is_some()
            && highlighted_members
                .iter()
                .any(|member| same_family(member, trace))
    };
    let make = || {
        let nominal = |index: &usize| {
            model
                .traces
                .get(*index)
                .is_some_and(|trace| family_part(trace) == FamilyPart::Nominal)
        };
        let nominals = pane.traces.iter().any(nominal);
        let mut traces = pane_curves(
            model,
            pane_traces(),
            (&input.standing, first_axis),
            (&highlighted, &banded),
            &held_traces,
            input.trace_width,
        );
        for (expr, held) in exprs.iter().zip(&held_exprs) {
            let Some((expr_x, expr_y)) = held else {
                continue;
            };
            let mut trace = apply_family_trace_style(
                Trace::new(expr_x, expr_y, expr.color)
                    .width(input.trace_width * SECONDARY_TRACE_RATIO)
                    .cache_key(expr.cache_key)
                    .shape(&expr.shape),
                expr.family_style,
            );
            // An expression's dash and marker follow its hue, as a signal's do,
            // so its legend swatch is its curve wherever the pane lists it. A
            // real lane's step trace is no expression.
            if expr.slot != usize::MAX {
                trace = trace.palette_slot(super::stack::expression_hue_slot(model, expr.slot));
            }
            let rank = Rank::of_expression(expr.y_extremes, first_axis, expr.slot, nominals);
            traces.push((rank, trace));
        }
        // The curves of the strip's other axes, each mapped through its own.
        for (axis, held) in input.secondary.iter().zip(&held_secondary) {
            let on = plot::TraceAxis {
                min: axis.range.0,
                max: axis.range.1,
                scale: XScale::Linear,
            };
            let nominals = axis.traces.iter().any(nominal);
            for (at, &index) in axis.traces.iter().enumerate() {
                let Some(trace) = model.traces.get(index) else {
                    continue;
                };
                let color = if trace.overlay {
                    full_ink(trace).gamma_multiply(OVERLAY_ALPHA)
                } else {
                    trace.color
                };
                let Some(samples) = curve_samples(trace, index, &held_traces, color) else {
                    continue;
                };
                let width = trace
                    .style
                    .width
                    .map_or(input.trace_width, |width| width.points());
                let width = if trace.overlay {
                    width * SECONDARY_TRACE_RATIO
                } else {
                    width
                };
                traces.push((
                    axis.standing.rank((at, index, trace), on, false),
                    styled(
                        strip_trace_cues(
                            samples
                                .cache_key(trace_key(model, trace))
                                .shape(&trace.shape),
                            trace.palette_slot,
                            trace.family_style,
                            trace.waveform_index,
                        ),
                        trace.style,
                    )
                    .width(width)
                    .on_axis(on),
                ));
            }
            for (expr, held) in axis.expressions.iter().zip(held) {
                let Some((expr_x, expr_y)) = held else {
                    continue;
                };
                let mut trace = apply_family_trace_style(
                    Trace::new(expr_x, expr_y, expr.color)
                        .width(input.trace_width * SECONDARY_TRACE_RATIO)
                        .cache_key(expr.cache_key)
                        .shape(&expr.shape),
                    expr.family_style,
                );
                if expr.slot != usize::MAX {
                    trace = trace.palette_slot(super::stack::expression_hue_slot(model, expr.slot));
                }
                let rank = Rank::of_expression(expr.y_extremes, on, expr.slot, nominals);
                traces.push((rank, trace.on_axis(on)));
            }
        }

        standing::in_order(traces)
    };
    if lazy {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (
            model.revision(),
            super::indices_digest(pane.traces.iter().copied()),
            input.standing.digest(),
            input.trace_width.to_bits(),
            held_traces.len(),
        )
            .hash(&mut hasher);
        let expression = |hasher: &mut std::collections::hash_map::DefaultHasher,
                          expr: &ResolvedExpr,
                          held: bool| {
            (
                expr.cache_key,
                expr.color.to_array(),
                expr.slot,
                held,
                format!("{:?}", expr.family_style),
            )
                .hash(hasher);
        };
        for (expr, held) in exprs.iter().zip(&held_exprs) {
            expression(&mut hasher, expr, held.is_some());
        }
        for (axis, held) in input.secondary.iter().zip(&held_secondary) {
            (
                axis.range.0.to_bits(),
                axis.range.1.to_bits(),
                super::indices_digest(axis.traces.iter().copied()),
                axis.standing.digest(),
            )
                .hash(&mut hasher);
            for (expr, held) in axis.expressions.iter().zip(held) {
                expression(&mut hasher, expr, held.is_some());
            }
        }
        // Every curve listed draws, but one held in memory over a stored axis
        // whose read is on its way.
        let waiting = model
            .trace_facts()
            .over_stored_axes
            .len()
            .saturating_sub(held_traces.len());
        let count = (pane.traces.len()
            + input
                .secondary
                .iter()
                .map(|axis| axis.traces.len())
                .sum::<usize>()
            + held_exprs.iter().flatten().count()
            + held_secondary.iter().flatten().flatten().count())
        .saturating_sub(waiting);
        // A pane of nothing but its traces makes them again where the frame
        // is not, from the strips the sheet shares.
        let off_frame = input
            .strips
            .filter(|_| {
                exprs.is_empty()
                    && input.secondary.is_empty()
                    && model.trace_facts().over_stored_axes.is_empty()
            })
            .and_then(|strips| {
                let strip = strips.iter().position(|other| std::ptr::eq(other, model))?;
                let strips = Arc::clone(strips);
                let indices = pane.traces.clone();
                let standing = input.standing.clone();
                let (highlighted, banded) = (highlighted.clone(), banded.clone());
                let trace_width = input.trace_width;
                let make: plot::OwnedCurves =
                    Arc::new(move |visit: &mut dyn FnMut(&[Trace<'_>])| {
                        let Some(model) = strips.get(strip) else {
                            return;
                        };
                        let traces: Vec<(usize, &StripTrace)> = indices
                            .iter()
                            .copied()
                            .filter_map(|index| model.traces.get(index).map(|trace| (index, trace)))
                            .collect();
                        let held = std::collections::HashMap::new();
                        visit(&standing::in_order(pane_curves(
                            model,
                            &traces,
                            (&standing, first_axis),
                            (&highlighted, &banded),
                            &held,
                            trace_width,
                        )));
                    });
                Some(make)
            });
        spec.curves = Some(plot::Curves {
            key: hasher.finish(),
            count,
            make: Box::new(make),
            off_frame,
        });
    } else {
        spec.traces.extend(make());
    }

    // A family reads out the member the reader points at, not the first six
    // of its members.
    let readout_traces = || {
        highlighted
            .iter()
            .filter_map(|index| model.traces.get(*index))
            .chain(
                pane_traces()
                    .iter()
                    .filter(|(index, trace)| {
                        !banded.contains(index)
                            && !highlighted.contains(index)
                            && !sibling_of_highlight(trace)
                    })
                    .map(|(_, trace)| *trace),
            )
            .chain(
                input
                    .secondary
                    .iter()
                    .flat_map(|axis| axis.traces.iter())
                    .filter_map(|index| model.traces.get(*index)),
            )
    };
    // A refusal said beside the pointer stands where the readout would: the
    // readout yields until the reader moves on.
    let refused = super::pointer::refusal_shown(ui.ctx());
    let readout = |x: f64| -> Vec<(String, String)> {
        if refused {
            return Vec::new();
        }
        let mut rows = vec![(
            model.x_label().to_owned(),
            model.format_x(x, significant_digits, quantity_policy),
        )];
        let mut samples: Vec<BranchSample> = Vec::new();
        for trace in readout_traces() {
            samples.clear();
            if !trace.shape.is_single_ascending()
                && let Some((xs, ys)) = trace.held()
            {
                sample_branches_into(&xs, &ys, &trace.shape, x, interpolation, &mut samples);
            }
            // A sweep with one answer at this X keeps its single unlabelled
            // row. A loop reports each branch that reaches here, because one
            // of the two numbers is not the reading.
            if trace.shape.branch_count() <= 1
                || samples.is_empty()
                || samples.len() > MAX_READOUT_BRANCHES
            {
                let value = model.trace_value(trace, x, interpolation);
                rows.push((
                    trace.name.clone(),
                    model.format_trace_value(trace, value, significant_digits, quantity_policy),
                ));
                continue;
            }
            for sample in &samples {
                rows.push((
                    format!("{} {}", trace.name, branch_tag(&trace.shape, sample.run)),
                    model.format_trace_value(
                        trace,
                        sample.value,
                        significant_digits,
                        quantity_policy,
                    ),
                ));
            }
        }
        // Every curve the strip draws reads out, however many: a readout
        // that stops at a count leaves the rest unread.
        let expressions = exprs
            .iter()
            .zip(&held_exprs)
            .map(|(expr, held)| (expr, held, pane.axis_unit()))
            .chain(
                input
                    .secondary
                    .iter()
                    .zip(&held_secondary)
                    .flat_map(|(axis, held)| {
                        axis.expressions
                            .iter()
                            .zip(held)
                            .map(|(expr, held)| (expr, held, axis.unit))
                    }),
            );
        for (expr, held, unit) in expressions {
            let value = held.as_ref().map_or(f64::NAN, |(xs, ys)| {
                sample_at_with_shape(xs, ys, &expr.shape, x, interpolation)
            });
            rows.push((
                expr.label.clone(),
                // The hover readout is a readout list: the expression's value
                // in the unit of the axis that draws it, at every one of the
                // reader's digits, as the traces' rows above it read.
                rspice_ui_kit::plot::fmt_column_reading(value, unit, significant_digits),
            ));
        }
        rows
    };

    let response = plot::show(ui, &spec, cache, input.cursors.as_ref(), Some(&readout));
    if pane.unlabeled
        && let Some(caption) = response.y_caption
    {
        // The axis says it has no unit; why is the expression's to say.
        let reason = model
            .expression_panes
            .iter()
            .filter(|expression| pane.expressions.contains(&expression.slot))
            .find_map(|expression| expression.unknown.as_deref())
            .unwrap_or("its unit cannot be stated");
        let explained = ui.interact(
            caption,
            response.response.id.with("no-unit-caption"),
            egui::Sense::hover(),
        );
        explained
            .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, UNKNOWN_UNIT));
        explained.on_hover_text(format!(
            "Unit unknown: {reason}, so this expression has an axis of its own"
        ));
    }
    // A click finds the curve it is nearest on whichever axis that curve is
    // read on, as the curves are drawn; they are listed only when asked.
    let secondary_traces = || -> Vec<AxisCurves<'_>> {
        input
            .secondary
            .iter()
            .map(|axis| {
                (
                    axis.traces
                        .iter()
                        .filter_map(|index| model.traces.get(*index).map(|trace| (*index, trace)))
                        .collect(),
                    axis.range,
                )
            })
            .collect()
    };
    let pointer_y = response.response.interact_pointer_pos().map(|pos| pos.y);
    // A marker is placed on the nearest of all the pane draws.
    let nearest_marked_at = |at: (f64, Option<f32>)| {
        let first = (&*pane.traces, exprs, (y0, y1), y_scale);
        let others = input
            .secondary
            .iter()
            .map(|axis| (axis.traces, axis.expressions, axis.range, XScale::Linear));
        let axes: Vec<_> = std::iter::once(first).chain(others).collect();
        nearest_marked(
            model,
            input.expression_rows,
            &axes,
            at,
            response.plot_rect,
            interpolation,
        )
    };
    let clicked_x = response.clicked_x.filter(|_| input.find_nearest);
    let nearest_marked = clicked_x.and_then(|x| nearest_marked_at((x, pointer_y)));
    let nearest_trace = response
        .clicked_x
        .filter(|_| input.find_nearest)
        .and_then(|x| {
            nearest_on_axes(
                pane_traces(),
                &secondary_traces(),
                (x, pointer_y),
                response.plot_rect,
                (y_scale, (y0, y1)),
                interpolation,
            )
        });
    let context = response.context_at.map(|(x, y)| PlotContext {
        x,
        y,
        trace: nearest_on_axes(
            pane_traces(),
            &secondary_traces(),
            (x, pointer_y),
            response.plot_rect,
            (y_scale, (y0, y1)),
            interpolation,
        ),
        values: readout(x),
    });
    // The keys that act at the pointer read where it stands and the curve
    // nearest it, found as a click finds one.
    let hover = response
        .response
        .hover_pos()
        .filter(|at| response.plot_rect.contains(*at))
        .map(|at| {
            let frame = super::notes::NoteFrame::of(
                &response,
                model,
                log_y,
                input.secondary,
                interpolation,
            );
            let x = frame.data_x(at.x);
            PlotHover {
                x,
                y: frame.data_y((frame.y, frame.y_scale), at.y),
                trace: nearest_on_axes(
                    pane_traces(),
                    &secondary_traces(),
                    (x, Some(at.y)),
                    response.plot_rect,
                    (y_scale, (y0, y1)),
                    interpolation,
                ),
                marked: nearest_marked_at((x, Some(at.y))),
            }
        });
    PanePlotResponse {
        response,
        y_labels_width,
        nearest_trace,
        nearest_marked,
        context,
        hover,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A curve coloured by its family's policy has no palette slot. With
    /// color-safe traces on, its pane draws it with the symbol its legend
    /// chip shows wherever it falls in the pane's draw order, and with them
    /// off it draws solid.
    #[test]
    fn a_curve_without_a_palette_slot_draws_the_symbol_its_chip_shows() {
        let style = FamilyTraceStyle {
            width_points: Some(1.2),
            ..FamilyTraceStyle::default()
        };
        for waveform_index in 0..12 {
            let chip = SwatchStyle {
                palette_slot: None,
                family_style: Some(style),
                ordinal: waveform_index,
                style: TraceStyle::default(),
            };
            for draw_index in 0..12 {
                let curve = strip_trace_cues(
                    Trace::new(&[], &[], egui::Color32::RED),
                    None,
                    Some(style),
                    waveform_index,
                );
                assert_eq!(
                    curve.look(draw_index, true),
                    chip.look(true),
                    "waveform {waveform_index} drawn {draw_index}th"
                );
                let solid = curve.look(draw_index, false);
                assert_eq!((solid.dash, solid.marker), (None, None));
            }
        }
    }
}
