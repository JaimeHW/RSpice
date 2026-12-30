//! A strip as the sheet draws it, taken from it for a page to show the same: the curves of each
//! axis with their inks and names, the scales and the ranges, the digital lanes and what the
//! reader placed on them.

use super::cursor_values::marker_x;
use super::dock::marker_label;
use super::header::curve_words;
use super::lanes::{self, BusReader};
use super::logic::{BusLane, LaneRow, LogicLane, LogicLevel};
use super::pane::{ResolvedExpr, SwatchStyle, nominals_last, same_family};
use super::stack::{
    by_pane, expression_extremes, expression_hue_slot, log_y_drawn, maximized_or_all,
    model_is_visible, pane_trace_extremes, reads_on_another_axis, shared_x_view, strips_of,
};
use super::{
    DisplayName, SHARED_X_SLOT, StripCurves, StripModel, StripTrace, UnitPane, anchor_key,
    cursor_interpolation,
};
use crate::session::{NoteAnchor, ResultViewerState, XyCurveOf};
use rspice_results::display_preferences::CursorInterpolation;
use rspice_results::drawn_strip::{
    DrawnAbscissa, DrawnAxis, DrawnCurve, DrawnJoin, DrawnLane, DrawnLevel, DrawnMarker, DrawnNote,
    DrawnNoteAnchor, DrawnPane, DrawnSpan, DrawnStrip,
};
use rspice_results::result_presentation::{MarkerKind, ResultViewer, WaveformPresentationKey};
use rspice_results::visualization_document::TraceDraw;
use rspice_ui_kit::plot::{CursorPair, XScale};
use std::collections::HashMap;

/// What a strip is drawn with besides its model and the session.
pub struct DrawnWith<'a> {
    /// The number of its analysis in the run.
    pub analysis_id: u64,
    /// The strip's expressions, evaluated.
    pub expressions: Vec<ResolvedExpr>,
    pub interpolation: CursorInterpolation,
    /// A signal's name as the design writes it.
    pub display_name: DisplayName<'a>,
    /// What a run overlaid on the strip is called.
    pub run_name: &'a dyn Fn(u64) -> String,
    /// What the members of the strip's family are called together, `trials`; empty outside one.
    pub members: &'a str,
}

/// `model`, one strip of `models`, as the sheet draws it, or `None` where it draws no curve and
/// no lane.
pub fn drawn_strip(
    model: &StripModel,
    models: &[StripModel],
    session: &mut ResultViewerState,
    with: DrawnWith<'_>,
) -> Option<DrawnStrip> {
    let window = shared_x_view(session, model.analysis_key).or(model.x_range)?;
    let unit_panes = model.unit_panes();
    let expressions = by_pane(model, &unit_panes, with.expressions.clone());
    let mut panes = Vec::new();
    for (pane, mut expressions) in unit_panes.iter().zip(expressions) {
        expressions.extend(lanes::real_step_traces(model, pane, window));
        let axes = drawn_axes(model, session, pane, &expressions, &with);
        if !axes.is_empty() {
            panes.push(DrawnPane { axes });
        }
    }
    let lanes = drawn_lanes(model, session, window, with.display_name);
    if panes.is_empty() && lanes.is_empty() {
        return None;
    }
    let cursors = cursors_on(model, models, session);
    Some(DrawnStrip {
        analysis_id: with.analysis_id,
        title: model.subtitle.clone(),
        abscissa: DrawnAbscissa {
            quantity: model.x_label.clone(),
            unit: model.x_unit.clone(),
            logarithmic: model.x_scale == XScale::Log10,
            window,
        },
        lanes,
        interpolation: with.interpolation,
        cursors: [cursors.a, cursors.b],
        markers: drawn_markers(model, session, &with.expressions, &panes),
        notes: drawn_notes(model, session, &unit_panes, with.interpolation),
        panes,
    })
}

