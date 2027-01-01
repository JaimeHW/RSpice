//! The project file on the page: a copy that holds what the page shows.

use std::collections::HashMap;

use rspice_design::deck::DeckSource;
use rspice_formats::project_results::{
    KeptResult, PersistedField, ProjectSimulationRun, TextWithSamples, seal_project_result_digests,
};
use rspice_project::publication::PageChoices;
use rspice_project::{ProjectFile, ProjectModelLibrary};
use rspice_publication::format::BasedOn;
use rspice_results::analysis_payload::AnalysisResultPayload;
use rspice_results::events::points::{EventPoint, EventPoints};

use crate::BuildError;
use crate::contents::Contents;
use crate::results::Progress;
use crate::results::shown::Reads;
use crate::texts::Origin;

/// The longest project file that RSpice opens from a page, in bytes before
/// it is packed.
pub const LONGEST: u64 = 1 << 30;

pub(crate) struct Reduced {
    pub text: TextWithSamples,
    /// The runs that are not in the file because they would not open again,
    /// by name, and why.
    pub refused: Vec<(String, String)>,
}

/// Writes the reduced project, with what the page `reads` of the results.
/// `address` is where the page will be, when it is known: a copy that someone
/// downloads says what it is based on.
pub(crate) async fn write(
    contents: &Contents,
    choices: &PageChoices,
    reads: &Reads,
    address: Option<&str>,
    progress: &Progress,
) -> Result<Reduced, BuildError> {
    let mut file = contents.file.clone();
    let failed = |error: String| BuildError::Project(error);
    leave_out_texts(contents, choices, &mut file).map_err(failed)?;
    for run in file.simulation_results.runs.iter_mut() {
        bring_in_events(run, reads, progress).await?;
    }
    file.keep_results(
        |run, analysis| reads.of(run.dataset_id?, analysis.id),
        reads.panes(),
    )
    .map_err(failed)?;
    file.leave_this_computer()
        .map_err(|error| failed(error.to_string()))?;
    file.workspace.publication.based_on = Some(BasedOn {
        title: choices.title.trim().to_owned(),
        author: choices.author.trim().to_owned(),
        slug: address.unwrap_or_default().to_owned(),
    });
    let savable = file.savable().map_err(|error| failed(error.to_string()))?;
    let text = TextWithSamples::of(|text| savable.write_to(text))
        .map_err(|error| failed(error.to_string()))?;
    let refused = savable.refused_runs.iter();
    let refused = refused.map(|run| (run.label.clone(), run.reason.clone()));
    Ok(Reduced {
        text,
        refused: refused.collect(),
    })
}

/// Puts the events of `run` that the page reads into the project. It names the
/// file on this computer that has them, which nobody else gets.
async fn bring_in_events(
    run: &mut ProjectSimulationRun,
    reads: &Reads,
    progress: &Progress,
) -> Result<(), BuildError> {
    let Some(dataset) = run.dataset_id else {
        return Ok(());
    };
    let mut is_changed = false;
    for analysis in &mut run.analyses {
        let Some(kept) = reads.of(dataset, analysis.id) else {
            continue;
        };
        let is_kept = |name: String| match &kept {
            KeptResult::Whole => true,
            KeptResult::Signals(signals) => signals.holds(&name),
        };
        if let PersistedField::Value(AnalysisResultPayload::TransientEvents {
            digital_traces,
            real_traces,
            ..
        }) = &mut analysis.result_payload
        {
            for trace in digital_traces {
                if is_kept(format!("D({})", trace.node_name)) {
                    is_changed |= bring_in(&mut trace.points, progress).await?;
                }
            }
            for trace in real_traces {
                if is_kept(format!("E({})", trace.node_name)) {
                    is_changed |= bring_in(&mut trace.points, progress).await?;
                }
            }
        }
    }
    if is_changed {
        seal_project_result_digests(run).map_err(BuildError::Project)?;
    }
    Ok(())
}

/// Whether `points` were somewhere else.
async fn bring_in<P: EventPoint>(
    points: &mut EventPoints<P>,
    progress: &Progress,
) -> Result<bool, BuildError> {
    if !points.is_stored() {
        return Ok(false);
    }
    let all = || {
        let all = points.around(f64::NEG_INFINITY, f64::INFINITY, |_, _| false);
        all.map_err(|failure| failure.cause)
    };
    *points = progress.read(all).await?.into();
    Ok(true)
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
