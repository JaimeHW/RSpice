//! The keys that act where the pointer stands over a strip's plot, as
//! ViVA's bindkeys do: A and B put a cursor there, H a horizontal cursor,
//! V, M and D a marker, L a note, and Q opens the properties of the marker
//! nearest it. From a menu or the palette, with the pointer on no plot,
//! each places what it names where the Cursors section's Add would.

use super::readout::with_readout;
use crate::ui::tokens::Tokens;
use crate::workbench::documents::result_document::{ResultsParts, ResultsReads};
use rspice_results_ui::waves::StripModel;
use rspice_results_ui::waves::pointer::{self, AtPointer, refusal_id};
use rspice_ui_kit::plot::CursorId;
use rspice_ui_kit::widgets::PointerRefusal;

/// Where a refusal of something done on the plot is said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefusalPlace {
    /// Beside the pointer: a key or a click at it.
    Pointer,
    /// Beside the stepping cursor on its strip: a cursor step from the
    /// keyboard, whose place is the cursor's and not the mouse's.
    SteppingCursor,
}

/// Why something done on the plot did nothing, waiting for the stack to say
/// it beside its place the next time it draws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RaisedRefusal {
    pub(crate) reason: String,
    pub(crate) place: RefusalPlace,
}

/// Say `reason` beside the pointer over the plot, or in a notice when the
/// pointer is elsewhere.
pub(crate) fn refuse_at_pointer(state: &mut ResultsParts<'_>, reason: impl Into<String>) {
    raise(state, reason.into(), RefusalPlace::Pointer);
}

/// Say `reason` beside the stepping cursor on its strip, or in a notice when
/// the strip is not in view.
pub(crate) fn refuse_at_cursor(state: &mut ResultsParts<'_>, reason: impl Into<String>) {
    raise(state, reason.into(), RefusalPlace::SteppingCursor);
}

fn raise(state: &mut ResultsParts<'_>, reason: String, place: RefusalPlace) {
    state.workbench.prompt_at_pointer(reason.clone());
    state.results.pointer_refusal = Some(RaisedRefusal { reason, place });
}

/// Say the refusal raised since the stack last drew beside its place, and
/// keep saying it, inside `zone`, until the reader moves on.
pub(super) fn show_refusal(
    ui: &egui::Ui,
    state: &mut ResultsParts<'_>,
    models: &[StripModel],
    zone: egui::Rect,
) {
    let ctx = ui.ctx();
    if let Some(raised) = state.results.pointer_refusal.take() {
        let anchor = match raised.place {
            RefusalPlace::Pointer => None,
            RefusalPlace::SteppingCursor => stepping_cursor_point(ctx, state, models),
        }
        .or_else(|| ctx.pointer_latest_pos());
        if let Some(anchor) = anchor {
            PointerRefusal::raise(ctx, refusal_id(), anchor, raised.reason);
        }
    }
    PointerRefusal::show(&ui.painter_at(zone), refusal_id());
}

/// Where the stepping cursor stands on its strip, on the active pane when
/// that is the strip's, as the stack last drew it.
fn stepping_cursor_point(
    ctx: &egui::Context,
    state: &ResultsParts<'_>,
    models: &[StripModel],
) -> Option<egui::Pos2> {
    let session = &state.results.session;
    let id = session.stepping_cursor;
    let x = session
        .cursors
        .get(id)
        .or(session.cursors.get(id.other()))?;
    let model = models
        .iter()
        .find(|model| Some(model.analysis_index) == session.cursor_strip)?;
    let unit = session
        .active_wave_pane
        .as_ref()
        .filter(|pane| pane.analysis == model.analysis_key)
        .map(|pane| pane.unit.as_str());
    rspice_results_ui::waves::stack::strip_point(ctx, model.analysis_key, unit, x)
}

