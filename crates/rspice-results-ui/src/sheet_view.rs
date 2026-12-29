//! A result as its sheet shows it, read without drawing it.
//!
//! What a sheet shows is settled in two places: the project's view of the
//! run, and what the reader set in the session. A reader that writes a
//! result out, rather than on the screen, asks for both already applied, so
//! it never works out a second time which traces show, in which colours and
//! on which axes.

use std::sync::Arc;

use rspice_results::result_presentation::ResultViewer;
use rspice_results::visualization_document::PaneId;
use rspice_vocabulary::product::{DatasetId, ResultDocumentId};

use crate::session::ResultViewerState;
use crate::waves::StripModel;
use crate::waves::pane::ResolvedExpr;

/// The view asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SheetRequest {
    /// The sheet `viewer` of an analysis, by its place in its run.
    Sheet {
        dataset: DatasetId,
        analysis: usize,
        viewer: ResultViewer,
    },
    /// A pane of a result document the author saved.
    Pane {
        document: ResultDocumentId,
        pane: PaneId,
    },
}

/// One analysis on one sheet.
#[derive(Clone)]
pub struct SheetView {
    pub viewer: ResultViewer,
    pub dataset: DatasetId,
    /// The analysis' place in its run.
    pub analysis: usize,
    /// The view applied: axes, markers, cursors and each sheet's settings.
    pub session: Box<ResultViewerState>,
    /// The strips the shown run draws, on a sheet that draws strips.
    pub models: Arc<Vec<StripModel>>,
    /// The expressions the analysis' strip draws, evaluated.
    pub expressions: Vec<ResolvedExpr>,
}

impl SheetView {
    /// The strip of the analysis the sheet shows.
    pub fn model(&self) -> Option<&StripModel> {
        self.models
            .iter()
            .find(|model| model.analysis_index == self.analysis)
    }
}

/// Reads sheets of a project's results, away from the window that shows them.
pub trait SheetReader: Send {
    /// The sheet as its window would draw it, or why it would draw nothing.
    fn read(&mut self, request: SheetRequest) -> Result<SheetView, String>;
}
