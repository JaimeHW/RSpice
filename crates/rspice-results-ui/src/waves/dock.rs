//! The cursor readout: what the cursors and markers currently say.
//!
//! Every number here is read from the sample the cursor is actually on, and a
//! value that would require interpolating between samples is reported under
//! the strip's declared interpolation policy rather than silently computed.
//! Deltas and slopes are shown only when both cursors sit on the same strip,
//! because a difference across two domains is not a measurement.

use super::cursor_values::x_separation;
use super::readout::readout_rows;
use super::{ReadoutPolicy, StripModel};
use crate::session::{MarkerSelector, MarkerView, ResultViewerState};
use egui::Ui;
use rspice_results::result_presentation::{AnalysisPresentationKey, MarkerKind};
use rspice_ui_kit::plot::CursorPair;
use rspice_ui_kit::tokens::Tokens;
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

/// Borrowed projections selected and validated by the host for this readout.
#[derive(Clone, Copy)]
pub struct ReadoutInput<'a> {
    pub models: &'a std::sync::Arc<Vec<StripModel>>,
    /// Which build of the strip models `models` is: what is measured of them
    /// is kept until it changes.
    pub models_generation: u64,
    pub on_screen_strips: &'a [AnalysisPresentationKey],
    pub presentation: ReadoutPolicy,
    pub quantity_policy: QuantityPresentationPolicy,
    /// How the host shows each row's name.
    pub display_name: super::DisplayName<'a>,
    /// The strips no view keeps, whose readings cannot be kept as
    /// measurements of one.
    pub unkept_strips: &'a [AnalysisPresentationKey],
}

/// Why a reading of a strip no view keeps is not kept as a measurement.
pub const UNKEPT_READING_REFUSAL: &str =
    "No view keeps this strip, so its readings cannot be kept in the Measurements table.";

/// Source-bound marker requests. The host applies removal before opening an edit.
#[derive(Default)]
pub struct MarkerActions {
    pub remove: Option<MarkerSelector>,
    pub edit: Option<MarkerSelector>,
    /// A marker moved to a typed or snapped X.
    pub moved: Option<MarkerMove>,
    /// A new offset marker asked for, at where this marker stands on the
    /// trace it rides.
    pub offset: Option<(super::cursor_table::MarkerSpot, MarkerSelector)>,
}

/// A marker moved to `x`; a saved view, which keeps a marker on a retained
/// sample, takes the nearest one of the trace it rides.
#[derive(Clone, Copy, Debug)]
pub struct MarkerMove {
    pub selector: MarkerSelector,
    pub x: f64,
    pub nearest_sample: Option<f64>,
}

/// Rows the readout strip will report for the cursor's strip.
///
/// The count comes from the projection the strip actually draws, not from the
/// retained waveform list: a run overlay, a real/imaginary split, a corner
/// family and a sweep that turns around each put more rows on the table than
/// there are retained waveforms, and the band was sized for the smaller
/// number and then scrolled. The same walk answers the opposite case — a
/// viewer whose projection drops the cursor's strip entirely reserved rows
/// nothing could fill.
pub fn readout_row_count(state: &mut ResultViewerState, source: ReadoutInput<'_>) -> usize {
    let Some(index) = state.cursor_strip else {
        return 0;
    };
    let presentation = source.presentation;
    let quantity_policy = source.quantity_policy;
    let cursors = state.cursors;
    let models = source.models;
    models
        .iter()
        .find(|model| model.analysis_index == index)
        .map_or(0, |model| {
            readout_rows(
                model,
                cursors,
                presentation,
                quantity_policy,
                source.display_name,
            )
            .len()
                + strip_lane_rows(state, model, cursors, presentation, source.display_name).len()
        })
}

/// The cursor table's rows for the strip's logic, bus and `E()` lanes, read
/// from their exact event histories.
pub(crate) fn strip_lane_rows(
    state: &mut ResultViewerState,
    model: &StripModel,
    cursors: CursorPair,
    presentation: ReadoutPolicy,
    display_name: super::DisplayName<'_>,
) -> Vec<super::readout::ReadoutRow> {
    let digits = usize::from(presentation.displayed_significant_digits().get());
    let Some(lanes) = super::lanes::lanes_at_cursors(model, cursors) else {
        return Vec::new();
    };
    let specs = super::lanes::lane_specs(model, state.event_lanes.get(&model.analysis_key));
    let user = super::lanes::user_bus_lanes(
        &mut state.derived,
        model,
        &lanes,
        &specs,
        super::lanes::BusReader::Cursors,
    );
    super::lanes::lane_readout_rows(model, &lanes, &specs, &user, cursors, digits, display_name)
}

