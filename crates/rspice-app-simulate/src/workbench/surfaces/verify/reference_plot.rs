//! The selected waveform over its reference, under the Reference table.
//!
//! It is drawn by the plot every result is drawn by: the reference and the
//! current run as two curves, the tolerance as a band about the reference, a
//! mark where the two differ most, and the same zoom, cursors and readout.
//! What is drawn is worked out once, off the frame, when the row or its
//! tolerance changes; a frame reads no sample but those under the pointer
//! and the cursors.

use std::sync::Arc;

use egui::{Align2, Color32, Pos2, Rect, Stroke, Ui, pos2, vec2};
use rspice_app_services::workbench::results_job::{JobOutcome, JobStop, ResultsJob};
use rspice_results::number_format::grouped_count;
use rspice_results::result_presentation::{AnalysisPresentationKey, ResultIdentity};
use rspice_results::verification::format_value;
use rspice_results::waveform::BEING_READ;
use rspice_results::waveform_comparison::AxisWarp;
use rspice_results::waveform_walk::{Curve, WalkRow, WalkRule, is_degrees, row_at, value_at};
use rspice_ui_kit::plot::{
    self, Axis, BandMember, CursorId, CursorPair, DecimationCache, InteractionMode, Marker,
    PlotSpec, ReadoutRow, Trace, TraceView, XScale, fmt_reading, padded_fit,
};
use rspice_ui_kit::widgets::Button;

use super::reference_rows::{
    HeldWaveform, departure, held_waveform, permitted_delta, validate_held_waveform,
};
use crate::state::{RegressionToleranceRule, RetainedTrace};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{RowKey, TABLE_EDGE_INSET};

/// The row over the plot: the waveform's name and what each line is.
const HEADER_H: f32 = 24.0;
/// One cursor's readings under the header.
const READING_H: f32 = 24.0;
/// Significant digits of a reading.
const DIGITS: usize = 4;
const CURVE_WIDTH: f32 = 1.5;

/// The two waveforms a plot is of.
#[derive(Debug, Clone, PartialEq)]
struct Subject {
    row: RowKey,
    reference: AnalysisPresentationKey,
    current: AnalysisPresentationKey,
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
            && match (&self.picture, &other.picture) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
    }
}

/// The waveform a frame shows.
pub(super) struct Shown<'a> {
    /// The row it is of, and the results it is in: the reference's and the
    /// current run's.
    pub(super) row: &'a RowKey,
    pub(super) results: (AnalysisPresentationKey, AnalysisPresentationKey),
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
            row: shown.row.clone(),
            reference: shown.results.0,
            current: shown.results.1,
        };
        if self.subject.as_ref() != Some(&subject) {
            *self = Self {
                subject: Some(subject),
                drawn: self.drawn,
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

/// Draw `shown` in the whole of `ui`.
pub(super) fn show(ui: &mut Ui, state: &mut ReferencePlot, shown: &Shown<'_>) {
    let t = Tokens::get(ui.ctx());
    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
    let name = match shown.point {
        Some(point) => format!("{} at {point}", shown.current.name),
        None => shown.current.name.clone(),
    };
    header(ui, &name, shown.rule.is_some());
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
    state.cache.ensure_version(state.drawn);
    let (reference, current) = shown.results;
    let curves = [
        (&picture.reference, reference, t.color.text_dim),
        (&picture.current, current, t.color.traces[0]),
    ];
    for (drawn, result, color) in curves {
        spec.traces.push(
            Trace::new(&drawn.held.x, &drawn.held.y, color)
                .width(CURVE_WIDTH)
                .cache_key(ResultIdentity::new(result, state.drawn).part("curve"))
                .show_single_point(),
        );
    }
    if let Some((low, high)) = &picture.allowed {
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
    plot::set_interaction_mode(ui.ctx(), InteractionMode::All);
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
    let placed = match (response.cursor_drag, response.clicked_x) {
        (Some((cursor, x)), _) => {
            state.cursors.set(cursor, x);
            true
        }
        (None, Some(x)) => state.cursors.place(x).is_some(),
        (None, None) => false,
    };
    if view.any() || placed {
        ui.ctx().request_repaint();
    }
}

/// The waveform's name, and what each line of the plot is.
fn header(ui: &mut Ui, name: &str, tolerance: bool) {
    let t = Tokens::get(ui.ctx());
    let (row, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H), egui::Sense::hover());
    let row = row.shrink2(vec2(TABLE_EDGE_INSET, 0.0));
    let painter = ui.painter().with_clip_rect(row.intersect(ui.clip_rect()));
    painter.text(
        row.left_center(),
        Align2::LEFT_CENTER,
        name,
        theme::sans(tokens::FS_0, FontWeight::SemiBold),
        t.color.text,
    );
    let entries: [(&str, Color32, f32); 3] = [
        ("current", t.color.traces[0], CURVE_WIDTH),
        ("reference", t.color.text_dim, CURVE_WIDTH),
        ("tolerance", t.color.text_faint.gamma_multiply(0.4), 8.0),
    ];
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let mut right = row.right();
    for (label, color, thick) in &entries[..if tolerance { 3 } else { 2 }] {
        let words = painter.layout_no_wrap((*label).to_owned(), font.clone(), t.color.text_dim);
        right -= words.size().x;
        let top = row.center().y - words.size().y * 0.5;
        painter.galley(pos2(right, top), words, t.color.text_dim);
        let swatch = [
            pos2(right - 20.0, row.center().y),
            pos2(right - 6.0, row.center().y),
        ];
        painter.line_segment(swatch, Stroke::new(*thick, *color));
        right -= 34.0;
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
