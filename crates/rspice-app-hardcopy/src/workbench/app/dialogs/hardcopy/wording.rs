//! What Print and Export say when they stop, and the heading over it.

use super::HardcopyWorkflow;

pub(crate) const CANCELLED: &str = "The print or export was cancelled.";
pub(crate) const STILL_RUNNING: &str = "Another print or export is still running.";
pub(crate) const CHANGED_MEANWHILE: &str = "The document or a setting changed while the pages were prepared. Check the preview and try again.";

/// A fault of RSpice's own that ended a print or an export. Nothing the reader
/// set causes it, so it is called one, with the detail a report of it needs.
pub(crate) fn own_error(detail: &str) -> String {
    format!("The print or export stopped because of an error in RSpice: {detail}.")
}

/// Such a fault before anything was printed or exported, or where the heading
/// alone says what it ended.
pub(crate) fn fault(detail: &str) -> String {
    format!("An error in RSpice: {detail}.")
}

/// A count of pages in words, "1 page" or "3 pages".
pub(crate) fn pages(count: usize) -> String {
    format!("{count} page{}", if count == 1 { "" } else { "s" })
}

/// What the dialog stopped at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoppedAt {
    Settings,
    Document,
    Preview,
    Printer,
    Output,
}

/// Why the dialog cannot go on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogError {
    at: StoppedAt,
    reason: String,
}

impl DialogError {
    fn at(at: StoppedAt, reason: impl Into<String>) -> Self {
        Self {
            at,
            reason: reason.into(),
        }
    }

    /// Something the reader can set stands in the way.
    pub fn settings(reason: impl Into<String>) -> Self {
        Self::at(StoppedAt::Settings, reason)
    }

    /// The document could not be read as it is to be printed.
    pub fn document(reason: impl Into<String>) -> Self {
        Self::at(StoppedAt::Document, reason)
    }

    /// The settings are sound and the pages could not be shown.
    pub fn preview(reason: impl Into<String>) -> Self {
        Self::at(StoppedAt::Preview, reason)
    }

    /// No printer is there to print on, or the chosen one does not answer.
    pub fn printer(reason: impl Into<String>) -> Self {
        Self::at(StoppedAt::Printer, reason)
    }

    /// The print or export was started and did not come to its end.
    pub fn output(reason: impl Into<String>) -> Self {
        Self::at(StoppedAt::Output, reason)
    }

    /// The heading over the reason. A print can go to a file, and what fails
    /// then is the file.
    pub(crate) const fn heading(&self, workflow: HardcopyWorkflow, to_file: bool) -> &'static str {
        match (self.at, workflow) {
            (StoppedAt::Settings, HardcopyWorkflow::Print) => "Cannot print with these settings",
            (StoppedAt::Settings, HardcopyWorkflow::Export) => "Cannot export with these settings",
            (StoppedAt::Document, _) => "The document could not be read",
            (StoppedAt::Preview, _) => "The preview could not be drawn",
            (StoppedAt::Printer, _) => "The printer cannot be used",
            (StoppedAt::Output, _) if to_file => "The file was not saved",
            (StoppedAt::Output, _) => "The document was not printed",
        }
    }
}

impl std::ops::Deref for DialogError {
    type Target = str;

    fn deref(&self) -> &str {
        &self.reason
    }
}
