//! Deterministic plot pages built from exact series and captured reading controls.

mod axis;
mod columns;
mod overlay;
mod strips;

use super::*;
pub(crate) use axis::{ReadUnit, project};
pub use axis::{ReaderUnits, plot_axes};
use axis::{ruled_at, ruled_axis};
pub(crate) use columns::print_read;
pub use columns::{PRINT_COLUMNS_PER_INCH, print_columns};
pub use overlay::{
    PlotFrame, RetainedCursorInterpolation, RetainedQuickMarker, RetainedQuickNote,
    RetainedQuickNoteAnchor, RetainedQuickViewOverlay, RetainedQuickViewOverlays,
    RetainedQuickViewport,
};
use overlay::{pinned, placed_notes, resolved_overlay_geometry};
pub use strips::QuickAbscissa;
pub(crate) use strips::strip_pages;
use strips::{StripRect, strip_rects, strips_under_lanes};

/// The most steps a printed strip in degrees is ruled in, as many as the
/// sheet's tallest pane rules.
const PRINTED_DEGREE_STEPS: usize = 6;

/// Where a printed plot's frames stand: from the page gutter at its top
/// left, `plot_width` across and `plot_height` down, with `foot` under
/// them for the abscissa's values, its caption and its anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlotArea {
    pub plot_width: i64,
    pub plot_height: i64,
    pub foot: i64,
}

impl PlotArea {
    /// A plot page: its frames inset from every edge.
    pub const PAGE: Self = Self {
        plot_width: PLOT_WIDTH_UM - 2 * PLOT_INSET_UM,
        plot_height: PLOT_HEIGHT_UM - 2 * PLOT_INSET_UM,
        foot: PLOT_INSET_UM,
    };

    /// The foot of the area, where the abscissa's anchor stands over.
    fn bottom(self) -> i64 {
        PLOT_INSET_UM + self.plot_height + self.foot
    }
}

#[derive(Debug)]
pub struct QuickResultSeries {
    pub identity: String,
    pub label: String,
    /// The unit the ordinate reads in. Series of one unit share a strip,
    /// whose top tick states the unit, as the sheet opens one strip per unit.
    pub unit: String,
    pub points: Vec<(f64, f64)>,
}

/// Build the printable plot for one sheet.
///
/// `overlay` is the reading the sheet was carrying — hidden traces already
/// applied by the caller, plus the cursors and markers this function places.
/// It is `None` for the sheets that compute their own abscissa: a marker
/// anchored in seconds has no position on a folded eye or a binned
/// distribution, and drawing it at one would be an invention.
pub fn quick_plot_from_series(
    viewer: ResultViewer,
    page: &str,
    pane_id: u64,
    series: Vec<QuickResultSeries>,
    overlay: Option<&RetainedQuickViewOverlay>,
    abscissa: &QuickAbscissa,
) -> Result<SemanticPlot, HardcopySourceError> {
    quick_plot_from_scaled_series(
        viewer,
        page,
        pane_id,
        series,
        overlay,
        abscissa,
        AxisScale::Linear,
    )
}

/// The same page, on axes that say how they map.
///
/// The geometry below is laid out in the axes' own space, so a decade of a
/// logarithmic sweep occupies the same width as every other decade. Retained
/// samples are untouched: they travel as the engine's own values, and only
/// the page coordinates move.
///
/// Series of one unit share a strip and series of another unit get their
/// own, stacked under one abscissa as the sheet stacks them: a 1 mA current
/// drawn against a 1 V axis is a flat line at zero.
pub fn quick_plot_from_scaled_series(
    viewer: ResultViewer,
    page: &str,
    pane_id: u64,
    series: Vec<QuickResultSeries>,
    overlay: Option<&RetainedQuickViewOverlay>,
    abscissa: &QuickAbscissa,
    y_scale: AxisScale,
) -> Result<SemanticPlot, HardcopySourceError> {
    quick_plot_in(
        PlotArea::PAGE,
        viewer,
        page,
        pane_id,
        series,
        overlay,
        abscissa,
        |_| y_scale.into(),
    )
}

/// How the strip of one unit maps its ordinate, and the range it is shown
/// over, in that unit, where its sheet fixes one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StripOrdinate {
    pub scale: AxisScale,
    pub range: Option<(f64, f64)>,
}

