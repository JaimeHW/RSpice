//! The panes of an answer: for each plot the bench draws, the legend row a
//! Results pane names its curves on, and the plot under it.
//! A curve the engine could not solve is said in the plot, where it would
//! have been drawn. While the model has changes not saved, the curves it
//! drew as it was last saved stand under the ones it draws now; datasheet
//! points are drawn over the curve they plot, with how far it lies from
//! them.

use std::collections::BTreeSet;

use egui::{Color32, Pos2, Rect, Sense, Ui, UiBuilder, pos2, vec2};
use rspice_results_ui::waves::header::{LegendCurve, curve_legend_row};
use rspice_simulation::model_curves::{
    BiasValue, Curve, CurveAxis, CurveData, CurveDevice, CurveLabel, CurvePane, CurveSet,
    DatasheetPoints, fit_error_percent,
};
use rspice_ui_kit::plot::{
    self, Axis, DecimationCache, InteractionMode, PlotSpec, ReadoutRow, Trace, TraceLook,
    TraceMarkerShape, XScale, fmt_reading, paint_marker_swatch,
};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};

/// The figures a reading is given to.
const DIGITS: usize = 4;
/// The marks of datasheet points, all open so the curve shows through: the
/// first temperature's are rings, and each other temperature takes the next.
const POINT_MARKS: [TraceMarkerShape; 5] = [
    TraceMarkerShape::Circle,
    TraceMarkerShape::Square,
    TraceMarkerShape::Diamond,
    TraceMarkerShape::Triangle,
    TraceMarkerShape::TriangleDown,
];
/// The dots the curves of the model as last saved are drawn in.
const ORIGINAL_DOTS: (f32, f32) = (1.5, 3.0);
/// What the legend calls them.
const ORIGINAL: &str = "Original";

/// One curve of a pane as it is drawn: its words, its ink, its place in
/// the palette, its values or why it has none.
struct Drawn<'a> {
    label: String,
    ink: Color32,
    /// The palette slot its ink was taken from, which keeps its look while
    /// others are hidden.
    slot: usize,
    /// The dash that tells its temperature from the others'; `None` draws
    /// it solid.
    dash: Option<usize>,
    curve: &'a Curve,
}

/// What the panes draw: the curves of the model as it stands, those it drew
/// as it was last saved where it has changed since, and the points read off
/// its datasheet.
pub(super) struct Shown<'a> {
    pub(super) device: CurveDevice,
    pub(super) set: &'a CurveSet,
    pub(super) original: Option<&'a CurveSet>,
    pub(super) datasheet: &'a [DatasheetPoints],
}

/// Datasheet points under one entry of the legend: those of every curve
/// drawn at one temperature, or those of a curve the bench does not draw.
struct Sheet<'a> {
    /// The points of each datasheet curve, in its curve's ink, and the
    /// curve.
    sets: Vec<(&'a DatasheetPoints, Color32, Option<&'a CurveData>)>,
    /// What its legend entry calls it, without the fit.
    label: String,
    mark: TraceMarkerShape,
    /// How far the curves lie from the points, in percent.
    fit: Option<f64>,
}

impl Sheet<'_> {
    /// The ink its legend entry is in: its curve's, or the text's where its
    /// points are of several.
    fn ink(&self, text: Color32) -> Color32 {
        match &self.sets[..] {
            [(_, first, _), rest @ ..] if rest.iter().all(|(_, ink, _)| ink == first) => *first,
            _ => text,
        }
    }
}

