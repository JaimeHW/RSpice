//! Validated captured reading controls and their physical plot geometry.

use super::*;
use rspice_results::display_preferences::CursorInterpolation;
use rspice_results::drawn_strip::{DrawnNoteAnchor, DrawnStrip};
use rspice_results::result_presentation::MarkerKind;
use rspice_results::sampling::{SampleInterpolation, sample_at_with};
use serde::{Deserialize, Serialize};

/// A strip carrying more markers than this is not a reading any more, and a
/// prepared snapshot must not carry an unbounded list across the boundary.
const MAX_RETAINED_OVERLAY_MARKERS: usize = 512;
/// The same bound over strips. A run with more analyses than this cannot be
/// printed as a stack either.
const MAX_RETAINED_OVERLAY_STRIPS: usize = 512;

/// How the sheet resamples a marker's Y off its anchored trace.
///
/// Its own enum rather than `SampleInterpolation` for the reason every other
/// prepared control has one: this travels to the worker as data, so the shape
/// that crosses the boundary is declared here and validated on the way back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RetainedCursorInterpolation {
    #[default]
    MonotoneCubic,
    Linear,
    Nearest,
}

impl RetainedCursorInterpolation {
    const fn sampler(self) -> SampleInterpolation {
        match self {
            Self::MonotoneCubic => SampleInterpolation::MonotoneCubic,
            Self::Linear => SampleInterpolation::Linear,
            Self::Nearest => SampleInterpolation::Nearest,
        }
    }
}

/// One marker as the sheet drew it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedQuickMarker {
    /// The tag text: the display id, and the reader's note when there is one.
    pub label: String,
    pub kind: MarkerKind,
    /// Anchor position in the strip's X data space.
    pub x: f64,
    /// The retained trace the marker rides, by the name the sheet lists it
    /// under. A spec limit has none: it constrains the axis position, which
    /// every pane of the strip shares, rather than one curve.
    pub trace_name: Option<String>,
}

/// A note the reader pinned to the plot itself rather than to a curve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedQuickNote {
    /// The id that names it on every page it prints on.
    pub id: u64,
    /// What the reader wrote.
    pub text: String,
    pub anchor: RetainedQuickNoteAnchor,
}

/// Where a note pinned to the plot stands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum RetainedQuickNoteAnchor {
    /// A place in the plot of the strip whose unit is `unit`, the first
    /// strip where it names none: shares of the plot's width and height
    /// from its top left. It stays put whatever window the plot shows.
    Place {
        unit: Option<String>,
        x_fraction: f64,
        y_fraction: f64,
    },
    /// A point of the data: `x` on the abscissa and `y` on the strip whose
    /// unit is `unit`, empty for a plain number.
    Point { unit: String, x: f64, y: f64 },
}

/// The transient reading state of one captured strip.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedQuickViewOverlay {
    /// The trace names the sheet is showing, after the reader's per-trace
    /// overrides. `None` means nothing was captured and the dataset's own
    /// flags stand.
    #[serde(default)]
    visible_traces: Option<Vec<String>>,
    #[serde(default)]
    cursor_a: Option<f64>,
    #[serde(default)]
    cursor_b: Option<f64>,
    /// Both marker stores, in placement order, exactly as `strip_markers`
    /// serves them to the renderer and the readout.
    #[serde(default)]
    markers: Vec<RetainedQuickMarker>,
    #[serde(default)]
    interpolation: RetainedCursorInterpolation,
    /// The window the reader had pinned on the sheet, in the axes' source
    /// space. `None` on either axis means that axis was showing the data's
    /// own extents, which is what the page rules when nothing is captured.
    #[serde(default)]
    viewport: Option<RetainedQuickViewport>,
    /// The notes the reader pinned to the plot rather than to a curve.
    #[serde(default)]
    notes: Vec<RetainedQuickNote>,
}

/// One captured zoom, in the source space of the axes it was pinned on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedQuickViewport {
    #[serde(default)]
    pub x: Option<(f64, f64)>,
    #[serde(default)]
    pub y: Option<(f64, f64)>,
}

