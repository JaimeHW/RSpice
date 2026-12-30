//! A strip of a sheet of curves on its page: the panes, lanes and curves the sheet draws, each in
//! its ink and against its axis, over the window it shows.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use rspice_results::drawn_strip::{
    DrawnAbscissa, DrawnCurve, DrawnJoin, DrawnLane, DrawnLevel, DrawnPane, DrawnSpan, DrawnStrip,
};

use super::super::quick_plot::{
    AXIS_LANES_UNIT, AxisRange, FURTHER_AXIS_UM, PlotArea, PlotAxis, project, quick_plot_on,
    strip_pages,
};
use super::*;

use rspice_results::harmonic_spectrum::lines::CoefficientLine;
use rspice_results::harmonic_spectrum::waveform::{WaveformSampling, rebuilt_span};

/// How high a digital lane's levels stand in its row of one.
const LEVELS: (f64, f64) = (0.2, 0.8);
/// The lettering of a bus's words, as a value on an axis is lettered.
const WORD_TEXT_UM: u64 = 2_300;

type FamilyLook<'a> = (&'a str, [u8; 3], Option<(u64, u64)>);

/// What the page adds to a series once its place is known.
struct Look<'a> {
    ink: [u8; 3],
    dash: Option<(u64, u64)>,
    key: String,
    /// The name, the ink and the dash of the family it is named as one with.
    family: Option<FamilyLook<'a>>,
    /// Its name stands whole beside it.
    named_beside: bool,
}

/// A pane as a page draws it: its axes, and its curves, each with the place of its axis here.
struct Pane<'a> {
    axes: Vec<PlotAxis>,
    curves: Vec<(QuickResultSeries, usize, Look<'a>)>,
}

/// The pages of `strip`, one where all it draws can be read on one, else as many as it takes: the
/// digital lanes first, then the panes, each over the same window under the same cursors. None
/// where the strip draws nothing.
pub(in crate::sources) fn strip_plots(
    viewer: ResultViewer,
    strip: &DrawnStrip,
    overlay: &RetainedQuickViewOverlay,
    units: ReaderUnits,
) -> Result<Vec<SemanticPlot>, HardcopySourceError> {
    // The first further axis stands in the page's right inset.
    let beyond = strip
        .panes
        .iter()
        .map(|pane| pane.axes.len().saturating_sub(2))
        .max()
        .and_then(|count| i64::try_from(count).ok())
        .unwrap_or(0);
    let area = PlotArea {
        plot_width: PlotArea::PAGE.plot_width - beyond * FURTHER_AXIS_UM,
        ..PlotArea::PAGE
    };
    let columns = print_columns(area.plot_width);
    let panes: Vec<Pane<'_>> = strip
        .panes
        .iter()
        .filter_map(|pane| pane_on_paper(pane, &strip.abscissa, columns, units))
        .collect();
    let pages = strip_pages(strip.lanes.len(), panes.len(), area.plot_height);
    let abscissa = QuickAbscissa::new(
        strip.abscissa.quantity.clone(),
        strip.abscissa.unit.clone(),
        axis_scale(strip.abscissa.logarithmic),
    )
    .read_in(units);
    let window = strip.abscissa.window;
    let mut lanes = strip.lanes.as_slice();
    let mut panes = panes.into_iter();
    pages
        .into_iter()
        .map(|(rows, held)| {
            let (here, below) = lanes.split_at(rows);
            lanes = below;
            let panes = panes.by_ref().take(held).collect();
            page_plot(viewer, (&abscissa, window), (here, panes), overlay, area)
        })
        .collect()
}