/// The strips the sheet stands, in its order, each by its model's place among `models` and, for
/// one drawn against a signal, its own among the session's.
pub fn sheet_strips(
    models: &[StripModel],
    session: &ResultViewerState,
) -> Vec<(usize, Option<usize>)> {
    let shown: Vec<&StripModel> = models
        .iter()
        .filter(|model| model_is_visible(model, models, session))
        .collect();
    let place = |model: &StripModel| {
        models
            .iter()
            .position(|held| held.analysis_key == model.analysis_key)
    };
    maximized_or_all(strips_of(&shown, session), session)
        .into_iter()
        .filter_map(|(model, xy)| Some((place(model)?, xy)))
        .collect()
}

/// What the strip at `index` among those drawn against a signal is drawn against, while a curve of
/// it is still being calculated or read. Its curves are paired as the sheet draws them, so a page
/// taken before they all are would leave some off.
pub fn still_pairing(session: &ResultViewerState, index: usize) -> Option<&str> {
    let strip = session.xy_strips.get(index)?;
    let waits = session.xy_focus.waiting.contains(&strip.key());
    waits.then(|| super::xy::abscissa_label(&strip.abscissa))
}

/// The strip at `index` among those drawn against a signal, a pane of `model`, as the sheet last
/// drew it: each curve as it was paired with the abscissa there. `None` where it drew nothing.
pub fn drawn_against_a_signal(
    model: &StripModel,
    session: &mut ResultViewerState,
    index: usize,
    with: DrawnWith<'_>,
) -> Option<DrawnStrip> {
    let strip = session.xy_strips.get(index)?.clone();
    let drawn = session.xy_focus.drawn.get(&strip.key())?.clone();
    let panes = model.unit_panes();
    let at = panes.iter().position(|pane| pane.axis == strip.unit)?;
    let pane = &panes[at];
    let expressions = by_pane(model, &panes, with.expressions.clone()).swap_remove(at);
    let expressions: Vec<&ResolvedExpr> = expressions.iter().collect();
    let sources =
        pane.traces
            .iter()
            .filter(|&&index| index < model.traces.len())
            .map(|&index| XyCurveOf::Trace(index))
            .chain(expressions.iter().map(|expression| {
                XyCurveOf::Expression(expression.slot, expression.presentation_key)
            }));
    let curves: Vec<DrawnCurve> = sources
        .zip(drawn_curves(model, &pane.traces, &expressions, &with))
        .filter_map(|(of, curve)| {
            let paired = drawn.curves.iter().find(|curve| curve.of == of)?;
            let points = |values: &[f64]| values[paired.range.clone()].to_vec().into();
            Some(DrawnCurve {
                x: points(&paired.data.x),
                y: points(&paired.data.y),
                ..curve
            })
        })
        .collect();
    if curves.is_empty() {
        return None;
    }
    Some(DrawnStrip {
        analysis_id: with.analysis_id,
        title: format!(
            "{} \u{b7} {}",
            model.subtitle,
            super::xy::strip_name(model, pane, &strip.abscissa)
        ),
        abscissa: DrawnAbscissa {
            quantity: super::xy::abscissa_label(&strip.abscissa).to_owned(),
            unit: plain_unit(&drawn.x_unit),
            logarithmic: drawn.log_x,
            window: drawn.x,
        },
        lanes: Vec::new(),
        panes: vec![DrawnPane {
            axes: vec![DrawnAxis {
                key: pane.unit.to_owned(),
                unit: plain_unit(pane.axis_unit()),
                logarithmic: drawn.log_y,
                range: Some(drawn.y),
                curves,
            }],
        }],
        interpolation: with.interpolation,
        cursors: [None; 2],
        markers: Vec::new(),
        notes: Vec::new(),
    })
}

/// The cursors, where the strip shows them: it holds them, or they are linked across strips of
/// one axis and the strip that holds them has this one's.
fn cursors_on(
    model: &StripModel,
    models: &[StripModel],
    session: &ResultViewerState,
) -> CursorPair {
    let holds = session.cursor_strip == Some(model.analysis_index);
    let linked = || {
        session.linked_cursors
            && session
                .cursor_strip
                .and_then(|holder| models.iter().find(|model| model.analysis_index == holder))
                .is_some_and(|holder| holder.cursor_domain() == model.cursor_domain())
    };
    if holds || linked() {
        session.cursors
    } else {
        CursorPair::default()
    }
}