impl RetainedQuickViewport {
    /// Whether each range it pins runs from one finite number up to another.
    pub fn validate(&self) -> Result<(), HardcopySourceError> {
        for (low, high) in [self.x, self.y].into_iter().flatten() {
            if !low.is_finite() || !high.is_finite() || low >= high {
                return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
                    "prepared viewport {low} .. {high} is not an interval"
                )));
            }
        }
        Ok(())
    }
}

/// One strip's reading, keyed by the analysis it belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetainedStripOverlay {
    /// The run-local analysis sequence, which is what a quick-view page's own
    /// identity is derived from.
    analysis_id: u64,
    overlay: RetainedQuickViewOverlay,
}

/// The reading of every strip in the captured run.
///
/// Plural because a stacked wave view resolves one page per analysis, each
/// through the same frozen presentation: a single overlay would put the first
/// strip's markers on all of them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RetainedQuickViewOverlays(Vec<RetainedStripOverlay>);

impl RetainedQuickViewOverlays {
    /// Validate the captured strips before retaining them for a publication.
    pub fn try_new(
        strips: impl IntoIterator<Item = (u64, RetainedQuickViewOverlay)>,
    ) -> Result<Self, HardcopySourceError> {
        let captured = Self(
            strips
                .into_iter()
                .map(|(analysis_id, overlay)| RetainedStripOverlay {
                    analysis_id,
                    overlay,
                })
                .collect(),
        );
        captured.validate()?;
        Ok(captured)
    }

    /// The reading for one strip, or an empty one for a page whose analysis
    /// was not captured — a page without annotation, never another strip's.
    pub fn for_analysis(&self, analysis_id: u64) -> RetainedQuickViewOverlay {
        self.0
            .iter()
            .find(|entry| entry.analysis_id == analysis_id)
            .map(|entry| entry.overlay.clone())
            .unwrap_or_default()
    }

    pub fn validate(&self) -> Result<(), HardcopySourceError> {
        if self.0.len() > MAX_RETAINED_OVERLAY_STRIPS {
            return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
                "prepared overlay carries {} strips, above the governed limit",
                self.0.len()
            )));
        }
        for entry in &self.0 {
            entry.overlay.validate()?;
        }
        Ok(())
    }
}

impl RetainedQuickViewOverlay {
    /// The page's own bounds, narrowed to whatever the reader had pinned.
    ///
    /// The bounds arrive in the axes' projected space, and so does the
    /// capture: both went through `project`, so a logarithmic abscissa is
    /// compared in decades at both ends. A captured edge that the projection
    /// cannot place — a non-positive frequency on a log axis — leaves that
    /// axis showing the data, rather than pinning the page to a coordinate
    /// the axis has no position for.
    pub(super) fn framed_x(&self, scale: AxisScale, data: (f64, f64)) -> (f64, f64) {
        pinned(scale, self.viewport.and_then(|viewport| viewport.x), data)
    }

    /// [`Self::framed_x`] for the ordinate.
    /// Whether the reader pinned the ordinate's window.
    pub(super) fn pins_y(&self) -> bool {
        self.viewport.and_then(|viewport| viewport.y).is_some()
    }

    pub(super) fn framed_y(&self, scale: AxisScale, data: (f64, f64)) -> (f64, f64) {
        pinned(scale, self.viewport.and_then(|viewport| viewport.y), data)
    }

    /// Capture only validated reading controls; source coordinates remain exact.
    pub fn try_new(
        visible_traces: Option<Vec<String>>,
        cursor_a: Option<f64>,
        cursor_b: Option<f64>,
        markers: Vec<RetainedQuickMarker>,
        interpolation: RetainedCursorInterpolation,
        viewport: Option<RetainedQuickViewport>,
    ) -> Result<Self, HardcopySourceError> {
        let captured = Self {
            visible_traces,
            cursor_a,
            cursor_b,
            markers,
            interpolation,
            viewport,
            notes: Vec::new(),
        };
        captured.validate()?;
        Ok(captured)
    }

