//! The selected waveform over its reference, on the dock's Plot page while
//! the Reference view is shown.
//!
//! It is drawn by the plot every result is drawn by, under the header and
//! the tools every plot has: the current and the reference run as the first
//! two curves, the tolerance as a quiet band about the reference, a mark
//! where the two differ most, and the same zoom, cursors and readout.
//! What is drawn is worked out once, off the frame, when the row or its
//! tolerance changes; a frame reads no sample but those under the pointer
//! and the cursors.

use std::sync::Arc;

use egui::{Align2, Pos2, Rect, Ui, pos2, vec2};
use rspice_app_services::workbench::results_job::{JobOutcome, JobStop, ResultsJob};
use rspice_app_workbench::workbench::docks::console;
use rspice_results::number_format::grouped_count;
use rspice_results::result_presentation::{AnalysisPresentationKey, ResultIdentity};
use rspice_results::verification::format_value;
use rspice_results::waveform::BEING_READ;
use rspice_results::waveform_comparison::AxisWarp;
use rspice_results::waveform_walk::{Curve, WalkRow, WalkRule, is_degrees, row_at, value_at};
use rspice_results_ui::chrome::instrument::{
    self, InstrumentAction, InstrumentControls, ResultPlotTool, WaveInstrumentHost,
};
use rspice_results_ui::chrome::{ExportRequests, instrument_separator};
use rspice_results_ui::presentation::well_hint;
use rspice_results_ui::strip::{LegendChip, LegendGlyph, StripHeader};
use rspice_ui_kit::plot::{
    self, Axis, BandMember, CursorId, CursorPair, DecimationCache, Marker, PlotSpec, ReadoutRow,
    Trace, TraceView, XBound, XScale, bounded_x, fmt_reading, padded_fit,
};
use rspice_ui_kit::widgets::Button;

use super::allowance_words;
use super::reference_rows::{
    HeldWaveform, departure, held_waveform, permitted_delta, validate_held_waveform,
};
use crate::state::{RegressionToleranceRule, RetainedTrace};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::TABLE_EDGE_INSET;

/// One cursor's readings under the header.
const READING_H: f32 = 24.0;
/// Significant digits of a reading.
const DIGITS: usize = 4;
/// The gap between two items of the page's band, as on the plot of a run.
const BAND_GAP: f32 = 6.0;

/// The two waveforms a plot is of.
#[derive(Debug, Clone, PartialEq)]
struct Subject {
    results: (AnalysisPresentationKey, AnalysisPresentationKey),
    waveforms: (usize, usize),
}

/// One waveform as it is drawn.
#[derive(Debug)]
struct Drawn {
    held: HeldWaveform,
    warp: AxisWarp,
}

impl Drawn {
    fn new(held: HeldWaveform) -> Self {
        let warp = AxisWarp::of(&held.x);
        Self { held, warp }
    }

    fn curve(&self) -> Curve<'_> {
        Curve {
            x: &self.held.x,
            y: &self.held.y,
            warp: self.warp,
        }
    }
}

/// Everything a frame draws, worked out once.
#[derive(Debug)]
pub(super) struct Picture {
    reference: Drawn,
    current: Drawn,
    /// The least and the greatest value the tolerance allows at each sample
    /// of the reference.
    allowed: Option<(Vec<f64>, Vec<f64>)>,
    walk: WalkRule,
    x_scale: XScale,
    /// The spans that show both waveforms whole.
    x: (f64, f64),
    y: (f64, f64),
    /// The largest change the row states, and both waveforms at its place.
    largest: Option<(f64, WalkRow)>,
}

/// The span of `values`, where there are any.
fn span(values: impl IntoIterator<Item = f64>) -> Option<(f64, f64)> {
    values.into_iter().fold(None, |span, value| {
        let (low, high) = span.unwrap_or((value, value));
        Some((low.min(value), high.max(value)))
    })
}

/// `span` with room above and below it. A level, or a change too small for an
/// axis to rule, stands in the middle of a tenth of its own value either side.
fn value_range((low, high): (f64, f64)) -> (f64, f64) {
    let size = low.abs().max(high.abs());
    if high - low > 1.0e-12 * size {
        return padded_fit((low, high));
    }
    let room = if size == 0.0 { 1.0 } else { 0.1 * size };
    (low - room, high + room)
}