impl From<AxisScale> for StripOrdinate {
    fn from(scale: AxisScale) -> Self {
        Self { scale, range: None }
    }
}

/// The same plot, its frames standing in `area`: a page of their own, or
/// the box a report gives a figure. `ordinate` says how the strip of each
/// unit maps its ordinate, as a sheet keeps a scale for each unit pane.
#[allow(clippy::too_many_arguments)]
pub(crate) fn quick_plot_in(
    area: PlotArea,
    viewer: ResultViewer,
    page: &str,
    pane_id: u64,
    series: Vec<QuickResultSeries>,
    overlay: Option<&RetainedQuickViewOverlay>,
    abscissa: &QuickAbscissa,
    ordinate: impl Fn(&str) -> StripOrdinate,
) -> Result<SemanticPlot, HardcopySourceError> {
    // A curve with no value its axis can place, as the decibels of a
    // coefficient that is zero throughout, is left off, as the sheet draws
    // nothing for it. With every curve so, the page is refused below.
    let drawn = |series: &QuickResultSeries| {
        let scale = ordinate(&series.unit).scale;
        series
            .points
            .iter()
            .any(|&(x, y)| project(abscissa.scale, x).is_some() && project(scale, y).is_some())
    };
    let series = if series.iter().any(drawn) {
        series.into_iter().filter(drawn).collect()
    } else {
        series
    };
    // One strip per unit, in the order the units first appear.
    let mut units: Vec<&str> = Vec::new();
    let axis_of = series
        .iter()
        .map(|series| {
            units
                .iter()
                .position(|unit| *unit == series.unit)
                .unwrap_or_else(|| {
                    units.push(&series.unit);
                    units.len() - 1
                })
        })
        .collect::<Vec<_>>();
    // A strip in degrees is ruled on the sheet's degree steps unless the
    // reader pinned its window, as the sheet rules it.
    let pinned_y = units.len() == 1 && overlay.is_some_and(RetainedQuickViewOverlay::pins_y);
    let axes = units
        .iter()
        .enumerate()
        .map(|(strip, unit)| {
            let StripOrdinate { scale, range } = ordinate(unit);
            PlotAxis {
                strip,
                key: (*unit).to_owned(),
                unit: (*unit).to_owned(),
                per_stored: 1.0,
                scale,
                range: range.map_or(AxisRange::Record, AxisRange::Pinned),
                degrees: *unit == "\u{b0}" && scale != AxisScale::Logarithmic && !pinned_y,
                ink: None,
            }
        })
        .collect::<Vec<_>>();
    quick_plot_on(
        area,
        viewer,
        (page, pane_id),
        (&series, &axis_of),
        &axes,
        overlay,
        abscissa,
    )
}

/// One ordinate of a printed plot. The first of a strip rules its grid and stands at its left;
/// each further one is valued at the strip's right.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PlotAxis {
    /// The strip it is of, counted from the top. A strip's axes follow one another.
    pub strip: usize,
    /// What the sheet keeps the strip by, which a note pinned to it names.
    pub key: String,
    /// The unit its values are read in, and how many of it one stored unit is.
    pub unit: String,
    pub per_stored: f64,
    pub scale: AxisScale,
    pub range: AxisRange,
    /// Whether it is ruled on the sheet's degree steps.
    pub degrees: bool,
    /// The colour its values take where the strip has several axes.
    pub ink: Option<[u8; 3]>,
}

impl PlotAxis {
    fn read_unit(&self) -> ReadUnit<'_> {
        ReadUnit {
            name: &self.unit,
            per_stored: self.per_stored,
        }
    }
}

/// What an ordinate spans.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum AxisRange {
    /// What its curves reach over the whole record.
    Record,
    /// What its curves reach over the abscissa's window.
    Window,
    /// A range the sheet fixes, in source units.
    Pinned((f64, f64)),
}

/// What stands for a unit on the axis of a strip of digital lanes, which has no values: its rows
/// are named beside it.
pub(crate) const AXIS_LANES_UNIT: &str = "digital lanes";
/// The height a digital lane's row takes, while the lanes leave the panes half the page.
const LANE_ROW_UM: i64 = 6_500;

/// The width a strip's second further axis and each after it takes, the first standing in the
/// page's right inset.
pub(crate) const FURTHER_AXIS_UM: i64 = PLOT_INSET_UM;