/// The axes of `pane` that draw a curve, its first before the others.
fn drawn_axes(
    model: &StripModel,
    session: &mut ResultViewerState,
    pane: &UnitPane,
    expressions: &[ResolvedExpr],
    with: &DrawnWith<'_>,
) -> Vec<DrawnAxis> {
    let first: Vec<&ResolvedExpr> = expressions
        .iter()
        .filter(|expression| !reads_on_another_axis(pane, expression))
        .collect();
    let mut whole = pane_trace_extremes(&mut session.derived, model, &pane.traces, None, |_| {});
    for expression in &first {
        whole.absorb(expression_extremes(&mut session.derived, expression, None));
    }
    let logarithmic = log_y_drawn(session, model, pane, whole.positive_range().is_some());
    let pinned = |slot: usize| {
        session
            .analysis_plot_view_pane(ResultViewer::Waves, model.analysis_key, slot)
            .y
    };
    let further = pane.secondary.iter().map(|axis| {
        let expressions: Vec<&ResolvedExpr> = expressions
            .iter()
            .filter(|expression| {
                expression.slot != usize::MAX && axis.expressions.contains(&expression.slot)
            })
            .collect();
        DrawnAxis {
            key: axis_key(pane, axis.unit),
            unit: plain_unit(axis.unit),
            logarithmic: false,
            range: pinned(axis.slot),
            curves: drawn_curves(
                model,
                &nominals_last(model, &axis.traces),
                &expressions,
                with,
            ),
        }
    });
    std::iter::once(DrawnAxis {
        key: pane.unit.to_owned(),
        unit: plain_unit(pane.axis_unit()),
        logarithmic,
        range: pinned(pane.slot),
        curves: drawn_curves(model, &nominals_last(model, &pane.traces), &first, with),
    })
    .chain(further)
    .filter(|axis| !axis.curves.is_empty())
    .collect()
}

/// `unit` as an axis letters it: a ratio's is not lettered.
fn plain_unit(unit: &str) -> String {
    if unit == "1" { "" } else { unit }.to_owned()
}

/// What tells the axis of `unit` in `pane` from the strip's other axes.
fn axis_key(pane: &UnitPane, unit: &str) -> String {
    if pane.secondary.iter().any(|axis| axis.unit == unit) {
        format!("{} \u{b7} {unit}", pane.unit)
    } else {
        pane.unit.to_owned()
    }
}