/// `pane` as a page `columns` columns wide draws it, or `None` where none of its curves has a
/// value its axes can place, as the sheet draws nothing there.
fn pane_on_paper<'a>(
    pane: &'a DrawnPane,
    abscissa: &DrawnAbscissa,
    columns: usize,
    units: ReaderUnits,
) -> Option<Pane<'a>> {
    let x_scale = axis_scale(abscissa.logarithmic);
    let several = pane.axes.len() > 1;
    let mut drawn = Pane {
        axes: Vec::new(),
        curves: Vec::new(),
    };
    for axis in &pane.axes {
        let y_scale = axis_scale(axis.logarithmic);
        let foot = axis.range.map_or(0.0, |(low, _)| low);
        let placed = |&(x, y): &(f64, f64)| {
            y.is_finite() && project(x_scale, x).is_some() && project(y_scale, y).is_some()
        };
        let curves = axis
            .curves
            .iter()
            .filter_map(|curve| {
                let read = if curve.sum_of.is_empty() {
                    print_read(&curve.x, &curve.y, x_scale, Some(abscissa.window), columns)
                } else {
                    summed(&curve.sum_of, abscissa.window, columns)
                };
                let points = joined(read, curve.join, foot);
                points.iter().any(placed).then_some((curve, points))
            })
            .collect::<Vec<_>>();
        let Some(((first, _), rest)) = curves.split_first() else {
            continue;
        };
        let one_ink = rest.iter().all(|(curve, _)| curve.ink == first.ink);
        let at = drawn.axes.len();
        let read = units.ordinate(&axis.unit);
        drawn.axes.push(PlotAxis {
            strip: 0,
            key: axis.key.clone(),
            unit: read.name.to_owned(),
            per_stored: read.per_stored,
            scale: y_scale,
            range: axis.range.map_or(AxisRange::Window, AxisRange::Pinned),
            // A full turn is ruled as the sheet rules it, at each quarter.
            degrees: axis.unit == "\u{b0}"
                && !axis.logarithmic
                && axis.range.is_none_or(|range| range == (-180.0, 180.0)),
            ink: (several && one_ink).then_some(first.ink),
        });
        drawn
            .curves
            .extend(curves.into_iter().map(|(curve, points)| {
                let series = QuickResultSeries {
                    identity: curve.identity.clone(),
                    label: curve.label.clone(),
                    unit: axis.unit.clone(),
                    points,
                };
                (series, at, look(curve, several.then_some(read.name)))
            }));
    }
    (!drawn.axes.is_empty()).then_some(drawn)
}

/// One page: rows of digital lanes over panes. What the reader placed on a curve or an axis of
/// another page is left to that page.
fn page_plot(
    viewer: ResultViewer,
    (abscissa, window): (&QuickAbscissa, (f64, f64)),
    (lanes, panes): (&[DrawnLane], Vec<Pane<'_>>),
    overlay: &RetainedQuickViewOverlay,
    area: PlotArea,
) -> Result<SemanticPlot, HardcopySourceError> {
    let mut axes = Vec::new();
    let mut series = Vec::new();
    let mut axis_of = Vec::new();
    let mut looks = Vec::new();
    if !lanes.is_empty() {
        axes.push(lane_axis(lanes.len()));
        for (row, lane) in lanes.iter().enumerate() {
            let floor = (lanes.len() - 1 - row) as f64;
            series.push(QuickResultSeries {
                identity: format!("lane:{row}:{}", lane.label),
                label: lane.label.clone(),
                unit: String::new(),
                points: lane_points(lane, floor),
            });
            axis_of.push(0);
            looks.push(Look {
                ink: lane.ink,
                dash: None,
                key: lane.label.clone(),
                family: None,
                named_beside: gutter_name(&lane.label) == lane.label,
            });
        }
    }
    for pane in panes {
        let place = axes.last().map_or(0, |axis: &PlotAxis| axis.strip + 1);
        let before = axes.len();
        axes.extend(pane.axes.into_iter().map(|axis| PlotAxis {
            strip: place,
            ..axis
        }));
        for (curve, axis, look) in pane.curves {
            series.push(curve);
            axis_of.push(before + axis);
            looks.push(look);
        }
    }
    let mut plot = quick_plot_on(
        area,
        viewer,
        ("Results", 0),
        (&series, &axis_of),
        &axes,
        Some(overlay),
        abscissa,
    )?;
    for (trace, look) in plot.traces.iter_mut().zip(&looks) {
        trace.look = Some(SemanticTraceLook {
            ink: look.ink,
            dash: look.dash,
            named_beside: look.named_beside,
        });
        trace.key = Some(look.key.clone());
    }
    name_families_once(&mut plot, &looks, &axis_of);
    if let Some(frame) = plot.frames.first().filter(|_| !lanes.is_empty()) {
        let captions = lane_words(lanes, window, *frame, abscissa.scale);
        plot.captions.extend(captions);
    }
    Ok(plot)
}

fn axis_scale(logarithmic: bool) -> AxisScale {
    if logarithmic {
        AxisScale::Logarithmic
    } else {
        AxisScale::Linear
    }
}

fn look<'a>(curve: &'a DrawnCurve, unit: Option<&str>) -> Look<'a> {
    let on_page = |points: f32| (f64::from(points) * AXIS_PIXEL_UM as f64).round().max(1.0) as u64;
    let name = curve.family.as_ref().unwrap_or(&curve.label);
    let dash = curve.dash.map(|(dash, gap)| (on_page(dash), on_page(gap)));
    Look {
        ink: curve.ink,
        dash,
        // Beside curves of another unit, a name says which axis it reads against.
        key: match unit {
            Some(unit) if !unit.is_empty() => format!("{name} ({unit})"),
            _ => name.clone(),
        },
        family: curve
            .family
            .as_deref()
            .map(|family| (family, curve.ink, dash)),
        named_beside: false,
    }
}