/// Every pane of the answer, sharing the room left in `ui` equally. A pane's
/// legend row starts with its analysis' tag where the pane above is of
/// another analysis, as a strip's first pane does in Results. The panes share
/// one X axis, as the panes of a Results strip do: its row stands once, under
/// the last pane, which takes what is left of the room down to the dock.
pub(super) fn show_panes(ui: &mut Ui, shown: &Shown<'_>) {
    let Shown {
        set,
        original,
        datasheet,
        ..
    } = *shown;
    let original = original.filter(|original| original.panes.len() == set.panes.len());
    let mut temperatures = set
        .panes
        .iter()
        .flat_map(|pane| {
            pane.curves
                .iter()
                .filter_map(|curve| curve.label.temperature)
        })
        .map(f64::to_bits)
        .collect::<Vec<_>>();
    temperatures.sort_unstable();
    temperatures.dedup();
    let several_temperatures = temperatures.len() > 1;
    // Where nothing drew, each cause is said once, not once a pane.
    let curves = set.panes.iter().flat_map(|pane| &pane.curves);
    if curves.clone().next().is_some() && curves.clone().all(|curve| curve.outcome.is_err()) {
        message(ui, &causes(curves).join("\n"), true);
        return;
    }
    let x_span = span(
        set.panes
            .iter()
            .chain(original.iter().flat_map(|original| &original.panes))
            .flat_map(|pane| &pane.curves)
            .filter_map(|curve| curve.outcome.as_ref().ok())
            .flat_map(|data| data.x.iter().copied())
            .chain(
                datasheet
                    .iter()
                    .filter(|points| points.fixture == set.fixture)
                    .flat_map(|points| points.x.iter().copied()),
            ),
        set.panes.first().is_some_and(|pane| pane.x.log),
    );
    let count = set.panes.len().max(1);
    let room = ui.available_height();
    let ruler = if count > 1 {
        plot::X_AXIS_ROW_HEIGHT
    } else {
        0.0
    };
    // Whole rows, so that every pane's legend row lies on the page's grid.
    let row = rspice_ui_kit::panels::grid_row(ui).unwrap_or(1.0);
    let height = ((room - ruler) / count as f32 / row).floor() * row;
    for (index, pane) in set.panes.iter().enumerate() {
        let sheet = datasheet
            .iter()
            .filter(|points| points.fixture == set.fixture && points.pane == index)
            .collect::<Vec<_>>();
        let last = index + 1 == set.panes.len();
        let height = if last {
            room - height * index as f32
        } else {
            height
        };
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        // Each pane its own id, so the controls of the panes' legend rows
        // stay apart.
        let mut child = ui.new_child(
            UiBuilder::new()
                .id_salt(("curve-pane", index))
                .max_rect(rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        child.set_clip_rect(ui.clip_rect().intersect(rect));
        let tag = (index == 0 || set.panes[index - 1].analysis != pane.analysis)
            .then(|| pane.analysis_tag());
        let place = Place {
            tag,
            hidden: egui::Id::new(("workbench.models.curves.hidden", set.fixture, index)),
            x_span,
            x_row: last,
        };
        show_pane(
            &mut child,
            shown,
            PaneShown {
                pane,
                original: original.map(|original| &original.panes[index]),
                sheet: &sheet,
                several_temperatures,
            },
            place,
        );
    }
}

/// Where a pane stands among its answer's panes: the tag its legend row
/// starts with, where the curves the reader hid in it are kept, the X span
/// the panes share and whether it carries their X row.
struct Place<'a> {
    tag: Option<&'a str>,
    hidden: egui::Id,
    x_span: (f64, f64),
    x_row: bool,
}

/// One pane's curves, those it drew as the model was last saved, and the
/// datasheet points on it.
#[derive(Clone, Copy)]
struct PaneShown<'a> {
    pane: &'a CurvePane,
    original: Option<&'a CurvePane>,
    sheet: &'a [&'a DatasheetPoints],
    several_temperatures: bool,
}

/// What a curve is called in its legend: the quantity it plots where the
/// pane plots several, its family value, and its temperature where the
/// answer was drawn at several.
pub(super) fn curve_label(pane: &CurvePane, curve: &Curve, several_temperatures: bool) -> String {
    let words = label_words(pane, &curve.label, several_temperatures);
    if words.is_empty() {
        pane.y.quantity.clone()
    } else {
        words.join(" · ")
    }
}