/// The ends of an axis over `span`; a single X stands in the middle.
fn axis_range((first, last): (f64, f64), scale: XScale) -> (f64, f64) {
    if last > first {
        return (first, last);
    }
    match scale {
        XScale::Log10 => (first / 10.0, last * 10.0),
        XScale::Linear => {
            let room = if first == 0.0 { 1.0 } else { 0.1 * first.abs() };
            (first - room, last + room)
        }
    }
}

impl Picture {
    /// The picture of `current` over `reference` under `rule`, values in
    /// `unit`.
    pub(super) fn of(
        reference: HeldWaveform,
        current: HeldWaveform,
        rule: Option<&RegressionToleranceRule>,
        unit: &str,
    ) -> Result<Self, String> {
        validate_held_waveform(&reference).map_err(|why| format!("the reference {why}"))?;
        validate_held_waveform(&current).map_err(|why| format!("the current one {why}"))?;
        let (reference, current) = (Drawn::new(reference), Drawn::new(current));
        let walk = WalkRule {
            degrees: is_degrees(Some(unit)),
            ..WalkRule::default()
        };
        let allowed = rule.map(|rule| {
            let edge = |side: f64| {
                reference
                    .held
                    .y
                    .iter()
                    .map(|value| value + side * permitted_delta(*value, rule))
                    .collect::<Vec<_>>()
            };
            (edge(-1.0), edge(1.0))
        });
        let values = reference
            .held
            .y
            .iter()
            .chain(current.held.y.iter())
            .copied();
        let edges = allowed
            .iter()
            .flat_map(|(low, high)| low.iter().chain(high))
            .copied()
            .filter(|value| value.is_finite());
        let y = span(values.chain(edges)).ok_or("the waveforms hold no value")?;
        let ends = |drawn: &Drawn| [drawn.held.x.first().copied(), drawn.held.x.last().copied()];
        let x = span(ends(&reference).into_iter().chain(ends(&current)).flatten())
            .ok_or("the waveforms hold no value")?;
        let decades = [&reference, &current]
            .iter()
            .all(|drawn| drawn.warp == AxisWarp::Log);
        let x_scale = if decades {
            XScale::Log10
        } else {
            XScale::Linear
        };
        let largest = departure(current.curve(), reference.curve(), rule, unit)
            .ok()
            .and_then(|found| found.largest)
            .filter(|largest| largest.difference > 0.0)
            .and_then(|largest| {
                let row = row_at(current.curve(), reference.curve(), walk, largest.x)?;
                Some((largest.difference, row))
            });
        Ok(Self {
            allowed,
            walk,
            x_scale,
            x: axis_range(x, x_scale),
            y: value_range(y),
            largest,
            reference,
            current,
        })
    }

    /// What each run holds at `x`, and by how much the current one differs.
    fn readings(
        &self,
        x: f64,
        (x_unit, unit): (&str, &str),
        rule: Option<&RegressionToleranceRule>,
    ) -> Vec<ReadoutRow> {
        let value = |label: &str, value: f64| (label.to_owned(), format_value(value, unit));
        let mut rows = vec![(
            x_quantity(x_unit).to_owned(),
            fmt_reading(x, x_unit, DIGITS),
        )];
        let degrees = self.walk.degrees;
        rows.extend(
            value_at(self.current.curve(), x, degrees).map(|current| value("Current", current)),
        );
        let reference = value_at(self.reference.curve(), x, degrees);
        rows.extend(reference.map(|reference| value("Reference", reference)));
        if let Some(row) = row_at(self.current.curve(), self.reference.curve(), self.walk, x) {
            let difference = row.difference();
            let sign = match difference.partial_cmp(&0.0) {
                Some(std::cmp::Ordering::Greater) => "+",
                Some(std::cmp::Ordering::Less) => "\u{2212}",
                _ => "",
            };
            rows.push((
                "Difference".to_owned(),
                format!("{sign}{}", format_value(difference.abs(), unit)),
            ));
        }
        if let (Some(reference), Some(rule)) = (reference, rule) {
            rows.push(value("Allowed", permitted_delta(reference, rule)));
        }
        rows
    }
}

/// What a run is swept over, by the unit of it.
fn x_quantity(unit: &str) -> &'static str {
    match unit {
        "s" => "Time",
        "Hz" => "Frequency",
        _ => "X",
    }
}