    /// What the reader placed on `strip`, over the window it shows.
    pub(crate) fn of_strip(strip: &DrawnStrip) -> Result<Self, HardcopySourceError> {
        let [cursor_a, cursor_b] = strip.cursors;
        let markers = strip.markers.iter().map(|marker| RetainedQuickMarker {
            label: marker.label.clone(),
            kind: marker.kind,
            x: marker.x,
            trace_name: marker.curve.clone(),
        });
        let notes = strip.notes.iter().map(|note| RetainedQuickNote {
            id: note.id,
            text: note.text.clone(),
            anchor: match note.anchor.clone() {
                DrawnNoteAnchor::Place {
                    axis,
                    x_fraction,
                    y_fraction,
                } => RetainedQuickNoteAnchor::Place {
                    unit: Some(axis),
                    x_fraction,
                    y_fraction,
                },
                DrawnNoteAnchor::Point { axis, x, y } => {
                    RetainedQuickNoteAnchor::Point { unit: axis, x, y }
                }
            },
        });
        Self::try_new(
            None,
            cursor_a,
            cursor_b,
            markers.collect(),
            match strip.interpolation {
                CursorInterpolation::NearestAcceptedPoint => RetainedCursorInterpolation::Nearest,
                CursorInterpolation::MonotoneCubicWhereValid | CursorInterpolation::Linear => {
                    RetainedCursorInterpolation::Linear
                }
            },
            Some(RetainedQuickViewport {
                x: Some(strip.abscissa.window),
                y: None,
            }),
        )?
        .with_notes(notes.collect())
    }

    /// The same reading, with the notes the reader pinned to the plot.
    pub fn with_notes(
        mut self,
        notes: Vec<RetainedQuickNote>,
    ) -> Result<Self, HardcopySourceError> {
        self.notes = notes;
        self.validate()?;
        Ok(self)
    }

    /// Reject a capture that cannot describe a page before it crosses the
    /// worker boundary, in the same shape as every other prepared control.
    pub fn validate(&self) -> Result<(), HardcopySourceError> {
        let invalid =
            |detail: String| Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(detail));
        let optional_label = |field, value: Option<&str>| {
            value.map_or(Ok(()), |value| {
                validate_label(field, value, DISPLAY_NAME_LIMIT)
            })
        };
        if self.markers.len() > MAX_RETAINED_OVERLAY_MARKERS {
            return invalid(format!(
                "prepared overlay carries {} markers, above the governed limit",
                self.markers.len()
            ));
        }
        for cursor in [self.cursor_a, self.cursor_b].into_iter().flatten() {
            if !cursor.is_finite() {
                return invalid("prepared overlay cursor is not finite".to_owned());
            }
        }
        if let Some(viewport) = self.viewport {
            viewport.validate()?;
        }
        for marker in &self.markers {
            validate_label("prepared overlay marker", &marker.label, DISPLAY_NAME_LIMIT)?;
            optional_label(
                "prepared overlay marker trace",
                marker.trace_name.as_deref(),
            )?;
            if !marker.x.is_finite() {
                return invalid(format!(
                    "prepared overlay marker {} has a non-finite position",
                    marker.label
                ));
            }
        }
        if let Some(names) = &self.visible_traces {
            for name in names {
                validate_label("prepared overlay trace", name, DISPLAY_NAME_LIMIT)?;
            }
        }
        if self.notes.len() > MAX_RETAINED_OVERLAY_MARKERS {
            return invalid(format!(
                "prepared overlay carries {} notes, above the governed limit",
                self.notes.len()
            ));
        }
        for note in &self.notes {
            validate_label("prepared overlay note", &note.text, DISPLAY_NAME_LIMIT)?;
            let (unit, finite) = match &note.anchor {
                RetainedQuickNoteAnchor::Place {
                    unit,
                    x_fraction,
                    y_fraction,
                } => (
                    unit.as_deref(),
                    x_fraction.is_finite() && y_fraction.is_finite(),
                ),
                RetainedQuickNoteAnchor::Point { unit, x, y } => {
                    (Some(unit.as_str()), x.is_finite() && y.is_finite())
                }
            };
            optional_label(
                "prepared overlay note unit",
                unit.filter(|unit| !unit.is_empty()),
            )?;
            if !finite {
                return invalid(format!(
                    "prepared overlay note {} has a non-finite position",
                    note.id
                ));
            }
        }
        Ok(())
    }

    /// Whether the captured sheet was showing this trace.
    ///
    /// The dataset's own flag is the default and the reader's override wins
    /// over it — the printed page carried every retained trace regardless,
    /// so hiding a trace changed the sheet and not the page taken from it.
    pub fn trace_is_visible(&self, name: &str, dataset_default: bool) -> bool {
        self.visible_traces
            .as_ref()
            .map_or(dataset_default, |names| {
                names.iter().any(|visible| visible == name)
            })
    }

    /// The abscissa window the reader had pinned, in source units, if any.
    pub(crate) fn window_x(&self) -> Option<(f64, f64)> {
        self.viewport.and_then(|viewport| viewport.x)
    }

    /// The ordinate window the reader had pinned, in source units, if any.
    pub(crate) fn window_y(&self) -> Option<(f64, f64)> {
        self.viewport.and_then(|viewport| viewport.y)
    }

    /// The Y a marker's tag sits at, resampled off its anchored trace exactly
    /// as the sheet resamples it every frame.
    pub(super) fn marker_y(&self, points: &[(f64, f64)], x: f64) -> f64 {
        let (xs, ys): (Vec<f64>, Vec<f64>) = points.iter().copied().unzip();
        sample_at_with(&xs, &ys, x, self.interpolation.sampler())
    }
}

