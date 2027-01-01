//! Add a pane to the open result document.

use egui::Context;
use rspice_results::result_presentation::ResultViewer;
use rspice_ui_kit::widgets::{CommandForm, DialogChoice};
use rspice_vocabulary::product::DatasetId;

use super::{labels_and_selection, signal_ticks};

/// The source, sheet and signals of the pane being added. The pane goes after
/// the selected pane, in the page's own layout.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AddPaneDraft {
    pub dataset: Option<DatasetId>,
    pub analysis: Option<u64>,
    pub viewer: Option<ResultViewer>,
    /// The signals the pane plots, by name.
    pub signals: Vec<String>,
    /// The run and analysis `signals` was ticked for. Another choice starts
    /// on the signals that one plots.
    pub ticked_for: Option<(DatasetId, u64)>,
}

/// What the form offers, resolved by the host against the retained datasets.
pub struct AddPaneChoices<'a> {
    /// The document and the selected pane in it, which the new one follows.
    pub anchor: String,
    /// Finished runs, named as the data browser names them.
    pub datasets: Vec<(DatasetId, String)>,
    pub analyses: Vec<(u64, String)>,
    pub viewers: Vec<(ResultViewer, String)>,
    /// The chosen analysis's signals, when the chosen sheet plots signals.
    pub signals: Vec<&'a str>,
    /// Why Add is refused, when it is.
    pub refusal: Option<String>,
}

pub fn show(ctx: &Context, draft: &mut AddPaneDraft, choices: &AddPaneChoices<'_>) -> DialogChoice {
    let refusal = choices.refusal.as_deref();
    let mut ticked = std::mem::take(&mut draft.signals);
    let form = CommandForm::new("Add pane", "Add")
        .describe("Add a result pane to this document after the selected pane.")
        .primary_enabled(refusal.is_none())
        .status(refusal.map_or(Ok(None), Err));
    let rows = |rows: &mut rspice_ui_kit::widgets::FormRows<'_>| {
        rows.value("After", &choices.anchor);
        let (labels, current) = labels_and_selection(&choices.datasets, draft.dataset);
        if let Some(index) = rows.select("Run", "rspice.add-pane.dataset", &current, &labels) {
            draft.dataset = Some(choices.datasets[index].0);
            draft.analysis = None;
        }
        let (labels, current) = labels_and_selection(&choices.analyses, draft.analysis);
        if let Some(index) = rows.select("Analysis", "rspice.add-pane.analysis", &current, &labels)
        {
            draft.analysis = Some(choices.analyses[index].0);
        }
        let (labels, current) = labels_and_selection(&choices.viewers, draft.viewer);
        if let Some(index) = rows.select("Sheet", "rspice.add-pane.viewer", &current, &labels) {
            draft.viewer = Some(choices.viewers[index].0);
        }
        None
    };
    let choice = if choices.signals.is_empty() {
        form.show(ctx, rows)
    } else {
        form.show_over(ctx, rows, |ui| {
            signal_ticks(
                ui,
                "rspice.add-pane.signals",
                &choices.signals,
                &[],
                &mut ticked,
            );
        })
    };
    draft.signals = ticked;
    choice
}