/// Kind owns the marker's colour: a spec limit reads as a bound to meet,
/// a peak as a called-out feature, a note as neutral annotation.
pub fn marker_color(kind: MarkerKind, t: &Tokens) -> egui::Color32 {
    match kind {
        MarkerKind::Note | MarkerKind::Vertical => t.color.text,
        MarkerKind::Peak(_)
        | MarkerKind::Valley(_)
        | MarkerKind::Crossing(_)
        | MarkerKind::Offset(_) => t.color.accent,
        MarkerKind::Spec => t.color.warn,
    }
}

/// Tag text: the id always, the note only when the user wrote one.
pub fn marker_label(marker: MarkerView<'_>) -> String {
    let id = marker.display_id();
    let note = marker.note().trim();
    if note.is_empty() {
        id
    } else {
        format!("{id} · {note}")
    }
}

/// Markers the strip will list, in placement order, across both stores.
///
/// A persistent pane's retained markers are listed here beside the dataset's
/// quick markers so the reader has exactly one marker list, not one per owner.
/// A marker on an expression or on another run is listed while its curve is
/// drawn, as one on a signal is.
pub fn visible_markers<'a>(
    state: &'a ResultViewerState,
    source: ReadoutInput<'_>,
) -> Vec<MarkerView<'a>> {
    source
        .on_screen_strips
        .iter()
        .copied()
        .flat_map(|analysis| state.strip_markers(analysis))
        .filter(|marker| {
            let (anchor, analysis) = (marker.anchor(), marker.analysis());
            let own = anchor.analysis == analysis && !anchor.trace.is_expression();
            let mut models = source.models.iter();
            own || !marker.kind().rides_a_trace()
                || models
                    .find(|model| model.analysis_key == analysis)
                    .is_some_and(|model| {
                        let curves = super::StripCurves::from(model);
                        curves.anchored(anchor).is_some_and(|curve| curve.visible)
                    })
        })
        .collect()
}

/// The instrument bar's inline `A · B · Δ`, while the box on the plot is
/// not drawn: closed, scrolled away with its strip, or with no room.
///
/// The host asks only then: the box owns these three numbers, and the bar
/// states them while it is away, never both at once.
pub fn inline_cursor_readout(
    state: &mut ResultViewerState,
    source: ReadoutInput<'_>,
) -> Option<String> {
    if !state.cursor_readout_active() {
        return None;
    }
    let presentation = source.presentation;
    let quantity_policy = source.quantity_policy;
    let significant_digits = usize::from(presentation.displayed_significant_digits().get());
    let models = source.models;
    let model = state
        .cursor_strip
        .and_then(|index| models.iter().find(|model| model.analysis_index == index))?;
    let cursors = state.cursors;
    let a = cursors.a?;
    let a_text = model.format_x(a, significant_digits, quantity_policy);
    let Some(b) = cursors.b else {
        return Some(format!("A {a_text}"));
    };
    Some(format!(
        "A {a_text} · B {} · \u{0394} {}",
        model.format_x(b, significant_digits, quantity_policy),
        x_separation(model, a, b, significant_digits, quantity_policy),
    ))
}

// ---------------------------------------------------------------------------
// right panel
// ---------------------------------------------------------------------------

/// Window statistics over the cursor span.
///
/// A reading of the details pane's measurements the reader kept: its
/// expression, the strip it was read on, and whether between the cursors or
/// over the whole record.
#[derive(Debug, Clone, PartialEq)]
pub struct KeptReading {
    pub analysis: AnalysisPresentationKey,
    pub expression: String,
    pub between_cursors: bool,
}

pub fn right_panel(
    ui: &mut Ui,
    state: &mut ResultViewerState,
    source: ReadoutInput<'_>,
) -> Option<KeptReading> {
    let presentation = source.presentation;
    let quantity_policy = source.quantity_policy;
    let significant_digits = usize::from(presentation.displayed_significant_digits().get());
    let models = source.models;
    let cursor_model = state
        .cursor_strip
        .and_then(|index| models.iter().position(|m| m.analysis_index == index));

    // Statistics over the cursor window (or the full range).
    let cursors = state.cursors;
    let measured = cursor_model.or_else(|| (!models.is_empty()).then_some(0))?;
    let window = match (cursors.a, cursors.b) {
        (Some(a), Some(b)) => Some((a.min(b), a.max(b))),
        _ => None,
    };
    let expression = super::readout::measurement_panel(
        ui,
        &mut state.derived,
        models,
        measured,
        source.models_generation,
        window,
        super::readout::MeasurementWording {
            significant_digits,
            quantity_policy,
            display_name: source.display_name,
            keep_refusal: models
                .get(measured)
                .is_some_and(|model| source.unkept_strips.contains(&model.analysis_key))
                .then_some(UNKEPT_READING_REFUSAL),
        },
    )?;
    Some(KeptReading {
        analysis: models.get(measured)?.analysis_key,
        expression,
        between_cursors: window.is_some(),
    })
}

#[cfg(test)]
mod tests;