/// What tells a curve from the others of its pane.
fn label_words(pane: &CurvePane, label: &CurveLabel, several_temperatures: bool) -> Vec<String> {
    let mut words = Vec::new();
    if let Some(series) = &label.series {
        words.push(series.clone());
    }
    if let (Some(step), Some((quantity, unit))) = (label.step, &pane.step) {
        words.push(format!("{quantity} {}", fmt_reading(step, unit, DIGITS)));
    }
    if several_temperatures && let Some(temperature) = label.temperature {
        words.push(fmt_reading(temperature, "°C", DIGITS));
    }
    words
}

/// What datasheet points are called: the datasheet, with what tells their
/// curve from the others drawn, or their temperature where they are of
/// several. Where none of the curves drawn is the datasheet's, the
/// temperature or the biases they were taken at say why.
fn sheet_label(
    shown: &Shown<'_>,
    pane: &PaneShown<'_>,
    sets: &[(&DatasheetPoints, Color32, Option<&CurveData>)],
) -> String {
    let points = sets[0].0;
    // The one curve a pane draws needs no telling from others.
    let one = sets.len() == 1 && (pane.pane.curves.len() > 1 || sets[0].2.is_none());
    let several = pane
        .sheet
        .iter()
        .any(|other| other.temperature != points.temperature);
    let label = CurveLabel {
        series: points.series.filter(|_| one).map(str::to_owned),
        step: points.step.filter(|_| one),
        temperature: points.temperature,
    };
    let drawn_there = pane.pane.curves.iter().any(|curve| {
        points
            .temperature
            .is_none_or(|temperature| curve.label.temperature == Some(temperature))
    });
    let mut words = label_words(
        pane.pane,
        &label,
        several || pane.several_temperatures || !drawn_there,
    );
    let fields = shown.set.fixture.fields();
    words.extend(points.conditions.iter().filter_map(|(at, stated)| {
        let field = fields.get(*at)?;
        let held = matches!(
            shown.set.biases.values.get(*at),
            Some(BiasValue::Value(value)) if (value - stated).abs() <= 1.0e-9 * stated.abs()
        );
        (!held).then(|| {
            format!(
                "{} {}",
                field.name_for(shown.device),
                fmt_reading(*stated, field.unit, DIGITS)
            )
        })
    }));
    if words.is_empty() {
        "Datasheet".to_owned()
    } else {
        format!("Datasheet {}", words.join(" · "))
    }
}

