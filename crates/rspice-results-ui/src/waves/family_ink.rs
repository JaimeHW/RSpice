//! What colours the curves of a family.
//!
//! A strip that draws one signal of a sweep tells its steps apart by hue.
//! Once it draws several, those hues would give every signal the same ones,
//! and two signals at one step would be drawn alike: the colour then belongs
//! to the signal, and each step is a shade of it.

use std::collections::HashSet;

use egui::Color32;
use rspice_results::family_projection::FamilyTraceStyle;
use rspice_ui_kit::palette::shade;

use super::{StripModel, StripTrace};

/// The place `style` gives a curve among the colours of its family; none for
/// a curve its family colours by nothing.
fn place(style: Option<FamilyTraceStyle>) -> Option<usize> {
    style?.color.map(|color| color.ordinal)
}

/// The signal `trace` is of: a magnitude and a phase of one signal are of
/// the same.
fn signal(trace: &StripTrace) -> &str {
    let name = trace.source_waveform_name.as_str();
    let part = name
        .strip_prefix('|')
        .and_then(|name| name.strip_suffix('|'))
        .or_else(|| name.strip_prefix("phase(")?.strip_suffix(')'));
    part.unwrap_or(name)
}

/// The colour of the curve `style` gives its place in a family of `places`,
/// of a signal drawn in `ink`: a shade of it over `ground`.
#[must_use]
pub fn signal_shade(
    style: FamilyTraceStyle,
    places: usize,
    ink: Color32,
    ground: Color32,
) -> Color32 {
    place(Some(style)).map_or(ink, |place| shade(ink, place, places, ground))
}

/// The colour the row of `trace`'s signal shows in a list of signals: its
/// own where the strip draws its family in shades of it, else its first
/// curve's.
#[must_use]
pub fn row_ink(model: &StripModel, trace: &StripTrace) -> Color32 {
    if model.families_by_signal && place(trace.family_style).is_some() {
        trace.signal_color
    } else {
        trace.color
    }
}

/// How many colours the members of `families` are given places among.
pub fn places(families: impl Iterator<Item = FamilyTraceStyle>) -> usize {
    families
        .filter_map(|style| place(Some(style)))
        .max()
        .map_or(0, |last| last + 1)
}

/// Settle what each of `models` colours its families by, once its curves
/// have their palette places and its expressions are known, and colour the
/// curves of a strip that draws several signals: each step a shade of its
/// signal's colour over `ground`.
pub fn ink_families(models: &mut [StripModel], ground: Color32) {
    for model in models {
        let families = model.traces.iter();
        let signals: HashSet<&str> = families
            .filter(|trace| place(trace.family_style).is_some())
            .map(signal)
            .collect();
        let places = places(model.traces.iter().filter_map(|trace| trace.family_style));
        let expressions = model.expression_panes.iter().filter(|pane| pane.visible);
        model.families_by_signal = signals.len() + expressions.count() > 1;
        let by_signal = model.families_by_signal;
        for trace in &mut model.traces {
            let Some(style) = trace
                .family_style
                .filter(|style| place(Some(*style)).is_some())
            else {
                continue;
            };
            if by_signal {
                trace.color = signal_shade(style, places, trace.signal_color, ground);
            } else {
                // A curve in its step's hue has no place of its own among
                // the signals' colours, and takes no cue from one.
                trace.palette_slot = None;
            }
        }
    }
}