/// The waveform `lines` add up to, over what `window` shows of it, as a page `columns` wide
/// draws it.
fn summed(lines: &[CoefficientLine], window: (f64, f64), columns: usize) -> Vec<(f64, f64)> {
    let outline = rebuilt_span(lines).and_then(|end| {
        let shown = (window.0.max(0.0), window.1.min(end));
        WaveformSampling::of(lines, shown, columns)?.read(lines, &|| true)
    });
    outline.map_or_else(Vec::new, |outline| {
        let samples = outline.time.iter().zip(outline.value.iter());
        samples.map(|(&time, &value)| (time, value)).collect()
    })
}

/// `points` as their curve joins them, on an axis that begins at `foot`. An infinite value is a
/// gap, as on the sheet.
fn joined(points: Vec<(f64, f64)>, join: DrawnJoin, foot: f64) -> Vec<(f64, f64)> {
    let placed = points
        .into_iter()
        .filter(|(x, _)| x.is_finite())
        .map(|(x, y)| (x, if y.is_finite() { y } else { f64::NAN }));
    match join {
        DrawnJoin::Line => placed.collect(),
        // Joined to nothing, a point off the axis leaves no mark at its edge.
        DrawnJoin::Points => placed.flat_map(|(x, y)| [(x, y), (x, f64::NAN)]).collect(),
        DrawnJoin::Steps => {
            let mut held: Option<f64> = None;
            placed
                .flat_map(|(x, y)| {
                    let corner = held.replace(y).map(|before| (x, before));
                    corner.into_iter().chain([(x, y)])
                })
                .collect()
        }
        DrawnJoin::Stems => placed
            .flat_map(|(x, y)| [(x, 0.0), (x, y), (x, f64::NAN)])
            .collect(),
        // A value under the foot stands on nothing.
        DrawnJoin::StemsFromFoot => placed
            .filter(|(_, y)| *y > foot)
            .flat_map(|(x, y)| [(x, foot), (x, y), (x, f64::NAN)])
            .collect(),
    }
}