fn show_pane(ui: &mut Ui, shown: &Shown<'_>, this: PaneShown<'_>, place: Place<'_>) {
    let PaneShown {
        pane,
        original,
        sheet,
        several_temperatures,
    } = this;
    let t = Tokens::get(ui.ctx());
    // The curves the reader hid, by their legend words.
    let mut hidden = ui
        .ctx()
        .data(|data| data.get_temp::<BTreeSet<String>>(place.hidden))
        .unwrap_or_default();
    // A curve's colour follows its series and step; its temperature is told
    // by its dash, so a family at three temperatures reads as three dashes
    // of each colour, not nine colours.
    let mut keys: Vec<(Option<&str>, Option<u64>)> = Vec::new();
    let mut temperatures: Vec<u64> = Vec::new();
    for curve in &pane.curves {
        let key = (
            curve.label.series.as_deref(),
            curve.label.step.map(f64::to_bits),
        );
        if !keys.contains(&key) {
            keys.push(key);
        }
        if let Some(temperature) = curve.label.temperature.map(f64::to_bits)
            && !temperatures.contains(&temperature)
        {
            temperatures.push(temperature);
        }
    }
    let drawn = pane
        .curves
        .iter()
        .map(|curve| {
            let key = (
                curve.label.series.as_deref(),
                curve.label.step.map(f64::to_bits),
            );
            let at = keys.iter().position(|held| *held == key).unwrap_or(0);
            let dash = curve
                .label
                .temperature
                .map(f64::to_bits)
                .and_then(|temperature| temperatures.iter().position(|held| *held == temperature))
                .filter(|at| *at > 0);
            Drawn {
                label: curve_label(pane, curve, several_temperatures),
                ink: if curve.outcome.is_ok() {
                    t.color.traces[at % t.color.traces.len()]
                } else {
                    t.color.err
                },
                slot: at,
                dash,
                curve,
            }
        })
        .collect::<Vec<_>>();
    // The points take their curve's ink, and their temperature's mark; those
    // none of the curves drawn is the datasheet's curve of stand in the text
    // ink, with no fit to give.
    let mut marked: Vec<Option<f64>> = Vec::new();
    for points in sheet {
        if !marked.contains(&points.temperature) {
            marked.push(points.temperature);
        }
    }
    let mut sheets: Vec<Sheet<'_>> = Vec::new();
    for points in sheet {
        let matched = drawn.iter().find_map(|drawn| {
            let data = drawn.curve.outcome.as_ref().ok()?;
            points
                .are_of(shown.set, drawn.curve)
                .then_some((drawn.ink, data))
        });
        let mark = marked
            .iter()
            .position(|temperature| *temperature == points.temperature)
            .unwrap_or_default();
        let mark = POINT_MARKS[mark % POINT_MARKS.len()];
        let set = (
            *points,
            matched.map_or(t.color.text, |(ink, _)| ink),
            matched.map(|(_, data)| data),
        );
        // A family's points are one entry: its fit is the whole family's.
        let held = sheets.iter_mut().find(|held| {
            matched.is_some()
                && held.sets[0].2.is_some()
                && held.sets[0].0.temperature == points.temperature
        });
        match held {
            Some(held) => held.sets.push(set),
            None => sheets.push(Sheet {
                sets: vec![set],
                label: String::new(),
                mark,
                fit: None,
            }),
        }
    }
    for sheet in &mut sheets {
        sheet.label = sheet_label(shown, &this, &sheet.sets);
        sheet.fit = fit_error_percent(
            sheet
                .sets
                .iter()
                .filter_map(|(points, _, data)| Some(((*data)?, &points.x[..], &points.y[..]))),
            pane.x.log,
        );
    }
    let before = original
        .iter()
        .flat_map(|original| &original.curves)
        .filter_map(|curve| curve.outcome.as_ref().ok())
        .collect::<Vec<_>>();
    // Each curve as the plot draws it, so its swatch is the curve.
    fn trace<'a>(drawn: &Drawn<'_>, data: &'a CurveData) -> Trace<'a> {
        let trace = Trace::new(&data.x, &data.y, drawn.ink).palette_slot(drawn.slot);
        match drawn.dash {
            Some(dash) => trace.dash_style(dash),
            None => trace,
        }
    }
    let solid = TraceLook {
        dash: None,
        marker: None,
    };
    let mut names = drawn
        .iter()
        .map(|drawn| {
            if drawn.curve.outcome.is_ok() {
                drawn.label.clone()
            } else {
                format!("{} \u{2014} not drawn", drawn.label)
            }
        })
        .collect::<Vec<_>>();
    names.extend(sheets.iter().map(|sheet| match sheet.fit {
        Some(error) => format!("{} \u{b7} error {error:.1} %", sheet.label),
        None => sheet.label.clone(),
    }));
    let mut entries = drawn
        .iter()
        .zip(&names)
        .enumerate()
        .map(|(at, (this, name))| LegendCurve {
            name,
            color: this.ink,
            look: this.curve.outcome.as_ref().map_or(solid, |data| {
                trace(this, data).look(this.slot, t.color_safe_traces)
            }),
            // A family's members stand closer together than the families.
            member: at > 0 && drawn[at - 1].curve.label.series == this.curve.label.series,
            visible: !hidden.contains(&this.label),
            markers_only: false,
            kept: false,
        })
        .collect::<Vec<_>>();
    entries.extend(
        sheets
            .iter()
            .zip(&names[drawn.len()..])
            .map(|(sheet, name)| LegendCurve {
                name,
                color: sheet.ink(t.color.text),
                look: TraceLook {
                    dash: None,
                    marker: Some(sheet.mark),
                },
                member: false,
                visible: !hidden.contains(&sheet.label),
                // The datasheet's points are drawn as marks alone, and their
                // fit is read however many curves the pane has.
                markers_only: true,
                kept: true,
            }),
    );
    if !before.is_empty() {
        entries.push(LegendCurve {
            name: ORIGINAL,
            color: t.color.canvas_text_dim,
            look: TraceLook {
                dash: Some(ORIGINAL_DOTS),
                marker: None,
            },
            member: false,
            visible: !hidden.contains(ORIGINAL),
            markers_only: false,
            kept: true,
        });
    }
    if let Some(pressed) = curve_legend_row(ui, place.tag, &entries) {
        let label = match drawn.get(pressed) {
            Some(drawn) => drawn.curve.outcome.is_ok().then_some(drawn.label.as_str()),
            None => Some(
                sheets
                    .get(pressed - drawn.len())
                    .map_or(ORIGINAL, |sheet| sheet.label.as_str()),
            ),
        };
        if let Some(label) = label
            && !hidden.remove(label)
        {
            hidden.insert(label.to_owned());
        }
        ui.ctx()
            .data_mut(|data| data.insert_temp(place.hidden, hidden.clone()));
    }

    // The axes span every curve that drew, so hiding one moves none of them.
    let solved = drawn
        .iter()
        .filter_map(|drawn| drawn.curve.outcome.as_ref().ok().map(|data| (drawn, data)))
        .collect::<Vec<_>>();
    let data = solved
        .iter()
        .copied()
        .filter(|(drawn, _)| !hidden.contains(&drawn.label))
        .collect::<Vec<_>>();
    // A pane none of whose curves drew has no axes to draw: it says why.
    if solved.is_empty() {
        message(
            ui,
            &causes(drawn.iter().map(|drawn| drawn.curve)).join("\n"),
            true,
        );
        return;
    }
    let ys = solved
        .iter()
        .map(|(_, data)| *data)
        .chain(before.iter().copied())
        .flat_map(|data| data.y.iter().copied())
        .chain(sheet.iter().flat_map(|points| points.y.iter().copied()));
    let x_axis = axis(&pane.x, place.x_span, false);
    let y_axis = axis(&pane.y, span(ys, pane.y.log), true);
    let x_scale = if pane.x.log {
        XScale::Log10
    } else {
        XScale::Linear
    };
    let name = format!("{} against {}", pane.y.quantity, pane.x.quantity);
    let mut spec = PlotSpec::new(x_axis, x_scale, y_axis).accessible_name(&name);
    if !place.x_row {
        spec = spec.without_x_axis_chrome();
    }
    if pane.y.log {
        spec = spec.with_log_y();
    }
    let before = if hidden.contains(ORIGINAL) {
        Vec::new()
    } else {
        before
    };
    for data in &before {
        spec.traces.push(
            Trace::new(&data.x, &data.y, t.color.canvas_text_dim)
                .width(1.3)
                .chosen_look(Some(Some(ORIGINAL_DOTS)), Some(None)),
        );
    }
    for (drawn, data) in &data {
        spec.traces.push(trace(drawn, data));
    }
    let failures = drawn
        .iter()
        .filter_map(|drawn| {
            drawn
                .curve
                .outcome
                .as_ref()
                .err()
                .map(|message| format!("{}: {}", drawn.label, plain_cause(message)))
        })
        .collect::<Vec<_>>();
    let marks = sheets
        .iter()
        .filter(|sheet| !hidden.contains(&sheet.label))
        .collect::<Vec<_>>();
    let (y_min, y_max) = (spec.y.min, spec.y.max);
    let (x_log, y_log) = (pane.x.log, pane.y.log);
    spec.overlay = Some(Box::new(move |painter, mapper| {
        let y_at = |value: f64| {
            if y_log {
                let fraction = (value.log10() - y_min.log10()) / (y_max.log10() - y_min.log10());
                mapper.rect.bottom() - fraction as f32 * mapper.rect.height()
            } else {
                mapper.y(value)
            }
        };
        let sets = marks
            .iter()
            .flat_map(|sheet| sheet.sets.iter().map(|set| (sheet.mark, set)));
        for (mark, (points, ink, _)) in sets {
            let mut last = Pos2::new(f32::NEG_INFINITY, 0.0);
            for (&x, &y) in points.x.iter().zip(&points.y) {
                // Nothing at or below zero has a place on decades.
                if (x_log && x <= 0.0) || (y_log && y <= 0.0) {
                    continue;
                }
                let at = pos2(mapper.x(x), y_at(y));
                // A point on the one before it adds nothing to the picture.
                if at.distance(last) < 0.5 {
                    continue;
                }
                last = at;
                paint_marker_swatch(
                    painter,
                    Rect::from_center_size(at, vec2(8.0, 8.0)),
                    *ink,
                    mark,
                    Color32::TRANSPARENT,
                );
            }
        }
    }));
    let err = t.color.err;
    spec.underlay = Some(Box::new(move |painter, mapper| {
        // A failed curve says why where it would have been drawn.
        let font = theme::sans(tokens::FS_1, FontWeight::Regular);
        let mut top = mapper.rect.top() + 6.0;
        for failure in &failures {
            let galley = painter.layout(
                failure.clone(),
                font.clone(),
                err,
                (mapper.rect.width() - 16.0).max(40.0),
            );
            let height = galley.size().y;
            painter.galley(pos2(mapper.rect.left() + 8.0, top), galley, err);
            top += height + 4.0;
        }
    }));
    let x_unit = pane.x.unit.clone();
    let y_unit = pane.y.unit.clone();
    let x_quantity = pane.x.quantity.clone();
    let readout = |x: f64| -> Vec<ReadoutRow> {
        let mut rows = vec![(x_quantity.clone(), fmt_reading(x, &x_unit, DIGITS))];
        rows.extend(data.iter().filter_map(|(drawn, data)| {
            value_at(data, x).map(|y| (drawn.label.clone(), fmt_reading(y, &y_unit, DIGITS)))
        }));
        // What the one curve of a pane was is read beside what it is.
        if let ([_], [original]) = (&data[..], &before[..])
            && let Some(y) = value_at(original, x)
        {
            rows.push((ORIGINAL.to_owned(), fmt_reading(y, &y_unit, DIGITS)));
        }
        rows
    };
    plot::set_interaction_mode(ui.ctx(), InteractionMode::Select);
    plot::show(
        ui,
        &spec,
        &mut DecimationCache::default(),
        None,
        Some(&readout),
    );
}

