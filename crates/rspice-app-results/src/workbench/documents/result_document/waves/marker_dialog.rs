//! Host projection and transactional commit for marker-purpose editing.
use super::{MarkerSelector, cached_models};
use crate::ui::tokens::Tokens;
use crate::workbench::documents::result_document::ResultsParts;
use rspice_results_ui::waves::marker_dialog::{self, MarkerDialogResponse};

pub(in super::super) fn open(state: &mut ResultsParts<'_>, selector: MarkerSelector) {
    marker_dialog::open(&mut state.results.session, selector);
}

pub(in super::super) fn show(ctx: &egui::Context, state: &mut ResultsParts<'_>) {
    let Some(dialog) = marker_dialog::prepare(&mut state.results.session) else {
        return;
    };
    let presentation = state.results_reads().presentation_policy();
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        &Tokens::get(ctx),
    );
    // Why the draft shown was refused, while it is the draft refused.
    let failure = state
        .results
        .marker_failure
        .as_ref()
        .filter(|(refused, _)| state.results.session.marker_edit.as_ref() == Some(refused))
        .map(|(_, why)| why.clone());
    match marker_dialog::show(
        ctx,
        dialog,
        &models,
        presentation.readout(),
        quantity_policy,
        failure.as_deref(),
    ) {
        MarkerDialogResponse::Apply(draft) => {
            if let Err(error) =
                super::super::commit_marker_edit(state, draft.selector, &draft.note, draft.kind)
            {
                // The form stays open over the draft, saying why.
                state.results.marker_failure = Some((draft.clone(), error));
                state.results.session.marker_edit = Some(draft);
                return;
            }
            state.results.marker_failure = None;
            state.results.session.marker_edit = None;
        }
        MarkerDialogResponse::Cancel => {
            state.results.marker_failure = None;
            state.results.session.marker_edit = None;
        }
        MarkerDialogResponse::Editing(draft) => state.results.session.marker_edit = Some(draft),
    }
}