/// The curves of one axis in the order the sheet strokes them: its signals, then its
/// expressions. The members of a family that nothing tells apart are named as one.
fn drawn_curves(
    model: &StripModel,
    traces: &[usize],
    expressions: &[&ResolvedExpr],
    with: &DrawnWith<'_>,
) -> Vec<DrawnCurve> {
    let traces: Vec<(usize, &StripTrace)> = traces
        .iter()
        .filter_map(|&index| Some((index, model.traces.get(index)?)))
        .collect();
    let mut families: Vec<(&StripTrace, usize)> = Vec::new();
    let mut family_of = Vec::with_capacity(traces.len());
    let mut first_of: HashMap<(u64, bool, &str), Vec<usize>> = HashMap::new();
    for (_, trace) in &traces {
        // Members lie among as many families as the axis has quantities, so each looks only
        // among those of its own signal.
        let known = first_of
            .entry((
                trace.run_id,
                trace.overlay,
                trace.source_waveform_name.as_str(),
            ))
            .or_default();
        let found = known.iter().copied().find(|&at| {
            let (lead, _) = families[at];
            same_family(trace, lead)
                && trace.color == lead.color
                && trace.family_style == lead.family_style
        });
        let at = found.unwrap_or_else(|| {
            families.push((trace, 0));
            known.push(families.len() - 1);
            families.len() - 1
        });
        families[at].1 += 1;
        family_of.push(at);
    }
    let named = |name: &str, count: usize| {
        let members = if with.members.is_empty() {
            "curves"
        } else {
            with.members
        };
        (count > 1).then(|| {
            let base = name.split_once(" \u{b7} ").map_or(name, |(base, _)| base);
            format!("{base} \u{b7} {count} {members}")
        })
    };
    let mut curves: Vec<DrawnCurve> = traces
        .iter()
        .zip(&family_of)
        .map(|(&(index, trace), &family)| {
            let shown = (with.display_name)(&trace.name);
            let label = curve_words(&shown, trace.kind).into_owned();
            let (of_run, ink) = if trace.overlay {
                (
                    format!(" \u{b7} {}", (with.run_name)(trace.run_id)),
                    super::pane::full_ink(trace).gamma_multiply(super::pane::OVERLAY_ALPHA),
                )
            } else {
                (String::new(), trace.color)
            };
            let look = SwatchStyle::of(trace).look(false);
            DrawnCurve {
                identity: curve_identity(index, trace),
                family: named(&label, families[family].1).map(|name| name + &of_run),
                label: label + &of_run,
                ink: on_paper(ink),
                dash: look.dash,
                join: match trace.style.draw {
                    TraceDraw::Line => DrawnJoin::Line,
                    TraceDraw::Points => DrawnJoin::Points,
                    TraceDraw::Steps => DrawnJoin::Steps,
                    TraceDraw::Stems => DrawnJoin::Stems,
                },
                x: trace.x.clone(),
                y: trace.y.clone(),
                sum_of: Vec::new(),
            }
        })
        .collect();
    curves.extend(expressions.iter().map(|expression| {
        let members = expressions
            .iter()
            .filter(|other| {
                other.slot == expression.slot
                    && other.color == expression.color
                    && other.family_style == expression.family_style
            })
            .count();
        let look = SwatchStyle {
            palette_slot: (expression.slot != usize::MAX)
                .then(|| expression_hue_slot(model, expression.slot)),
            family_style: expression.family_style,
            ordinal: 0,
            style: Default::default(),
        }
        .look(false);
        DrawnCurve {
            identity: expression_identity(expression),
            label: expression.label.clone(),
            family: (expression.slot != usize::MAX)
                .then(|| named(&expression.label, members))
                .flatten(),
            ink: on_paper(expression.color),
            dash: look.dash,
            join: DrawnJoin::Line,
            x: expression.x.clone(),
            y: expression.y.clone(),
            sum_of: Vec::new(),
        }
    }));
    curves
}

fn curve_identity(index: usize, trace: &StripTrace) -> String {
    format!("{index}:{}", trace.name)
}

fn expression_identity(expression: &ResolvedExpr) -> String {
    format!(
        "expression:{}:{}:{}",
        expression.slot, expression.presentation_key, expression.label
    )
}

/// `color` as it lies on white paper.
fn on_paper(color: egui::Color32) -> [u8; 3] {
    let ground = 255 - color.a();
    [color.r(), color.g(), color.b()].map(|channel| channel.saturating_add(ground))
}

fn drawn_markers(
    model: &StripModel,
    session: &ResultViewerState,
    expressions: &[ResolvedExpr],
    panes: &[DrawnPane],
) -> Vec<DrawnMarker> {
    let rows = session
        .analysis_exprs
        .get(&model.analysis_key)
        .map_or_else(Vec::new, |list| {
            model.expression_rows(list, expressions.iter().cloned())
        });
    let curves = StripCurves {
        model,
        expressions: &rows,
    };
    let identities = (model.traces.iter().enumerate())
        .map(|(index, trace)| (trace, None::<&ResolvedExpr>, index))
        .chain(
            rows.iter()
                .zip(expressions)
                .map(|(row, drawn)| (row, Some(drawn), 0)),
        );
    let identity = |anchor: &WaveformPresentationKey| {
        let (trace, expression, index) =
            (identities.clone()).find(|(trace, ..)| anchor_key(model, trace) == *anchor)?;
        Some(match expression {
            Some(expression) => expression_identity(expression),
            None => curve_identity(index, trace),
        })
    };
    session
        .strip_markers(model.analysis_key)
        .filter_map(|marker| {
            let curve = if marker.kind() == MarkerKind::Spec {
                None
            } else {
                // One whose curve is off the plot is not drawn.
                let curve = identity(marker.anchor())?;
                panes
                    .iter()
                    .flat_map(|pane| &pane.axes)
                    .flat_map(|axis| &axis.curves)
                    .any(|drawn| drawn.identity == curve)
                    .then_some(())?;
                Some(curve)
            };
            Some(DrawnMarker {
                label: marker_label(marker),
                kind: marker.kind(),
                x: marker_x(curves, session, marker).unwrap_or_else(|seed| seed),
                curve,
            })
        })
        .collect()
}