/// `range`, pinned in source units, in the axis's projected space, or `data`
/// when nothing was pinned or the pin has no position on the axis.
pub(super) fn pinned(scale: AxisScale, range: Option<(f64, f64)>, data: (f64, f64)) -> (f64, f64) {
    range
        .and_then(|(low, high)| Some((project(scale, low)?, project(scale, high)?)))
        .filter(|(low, high)| low < high)
        .unwrap_or(data)
}

/// Whether one printed series carries the retained trace a marker rides.
///
/// The label is what the sheet writes on the legend, and several viewers
/// decorate it: the Bode page lists `|V(out)| (dB)`, which is never equal to
/// the `V(out)` a marker is anchored to, so every marker on a printed Bode
/// page was dropped without a word. The identity is the other half of the
/// same series and is built from the retained name — `dataset:run:analysis`
/// and then the name, colon-delimited, with a derivation suffix where the
/// series is one — so the anchor is resolved there instead. The first three
/// components are skipped rather than searched: an analysis ordinal of `3`
/// would otherwise answer to a net called `3`.
fn series_carries_trace(series: &QuickResultSeries, trace_name: &str) -> bool {
    if series.label == trace_name || series.identity == trace_name {
        return true;
    }
    series
        .identity
        .splitn(4, ':')
        .nth(3)
        .is_some_and(|retained| {
            retained == trace_name
                || retained
                    .strip_prefix(trace_name)
                    .is_some_and(|suffix| suffix.starts_with(':'))
        })
}

/// The axis rectangle one plot's overlay is mapped into.
pub struct PlotFrame {
    pub x_minimum: f64,
    pub x_maximum: f64,
    pub y_minimum: f64,
    pub y_maximum: f64,
    pub x_span: f64,
    pub y_span: f64,
    pub plot_width: i64,
    pub plot_height: i64,
}