/// What the plot keeps between frames.
#[derive(Debug, Clone, Default)]
pub(crate) struct ReferencePlot {
    subject: Option<Subject>,
    rule: Option<RegressionToleranceRule>,
    job: Option<ResultsJob<Arc<Picture>>>,
    picture: Option<Arc<Picture>>,
    /// Why there is no picture.
    failed: Option<String>,
    /// The part of each axis the reader zoomed to.
    x: Option<(f64, f64)>,
    y: Option<(f64, f64)>,
    cursors: CursorPair,
    horizontal: [Option<f64>; 2],
    /// What a press on the plot does, and whether the cursor tool is put
    /// down: the reader's, whatever waveform is shown.
    tool: ResultPlotTool,
    cursors_put_down: bool,
    /// The curves and the band the reader hid on the legend, in its order.
    hidden: [bool; 3],
    /// The curves as the plot reduced them, and which picture they are of.
    cache: DecimationCache,
    drawn: u64,
}

/// Two are one while they show the same: a picture compares by identity.
impl PartialEq for ReferencePlot {
    fn eq(&self, other: &Self) -> bool {
        self.subject == other.subject
            && self.rule == other.rule
            && self.failed == other.failed
            && (self.x, self.y, self.cursors) == (other.x, other.y, other.cursors)
            && (
                self.horizontal,
                self.tool,
                self.cursors_put_down,
                self.hidden,
            ) == (
                other.horizontal,
                other.tool,
                other.cursors_put_down,
                other.hidden,
            )
            && match (&self.picture, &other.picture) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
    }
}

/// The waveform a frame shows.
pub(super) struct Shown<'a> {
    /// The results it is in, its place in each and the numbers of their
    /// runs: the reference's, then the current run's.
    pub(super) results: (AnalysisPresentationKey, AnalysisPresentationKey),
    pub(super) waveforms: (usize, usize),
    pub(super) runs: (u64, u64),
    /// What kind of analysis it is of, as a strip's header says it.
    pub(super) kind: &'a str,
    pub(super) reference: &'a RetainedTrace,
    pub(super) current: &'a RetainedTrace,
    /// The point it was solved at, where the runs solved several.
    pub(super) point: Option<&'a str>,
    /// The unit of what it was swept over.
    pub(super) x_unit: &'a str,
    /// The unit the values are in.
    pub(super) unit: &'a str,
    pub(super) rule: Option<&'a RegressionToleranceRule>,
}

impl ReferencePlot {
    /// The picture of `shown`, asked for when it is not the one kept: `None`
    /// while its samples are being read or it is being worked out.
    fn picture(&mut self, shown: &Shown<'_>) -> Result<Option<Arc<Picture>>, String> {
        let subject = Subject {
            results: shown.results,
            waveforms: shown.waveforms,
        };
        if self.subject.as_ref() != Some(&subject) {
            *self = Self {
                subject: Some(subject),
                drawn: self.drawn,
                tool: self.tool,
                cursors_put_down: self.cursors_put_down,
                ..Self::default()
            };
        }
        if self.rule.as_ref() != shown.rule {
            self.rule = shown.rule.cloned();
            self.job = None;
            self.picture = None;
            self.failed = None;
        }
        if let Some(why) = &self.failed {
            return Err(why.clone());
        }
        if self.picture.is_none() {
            self.work_out(shown);
        }
        match &self.failed {
            Some(why) => Err(why.clone()),
            None => Ok(self.picture.clone()),
        }
    }

    fn work_out(&mut self, shown: &Shown<'_>) {
        if self.job.is_none() {
            let held = held_waveform(shown.reference)
                .and_then(|reference| Ok((reference, held_waveform(shown.current)?)));
            let (reference, current) = match held {
                Ok(held) => held,
                Err(why) if why == BEING_READ => return,
                Err(why) => {
                    self.failed = Some(why);
                    return;
                }
            };
            let (rule, unit) = (shown.rule.cloned(), shown.unit.to_owned());
            self.job = Some(ResultsJob::start("reference-plot", move |_| {
                Picture::of(reference, current, rule.as_ref(), &unit)
                    .map(Arc::new)
                    .map_err(JobStop::Failed)
            }));
        }
        let Some(outcome) = self.job.as_ref().and_then(ResultsJob::take_outcome) else {
            return;
        };
        self.job = None;
        match outcome {
            JobOutcome::Done(picture) => {
                self.picture = Some(picture);
                self.drawn += 1;
            }
            JobOutcome::Failed(why) => self.failed = Some(why),
            JobOutcome::Cancelled => {}
        }
    }

