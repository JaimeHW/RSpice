//! Deterministic plot pages built from exact series and captured reading controls.

mod axis;
mod columns;
mod overlay;
mod strips;

use super::*;
pub use axis::plot_axes;
use axis::{project, ruled_at, ruled_axis};
pub(crate) use columns::print_read;
pub use columns::{PRINT_COLUMNS_PER_INCH, print_columns};
pub use overlay::{
    PlotFrame, RetainedCursorInterpolation, RetainedQuickMarker, RetainedQuickNote,
    RetainedQuickNoteAnchor, RetainedQuickViewOverlay, RetainedQuickViewOverlays,
    RetainedQuickViewport,
};
use overlay::{pinned, placed_notes, resolved_overlay_geometry};
pub use strips::QuickAbscissa;
use strips::{StripRect, strip_rects};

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
    let x_scale = abscissa.scale;
    if series.is_empty() {
        return Err(HardcopySourceError::MissingViewerEvidence(
            "visible plot series",
        ));
    }
    // An unavailable sample (NaN) is a gap the line breaks at, as the sheet
    // draws it; an infinity is no sample at all.
    if series.iter().any(|series| {
        series.points.is_empty()
            || series
                .points
                .iter()
                .any(|(x, y)| !x.is_finite() || y.is_infinite())
    }) {
        return Err(HardcopySourceError::InvalidRetainedWaveform(
            "active viewer series".to_owned(),
        ));
    }
    if let Some(overlay) = overlay {
        overlay.validate()?;
    }
    // One strip per unit, in the order the units first appear.
    let mut units: Vec<&str> = Vec::new();
    let strip_of = series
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
    let ordinates = units.iter().map(|unit| ordinate(unit)).collect::<Vec<_>>();
    let scales = ordinates.iter().map(|own| own.scale).collect::<Vec<_>>();
    // A logarithmic axis has no position for a non-positive value, so those
    // samples are dropped rather than clamped — exactly as the sheet drops
    // them. A series that is entirely non-positive on a log axis has nothing
    // the page can show. Each projected point keeps the index of the sample
    // it came from.
    let projected = series
        .iter()
        .zip(&strip_of)
        .map(|(series, &strip)| {
            series
                .points
                .iter()
                .enumerate()
                .filter_map(|(index, &(x, y))| {
                    let y = if y.is_nan() {
                        f64::NAN
                    } else {
                        project(scales[strip], y)?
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
    // A strip in degrees is ruled on the sheet's degree steps unless the
    // reader pinned its window, as the sheet rules it.
    let lattices = units
        .iter()
        .zip(&scales)
        .map(|(unit, scale)| {
            *unit == "\u{b0}"
                && *scale != AxisScale::Logarithmic
                && !(units.len() == 1 && overlay.is_some_and(|overlay| overlay.pins_y()))
        })
        .collect::<Vec<_>>();
    let frames = (0..units.len())
        .map(|strip| {
            let data = available_range(
                projected
                    .iter()
                    .zip(&strip_of)
                    .filter(|(_, of)| **of == strip)
                    .flat_map(|(points, _)| points.iter().map(|(_, point)| point.1)),
            )?;
            // Unpinned, a strip fits its values with the sheet's headroom,
            // so no curve runs along the frame and both ends of the axis
            // are ruled and named, as on the sheet.
            let fitted = rspice_results::plot_axis::padded_fit(data);
            let own = ordinates[strip].range;
            let (y_minimum, y_maximum) = match overlay {
                _ if own.is_some() => pinned(scales[strip], own, fitted),
                _ if lattices[strip] => fitted,
                Some(overlay) if units.len() == 1 => overlay.framed_y(scales[0], fitted),
                _ => fitted,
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
    let rects = strip_rects(frames.len(), plot_height);
    // The page keeps what its columns can draw of each series, and the
    // samples it keeps are the ones it states it drew.
    let columns = columns::print_columns(plot_width);
    let projected = projected
        .into_iter()
        .map(|points| {
            let page = points.iter().map(|(_, point)| *point).collect::<Vec<_>>();
            columns::column_extremes(&page, x_minimum, x_maximum, columns)
                .into_iter()
                .map(|kept| points[kept])
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let (axis_ticks, captions) = strip_axes(
        area,
        &frames,
        &rects,
        (&units, &lattices),
        abscissa,
        &scales,
    )?;
    let (cursors, markers) = overlay.map_or_else(
        || Ok((Vec::new(), Vec::new())),
        |overlay| {
            resolved_overlay_geometry(
                viewer,
                overlay,
                &series,
                (x_scale, &scales),
                &frames,
                &strip_of,
                |strip, point| rects[strip].place(point),
            )
        },
    )?;
    let mut trace_ids = std::collections::HashSet::new();
    let traces = series
        .iter()
        .zip(projected.iter())
        .zip(&strip_of)
        .enumerate()
        .map(|(index, ((series, points), &strip))| {
            let trace_id = stable_quick_trace_id(viewer, index, &series.identity);
            if !trace_ids.insert(trace_id) {
                return Err(HardcopySourceError::DuplicateStableTraceIdentity(trace_id));
            }
            let frame = &frames[strip];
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
                    .map(|point| rects[strip].place(point))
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
                    &units,
                    (x_scale, &scales),
                    &frames,
                    |strip, point| rects[strip].place(point),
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
        guides: strips::decibel_references(&frames, &rects, &units, &scales)?,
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

/// Every strip's rules and the words beside them: the shared abscissa ruled
/// down each strip and valued under the last, its quantity and unit in the
/// gutter of that row, and each strip's ordinate with its unit on its top
/// value, as the sheet states them.
fn strip_axes(
    area: PlotArea,
    frames: &[PlotFrame],
    rects: &[StripRect],
    (units, lattices): (&[&str], &[bool]),
    abscissa: &QuickAbscissa,
    scales: &[AxisScale],
) -> Result<(Vec<SemanticAxisTick>, Vec<SemanticPlotCaption>), HardcopySourceError> {
    let mut ticks = Vec::new();
    let mut captions = Vec::new();
    let last = frames.len() - 1;
    let (verticals, x_anchor) = ruled_axis(
        SemanticAxisKind::Horizontal,
        abscissa.scale,
        &frames[0],
        &abscissa.unit,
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
    captions.push(SemanticPlotCaption {
        text: abscissa.caption(),
        position: SemanticPoint::new(PLOT_INSET_UM - X_CAPTION_GAP_UM, foot + 2_600),
        anchor: SemanticCaptionAnchor::Abscissa,
    });
    if let Some(anchor) = x_anchor {
        captions.push(SemanticPlotCaption::new(
            format!("x: {anchor}"),
            SemanticPoint::new(PLOT_INSET_UM, area.bottom() - 1_500),
        ));
    }
    for ((((frame, rect), unit), lattice), scale) in frames
        .iter()
        .zip(rects)
        .zip(units)
        .zip(lattices)
        .zip(scales)
    {
        let degrees = (*lattice)
            .then(|| {
                rspice_results::plot_axis::degree_ticks(
                    (frame.y_minimum, frame.y_maximum),
                    PRINTED_DEGREE_STEPS,
                )
            })
            .filter(|values| !values.is_empty());
        let (mut horizontals, anchor) = if let Some(values) = degrees {
            (ruled_at(SemanticAxisKind::Vertical, frame, &values)?, None)
        } else {
            ruled_axis(SemanticAxisKind::Vertical, *scale, frame, unit)?
        };
        // The unit stands on the top value while that one is at the top, and
        // else at the head of the values alone, where the sheet writes it.
        if let Some(top) = horizontals
            .iter_mut()
            .filter(|tick| !tick.label.is_empty())
            .min_by_key(|tick| tick.start.y_um)
        {
            let under = rect.place(top.start).y_um - rect.top;
            if !unit.is_empty() && under >= Y_UNIT_ROOM_UM {
                captions.push(SemanticPlotCaption {
                    text: (*unit).to_owned(),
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
    Ok((ticks, captions))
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
