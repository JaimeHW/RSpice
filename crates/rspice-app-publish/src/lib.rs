//! Turns the open project into a published page.
//!
//! The page itself, its format and the program that shows it are
//! `rspice-publication`. This crate reads the project the
//! way the application's own windows read it and writes that format: the
//! sheets as the canvas and the printer draw them, each result as its result
//! window shows it, the texts the circuit is made of, and a project file with
//! only what the author ticked.

#![deny(clippy::print_stdout, clippy::print_stderr)]

use std::collections::BTreeMap;

mod badges;
mod build;
mod card;
mod circuit;
mod contents;
mod drawing;
mod here;
mod made;
mod netlist;
mod outline;
mod picture;
pub mod preview;
mod project;
mod results;
mod texts;

pub use build::Built;
pub use build::megabytes;
use build::{FILE_LIMIT, PAGE_LIMIT};
pub use contents::{Capture, Contents, Reads};
pub use outline::{Entry, EntryKind, EntryPart, EntryState, Outline, part_id};
pub use project::LONGEST as LONGEST_PROJECT;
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
    #[error("The results could not be read. Run the circuit again.")]
    Samples(String),
    /// The page is larger than a page can be. `each` has the bytes of every
    /// entry of the list, by its id.
    #[error(
        "This page would be {}. The most a page can hold is {}.{}",
        megabytes(*bytes),
        megabytes(PAGE_LIMIT),
        most_of_it(largest)
    )]
    TooLarge {
        bytes: u64,
        largest: Option<Largest>,
        each: BTreeMap<String, u64>,
    },
    #[error(
        "The project file would be larger than {}, which is the most it can be.{}",
        megabytes(FILE_LIMIT),
        largest.as_ref().map_or_else(String::new, |largest| {
            format!(" {} is the largest result in it.", largest.name)
        })
    )]
    ProjectTooLarge { largest: Option<Largest> },
    /// The project file of the page could not be written.
    #[error("The project file of the page could not be written: {0}")]
    Project(String),
    #[error(transparent)]
    Page(#[from] rspice_publication::check::PageError),
    #[error("Publishing was stopped.")]
    Cancelled,
}

/// The result that takes the most of a page.
#[derive(Debug, Clone, PartialEq)]
pub struct Largest {
    pub id: String,
    pub name: String,
    pub bytes: u64,
}

/// " Component spread is 290 MB of it."
fn most_of_it(largest: &Option<Largest>) -> String {
    largest.as_ref().map_or_else(String::new, |largest| {
        format!(" {} is {} of it.", largest.name, megabytes(largest.bytes))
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