/// The value `data` passes through at `x`, between the points either side.
fn value_at(data: &CurveData, x: f64) -> Option<f64> {
    data.x
        .windows(2)
        .zip(data.y.windows(2))
        .find_map(|(xs, ys)| {
            let (low, high) = if xs[0] <= xs[1] {
                (xs[0], xs[1])
            } else {
                (xs[1], xs[0])
            };
            if x < low || x > high {
                return None;
            }
            if xs[1] == xs[0] {
                return Some(ys[0]);
            }
            Some(ys[0] + (ys[1] - ys[0]) * (x - xs[0]) / (xs[1] - xs[0]))
        })
}

/// The span `values` cover: on decades, the whole decades around the
/// values above zero; else the values' own span. A span with nothing in it
/// is a unit one.
fn span(values: impl Iterator<Item = f64>, log: bool) -> (f64, f64) {
    let (low, high) = values
        .filter(|value| value.is_finite() && (!log || *value > 0.0))
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
            (low.min(value), high.max(value))
        });
    if !low.is_finite() {
        return if log { (1.0, 10.0) } else { (0.0, 1.0) };
    }
    if log {
        let low = 10f64.powf(low.log10().floor());
        let high = 10f64.powf(high.log10().ceil());
        return (low, if high > low { high } else { low * 10.0 });
    }
    if high > low {
        (low, high)
    } else {
        let pad = if high == 0.0 { 1.0 } else { high.abs() * 0.1 };
        (low - pad, high + pad)
    }
}