fn drawn_notes(
    model: &StripModel,
    session: &ResultViewerState,
    panes: &[UnitPane],
    interpolation: CursorInterpolation,
) -> Vec<DrawnNote> {
    // The axis that reads `unit`: a pane is kept by its first one's.
    let axis_of = |unit: &str| {
        panes
            .iter()
            .find(|pane| pane.unit == unit)
            .or_else(|| {
                panes
                    .iter()
                    .find(|pane| pane.secondary.iter().any(|axis| axis.unit == unit))
            })
            .map(|pane| axis_key(pane, unit))
    };
    session
        .strip_notes(model.analysis_key)
        .filter_map(|note| {
            let anchor = match &note.anchor {
                NoteAnchor::Frame { unit, x, y } => {
                    let pane = panes.iter().find(|pane| {
                        unit.as_deref()
                            .map_or(pane.slot == SHARED_X_SLOT, |unit| unit == pane.unit)
                    })?;
                    DrawnNoteAnchor::Place {
                        axis: pane.unit.to_owned(),
                        x_fraction: f64::from(*x),
                        y_fraction: f64::from(*y),
                    }
                }
                NoteAnchor::Trace { anchor, x, .. } => {
                    let (index, trace) =
                        model.traces.iter().enumerate().find(|(_, trace)| {
                            !trace.overlay && anchor_key(model, trace) == *anchor
                        })?;
                    let axis = panes.iter().find_map(|pane| {
                        if pane.traces.contains(&index) {
                            return Some(pane.unit.to_owned());
                        }
                        let further = pane
                            .secondary
                            .iter()
                            .find(|axis| axis.traces.contains(&index))?;
                        Some(axis_key(pane, further.unit))
                    })?;
                    DrawnNoteAnchor::Point {
                        axis,
                        x: *x,
                        y: model.trace_value(trace, *x, cursor_interpolation(interpolation)),
                    }
                }
                NoteAnchor::Data { unit, x, y } => DrawnNoteAnchor::Point {
                    axis: axis_of(unit)?,
                    x: *x,
                    y: *y,
                },
            };
            Some(DrawnNote {
                id: note.retained_id.get(),
                text: note.text.clone(),
                anchor,
            })
        })
        .collect()
}

/// How many cells of the window tell one change of a lane from the next: finer than a page's
/// columns.
const LANE_CELLS: f64 = 2_000.0;