/// Place the captured cursors and markers on the page.
///
/// Every position is derived from the source coordinate through the same
/// mapping the traces went through, so a marker sits on its curve on the page
/// for the same reason it sits on it on screen. A cursor, and a spec marker,
/// are full-height lines: a spec constrains the axis position rather than one
/// curve, which is exactly what the semantic cursor primitive expresses, so
/// it travels there rather than being flattened into a point.
///
/// `frames` are the strips' frames, top to bottom, `strip_of` the strip each
/// series is drawn in, and `place` moves a point mapped into the whole plot
/// area into a strip. A full-height line runs from the bottom of the last
/// strip to the top of the first, through every strip the abscissa rules.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolved_overlay_geometry(
    viewer: ResultViewer,
    overlay: &RetainedQuickViewOverlay,
    series: &[QuickResultSeries],
    (x_scale, y_scales): (AxisScale, &[AxisScale]),
    frames: &[PlotFrame],
    strip_of: &[usize],
    place: impl Fn(usize, SemanticPoint) -> SemanticPoint,
) -> Result<(Vec<SemanticPlotCursor>, Vec<SemanticPlotMarker>), HardcopySourceError> {
    let (Some(frame), Some(last)) = (frames.first(), frames.len().checked_sub(1)) else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut cursors = Vec::new();
    let mut markers = Vec::new();
    // Two entities lettered alike, as two notes reading the same can be,
    // are still two: the second and later of a name are told apart by
    // their order, and the first keeps the id the name alone gives it.
    let taken = std::cell::RefCell::new(std::collections::HashMap::<(&str, String), u32>::new());
    let overlay_id = |kind: &'static str, label: &str| {
        let mut taken = taken.borrow_mut();
        let seen = taken.entry((kind, label.to_owned())).or_insert(0);
        let id = match *seen {
            0 => stable_overlay_id(viewer, kind, label),
            n => stable_overlay_id(viewer, kind, &format!("{label}#{n}")),
        };
        *seen += 1;
        id
    };
    let mut vertical = |label: &str, source_x: f64| -> Result<(), HardcopySourceError> {
        // The frame is in the axes' own space, so the source coordinate is
        // projected before it is placed — and the exact source value still
        // travels beside the geometry.
        let Some(x) = project(x_scale, source_x) else {
            return Ok(());
        };
        if x < frame.x_minimum || x > frame.x_maximum {
            return Ok(());
        }
        let point = |y| {
            map_plot_point(
                (x, y),
                frame.x_minimum,
                frame.y_minimum,
                frame.x_span,
                frame.y_span,
                frame.plot_width,
                frame.plot_height,
            )
        };
        cursors.push(SemanticPlotCursor {
            cursor_id: overlay_id("cursor", label),
            label: label.to_owned(),
            source_x_bits: source_x.to_bits(),
            start: place(last, point(frame.y_minimum)?),
            end: place(0, point(frame.y_maximum)?),
        });
        Ok(())
    };
    if let Some(x) = overlay.cursor_a {
        vertical("A", x)?;
    }
    if let Some(x) = overlay.cursor_b {
        vertical("B", x)?;
    }
    for marker in &overlay.markers {
        let Some(trace_name) = marker.trace_name.as_deref() else {
            vertical(&marker.label, marker.x)?;
            continue;
        };
        // A marker whose anchored trace is not on this page has nothing to
        // ride, exactly as on screen: the sheet skips it rather than pinning
        // it to a neighbouring curve.
        let Some((index, source)) = series
            .iter()
            .enumerate()
            .find(|(_, source)| series_carries_trace(source, trace_name))
        else {
            continue;
        };
        let strip = strip_of.get(index).copied().unwrap_or(0);
        let frame = &frames[strip.min(last)];
        let source_y = overlay.marker_y(&source.points, marker.x);
        let (Some(x), Some(y)) = (
            project(x_scale, marker.x),
            project(y_scales[strip.min(last)], source_y),
        ) else {
            continue;
        };
        if x < frame.x_minimum || x > frame.x_maximum || y < frame.y_minimum || y > frame.y_maximum
        {
            continue;
        }
        markers.push(SemanticPlotMarker {
            marker_id: overlay_id("marker", &marker.label),
            label: marker.label.clone(),
            trace_id: Some(stable_quick_trace_id(viewer, index, &source.identity)),
            source_x_bits: Some(marker.x.to_bits()),
            source_y_bits: Some(source_y.to_bits()),
            position: Some(place(
                strip,
                map_plot_point(
                    (x, y),
                    frame.x_minimum,
                    frame.y_minimum,
                    frame.x_span,
                    frame.y_span,
                    frame.plot_width,
                    frame.plot_height,
                )?,
            )),
        });
    }
    Ok((cursors, markers))
}

/// The height of a note's lettering, as the page compiler sets it.
const NOTE_TEXT_UM: u64 = 2_400;
/// Where a note pinned to a place starts its words, from that place: the
/// pad the sheet boxes them in, and the lettering's ascent under it.
const NOTE_INSET_UM: (i64, i64) = (1_250, 2_400);
/// The room a note's words keep under their baseline, inside the plot.
const NOTE_DESCENT_UM: i64 = 1_200;

