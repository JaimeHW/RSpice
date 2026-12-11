//! The strip-plot engine.
//!
//! Implements the design's plot grammar for every results surface: token
//! styled axes and grid, linear/log scales, dual Y axes, decimated traces,
//! reference lines, σ bands, bordered marker tags, a hover crosshair with
//! readout, and A/B measurement cursors.
//!
//! Design contract:
//! - grid lines in `canvas_grid`, frame in `canvas_frame`, ticks in
//!   `text_dim` 10 px mono, axis units in `text_dim` mono at the axis ends
//! - traces are 1.8 pt (1.4 pt thin), dashed for secondary quantities
//! - numbers never float over traces — they live in marker tags, the hover
//!   readout, or the right panel
//! - cursor A is `accent`, cursor B is `trace-5`, letter flags at the top
//!
//! Performance: traces are decimated to a per-pixel-column min/max envelope
//! (at most two points per column) and the envelope is cached keyed by data
//! identity, range and width — see [`decimate`]. A 1 M-point transient costs
//! one O(n) pass when first shown at a given zoom, then ~2·width points per
//! frame thereafter.

mod cursor;
mod decimate;
mod picture;
mod render;
mod spec;
mod x_row;

pub use rspice_results::{number_format as format, plot_axis as scale};

/// Sweep-shape classification and branch-aware sampling.
///
/// Namespaced rather than flattened into this module's surface: a caller
/// reading `sample::SweepShape` is told where the answer comes from, and the
/// branch queries beside it read as one contract rather than as loose
/// functions among the plot's own types.
pub use rspice_results::sampling as sample;

pub use cursor::{CursorId, CursorPair};
#[cfg(any(test, feature = "test-support"))]
pub use decimate::DecimationWork;
pub use decimate::TraceView;
pub use decimate::{BandMember, DecimationCache, SampleInterpolation, display_columns, sample_at};
pub use format::{
    fmt_column_reading, fmt_complex, fmt_reading, fmt_si_signed, fmt_si_significant,
    fmt_signed_reading, si_tick_label, tick_with_unit,
};
#[cfg(any(test, feature = "test-support"))]
pub use picture::drawing_off_frame;
pub use render::{
    InteractionMode, LOG_CAPTION_NOTE, OneAxisZoom, PlotResponse, ReadoutRow, ViewChange, XBound,
    Y_LABEL_GAP, bounded_x, caption_with_note, equal_scale_ranges, floored_span, hairline,
    plot_rect, request_one_axis_zoom, set_interaction_mode, show, square_outer_rect,
    y_label_column, y_tick_font,
};
pub use render::{
    TraceLook, TraceMarkerShape, paint_marker_swatch, paint_min_max_band, paint_trace_swatch,
};
pub use scale::{LabelColumn, MAX_AXIS_TICKS, XScale, anchor_label, even_labels, linear_ticks};
pub use spec::{
    Axis, Band, CursorTabs, Curves, DrawMode, FIT_HEADROOM, LimitLine, Marker, MarkerShape,
    OwnedCurves, PLOT_GUTTER, PlotMapper, PlotSpec, RefLine, StoredSamples, Trace, TraceAxis,
    padded_fit, trace_cache_key,
};
pub use x_row::{
    X_AXIS_ROW_HEIGHT, X_CAPTION_BELOW_HEIGHT, X_CAPTION_GAP, XAxisRow, paint_x_axis_band,
    paint_x_axis_row, paint_x_caption_below, x_axis_caption, x_axis_value_spans,
    x_caption_fits_gutter,
};