    /// Whether a frame drew the waveforms.
    #[cfg(test)]
    pub(super) const fn is_drawn(&self) -> bool {
        self.picture.is_some()
    }

    /// Wait for the picture being worked out, for a test that draws it.
    #[cfg(test)]
    pub(super) fn settle(&self) {
        if let Some(job) = &self.job {
            assert!(job.wait(std::time::Duration::from_secs(60)));
        }
    }
}

/// The plot's tools, as every plot's bar has them, acting on this one.
struct Tools<'a> {
    state: &'a mut ReferencePlot,
}

impl WaveInstrumentHost for Tools<'_> {
    fn controls(&self) -> InstrumentControls {
        InstrumentControls {
            plot_tool: self.state.tool,
            cursor_armed: !self.state.cursors_put_down,
            show_spec_limits: false,
            show_family_envelope: false,
            show_minor_grid: false,
        }
    }

    fn request(&mut self, action: InstrumentAction) {
        let state = &mut *self.state;
        match action {
            // As in Results: the tool in hand is put down, and takes its
            // cursors with it.
            InstrumentAction::Cursor => {
                state.cursors_put_down =
                    state.tool == ResultPlotTool::Cursor && !state.cursors_put_down;
                state.tool = ResultPlotTool::Cursor;
                if state.cursors_put_down {
                    state.cursors.clear();
                }
            }
            InstrumentAction::Tool(ResultPlotTool::HorizontalCursor)
                if state.tool == ResultPlotTool::HorizontalCursor =>
            {
                state.tool = ResultPlotTool::Cursor;
                state.horizontal = [None; 2];
            }
            InstrumentAction::Tool(tool) => state.tool = tool,
            InstrumentAction::View(gesture) => match gesture.zoom_factor() {
                Some(factor) => state.zoom(factor),
                None => (state.x, state.y) = (None, None),
            },
            InstrumentAction::ToggleLimits
            | InstrumentAction::ToggleEnvelope
            | InstrumentAction::ToggleGrid
            | InstrumentAction::DropMarker
            | InstrumentAction::RestoreStrips
            | InstrumentAction::AddExpression
            | InstrumentAction::ToggleLogX
            | InstrumentAction::ToggleMaximize => {}
        }
    }

    fn export(&mut self, _requests: ExportRequests) {}

    fn inline_cursor_readout(&mut self) -> Option<String> {
        None
    }

    fn hidden_strip_count(&self) -> usize {
        0
    }

    fn active_strip(&self) -> Option<String> {
        None
    }
}

impl ReferencePlot {
    /// Zoom both axes by `factor` about the middle of what is shown.
    fn zoom(&mut self, factor: f64) {
        let Some(picture) = &self.picture else {
            return;
        };
        let zoomed = |range: (f64, f64), scale: XScale| {
            let edge = |share: f64| scale.denormalize(share, range.0, range.1);
            (edge(0.5 - 0.5 * factor), edge(0.5 + 0.5 * factor))
        };
        let x = zoomed(self.x.unwrap_or(picture.x), picture.x_scale);
        self.x = bounded_x(x, picture.x, picture.x_scale, XBound::Slide);
        self.y = Some(zoomed(self.y.unwrap_or(picture.y), XScale::Linear));
    }
}

/// The dock's Plot page over the Reference view: the tools' band, then
/// `shown` flush to the dock's sides and foot, or `nothing` to say what would
/// be there.
pub(super) fn page(
    ui: &mut Ui,
    state: &mut ReferencePlot,
    shown: Option<&Shown<'_>>,
    nothing: &str,
) {
    console::toolbar(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = BAND_GAP;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                instrument::show_plot_view_tools(ui, &mut Tools { state });
                instrument_separator(ui);
                let rest = ui.available_size();
                ui.allocate_ui_with_layout(
                    rest,
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_clip_rect(ui.max_rect().intersect(ui.clip_rect()));
                        instrument::show_plot_tools(ui, &mut Tools { state });
                    },
                );
            });
        });
    });
    let well = ui.available_rect_before_wrap();
    ui.allocate_ui(well.size(), |ui| {
        ui.set_min_height(well.height());
        match shown {
            Some(shown) => show(ui, state, shown),
            None => {
                ui.painter()
                    .rect_filled(well, 0.0, Tokens::get(ui.ctx()).color.canvas_bg);
                well_hint(ui, nothing);
            }
        }
    });
}