/// The strip's logic and bus rows over `window`, in the order the reader has them.
fn drawn_lanes(
    model: &StripModel,
    session: &mut ResultViewerState,
    window: (f64, f64),
    display_name: DisplayName<'_>,
) -> Vec<DrawnLane> {
    let Some(history) = lanes::lanes_over(model, window) else {
        return Vec::new();
    };
    let layout = session.event_lanes.get(&model.analysis_key).cloned();
    let specs = lanes::lane_specs(model, layout.as_ref());
    let user = lanes::user_bus_lanes(
        &mut session.derived,
        model,
        &history,
        &specs,
        BusReader::Lanes,
    );
    let logic = |lane: &LogicLane, color| DrawnLane {
        label: display_name(lane.name()).into_owned(),
        ink: on_paper(color),
        spans: spans(lane.times(), window, |at| {
            lane.levels().get(at).map(|level| match level {
                LogicLevel::Low => DrawnLevel::Low,
                LogicLevel::High => DrawnLevel::High,
                LogicLevel::Unknown => DrawnLevel::Unknown,
                LogicLevel::HighImpedance => DrawnLevel::Floating,
            })
        }),
    };
    let mut drawn = Vec::new();
    for row in lanes::lane_rows(&history, &specs, &user) {
        match row {
            LaneRow::Logic { lane, color } => drawn.push(logic(lane, color)),
            LaneRow::Bus {
                lane,
                radix,
                names,
                expanded,
                members,
                color,
            } => {
                let word = |lane: &BusLane, at: usize| {
                    let word = lane.spell_named(at, radix, names)?;
                    Some(DrawnLevel::Word(word.text().to_owned()))
                };
                drawn.push(DrawnLane {
                    label: display_name(lane.name()).into_owned(),
                    ink: on_paper(color),
                    spans: spans(lane.times(), window, |at| word(lane, at)),
                });
                if expanded {
                    drawn.extend(members.into_iter().map(|member| logic(member, color)));
                }
            }
        }
    }
    drawn
}

/// What a lane that changes at `times` holds over the window, span after span. Where it changes
/// oftener than a page can show, the first, the next and the last of a cell stand for them all.
fn spans(
    times: &[f64],
    (start, end): (f64, f64),
    level: impl Fn(usize) -> Option<DrawnLevel>,
) -> Vec<DrawnSpan> {
    let first = times
        .partition_point(|&time| time <= start)
        .saturating_sub(1);
    let last = times.partition_point(|&time| time < end);
    let cell = |time: f64| ((time - start) / (end - start) * LANE_CELLS) as i64;
    let begins = |at: usize| times[at].max(start);
    let mut kept: Vec<usize> = Vec::new();
    let mut held = 0_usize;
    for at in first..last {
        if kept
            .last()
            .is_some_and(|&before| cell(begins(before)) == cell(begins(at)))
        {
            held += 1;
        } else {
            held = 1;
        }
        if held > 3 {
            kept.pop();
        }
        kept.push(at);
    }
    kept.iter()
        .enumerate()
        .filter_map(|(place, &at)| {
            Some(DrawnSpan {
                from: begins(at),
                to: kept.get(place + 1).map_or(end, |&next| begins(next)),
                level: level(at)?,
            })
        })
        .filter(|span| span.from < span.to)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A net that changes a hundred thousand times in the window is a few spans for each of the
    /// page's columns, from the window's start to its end, and one that changes thrice is as it
    /// was.
    #[test]
    fn a_busy_net_is_drawn_in_as_many_spans_as_a_page_can_show() {
        let level = |at: usize| {
            Some(if at.is_multiple_of(2) {
                DrawnLevel::Low
            } else {
                DrawnLevel::High
            })
        };
        let busy: Vec<f64> = (0..100_000).map(|at| f64::from(at) * 1e-9).collect();
        let window = (0.0, 1e-4);
        let drawn = spans(&busy, window, level);
        assert!(drawn.len() <= 3 * 2_001, "{}", drawn.len());
        assert_eq!(drawn.first().map(|span| span.from), Some(0.0));
        assert_eq!(drawn.last().map(|span| span.to), Some(1e-4));
        assert!(drawn.windows(2).all(|pair| pair[0].to == pair[1].from));
        // A cell of a clock holds both its levels.
        assert_ne!(drawn[0].level, drawn[1].level);

        let calm = spans(&[0.0, 2e-5, 6e-5], (1e-5, 5e-5), level);
        assert_eq!(
            calm,
            [
                DrawnSpan {
                    from: 1e-5,
                    to: 2e-5,
                    level: DrawnLevel::Low,
                },
                DrawnSpan {
                    from: 2e-5,
                    to: 5e-5,
                    level: DrawnLevel::High,
                },
            ]
        );
    }
}
