//! The small forms the result viewer opens over a project result document.
//!
//! Each form is a [`rspice_ui_kit::widgets::CommandForm`]: a few labelled
//! rows, Cancel, and one primary action. The draft a form edits lives here, in
//! the host's runtime state. The choices a form offers and the transaction it
//! commits stay with the host, which resolves both against the retained
//! datasets every frame.

pub mod add_pane;
pub mod compare;
pub mod family;
pub mod measurement;
pub mod open;
pub mod properties;
pub mod rename;

/// The one result-document form open at a time.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum ResultDocumentDialog {
    AddPane(add_pane::AddPaneDraft),
    /// Compare datasets also opens over a quick view, where its outcome is
    /// shown and not kept.
    Compare(compare::CompareDraft),
    /// Add measurement also opens over a quick view, where it evaluates the
    /// expression and refuses to keep it.
    Measurement(measurement::MeasurementDraft),
    /// Family slicing keeps its policy with the selected pane over a
    /// document, and with the analysis for the session over a quick view.
    Family(family::FamilyDraft),
    /// Plot properties set the document's digits and phase over a document,
    /// and the reader's own over a quick view.
    Properties(properties::PropertiesDraft),
    /// Rename a saved result document.
    Rename(rename::RenameDraft),
    /// Bring a saved result document forward as a tab.
    Open(open::OpenDraft),
}

/// Signal rows the list shows before it scrolls by itself.
const SIGNAL_ROWS: f32 = 8.0;

/// The signals a new pane plots, ticked in a list under the form's rows:
/// `signals` in the run's order, `places` naming where each lands when there
/// is a choice of pane. `ticked` holds the ticked ones in the same order.
pub(crate) fn signal_ticks(
    ui: &mut egui::Ui,
    id: &'static str,
    signals: &[&str],
    places: &[Option<String>],
    ticked: &mut Vec<String>,
) {
    use rspice_ui_kit::widgets::table::{Cell, Column, DataTable, LineHeights};
    let plotted = |signal: &str| ticked.iter().any(|kept| kept == signal);
    let count = signals.iter().filter(|signal| plotted(signal)).count();
    rspice_ui_kit::widgets::band_header(
        ui,
        "Signals",
        Some(&format!("{count} of {}", signals.len())),
    );
    let columns = [Column::name("Signal", 120.0)];
    let row_h = LineHeights::list(&rspice_ui_kit::tokens::Tokens::get(ui.ctx())).row;
    let response = DataTable::new(id, &columns, signals.len())
        .list()
        .max_height(row_h * SIGNAL_ROWS)
        .show(ui, |row| {
            let cell = Cell::text(signals[row]).check(plotted(signals[row]));
            vec![match places.get(row).and_then(Option::as_deref) {
                Some(place) => cell.state(place, None),
                None => cell,
            }]
        });
    if let Some((row, on)) = response.checked {
        let signal = signals[row];
        ticked.retain(|kept| kept != signal);
        if on {
            ticked.push(signal.to_owned());
        }
        // The run's order, so the panes plot them as the run lists them.
        ticked.sort_by_key(|kept| signals.iter().position(|signal| signal == kept));
        // The panes the ticks land in follow on the next frame.
        ui.ctx().request_repaint();
    }
}

/// Option labels for a select row, and the label of the selected entry.
pub(crate) fn labels_and_selection<K: PartialEq + Copy>(
    entries: &[(K, String)],
    selected: Option<K>,
) -> (Vec<String>, String) {
    let labels = entries.iter().map(|(_, label)| label.clone()).collect();
    let current = selected
        .and_then(|key| entries.iter().find(|(candidate, _)| *candidate == key))
        .map_or_else(String::new, |(_, label)| label.clone());
    (labels, current)
}
