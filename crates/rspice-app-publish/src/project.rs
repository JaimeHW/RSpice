//! The project file on the page: a copy that holds what is ticked.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};

use rspice_design::deck::DeckSource;
use rspice_formats::project_results::writing_samples;
use rspice_project::publication::PageChoices;
use rspice_project::{ProjectFile, ProjectModelLibrary};
use rspice_publication::format::BasedOn;

use crate::BuildError;
use crate::contents::Contents;
use crate::results::Progress;
use crate::texts::Origin;

/// More than this does not pack into one file of a page, so it is not worth
/// writing to its end.
const LONGEST: usize = 1 << 30;

type Written = (Vec<u8>, Vec<(String, String)>);

pub(crate) struct Reduced {
    pub bytes: Vec<u8>,
    /// How much of `bytes` is results.
    pub results: usize,
    /// The runs that are not in the file because they would not open again,
    /// by name, and why.
    pub refused: Vec<(String, String)>,
}

/// Writes the reduced project. `address` is where the page will be, when it
/// is known: a copy that someone downloads says what it is based on.
pub(crate) fn write(
    contents: &Contents,
    choices: &PageChoices,
    address: Option<&str>,
    progress: &Progress,
) -> Result<Reduced, BuildError> {
    let mut file = contents.file.clone();
    let failed = |error: String| BuildError::Project(error);
    leave_out_texts(contents, choices, &mut file).map_err(failed)?;
    let runs = &contents.model.simulation.retained.runs;
    let kept: HashSet<_> = contents
        .ticked_results(choices)
        .flat_map(|result| {
            let run = &runs[result.run];
            let members = result.members.iter();
            members.map(|member| (run.dataset_id, run.analyses[*member].id))
        })
        .collect();
    file.keep_results(|run, analysis| {
        run.dataset_id
            .is_some_and(|dataset| kept.contains(&(dataset, analysis.id)))
    })
    .map_err(failed)?;
    progress.check()?;
    file.leave_this_computer()
        .map_err(|error| failed(error.to_string()))?;
    file.workspace.publication.based_on = Some(BasedOn {
        title: choices.title.trim().to_owned(),
        author: choices.author.trim().to_owned(),
        slug: address.unwrap_or_default().to_owned(),
    });
    let (bytes, refused) = text_of(&file, progress)?;
    file.simulation_results = Default::default();
    file.workspace.visualization_documents.clear();
    let results = bytes
        .len()
        .saturating_sub(text_of(&file, progress)?.0.len());
    Ok(Reduced {
        bytes,
        results,
        refused,
    })
}

/// Takes the files that are not ticked out of the project, and puts the ones
/// that are ticked and stand beside it into it.
fn leave_out_texts(
    contents: &Contents,
    choices: &PageChoices,
    file: &mut ProjectFile,
) -> Result<(), String> {
    let mut manager = contents.model.model_library_manager.clone();
    let mut decks = contents.texts.decks.clone();
    let mut copied = HashMap::new();
    for text in &contents.texts.list {
        let ticked = text.refused.is_none() && choices.ticked.contains(&text.id);
        match &text.origin {
            Origin::Netlist => {}
            Origin::Source(id) => {
                if !ticked {
                    file.workspace.project_sources.remove_bundle(*id);
                }
            }
            Origin::Deck(id) => {
                if !ticked {
                    decks.retain(|deck| deck.id != *id);
                }
            }
            Origin::DeckFile { deck, path } => {
                if !ticked
                    && let Some(DeckSource::Stored(stored)) = (decks.iter_mut())
                        .find(|held| held.id == *deck)
                        .map(|deck| &mut deck.source)
                {
                    stored.files.retain(|held| held.path != *path);
                }
            }
            Origin::Library { name, .. } => {
                if !ticked {
                    file.leave_out_model_file(name);
                } else if manager
                    .get_library(name)
                    .is_some_and(|library| !library.source_authority.uses_retained_bytes())
                {
                    manager.copy_library_into_project(name)?;
                    if let Some(copy) = manager.get_library(name) {
                        copied.insert(name.clone(), ProjectModelLibrary::from(copy));
                    }
                }
            }
            Origin::Network { stored } => {
                if ticked {
                    let bytes = contents.model.touchstone_bytes(stored)?.into_owned();
                    let name = manager.load_library_bundle_from_root(
                        &text.name,
                        &text.name,
                        vec![(text.name.clone(), bytes)],
                        None,
                    )?;
                    let models = file.execution_context.iter_mut();
                    for context in models {
                        if let Some(added) = manager.get_library(&name) {
                            context.model_libraries.push(added.into());
                        }
                    }
                }
            }
        }
    }
    file.workspace.decks = decks;
    let models = file.execution_context.iter_mut();
    for library in models.flat_map(|context| &mut context.model_libraries) {
        if let Some(copy) = copied.remove(&library.name) {
            *library = copy;
        }
    }
    Ok(())
}

/// The file, and the runs that are not in it.
fn text_of(file: &ProjectFile, progress: &Progress) -> Result<Written, BuildError> {
    let failed = |reason: String| BuildError::Project(reason);
    let savable = file.savable().map_err(|error| failed(error.to_string()))?;
    let mut text = Text {
        bytes: Vec::new(),
        progress,
    };
    let written = writing_samples(|| savable.write_to(&mut text));
    progress.check()?;
    if text.bytes.len() > LONGEST {
        return Err(BuildError::ProjectTooLarge {
            bytes: text.bytes.len() as u64,
            largest: None,
        });
    }
    written.map_err(|error| failed(error.to_string()))?;
    let refused = savable.refused_runs.iter();
    let refused = refused.map(|run| (run.label.clone(), run.reason.clone()));
    Ok((text.bytes, refused.collect()))
}

/// Collects the file until it is too long or no longer wanted.
struct Text<'a> {
    bytes: Vec<u8>,
    progress: &'a Progress,
}

impl Write for Text<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(bytes);
        if self.progress.is_cancelled() || self.bytes.len() > LONGEST {
            return Err(io::Error::other("the file is not finished"));
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
