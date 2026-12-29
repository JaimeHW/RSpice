//! Turns the open project into a published page.
//!
//! The page itself, its format and the program that shows it are
//! `rspice-publication` and `rspice-viewer`. This crate reads the project the
//! way the application's own windows read it and writes that format: the
//! sheets as the canvas and the printer draw them, each result as its result
//! window shows it, the texts the circuit is made of, and a project file with
//! only what the author ticked.

#![deny(clippy::print_stdout, clippy::print_stderr)]

mod badges;
mod circuit;
mod drawing;
mod results;

pub use results::Progress;

/// Why no page was made.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BuildError {
    #[error("The sheet {name} could not be drawn: {reason}")]
    Sheet { name: String, reason: String },
    /// There is nothing to show, and why.
    #[error("{0}")]
    Nothing(String),
    /// A curve could not be read from where it is kept.
    #[error("The samples of a curve could not be read: {0}")]
    Samples(String),
    #[error(transparent)]
    Page(#[from] rspice_publication::check::PageError),
    #[error("Publishing was stopped.")]
    Cancelled,
}

impl BuildError {
    pub(crate) fn nothing(reason: impl Into<String>) -> Self {
        Self::Nothing(reason.into())
    }
}