/// The plot of `series`, each on the axis `axis_of` names, in the strips `axes` stand in.
pub(crate) fn quick_plot_on(
    area: PlotArea,
    viewer: ResultViewer,
    (page, pane_id): (&str, u64),
    (series, axis_of): (&[QuickResultSeries], &[usize]),
    axes: &[PlotAxis],
    overlay: Option<&RetainedQuickViewOverlay>,
    abscissa: &QuickAbscissa,
) -> Result<SemanticPlot, HardcopySourceError> {
    let x_scale = abscissa.scale;
    if series.is_empty() {
        return Err(HardcopySourceError::MissingViewerEvidence(
            "visible plot series",
        ));
    }
    if series
        .iter()
        .any(|series| series.points.is_empty() || series.points.iter().any(|(x, _)| !x.is_finite()))
    {
        return Err(HardcopySourceError::InvalidRetainedWaveform(
            "active viewer series".to_owned(),
        ));
    }
    if let Some(overlay) = overlay {
        overlay.validate()?;
    }
    // Magnitudes, delays and densities over frequency stand on zero, and so
    // does every sheet that is no stack of waveforms.
    let stands_on_zero = !rspice_results::result_presentation::viewer_uses_wave_stack(viewer)
        || matches!(abscissa.unit.as_str(), "Hz" | "rad/s");
    let scales = axes.iter().map(|axis| axis.scale).collect::<Vec<_>>();
    // A logarithmic axis has no position for a non-positive value, so those
    // samples are dropped rather than clamped — exactly as the sheet drops
    // them. A series that is entirely non-positive on a log axis has nothing
    // the page can show. An unavailable sample (NaN) and an infinity, as the
    // decibels of zero are, is a gap the line breaks at, as on the sheet.
    // Each projected point keeps the index of the sample it came from.
    let projected = series
        .iter()
        .zip(axis_of)
        .map(|(series, &axis)| {
            series
                .points
                .iter()
                .enumerate()
                .filter_map(|(index, &(x, y))| {
                    let y = if y.is_finite() {
                        project(scales[axis], y)?
                    } else {
                        f64::NAN
                    };
                    Some((index, (project(x_scale, x)?, y)))
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    if projected
        .iter()
        .any(|points| points.iter().all(|(_, (_, y))| y.is_nan()))
    {
        return Err(HardcopySourceError::InvalidRetainedWaveform(
            "active viewer series has no sample its axis can place".to_owned(),
        ));
    }
    let (x_minimum, x_maximum) = available_range(
        projected
            .iter()
            .flat_map(|points| points.iter().map(|(_, point)| point.0)),
    )?;
    // The window the reader had pinned is part of the sheet they captured,
    // exactly as the hidden traces and the placed cursors are. A pinned
    // ordinate names one window, so it holds only on a page of one strip.
    let (x_minimum, x_maximum) = overlay.map_or((x_minimum, x_maximum), |overlay| {
        overlay.framed_x(x_scale, (x_minimum, x_maximum))
    });
    let (x_minimum, x_maximum) = nondegenerate_range(x_minimum, x_maximum);
    let (plot_width, plot_height) = (area.plot_width, area.plot_height);
    let frames = axes
        .iter()
        .enumerate()
        .map(|(index, axis)| {
            let curves = || {
                projected
                    .iter()
                    .zip(axis_of)
                    .filter(move |(_, of)| **of == index)
                    .map(|(points, _)| points)
            };
            let record = || {
                available_range(curves().flat_map(|points| points.iter().map(|(_, point)| point.1)))
            };
            // Unpinned, a strip fits its values with the sheet's headroom,
            // so no curve runs along the frame and both ends of the axis
            // are ruled and named, as on the sheet.
            let fitted = |range| rspice_results::plot_axis::strip_fit(stands_on_zero, range);
            let (y_minimum, y_maximum) = match (axis.range, overlay) {
                (AxisRange::Pinned(range), _) => pinned(axis.scale, Some(range), fitted(record()?)),
                (AxisRange::Window, _) => fitted(
                    curves()
                        .filter_map(|points| range_within(points, (x_minimum, x_maximum)))
                        .reduce(|(low, high), (least, most)| (low.min(least), high.max(most)))
                        .map_or_else(record, Ok)?,
                ),
                (AxisRange::Record, Some(overlay)) if axes.len() == 1 => {
                    overlay.framed_y(axis.scale, fitted(record()?))
                }
                (AxisRange::Record, _) => fitted(record()?),
            };
            let (y_minimum, y_maximum) = nondegenerate_range(y_minimum, y_maximum);
            Ok(PlotFrame {
                x_minimum,
                x_maximum,
                y_minimum,
                y_maximum,
                x_span: x_maximum - x_minimum,
                y_span: y_maximum - y_minimum,
                plot_width,
                plot_height,
            })
        })
        .collect::<Result<Vec<_>, HardcopySourceError>>()?;
    let strips = axes.last().map_or(0, |axis| axis.strip + 1);
    let rects = match axes.first() {
        Some(PlotAxis {
            unit,
            range: AxisRange::Pinned((_, rows)),
            ..
        }) if unit == AXIS_LANES_UNIT => {
            let wanted = (*rows as i64).saturating_mul(LANE_ROW_UM);
            strips_under_lanes(strips, plot_height, wanted)
        }
        _ => strip_rects(strips, plot_height),
    };
    let rect_of = |axis: usize| rects[axes[axis].strip];
    // The page keeps what its columns can draw of each series, and the
    // samples it keeps are the ones it states it drew.
    let columns = columns::print_columns(plot_width);
    let projected = projected
        .into_iter()
        .map(|points| {
            let page = points.iter().map(|(_, point)| *point).collect::<Vec<_>>();
            rspice_results::waveform::column_extremes(&page, x_minimum, x_maximum, columns)
                .into_iter()
                .map(|kept| points[kept])
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let (axis_ticks, captions, lines) = strip_axes(area, &frames, &rects, axes, abscissa)?;
    let (cursors, markers) = overlay.map_or_else(
        || Ok((Vec::new(), Vec::new())),
        |overlay| {
            resolved_overlay_geometry(
                viewer,
                overlay,
                series,
                (x_scale, &scales),
                &frames,
                axis_of,
                |axis, point| rect_of(axis).place(point),
            )
        },
    )?;
    let mut trace_ids = std::collections::HashSet::new();
    let traces = series
        .iter()
        .zip(projected.iter())
        .zip(axis_of)
        .enumerate()
        .map(|(index, ((series, points), &axis))| {
            let trace_id = stable_quick_trace_id(viewer, index, &series.identity);
            if !trace_ids.insert(trace_id) {
                return Err(HardcopySourceError::DuplicateStableTraceIdentity(trace_id));
            }
            let frame = &frames[axis];
            let paths = clipped_plot_paths(
                &points.iter().map(|(_, point)| *point).collect::<Vec<_>>(),
                frame.x_minimum,
                frame.x_maximum,
                frame.y_minimum,
                frame.y_maximum,
                plot_width,
                plot_height,
            )?
            .into_iter()
            .map(|path| {
                path.into_iter()
                    .map(|point| rect_of(axis).place(point))
                    .collect()
            })
            .collect();
            Ok(SemanticPlotTrace {
                trace_id,
                label: series.label.clone(),
                paths,
                source_samples: points
                    .iter()
                    .map(|&(index, _)| {
                        let (x, y) = series.points[index];
                        (x.to_bits(), y.to_bits())
                    })
                    .collect(),
                companion: false,
                look: None,
                palette_slot: None,
                key: None,
            })
        })
        .collect::<Result<Vec<_>, HardcopySourceError>>()?;
    Ok(SemanticPlot {
        viewer,
        page_id: stable_page_id(page),
        pane_id,
        x_scale,
        // The scale every strip shares; strips that differ are each ruled
        // on their own.
        y_scale: match scales.as_slice() {
            [first, rest @ ..] if rest.iter().all(|scale| scale == first) => *first,
            _ => AxisScale::Linear,
        },
        axis_ticks,
        traces,
        cursors,
        markers,
        annotations: overlay.map_or_else(
            || Ok(Vec::new()),
            |overlay| {
                placed_notes(
                    overlay,
                    &axes
                        .iter()
                        .map(|axis| axis.key.as_str())
                        .collect::<Vec<_>>(),
                    (x_scale, &scales),
                    &frames,
                    |axis, point| rect_of(axis).place(point),
                )
            },
        )?,
        captions,
        frames: rects
            .iter()
            .map(|rect| SemanticPlotFrame {
                minimum: SemanticPoint::new(PLOT_INSET_UM, rect.top),
                maximum: SemanticPoint::new(PLOT_INSET_UM + plot_width, rect.bottom()),
            })
            .collect(),
        guides: strips::decibel_references(&frames, &rects, axes)?
            .into_iter()
            .chain(lines)
            .collect(),
    })
}

/// The least and greatest of `values`, an unavailable value counting as
/// neither.
fn available_range(values: impl Iterator<Item = f64>) -> Result<(f64, f64), HardcopySourceError> {
    values
        .filter(|value| !value.is_nan())
        .fold(None, |range: Option<(f64, f64)>, value| {
            Some(range.map_or((value, value), |(low, high)| {
                (low.min(value), high.max(value))
            }))
        })
        .ok_or(HardcopySourceError::InvalidResultRange)
}

/// What `points`, in projected space, reach between `low` and `high` of the abscissa, a line
/// that crosses either edge counted where it crosses it. `None` with nothing there.
fn range_within(points: &[(usize, (f64, f64))], (low, high): (f64, f64)) -> Option<(f64, f64)> {
    let mut range: Option<(f64, f64)> = None;
    let mut reach = |value: f64| {
        if value.is_finite() {
            range = Some(range.map_or((value, value), |(least, most)| {
                (least.min(value), most.max(value))
            }));
        }
    };
    let mut before: Option<(f64, f64)> = None;
    for &(_, (x, y)) in points {
        if let Some((from, start)) = before {
            for edge in [low, high] {
                if (from < edge && edge < x) || (x < edge && edge < from) {
                    reach(start + (y - start) * (edge - from) / (x - from));
                }
            }
        }
        if x >= low && x <= high {
            reach(y);
        }
        before = Some((x, y));
    }
    range
}

/// Every strip's rules and the words beside them: the shared abscissa ruled
/// down each strip and valued under the last, its quantity and unit in the
/// gutter of that row, and each strip's ordinate with its unit on its top
/// value, as the sheet states them. A strip's further ordinates are valued at its right, the
/// second and later on lines of their own.
#[allow(clippy::type_complexity)]
fn strip_axes(
    area: PlotArea,
    frames: &[PlotFrame],
    rects: &[StripRect],
    axes: &[PlotAxis],
    abscissa: &QuickAbscissa,
) -> Result<
    (
        Vec<SemanticAxisTick>,
        Vec<SemanticPlotCaption>,
        Vec<SemanticPlotGuide>,
    ),
    HardcopySourceError,
> {
    let mut lines = Vec::new();
    let mut ticks = Vec::new();
    let mut captions = Vec::new();
    let last = rects.len() - 1;
    let (verticals, x_anchor) = ruled_axis(
        SemanticAxisKind::Horizontal,
        abscissa.scale,
        &frames[0],
        abscissa.read_unit(),
    )?;
    for (strip, rect) in rects.iter().enumerate() {
        ticks.extend(verticals.iter().map(|tick| SemanticAxisTick {
            start: rect.place(tick.start),
            end: rect.place(tick.end),
            label: if strip == last {
                tick.label.clone()
            } else {
                String::new()
            },
            ..tick.clone()
        }));
    }
    let foot = rects[last].bottom();
    captions.push(abscissa.captioned(foot, area.plot_width));
    if let Some(anchor) = x_anchor {
        captions.push(SemanticPlotCaption::new(
            format!("x: {anchor}"),
            SemanticPoint::new(PLOT_INSET_UM, area.bottom() - 1_500),
        ));
    }
    let mut further = 0;
    for (index, (frame, axis)) in frames.iter().zip(axes).enumerate() {
        let (rect, unit) = (&rects[axis.strip], axis.unit.as_str());
        let first = index == 0 || axes[index - 1].strip != axis.strip;
        if !first {
            let x = PLOT_INSET_UM + frame.plot_width + further * FURTHER_AXIS_UM;
            if further > 0 {
                lines.push(SemanticPlotGuide {
                    paths: vec![vec![
                        SemanticPoint::new(x, rect.top),
                        SemanticPoint::new(x, rect.bottom()),
                    ]],
                    major: true,
                    second: false,
                    reference: false,
                });
            }
            further += 1;
            ticks.extend(further_ordinate(frame, axis, rect, x)?);
            continue;
        }
        further = 0;
        if unit == AXIS_LANES_UNIT {
            continue;
        }
        let degrees = axis
            .degrees
            .then(|| {
                rspice_results::plot_axis::degree_ticks(
                    (frame.y_minimum, frame.y_maximum),
                    PRINTED_DEGREE_STEPS,
                )
            })
            .filter(|values| !values.is_empty());
        let (mut horizontals, anchor) = if let Some(values) = degrees {
            let ruled = ruled_at(SemanticAxisKind::Vertical, frame, &values, axis.read_unit())?;
            (ruled, None)
        } else {
            ruled_axis(
                SemanticAxisKind::Vertical,
                axis.scale,
                frame,
                axis.read_unit(),
            )?
        };
        // The unit stands on the top value while that one is at the top, and
        // else at the head of the values alone, where the sheet writes it.
        if !unit.is_empty()
            && let Some(top) = horizontals
                .iter_mut()
                .filter(|tick| !tick.label.is_empty())
                .min_by_key(|tick| tick.start.y_um)
        {
            let under = rect.place(top.start).y_um - rect.top;
            if under >= Y_UNIT_ROOM_UM {
                captions.push(SemanticPlotCaption {
                    text: unit.to_owned(),
                    position: SemanticPoint::new(PLOT_INSET_UM - Y_VALUE_GAP_UM, rect.top),
                    anchor: SemanticCaptionAnchor::Ordinate,
                });
            } else {
                top.label = rspice_results::number_format::tick_with_unit(&top.label, unit);
            }
        }
        ticks.extend(horizontals.into_iter().map(|tick| SemanticAxisTick {
            start: rect.place(tick.start),
            end: rect.place(tick.end),
            ..tick
        }));
        if let Some(anchor) = anchor {
            captions.push(SemanticPlotCaption::new(
                format!("y: {anchor}"),
                SemanticPoint::new(PLOT_INSET_UM, rect.top - 1_200),
            ));
        }
    }
    Ok((ticks, captions, lines))
}

/// The values of an ordinate that stands at `x`, right of its strip's plot, each on a short mark
/// and its unit on the top one.
fn further_ordinate(
    frame: &PlotFrame,
    axis: &PlotAxis,
    rect: &StripRect,
    x: i64,
) -> Result<Vec<SemanticAxisTick>, HardcopySourceError> {
    /// How far a value's mark reaches from the axis.
    const MARK_UM: i64 = 800;
    let (ruled, anchor) = ruled_axis(
        SemanticAxisKind::Secondary,
        axis.scale,
        frame,
        axis.read_unit(),
    )?;
    let mut values = ruled
        .into_iter()
        .filter(|tick| !tick.label.is_empty())
        .map(|tick| {
            let y = rect.place(tick.start).y_um;
            SemanticAxisTick {
                start: SemanticPoint::new(x, y),
                end: SemanticPoint::new(x + MARK_UM, y),
                ink: axis.ink,
                ..tick
            }
        })
        .collect::<Vec<_>>();
    if let Some(top) = values.iter_mut().min_by_key(|tick| tick.start.y_um) {
        if !axis.unit.is_empty() {
            top.label = rspice_results::number_format::tick_with_unit(&top.label, &axis.unit);
        }
        if let Some(anchor) = anchor {
            top.label = format!("{} {anchor}", top.label);
        }
    }
    Ok(values)
}

pub fn stable_quick_trace_id(viewer: ResultViewer, index: usize, identity: &str) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(b"rspice-hardcopy-results-trace-v1");
    hasher.update(viewer.label().as_bytes());
    hasher.update((index as u64).to_be_bytes());
    hasher.update(identity.as_bytes());
    let bytes: [u8; 8] = hasher.finalize()[..8]
        .try_into()
        .expect("SHA-256 prefix has fixed length");
    u64::from_be_bytes(bytes)
}

pub fn nondegenerate_range(minimum: f64, maximum: f64) -> (f64, f64) {
    if minimum < maximum {
        (minimum, maximum)
    } else {
        let padding = (minimum.abs() * 0.05).max(1.0e-12);
        (minimum - padding, maximum + padding)
    }
}

pub fn stable_page_id(page: &str) -> u64 {
    let digest = Sha256::digest([b"rspice-studio-page-id-v1".as_slice(), page.as_bytes()].concat());
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(bytes).max(1)
}

#[cfg(test)]
mod tests;
