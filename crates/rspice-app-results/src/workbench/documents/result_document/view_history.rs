//! Zoom previous and Zoom next on the waveform sheets.
//!
//! A waveform sheet keeps the views it showed, so View ▸ Zoom previous steps
//! it back through them the way it steps a drawing back, and View ▸ Zoom
//! next steps forward again through the views it stepped back from, until
//! the reader changes the view. One view is
//! everything a wheel, a zoom box, a pan, an axis drag, the zoom keys or a fit
//! move: every strip's shared X window and every unit pane's Y window. The
//! quick view keeps those windows in the session. A project result document
//! keeps the windows of each pane's first unit pane in its own axes and the
//! rest in the session, so its view is read from both and put back into both.
//!
//! The history is what the reader looked at, not what the project holds: it
//! is never saved, and Undo does not step through it.

use std::collections::HashMap;

use egui::Ui;
use rspice_results::result_presentation::AnalysisPresentationSource;
use rspice_results::visualization_document::{AxisId, AxisRange, DocumentEdit};
use rspice_results_ui::session::ResultViewerState;
use rspice_schematic_editor::view::navigation::ViewHistory;
use rspice_vocabulary::product::ResultDocumentId;

use super::{
    AxisExtent, PlotPresentationKey, PlotView, ResultViewer, ResultsParts, ResultsReads,
    zoom_gesture_available,
};

/// The waveform sheet a history belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum WaveSheet {
    /// The quick view of the retained runs.
    QuickView,
    /// One project result document.
    Document(ResultDocumentId),
}

/// One pinned window in the session's waveform store: the plot and unit pane
/// it belongs to, then its X and Y intervals.
type PaneWindow = (
    (PlotPresentationKey, usize),
    Option<AxisExtent>,
    Option<AxisExtent>,
);

/// What one waveform sheet showed.
#[derive(Debug, Clone, Default)]
struct SheetView {
    /// The windows the session keeps for the sheet, in no particular order.
    windows: Vec<PaneWindow>,
    /// A result document's own axis ranges, in document order.
    axes: Vec<(AxisId, Option<AxisRange>)>,
}

impl PartialEq for SheetView {
    /// The same windows, in whatever order the session's map lists them.
    fn eq(&self, other: &Self) -> bool {
        self.axes == other.axes
            && self.windows.len() == other.windows.len()
            && self
                .windows
                .iter()
                .all(|window| other.windows.contains(window))
    }
}

/// Each waveform sheet's history, and the sheet the workspace last drew.
#[derive(Debug, Clone, Default)]
pub(super) struct WaveViewHistories {
    sheets: HashMap<WaveSheet, ViewHistory<SheetView>>,
    /// The views Zoom previous stepped back from, the latest last: what Zoom
    /// next goes forward to.
    later: HashMap<WaveSheet, Vec<SheetView>>,
    /// The view each sheet ended its last frame on, so a change of the
    /// reader's own drops the views ahead of it.
    shown: HashMap<WaveSheet, SheetView>,
    front: Option<WaveSheet>,
}

/// Note the view `sheet` ends the frame on. The workspace calls it once it
/// has drawn, so a wheel, a box, a key, Fit and a menu zoom are all caught
/// here.
pub(super) fn observe(ui: &Ui, state: &mut ResultsParts<'_>, sheet: WaveSheet) {
    let Some(view) = sheet_view(state.results_reads(), sheet) else {
        return;
    };
    let time = ui.input(|input| input.time);
    let histories = &mut state.results.view_histories;
    histories.front = Some(sheet);
    if histories.shown.get(&sheet) != Some(&view) {
        // The reader moved the view: there is no going forward past it.
        histories.later.remove(&sheet);
        histories.shown.insert(sheet, view.clone());
    }
    histories
        .sheets
        .entry(sheet)
        .or_default()
        .observe(view, time);
}

/// Name the quick view's strips in every view it keeps by the analyses that
/// took the place of theirs, as `moved` lists them.
pub(super) fn follow_analyses(
    histories: &mut WaveViewHistories,
    moved: &HashMap<AnalysisPresentationSource, AnalysisPresentationSource>,
) {
    let sheet = WaveSheet::QuickView;
    let views = histories
        .sheets
        .get_mut(&sheet)
        .into_iter()
        .flat_map(ViewHistory::views_mut)
        .chain(histories.later.get_mut(&sheet).into_iter().flatten())
        .chain(histories.shown.get_mut(&sheet));
    for ((plot, _), _, _) in views.flat_map(|view| &mut view.windows) {
        if let PlotPresentationKey::Analysis(source) = plot
            && let Some(now) = moved.get(source)
        {
            *source = *now;
        }
    }
}

/// Whether the waveform sheet in front has an earlier view to go back to.
pub(crate) fn zoom_previous_available(state: ResultsReads<'_>) -> bool {
    let histories = &state.results.view_histories;
    zoom_gesture_available(state)
        && histories
            .front
            .and_then(|sheet| histories.sheets.get(&sheet))
            .is_some_and(ViewHistory::can_step_back)
}