/// Place the notes the reader pinned to the plot, as the sheet places them.
///
/// A note pinned to a place stands there in the plot of its strip, its
/// words starting from that corner as the sheet boxes them and held inside
/// the plot. A note pinned to a point of the data stands on that point
/// while the window shows it, its words led off it, as the sheet leads
/// them; a point outside the window, or on a strip the page does not draw,
/// has nowhere to stand. `units` are the strips' units, top to bottom, and
/// `place` moves a point mapped into the whole plot area into a strip.
pub(super) fn placed_notes(
    overlay: &RetainedQuickViewOverlay,
    units: &[&str],
    (x_scale, y_scales): (AxisScale, &[AxisScale]),
    frames: &[PlotFrame],
    place: impl Fn(usize, SemanticPoint) -> SemanticPoint,
) -> Result<Vec<SemanticPlotAnnotation>, HardcopySourceError> {
    let strip_of = |unit: &str| units.iter().position(|strip| *strip == unit);
    let mut annotations = Vec::new();
    for note in &overlay.notes {
        match &note.anchor {
            RetainedQuickNoteAnchor::Place {
                unit,
                x_fraction,
                y_fraction,
            } => {
                let Some((strip, frame)) = unit
                    .as_deref()
                    .map_or(Some(0), strip_of)
                    .and_then(|strip| Some((strip, frames.get(strip)?)))
                else {
                    continue;
                };
                let share = |fraction: f64, span: i64| {
                    (fraction.clamp(0.0, 1.0) * span as f64).round() as i64
                };
                let corner = |x: i64, y: i64| place(strip, SemanticPoint::new(x, y));
                let (top_left, bottom_right) = (
                    corner(PLOT_INSET_UM, PLOT_INSET_UM),
                    corner(
                        PLOT_INSET_UM + frame.plot_width,
                        PLOT_INSET_UM + frame.plot_height,
                    ),
                );
                let at = corner(
                    PLOT_INSET_UM + share(*x_fraction, frame.plot_width),
                    PLOT_INSET_UM + share(*y_fraction, frame.plot_height),
                );
                let width = i64::try_from(crate::sources::set_width(
                    rspice_fonts::Role::Sans,
                    &note.text,
                    NOTE_TEXT_UM,
                ))
                .unwrap_or(i64::MAX);
                let (left, top) = (
                    top_left.x_um + NOTE_INSET_UM.0,
                    top_left.y_um + NOTE_INSET_UM.1,
                );
                let x = (at.x_um + NOTE_INSET_UM.0)
                    .min(bottom_right.x_um - NOTE_INSET_UM.0 - width)
                    .max(left);
                let y = (at.y_um + NOTE_INSET_UM.1)
                    .min(bottom_right.y_um - NOTE_DESCENT_UM)
                    .max(top);
                annotations.push(SemanticPlotAnnotation {
                    annotation_id: note.id,
                    text: note.text.clone(),
                    trace_id: None,
                    source_x_bits: None,
                    source_y_bits: None,
                    position: Some(SemanticPoint::new(x, y)),
                    placed: true,
                });
            }
            RetainedQuickNoteAnchor::Point { unit, x, y } => {
                let Some((strip, frame)) =
                    strip_of(unit).and_then(|strip| Some((strip, frames.get(strip)?)))
                else {
                    continue;
                };
                let (Some(page_x), Some(page_y)) =
                    (project(x_scale, *x), project(y_scales[strip], *y))
                else {
                    continue;
                };
                if page_x < frame.x_minimum
                    || page_x > frame.x_maximum
                    || page_y < frame.y_minimum
                    || page_y > frame.y_maximum
                {
                    continue;
                }
                annotations.push(SemanticPlotAnnotation {
                    annotation_id: note.id,
                    text: note.text.clone(),
                    trace_id: None,
                    source_x_bits: Some(x.to_bits()),
                    source_y_bits: Some(y.to_bits()),
                    position: Some(place(
                        strip,
                        map_plot_point(
                            (page_x, page_y),
                            frame.x_minimum,
                            frame.y_minimum,
                            frame.x_span,
                            frame.y_span,
                            frame.plot_width,
                            frame.plot_height,
                        )?,
                    )),
                    placed: false,
                });
            }
        }
    }
    Ok(annotations)
}