/// Draw `shown` in the whole of `ui`.
fn show(ui: &mut Ui, state: &mut ReferencePlot, shown: &Shown<'_>) {
    let t = Tokens::get(ui.ctx());
    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
    let name = match shown.point {
        Some(point) => format!("{} at {point}", shown.current.name),
        None => shown.current.name.clone(),
    };
    header(ui, state, shown);
    let picture = match state.picture(shown) {
        Ok(Some(picture)) => picture,
        Ok(None) => {
            ui.ctx().request_repaint();
            return;
        }
        Err(why) => {
            let at = ui.cursor().left_top() + vec2(TABLE_EDGE_INSET, 0.0);
            ui.painter().text(
                at,
                Align2::LEFT_TOP,
                format!("The waveforms cannot be drawn: {why}."),
                theme::sans(tokens::FS_0, FontWeight::Regular),
                t.color.err,
            );
            return;
        }
    };
    let units = (shown.x_unit, shown.unit);
    cursor_readings(ui, state, &picture, units, shown.rule);

    let (x0, x1) = state.x.unwrap_or(picture.x);
    let (y0, y1) = state.y.unwrap_or(picture.y);
    let x_axis = match picture.x_scale {
        XScale::Log10 => Axis::log_decades(x0, x1, units.0),
        XScale::Linear => Axis::linear(x0, x1, units.0),
    };
    let name = format!(
        "Waveform {name}: reference {} samples, current {} samples",
        grouped_count(picture.reference.held.y.len()),
        grouped_count(picture.current.held.y.len())
    );
    let mut spec = PlotSpec::new(x_axis, picture.x_scale, Axis::linear(y0, y1, units.1))
        .accessible_name(&name)
        .with_x_bounds(picture.x)
        .with_significant_digits(DIGITS);
    spec.horizontal_cursors = state.horizontal;
    spec.horizontal_cursor_interactive = state.tool == ResultPlotTool::HorizontalCursor;
    state.cache.ensure_version(state.drawn);
    let (reference, current) = shown.results;
    // The current run is drawn last, over the reference.
    let curves = [
        (&picture.reference, reference, 1),
        (&picture.current, current, 0),
    ];
    for (drawn, result, place) in curves {
        if state.hidden[place] {
            continue;
        }
        spec.traces.push(
            Trace::new(&drawn.held.x, &drawn.held.y, t.color.traces[place])
                .palette_slot(place)
                .cache_key(ResultIdentity::new(result, state.drawn).part("curve"))
                .show_single_point(),
        );
    }
    if let Some((low, high)) = picture.allowed.as_ref().filter(|_| !state.hidden[2]) {
        let columns = plot::display_columns(
            plot::plot_rect(ui, &spec).width(),
            ui.ctx().pixels_per_point(),
        );
        let edge = |y| BandMember {
            x: &picture.reference.held.x,
            y,
            parametric: false,
            shape: None,
            stored: None,
        };
        let band = state.cache.band(
            curves.len() as u64,
            &[edge(low), edge(high)],
            TraceView {
                x0,
                x1,
                y0,
                y1,
                x_scale: spec.x_scale,
                y_scale: spec.y_scale,
                columns,
                rows: 0,
            },
        );
        let color = t.color.text_faint;
        spec.underlay = Some(Box::new(move |painter, mapper| {
            let columns = band.len() as f32;
            let at = |column: usize| {
                mapper.rect.left() + (column as f32 + 0.5) / columns * mapper.rect.width()
            };
            let shown = band
                .iter()
                .enumerate()
                .filter(|(_, [low, high])| low.is_finite() && high.is_finite())
                .map(|(column, [low, high])| {
                    (
                        pos2(at(column), mapper.y(*high)),
                        pos2(at(column), mapper.y(*low)),
                    )
                })
                .collect::<Vec<(Pos2, Pos2)>>();
            plot::paint_min_max_band(painter, &shown, color, 1.0);
        }));
    }
    if let Some((difference, row)) = picture.largest {
        spec.markers.push(Marker::span(
            row.x,
            row.baseline,
            row.candidate,
            t.color.text,
            format!("Largest change {}", format_value(difference, units.1)),
        ));
    }
    let readout = |x: f64| picture.readings(x, units, shown.rule);
    plot::set_interaction_mode(ui.ctx(), state.tool.interaction_mode());
    let response = plot::show(
        ui,
        &spec,
        &mut state.cache,
        Some(&state.cursors),
        Some(&readout),
    );
    drop(spec);
    let view = response.view;
    if view.reset {
        (state.x, state.y) = (None, None);
    } else {
        if view.x_fitted {
            state.x = None;
        } else if view.x.is_some() {
            state.x = view.x;
        }
        if view.y.is_some() {
            state.y = view.y;
        }
    }
    let places = state.tool == ResultPlotTool::Cursor && !state.cursors_put_down;
    let mut placed = match (response.cursor_drag, response.clicked_x) {
        (Some((cursor, x)), _) => {
            state.cursors.set(cursor, x);
            true
        }
        (None, Some(x)) if places => state.cursors.place(x).is_some(),
        (None, _) => false,
    };
    if let Some((slot, y)) = response.horizontal_cursor
        && let Some(cursor) = state.horizontal.get_mut(slot)
    {
        *cursor = Some(y);
        placed = true;
    }
    if view.any() || placed {
        ui.ctx().request_repaint();
    }
}

