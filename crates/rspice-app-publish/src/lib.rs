//! Turns the open project into a published page.
//!
//! The page itself, its format and the program that shows it are
//! `rspice-publication`. This crate reads the project the
//! way the application's own windows read it and writes that format: the
//! sheets as the canvas and the printer draw them, each result as its result
//! window shows it, the texts the circuit is made of, and a project file with
//! only what the author ticked.

#![deny(clippy::print_stdout, clippy::print_stderr)]

mod badges;
mod build;
mod card;
mod circuit;
mod contents;
mod drawing;
mod made;
mod netlist;
mod outline;
mod project;
mod results;
mod texts;

pub use build::Built;
use build::{FILE_LIMIT, PAGE_LIMIT, megabytes};
pub use contents::{Capture, Contents, Reads};
pub use outline::{Entry, EntryKind, EntryPart, EntryState, Outline, part_id};
pub use results::Progress;
/// What the author chose for the page.
pub use rspice_project::publication::PageChoices as Choices;
pub use rspice_project::publication::{OpensWith, ResultNote};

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
    /// The page is larger than a page can be. `largest` is the result that
    /// takes the most of it.
    #[error(
        "This page would be {}. The most a page can hold is {}.{}",
        megabytes(*bytes),
        megabytes(PAGE_LIMIT),
        most_of_it(largest)
    )]
    TooLarge {
        bytes: u64,
        largest: Option<(String, u64)>,
    },
    #[error(
        "The project file on this page would be {}. The most it can be is {}.{}",
        megabytes(*bytes),
        megabytes(FILE_LIMIT),
        most_of_it(largest)
    )]
    ProjectTooLarge {
        bytes: u64,
        largest: Option<(String, u64)>,
    },
    /// The project file of the page could not be written.
    #[error("The project file of the page could not be written: {0}")]
    Project(String),
    #[error(transparent)]
    Page(#[from] rspice_publication::check::PageError),
    #[error("Publishing was stopped.")]
    Cancelled,
}

/// " Component spread is 290 MB of it."
fn most_of_it(largest: &Option<(String, u64)>) -> String {
    largest.as_ref().map_or_else(String::new, |(name, bytes)| {
        format!(" {name} is {} of it.", megabytes(*bytes))
    })
}

/// "a, b and c".
pub(crate) fn joined(words: &[String]) -> String {
    match words {
        [] => String::new(),
        [only] => only.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// The paragraphs of a note: an empty line starts one.
pub(crate) fn paragraphs(note: &str) -> Vec<String> {
    let mut paragraphs = vec![String::new()];
    for line in note.lines() {
        if line.trim().is_empty() {
            paragraphs.push(String::new());
            continue;
        }
        for word in line.split_whitespace() {
            let last = paragraphs.last_mut().expect("there is one from the start");
            let is_full = last.chars().count() + word.chars().count()
                >= rspice_publication::check::MAX_PARAGRAPH;
            match last.is_empty() {
                true => last.push_str(word),
                false if is_full => paragraphs.push(word.to_owned()),
                false => {
                    last.push(' ');
                    last.push_str(word);
                }
            }
        }
    }
    paragraphs.retain(|paragraph| !paragraph.is_empty());
    paragraphs
}

impl BuildError {
    pub(crate) fn nothing(reason: impl Into<String>) -> Self {
        Self::Nothing(reason.into())
    }
}