/// A stable id for one overlay entity, in the same shape as the trace ids so
/// a print mapping can name a cursor or a marker across two runs of the same
/// page.
fn stable_overlay_id(viewer: ResultViewer, kind: &str, label: &str) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(b"rspice-hardcopy-results-overlay-v1");
    hasher.update(viewer.label().as_bytes());
    hasher.update(kind.as_bytes());
    hasher.update(label.as_bytes());
    let bytes: [u8; 8] = hasher.finalize()[..8]
        .try_into()
        .expect("sha256 yields at least eight bytes");
    u64::from_be_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> PlotFrame {
        PlotFrame {
            x_minimum: 1.0,
            x_maximum: 6.0,
            y_minimum: -40.0,
            y_maximum: 40.0,
            x_span: 5.0,
            y_span: 80.0,
            plot_width: 100_000,
            plot_height: 100_000,
        }
    }

    fn anchored_marker(trace_name: &str) -> RetainedQuickViewOverlay {
        RetainedQuickViewOverlay::try_new(
            None,
            None,
            None,
            vec![RetainedQuickMarker {
                label: "D1".to_owned(),
                kind: MarkerKind::Note,
                x: 3.0,
                trace_name: Some(trace_name.to_owned()),
            }],
            RetainedCursorInterpolation::default(),
            None,
        )
        .unwrap()
    }

    /// A marker rides its retained trace, whatever the page calls it.
    ///
    /// Markers were matched against the series' display label, and the Bode
    /// page decorates its labels — `|V(out)| (dB)` is never equal to the
    /// `V(out)` a marker is anchored to. Every marker on a printed Bode page
    /// was therefore dropped without a word, on a page whose whole reason for
    /// carrying the overlay is that the annotations are the reading.
    #[test]
    fn a_bode_marker_finds_its_trace_through_the_decorated_label() {
        let series = vec![QuickResultSeries {
            unit: "V".to_owned(),
            identity: "dataset:run:1:V(out):magnitude-db".to_owned(),
            label: "|V(out)| (dB)".to_owned(),
            points: vec![(1.0, 40.0), (6.0, -40.0)],
        }];

        let (_, markers) = resolved_overlay_geometry(
            ResultViewer::Bode,
            &anchored_marker("V(out)"),
            &series,
            (AxisScale::Linear, &[AxisScale::Linear]),
            &[frame()],
            &[0],
            |_, point| point,
        )
        .expect("the marker maps inside the frame");

        assert_eq!(
            markers.len(),
            1,
            "the marker was dropped because the page decorates its label"
        );
        assert_eq!(markers[0].label, "D1");
        assert_eq!(
            markers[0].trace_id,
            Some(stable_quick_trace_id(
                ResultViewer::Bode,
                0,
                "dataset:run:1:V(out):magnitude-db"
            ))
        );
    }

    /// And a marker whose trace is not on this page still has nothing to
    /// ride: the match is on the retained name, not on any substring of it.
    #[test]
    fn a_marker_for_another_trace_is_still_dropped() {
        let series = vec![QuickResultSeries {
            unit: "V".to_owned(),
            identity: "dataset:run:1:V(out):magnitude-db".to_owned(),
            label: "|V(out)| (dB)".to_owned(),
            points: vec![(1.0, 40.0), (6.0, -40.0)],
        }];

        let (_, markers) = resolved_overlay_geometry(
            ResultViewer::Bode,
            &anchored_marker("V(in)"),
            &series,
            (AxisScale::Linear, &[AxisScale::Linear]),
            &[frame()],
            &[0],
            |_, point| point,
        )
        .expect("the overlay resolves");

        assert!(markers.is_empty());
    }

    /// The undecorated sheets keep matching on the name they already show.
    #[test]
    fn a_waveform_marker_still_rides_its_own_series() {
        let series = vec![QuickResultSeries {
            unit: "V".to_owned(),
            identity: "dataset:run:1:V(out)".to_owned(),
            label: "V(out)".to_owned(),
            points: vec![(1.0, 40.0), (6.0, -40.0)],
        }];

        let (_, markers) = resolved_overlay_geometry(
            ResultViewer::Waves,
            &anchored_marker("V(out)"),
            &series,
            (AxisScale::Linear, &[AxisScale::Linear]),
            &[frame()],
            &[0],
            |_, point| point,
        )
        .expect("the marker maps inside the frame");

        assert_eq!(markers.len(), 1);
    }
}
