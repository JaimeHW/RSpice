//! Retained-source controls and application transactions for Results bars.

use super::{
    ResultViewer, ResultsParts, ResultsReads, Ui, ViewGesture, eye, instrument,
    sheet_domain_controls, sheet_purpose, sheet_view_gesture, sheet_zooms_plot, table,
};
use crate::workbench::framework::requests::{ExportCsv, ExportFigure};
use rspice_results_ui::chrome::{
    ExportRequests,
    bars::{self, SheetBarHost},
};

/// The sheet's one bar, carrying the document's actions when its docbar
/// folded into it; returns what they asked for.
pub(super) fn show(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    folded: Option<bars::FoldedDocumentBar<'_>>,
) -> bars::DocumentBarActions {
    bars::show(ui, &mut Host(state, ui.ctx().clone()), folded)
}

/// Carry out what a result document's export control asked for. Copying
/// the values is done here, onto `ctx`'s clipboard; the dataset export
/// needs the application's IO, and the figure goes through the hardcopy
/// workflow, so those two are raised.
pub(super) fn raise_exports(
    ctx: &egui::Context,
    state: &mut ResultsParts<'_>,
    requests: ExportRequests,
) {
    if requests.copy {
        match crate::workbench::menu_bar::waveform_export::active_sheet_values(
            state.results_reads(),
        ) {
            Ok(values) => ctx.copy_text(values),
            Err(reason) => state.report_failure("Values not copied", reason),
        }
    }
    if requests.csv {
        state.workbench.outbox.push(ExportCsv);
    }
    if requests.figure {
        state.workbench.outbox.push(ExportFigure);
    }
}

/// Why the sheet shown has no values to copy, known before Copy values is
/// pressed: no result view is displayed.
pub(super) fn copy_refusal(state: ResultsReads<'_>) -> Option<String> {
    super::view_context::resolve_displayed_result_view(state).err()
}

struct Host<'a, 'p>(&'a mut ResultsParts<'p>, egui::Context);
impl SheetBarHost for Host<'_, '_> {
    fn viewer(&self) -> ResultViewer {
        self.0.results.session.viewer
    }
    fn export(&mut self, requests: ExportRequests) {
        raise_exports(&self.1, self.0, requests);
    }
    fn copy_refusal(&self) -> Option<String> {
        copy_refusal(self.0.results_reads())
    }
    fn operating_point_filter(&mut self) -> &mut String {
        &mut self.0.results.session.op_filter
    }
    fn instrument(&mut self, ui: &mut Ui) {
        instrument::show(ui, self.0);
    }
    fn eye_actions(&mut self, ui: &mut Ui) {
        eye::inline_actions(ui, self.0);
    }
    fn table_actions(&mut self, ui: &mut Ui) {
        table::inline_actions(ui, self.0);
    }
    fn table_choice(&mut self, ui: &mut Ui) -> bool {
        table::choice(ui, self.0)
    }
    fn domain_controls(&mut self, ui: &mut Ui) -> bool {
        sheet_domain_controls(ui, self.0)
    }
    fn purpose(&self) -> String {
        sheet_purpose(self.0.results_reads())
    }
    fn zooms_plot(&self) -> bool {
        sheet_zooms_plot(self.0.results_reads())
    }
    /// At once, not queued for the well: over a saved document, the bar's
    /// change to the active pane's view is the document's before any pane
    /// draws.
    fn view_gesture(&mut self, gesture: ViewGesture) {
        sheet_view_gesture(self.0, gesture);
    }
}