/// An axis over `span`: the quantity is its caption, the unit is stated once.
/// A value axis takes room above and below its curves; a swept one spans the
/// sweep exactly.
fn axis(axis: &CurveAxis, span: (f64, f64), value: bool) -> Axis {
    // A phase is read in the steps a reader counts degrees in, each tick
    // marked as degrees.
    if value && !axis.log && axis.unit == "\u{b0}" {
        let (low, high) = plot::padded_fit(span);
        let step = match high - low {
            s if s <= 60.0 => 15.0,
            s if s <= 135.0 => 30.0,
            s if s <= 400.0 => 45.0,
            _ => 90.0,
        };
        let (low, high) = ((low / step).floor() * step, (high / step).ceil() * step);
        let ticks = (0..=((high - low) / step).round() as usize)
            .map(|at| low + at as f64 * step)
            .collect::<Vec<_>>();
        let mut built = Axis::with_ticks(low, high, "", &ticks);
        built.ticks = ticks
            .iter()
            .map(|tick| (*tick, format!("{tick:.0}\u{b0}")))
            .collect();
        return built.with_label(axis.quantity.clone());
    }
    let built = if axis.log {
        Axis::log_decades(span.0, span.1, axis.unit.clone())
    } else if value {
        let (low, high) = plot::padded_fit(span);
        Axis::linear(low, high, axis.unit.clone())
    } else {
        Axis::linear(span.0, span.1, axis.unit.clone())
    };
    built.with_label(axis.quantity.clone())
}