/// The header every plot has: the analysis and the point, and a legend entry
/// for each run's curve and for the tolerance, which shows and hides it.
fn header(ui: &mut Ui, state: &mut ReferencePlot, shown: &Shown<'_>) {
    let t = Tokens::get(ui.ctx());
    let name = &shown.current.name;
    let words = [
        format!("{name} \u{b7} Run {}", shown.runs.1),
        format!("{name} \u{b7} Run {} (reference)", shown.runs.0),
        shown
            .rule
            .map(|rule| format!("{} tolerance", allowance_words(rule, shown.unit)))
            .unwrap_or_default(),
    ];
    let looks = [
        (t.color.traces[0], LegendGlyph::Line),
        (t.color.traces[1], LegendGlyph::Line),
        (t.color.text_faint, LegendGlyph::Band),
    ];
    let shows = if shown.rule.is_some() { 3 } else { 2 };
    let legend = words[..shows]
        .iter()
        .zip(looks)
        .zip(state.hidden)
        .map(|((name, (color, glyph)), hidden)| LegendChip {
            name,
            color,
            on: !hidden,
            glyph,
        })
        .collect::<Vec<_>>();
    let response = StripHeader::new(shown.kind, shown.point.unwrap_or_default(), &legend)
        .id_salt("verify.reference.plot")
        .pane_actions(false)
        .show(ui);
    // Nothing on this plot is selected, so a press anywhere on an entry shows
    // or hides what it names.
    if let Some(entry) = response
        .legend_visibility_clicked
        .or(response.legend_clicked)
    {
        state.hidden[entry] = !state.hidden[entry];
        ui.ctx().request_repaint();
    }
}

/// What both runs hold at each cursor placed, a line for each.
fn cursor_readings(
    ui: &mut Ui,
    state: &mut ReferencePlot,
    picture: &Picture,
    units: (&str, &str),
    rule: Option<&RegressionToleranceRule>,
) {
    let t = Tokens::get(ui.ctx());
    let mut clear = false;
    let mut first = true;
    for cursor in [CursorId::A, CursorId::B] {
        let Some(x) = state.cursors.get(cursor) else {
            continue;
        };
        let (row, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), READING_H), egui::Sense::hover());
        let row = row.shrink2(vec2(TABLE_EDGE_INSET, 0.0));
        let mut words_end = row.right();
        if std::mem::take(&mut first) {
            let label = "Clear cursors";
            let at = Rect::from_min_max(pos2(row.right() - 110.0, row.top()), row.max);
            let mut corner = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(at)
                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
            );
            let pressed = Button::new(label).compact().show(&mut corner);
            clear = pressed.clicked();
            words_end = pressed.rect.left() - 8.0;
        }
        let words = picture
            .readings(x, units, rule)
            .into_iter()
            .map(|(label, value)| format!("{label} {value}"))
            .collect::<Vec<_>>()
            .join("   ");
        let clip = Rect::from_min_max(row.min, pos2(words_end, row.bottom()));
        ui.painter()
            .with_clip_rect(clip.intersect(ui.clip_rect()))
            .text(
                row.left_center(),
                Align2::LEFT_CENTER,
                format!("{}   {words}", cursor.letter()),
                theme::mono(tokens::FS_0, FontWeight::Regular),
                t.color.text,
            );
    }
    if clear {
        state.cursors.clear();
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
mod tests;