/// Whether `action` can run now, and why not. With no strip on the sheet,
/// nothing a key at the pointer places has anywhere to go.
pub(crate) fn availability(state: ResultsReads<'_>, action: AtPointer) -> Result<(), &'static str> {
    if !super::super::zoom_gesture_available(state) {
        return Err("open a waveform sheet in Results");
    }
    if action == AtPointer::Properties && state.results.session.document_markers.is_empty() {
        return Err("place a marker first");
    }
    let no_strip = state
        .results
        .models
        .last_built()
        .is_none_or(<[StripModel]>::is_empty);
    if no_strip {
        return Err(match action {
            AtPointer::CursorA | AtPointer::CursorB | AtPointer::HorizontalCursor => {
                "there is no waveform strip to put the cursor on"
            }
            AtPointer::VerticalMarker | AtPointer::PointMarker | AtPointer::DeltaMarker => {
                "there is no curve to put the marker on"
            }
            AtPointer::Note => "there is no waveform strip to write the note on",
            AtPointer::Properties => "there is no marker on a waveform strip",
        });
    }
    Ok(())
}

/// Do what `action` names where the pointer stands, or says why not.
pub(crate) fn act(state: &mut ResultsParts<'_>, action: AtPointer) {
    let tokens = Tokens::default();
    match action {
        AtPointer::CursorA | AtPointer::CursorB => {
            let id = if action == AtPointer::CursorA {
                CursorId::A
            } else {
                CursorId::B
            };
            if !with_readout(state, &tokens, true, |session, source| {
                pointer::place_cursor(session, source, id)
            }) {
                refuse_at_pointer(state, "There is no waveform strip to put the cursor on.");
            }
        }
        AtPointer::HorizontalCursor => {
            if !with_readout(state, &tokens, true, pointer::place_horizontal) {
                refuse_at_pointer(
                    state,
                    "Both horizontal cursors of the pane are placed; drag one to move it.",
                );
            }
        }
        AtPointer::VerticalMarker | AtPointer::PointMarker | AtPointer::DeltaMarker => {
            let Some(spot) = with_readout(state, &tokens, true, |session, source| {
                pointer::marker_spot(session, source)
            }) else {
                refuse_at_pointer(state, "There is no curve to put the marker on.");
                return;
            };
            let analysis = spot.analysis;
            let placement = super::super::MarkerPlacement {
                analysis,
                anchor: spot.anchor,
                trace_name: spot.trace_name,
                x: spot.x,
                samples: &spot.samples,
            };
            // A key places the marker and leaves its dialog to Q: the reader
            // pressing it is reading the plot, not filling in a form.
            let selector = match super::super::try_place_marker(state, placement) {
                Ok(selector) => selector,
                Err(super::super::MarkerRefusal::Refused(reason)) => {
                    refuse_at_pointer(state, reason);
                    return;
                }
                Err(super::super::MarkerRefusal::Failed) => return,
            };
            match action {
                AtPointer::VerticalMarker => {
                    if let Err(error) = super::super::commit_marker_edit(
                        state,
                        selector,
                        "",
                        super::super::MarkerKind::Vertical,
                    ) {
                        state.report_failure_with_cause(
                            "Marker not made vertical",
                            super::super::MARKER_NOT_VERTICAL,
                            &error,
                        );
                    }
                }
                AtPointer::DeltaMarker => {
                    pointer::read_delta_against_base(
                        &mut state.results.session,
                        analysis,
                        selector,
                    );
                }
                _ => {}
            }
        }
        AtPointer::Note => {
            let Some(draft) = with_readout(state, &tokens, true, |session, source| {
                pointer::note_draft(session, source)
            }) else {
                refuse_at_pointer(state, "There is no waveform strip to write the note on.");
                return;
            };
            if state.results.session.pane_for(draft.analysis).is_none() {
                refuse_at_pointer(
                    state,
                    "No view keeps this strip, so the note was not added.",
                );
                return;
            }
            state.results.session.note_draft = Some(draft);
        }
        AtPointer::Properties => match with_readout(state, &tokens, true, |session, source| {
            pointer::nearest_marker(session, source)
        }) {
            Some(selector) => super::marker_dialog::open(state, selector),
            None => refuse_at_pointer(state, "There is no marker on this strip."),
        },
    }
}
