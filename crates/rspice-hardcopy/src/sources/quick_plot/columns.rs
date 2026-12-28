//! A printed trace holds what its device can draw.
//!
//! The screen draws a trace as the least and greatest value of each pixel
//! column; the page does the same at the resolution it is printed at. A
//! million-point transient printed point for point carried every sample into
//! the PDF and SVG and through the rasteriser, which needed gigabytes at
//! 150 dpi and was killed at 300 dpi. Kept to the first, least, greatest and
//! last sample of each column ([`rspice_results::waveform::column_extremes`]),
//! it draws the same ink at a few points a column.

use rspice_results::visualization_document::{figure_points, tile_points};
use rspice_results::waveform::{ColumnTile, WaveformValues};

use super::AxisScale;

/// The resolution a printed plot is read and drawn at, in columns per inch
/// of its natural width: the finest a desktop printer lays ink at, so a
/// 300 dpi page draws each of its columns from two of these.
pub const PRINT_COLUMNS_PER_INCH: i64 = 600;

/// The columns a plot `plot_width_um` wide is read and drawn at.
#[must_use]
pub fn print_columns(plot_width_um: i64) -> usize {
    usize::try_from(plot_width_um.saturating_mul(PRINT_COLUMNS_PER_INCH) / 25_400)
        .unwrap_or(1)
        .max(1)
}

/// `y` over `x` as a printed plot reads it: over `window` (the whole run when
/// `None`) at `columns` columns, from the store's tiles for a stored window
/// and from the samples in the window for one in memory — never the whole
/// column of a stored run. Each point is a sample, or a column's least or
/// greatest value at the column's centre; NaN is an unavailable value.
pub(crate) fn print_read(
    x: &WaveformValues,
    y: &WaveformValues,
    scale: AxisScale,
    window: Option<(f64, f64)>,
    columns: usize,
) -> Vec<(f64, f64)> {
    if x.len() != y.len() || x.is_empty() || columns == 0 {
        return Vec::new();
    }
    let window = window.or_else(|| x.ends());
    if scale == AxisScale::Logarithmic
        && let Some((x0, x1)) = window
        && x0 > 0.0
        && x0 < x1
        && let Some(tile) = y.log_tile_over(x, x0, x1, columns)
    {
        return log_tile_points(tile, x0, x1);
    }
    if scale != AxisScale::Logarithmic
        && let Some((xs, ys)) = figure_points(x, y, window, columns)
    {
        return xs.into_iter().zip(ys).collect();
    }
    // An axis that cannot tile (an imported sweep that does not ascend, or a
    // decade axis over an in-memory run) is read over the window's rows;
    // the page keeps each column's extremes of those.
    let (first, end) = match window {
        Some((x0, x1)) if x.is_ascending_axis() => {
            let first = x.partition_point(|value| value < x0).saturating_sub(1);
            let end = (x.partition_point(|value| value <= x1) + 1).min(x.len());
            (first, end)
        }
        _ => (0, x.len()),
    };
    x.samples(first..end).zip(y.samples(first..end)).collect()
}

/// The points of a tile read on a decade axis: [`tile_points`] for its rows,
/// and each touched column's least and greatest value at its centre in
/// decades for an envelope, the one nearer the line first.
fn log_tile_points(tile: ColumnTile, x0: f64, x1: f64) -> Vec<(f64, f64)> {
    match tile {
        tile @ ColumnTile::Samples { .. } => {
            let (xs, ys) = tile_points(tile, x0, x1);
            xs.into_iter().zip(ys).collect()
        }
        ColumnTile::Envelope { min, max, touched } => {
            let (l0, l1) = (x0.log10(), x1.log10());
            let width = (l1 - l0) / min.len() as f64;
            rspice_results::waveform::envelope_points(&min, &max, &touched, |column| {
                10f64.powf(l0 + (column as f64 + 0.5) * width)
            })
        }
    }
}