/// Show the view the waveform sheet in front showed before this one.
pub(crate) fn zoom_previous(state: &mut ResultsParts<'_>) {
    let Some(sheet) = state.results.view_histories.front else {
        return;
    };
    let now = sheet_view(state.results_reads(), sheet);
    let histories = &mut state.results.view_histories;
    let Some(view) = histories
        .sheets
        .get_mut(&sheet)
        .and_then(ViewHistory::step_back)
    else {
        return;
    };
    if let Some(now) = now {
        histories.later.entry(sheet).or_default().push(now);
    }
    histories.shown.insert(sheet, view.clone());
    restore(state, sheet, &view);
}

/// Whether Zoom previous stepped the waveform sheet in front back from a
/// view it can go forward to again.
pub(crate) fn zoom_next_available(state: ResultsReads<'_>) -> bool {
    let histories = &state.results.view_histories;
    zoom_gesture_available(state)
        && histories
            .front
            .and_then(|sheet| histories.later.get(&sheet))
            .is_some_and(|later| !later.is_empty())
}

/// Show the view Zoom previous last stepped the waveform sheet in front back
/// from; the view it leaves is the one Zoom previous goes back to next.
pub(crate) fn zoom_next(state: &mut ResultsParts<'_>) {
    let histories = &mut state.results.view_histories;
    let Some(sheet) = histories.front else {
        return;
    };
    let Some(view) = histories.later.get_mut(&sheet).and_then(Vec::pop) else {
        return;
    };
    // Noted as a gesture of its own, so the view it leaves is kept.
    histories
        .sheets
        .entry(sheet)
        .or_default()
        .observe(view.clone(), f64::NEG_INFINITY);
    histories.shown.insert(sheet, view.clone());
    restore(state, sheet, &view);
}

/// What `sheet` shows now; `None` for a document the project no longer has.
fn sheet_view(state: ResultsReads<'_>, sheet: WaveSheet) -> Option<SheetView> {
    let axes = match sheet {
        WaveSheet::QuickView => Vec::new(),
        WaveSheet::Document(document_id) => state
            .model
            .workspace
            .content
            .visualization_document(document_id)?
            .axes()
            .iter()
            .map(|axis| (axis.id, axis.range))
            .collect(),
    };
    let windows = state
        .results
        .session
        .views
        .iter()
        .filter_map(|(&(viewer, plot, ordinal), view)| {
            (viewer == ResultViewer::Waves
                && kept_in_session(sheet, plot, ordinal)
                && view.is_zoomed())
            .then_some(((plot, ordinal), view.x, view.y))
        })
        .collect();
    Some(SheetView { windows, axes })
}

/// Whether the session keeps `sheet`'s window of unit pane `ordinal` of
/// `plot`. A document pane's first unit pane keeps its windows in the
/// document's axes, which the session only mirrors while the pane draws.
fn kept_in_session(sheet: WaveSheet, plot: PlotPresentationKey, ordinal: usize) -> bool {
    match (sheet, plot) {
        (WaveSheet::QuickView, PlotPresentationKey::Analysis(_)) => true,
        (WaveSheet::Document(document_id), PlotPresentationKey::Document(document, _)) => {
            document == document_id && ordinal != ResultViewerState::RETAINED_PANE_ORDINAL
        }
        _ => false,
    }
}

/// Put `view` back on `sheet`: the session's windows at once, and a
/// document's axis ranges through one transaction, which its panes project
/// from the next frame.
fn restore(state: &mut ResultsParts<'_>, sheet: WaveSheet, view: &SheetView) {
    let views = &mut state.results.session.views;
    views.retain(|&(viewer, plot, ordinal), _| {
        viewer != ResultViewer::Waves || !kept_in_session(sheet, plot, ordinal)
    });
    views.extend(
        view.windows.iter().map(|&((plot, ordinal), x, y)| {
            ((ResultViewer::Waves, plot, ordinal), PlotView { x, y })
        }),
    );
    let WaveSheet::Document(document_id) = sheet else {
        return;
    };
    let Some(document) = state
        .model
        .workspace
        .content
        .visualization_document(document_id)
    else {
        return;
    };
    let edits = view
        .axes
        .iter()
        .filter(|&&(axis_id, range)| {
            document
                .axes()
                .iter()
                .any(|axis| axis.id == axis_id && axis.range != range)
        })
        .map(|&(axis_id, range)| DocumentEdit::SetAxisRange { axis_id, range })
        .collect::<Vec<_>>();
    if edits.is_empty() {
        return;
    }
    let revision = document.revision();
    if let Err(error) = super::view_edits::apply(state, document_id, revision, edits) {
        state.report_failure_with_cause(
            "Earlier view not shown",
            "Results could not go back to the earlier view, so the view is as it was.",
            &error.to_string(),
        );
    }
}
