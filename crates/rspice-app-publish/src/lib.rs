//! Turns the open project into a published page.
//!
//! The page itself, its format and the program that shows it are
//! `rspice-publication` and `rspice-viewer`. This crate reads the project the
//! way the application's own windows read it and writes that format: the
//! sheets as the canvas and the printer draw them, each result as its result
//! window shows it, the texts the circuit is made of, and a project file with
//! only what the author ticked.

#![deny(clippy::print_stdout, clippy::print_stderr)]

mod circuit;
mod drawing;

/// Why no page was made.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BuildError {
    #[error("The sheet {name} could not be drawn: {reason}")]
    Sheet { name: String, reason: String },
}
