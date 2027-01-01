//! A curve drawn in decibels of a signal that is 0 all along. The level of 0
//! is minus infinity, which no axis has a place for, so the plot has nothing
//! to draw of it and says so in words.

use egui::Ui;
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::{self, Tokens};

use super::{StripModel, StripTrace, TraceKind, header::curve_words};

/// The decibels the axis of a pane is ruled over when no curve on it has a
/// level.
pub(super) const RULED_LEVELS: (f64, f64) = (-100.0, 0.0);

/// Whether `trace` is drawn in decibels and is 0 at every sample.
fn is_without_level(trace: &StripTrace) -> bool {
    trace.kind == TraceKind::MagnitudeDb
        && trace.held().is_some_and(|(_, levels)| {
            !levels.is_empty() && levels.iter().all(|level| *level == f64::NEG_INFINITY)
        })
}

fn sentence(model: &StripModel, subject: &str) -> String {
    let along = if model.x_dimension_key.ends_with("frequency") {
        "frequency"
    } else {
        "point"
    };
    format!("{subject} is 0 at every {along}, which has no level in decibels.")
}

/// Why the plot of `model` draws nothing of `trace`, which the reader knows
/// as `name`, when it is that it has no level.
pub(super) fn of_trace(model: &StripModel, trace: &StripTrace, name: &str) -> Option<String> {
    is_without_level(trace).then(|| sentence(model, name))
}

/// Why a pane with the traces `indices` of `model` draws nothing, when it is
/// that no curve plotted on it has a level.
pub(super) fn of_pane(
    model: &StripModel,
    indices: &[usize],
    display_name: impl for<'n> Fn(&'n str) -> std::borrow::Cow<'n, str>,
) -> Option<String> {
    let plotted = || {
        indices
            .iter()
            .filter_map(|index| model.traces.get(*index))
            .filter(|trace| trace.visible)
    };
    let first = plotted().next()?;
    if !plotted().all(is_without_level) {
        return None;
    }
    // A signal drawn once for each point of a run is named without the point.
    let subject = if plotted().nth(1).is_none() {
        curve_words(&display_name(&first.name), first.kind).into_owned()
    } else if plotted().all(|trace| trace.base_name == first.base_name) {
        curve_words(&display_name(&first.base_name), first.kind).into_owned()
    } else {
        "Every curve here".to_owned()
    };
    Some(sentence(model, &subject))
}

/// Say `why` in the middle of `plot`, over its grid.
pub(super) fn show(ui: &mut Ui, plot: egui::Rect, why: &str) {
    let faint = Tokens::get(ui.ctx()).color.canvas_text_faint;
    let words = egui::RichText::new(why)
        .font(theme::sans(tokens::FS_2, FontWeight::Regular))
        .color(faint);
    let mut middle = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("no-level")
            .max_rect(plot.shrink(8.0))
            .layout(egui::Layout::centered_and_justified(
                egui::Direction::TopDown,
            )),
    );
    middle.add(egui::Label::new(words).wrap().selectable(false));
}