/// The members of a family that nothing on its axis tells apart are one entry of the key.
fn name_families_once(plot: &mut SemanticPlot, looks: &[Look<'_>], axis_of: &[usize]) {
    let mut lead_of: HashMap<(usize, FamilyLook<'_>), usize> = HashMap::new();
    let mut joined: HashMap<u64, u64> = HashMap::new();
    let mut kept: Vec<SemanticPlotTrace> = Vec::new();
    let traces = std::mem::take(&mut plot.traces);
    for ((trace, look), axis) in traces.into_iter().zip(looks).zip(axis_of) {
        if let Some(family) = look.family {
            match lead_of.entry((*axis, family)) {
                Entry::Occupied(lead) => {
                    let lead = &mut kept[*lead.get()];
                    joined.insert(trace.trace_id, lead.trace_id);
                    lead.paths.extend(trace.paths);
                    lead.source_samples.extend(trace.source_samples);
                    continue;
                }
                Entry::Vacant(place) => {
                    place.insert(kept.len());
                }
            }
        }
        kept.push(trace);
    }
    plot.traces = kept;
    for marker in &mut plot.markers {
        if let Some(lead) = marker.trace_id.and_then(|id| joined.get(&id)) {
            marker.trace_id = Some(*lead);
        }
    }
}

/// The strip the digital lanes stand in, a row of one for each.
fn lane_axis(lanes: usize) -> PlotAxis {
    PlotAxis {
        strip: 0,
        key: AXIS_LANES_UNIT.to_owned(),
        unit: AXIS_LANES_UNIT.to_owned(),
        per_stored: 1.0,
        scale: AxisScale::Linear,
        range: AxisRange::Pinned((0.0, lanes as f64)),
        degrees: false,
        ink: None,
    }
}

/// A lane's line over `floor`: at its level, at both levels where the value is not known, midway
/// where nothing drives it, and for a bus both edges of each word, crossing where it changes.
fn lane_points(lane: &DrawnLane, floor: f64) -> Vec<(f64, f64)> {
    let (low, high) = (floor + LEVELS.0, floor + LEVELS.1);
    let middle = f64::midpoint(low, high);
    let line = |second: bool| {
        let mut points: Vec<(f64, f64)> = Vec::new();
        let mut words = 0_usize;
        for DrawnSpan { from, to, level } in &lane.spans {
            let at = match level {
                DrawnLevel::Low => (!second).then_some(low),
                DrawnLevel::High => (!second).then_some(high),
                DrawnLevel::Floating => (!second).then_some(middle),
                DrawnLevel::Unknown => Some(if second { low } else { high }),
                DrawnLevel::Word(_) => {
                    words += 1;
                    Some(if (words % 2 == 1) == second {
                        low
                    } else {
                        high
                    })
                }
            };
            match at {
                Some(y) => points.extend([(*from, y), (*to, y)]),
                None => points.push((*from, f64::NAN)),
            }
        }
        points
    };
    let mut points = line(false);
    let second = line(true);
    if second.iter().any(|(_, y)| y.is_finite()) {
        points.extend(second.first().map(|(x, _)| (*x, f64::NAN)));
        points.extend(second);
    }
    points
}

/// A lane's name as the gutter holds it. One wider than the gutter keeps its end, which tells one
/// net from another.
fn gutter_name(label: &str) -> String {
    let room = (PLOT_INSET_UM - Y_VALUE_GAP_UM).unsigned_abs();
    let mut name = label;
    while lettered_width(name) > room && !name.is_empty() {
        let next = name.chars().next().map_or(1, char::len_utf8);
        name = &name[next..];
    }
    if name.len() == label.len() {
        name.to_owned()
    } else {
        format!("\u{2026}{}", name.chars().skip(1).collect::<String>())
    }
}

fn lettered_width(text: &str) -> u64 {
    crate::sources::set_width(rspice_fonts::Role::Mono, text, WORD_TEXT_UM)
}

/// The lanes' names at the left of their rows, and each bus word inside its span where it fits.
fn lane_words(
    lanes: &[DrawnLane],
    (low, high): (f64, f64),
    frame: SemanticPlotFrame,
    x_scale: AxisScale,
) -> Vec<SemanticPlotCaption> {
    let rows = lanes.len() as f64;
    let height = (frame.maximum.y_um - frame.minimum.y_um) as f64;
    let width = (frame.maximum.x_um - frame.minimum.x_um) as f64;
    let (Some(low), Some(high)) = (project(x_scale, low), project(x_scale, high)) else {
        return Vec::new();
    };
    let across = |x: f64| {
        let share = project(x_scale, x).map_or(0.0, |x| (x - low) / (high - low));
        frame.minimum.x_um as f64 + share.clamp(0.0, 1.0) * width
    };
    let mut captions = Vec::new();
    for (row, lane) in lanes.iter().enumerate() {
        let baseline = frame.minimum.y_um
            + ((row as f64 + 0.5) * height / rows).round() as i64
            + WORD_TEXT_UM as i64 / 3;
        captions.push(SemanticPlotCaption {
            text: gutter_name(&lane.label),
            position: SemanticPoint::new(PLOT_INSET_UM - Y_VALUE_GAP_UM, baseline),
            anchor: SemanticCaptionAnchor::Row,
        });
        for DrawnSpan { from, to, level } in &lane.spans {
            let DrawnLevel::Word(word) = level else {
                continue;
            };
            let (left, right) = (across(*from), across(*to));
            let wide = lettered_width(word) as f64;
            if wide + 1_000.0 <= right - left {
                captions.push(SemanticPlotCaption {
                    text: word.clone(),
                    position: SemanticPoint::new(
                        (f64::midpoint(left, right) + wide / 2.0).round() as i64,
                        baseline,
                    ),
                    anchor: SemanticCaptionAnchor::Row,
                });
            }
        }
    }
    captions
}