/// Why `curves` were not drawn, each cause once.
fn causes<'a>(curves: impl Iterator<Item = &'a Curve>) -> Vec<String> {
    let mut causes = Vec::new();
    for curve in curves {
        if let Err(cause) = &curve.outcome {
            let said = plain_cause(cause);
            if !causes.contains(&said) {
                causes.push(said);
            }
        }
    }
    causes
}

/// What the engine said about a curve it could not draw, as a reader
/// needs it: a subcircuit no file defines is named, with what to do.
fn plain_cause(cause: &str) -> String {
    if let Some(at) = cause.find("Subcircuit ")
        && let Some(name) = cause[at + "Subcircuit ".len()..].split_whitespace().next()
        && cause.contains("has not been defined")
    {
        return format!(
            "This part uses a subcircuit, {name}, that none of the project's model files \
             defines. Add the file that holds {name} to draw its curves."
        );
    }
    let mut said = cause;
    for prefix in ["Parse error: ", "subcircuit flattening error: "] {
        said = said.strip_prefix(prefix).unwrap_or(said);
    }
    let mut chars = said.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// `text` where the panes would be, for an answer with nothing to draw: in
/// the error tone where it says why a curve was not drawn.
pub(super) fn message(ui: &mut Ui, text: &str, error: bool) {
    let t = Tokens::get(ui.ctx());
    let ink = if error { t.color.err } else { t.color.text_dim };
    let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text));
    let galley = ui.painter().layout(
        text.to_owned(),
        theme::sans(tokens::FS_2, FontWeight::Regular),
        ink,
        (rect.width() - 48.0).clamp(80.0, 560.0),
    );
    let at = rect.center() - galley.size() * 0.5;
    ui.painter().galley(Pos2::new(at.x, at.y), galley, ink);
}
