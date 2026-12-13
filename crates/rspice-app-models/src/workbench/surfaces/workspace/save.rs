//! Saving the model being edited into the project's own models.
//!
//! A model written here, or a copy of a file's part, is written on its first
//! save into a model library of its own in the project, which a run reads
//! before the project's model files. A model the project already owns gets a
//! new revision in its library. Either way the save is one step of the
//! project's history, so Undo takes it back, and the project keeps it when it
//! is saved and opened again.
//!
//! The points read off the part's datasheet are saved with it. Those of a
//! part in a file the project only reads are kept in the project, with its
//! record of the file: the file is never written. What was typed for a point
//! and is none is saved nowhere, and the save says so.

use std::path::Path;

use rspice_model_library::{DatasheetCurve, ProjectModelCommit};
use sha2::{Digest as _, Sha256};

use crate::product::ContentDigest;
use crate::state::model_library::{
    DeviceModel, ModelLibrary, ModelLibraryManager, ModelSourceAuthority, ProjectModelDefinition,
    ProjectModelRevisionDefinition,
};
use crate::workbench::app_state::{Model, PlatformState};

use super::ModelsWorkspace;
use super::editor::ModelEdit;

/// Save the model being edited. Returns what the status line says of it.
pub fn save_edit(
    workspace: &mut ModelsWorkspace,
    model: &mut Model,
    platform: &PlatformState,
) -> Result<String, String> {
    if !platform.project_lifecycle.is_open() {
        return Err("Open a project before saving a model.".to_owned());
    }
    if model.safe_mode.project_read_only() {
        return Err("The project is open read-only, so the model cannot be saved.".to_owned());
    }
    if platform.project_lifecycle.operation_in_progress() {
        return Err("Wait for the project operation to finish, then save the model.".to_owned());
    }
    let edit = workspace
        .editing
        .as_mut()
        .ok_or_else(|| "No model is being edited.".to_owned())?;
    let left_out = left_out(edit);
    if edit.unsaved() && !edit.has_changes() {
        return Ok(format!("{} has nothing else to save.{left_out}", edit.name));
    }
    if let (true, true, Some(library)) = (edit.read_only, edit.unsaved(), edit.library.clone()) {
        model.publish_datasheet(&library, &edit.name, edit.points.to_vec())?;
        edit.saved_points = std::sync::Arc::clone(&edit.points);
        return Ok(format!(
            "Saved the datasheet points of {} in the project. Undo takes the save back.{left_out}",
            edit.name
        ));
    }
    if edit.read_only {
        return Err(
            "The project does not own this model: edit a copy in this project to change it."
                .to_owned(),
        );
    }
    if edit.subcircuit {
        return Err(
            "The project's own models hold model cards, so a subcircuit cannot be saved there yet."
                .to_owned(),
        );
    }
    let owned = edit
        .library
        .as_deref()
        .and_then(|name| model.model_library_manager.get_library(name))
        .filter(|library| library.source_authority.is_project_owned() && !edit.new)
        .map(|library| library.name.clone());
    let (library, name) = match owned {
        // Only the points changed: the card keeps its revision, and the
        // results drawn from it stay current.
        Some(library) if edit.text.equals_str(&edit.saved) => {
            model.publish_datasheet(&library, &edit.name, edit.points.to_vec())?;
            (library, edit.name.clone())
        }
        Some(library) => {
            let base = definition_of(&edit.text.to_string())?;
            revise(model, &library, &edit.card, base, &edit.points)?
        }
        None => create(model, definition_of(&edit.text.to_string())?, &edit.points)?,
    };
    saved(edit, &library, &name);
    Ok(format!(
        "Saved {name} in the project's own models. Undo takes the save back.{left_out}"
    ))
}

/// What of the datasheet points a save of `edit` leaves out, after what the
/// status line says it saved; nothing where every one is a point.
fn left_out(edit: &ModelEdit) -> String {
    match edit.unread_points() {
        [] => String::new(),
        [only] => format!(" {only}"),
        [first, more @ ..] => {
            let rows = if more.len() == 1 {
                "row is"
            } else {
                "rows are"
            };
            format!(" {first} {} more {rows} left out too.", more.len())
        }
    }
}

/// What `text`, one `.model` card, defines, as the project's own models
/// keep it: the card as it is typed, its names and numbers as written.
fn definition_of(text: &str) -> Result<ProjectModelDefinition, String> {
    let parsed = rspice_core::library::LibParser::new(std::path::PathBuf::new()).parse_string(text);
    if let Some(error) = parsed.errors.first() {
        return Err(match error.line {
            Some(line) => format!("Line {line}: {}", error.message),
            None => error.message.clone(),
        });
    }
    if !parsed.sections.is_empty() || !parsed.top_level_subcircuits.is_empty() {
        return Err("The text must be one model card and nothing else.".to_owned());
    }
    let [card] = parsed.top_level_models.as_slice() else {
        return Err("The text must be one model card and nothing else.".to_owned());
    };
    let device = DeviceModel::from_parsed(card, Path::new("model.lib"), None);
    let mut definition = ProjectModelDefinition::from_device_model(&device);
    definition.source_text = super::card::part_text(text, &card.name, false).map(|card| card.text);
    definition.validate()?;
    Ok(definition)
}

/// Write `base` as a new model in a library of its own, which every test
/// reads, with the datasheet `points`. Returns the library and the model's
/// name.
fn create(
    model: &mut Model,
    base: ProjectModelDefinition,
    points: &[DatasheetCurve],
) -> Result<(String, String), String> {
    let metadata = base.reconcile_metadata(None)?;
    let definition = ProjectModelRevisionDefinition::new(base, metadata);
    let library = library_name_for(&model.model_library_manager, &definition.base.name);
    let mut candidate = model.model_library_manager.clone();
    let mut commit = candidate.create_project_model_revision(&library, &definition)?;
    let name = commit.model_name.clone();
    keep_points(&mut candidate, &mut commit, &name, points);
    model.publish_project_model_candidate(candidate, commit, format!("save model {name}"))?;
    if let Err(error) = read_by_the_test(model, &library) {
        model.record(
            crate::diagnostics::LogSeverity::Warning,
            crate::diagnostics::LogSource::Studio,
            format!("The test does not read {library}: {error}"),
        );
    }
    Ok((library, name))
}

/// Write `base`, with the datasheet `points`, as the next revision of the
/// model `card` of the project's library `library`.
fn revise(
    model: &mut Model,
    library: &str,
    card: &str,
    base: ProjectModelDefinition,
    points: &[DatasheetCurve],
) -> Result<(String, String), String> {
    let held = model
        .model_library_manager
        .get_library(library)
        .ok_or_else(|| format!("The project no longer holds {library}."))?;
    let target = Target::of(held, card)?;
    let metadata = base.reconcile_metadata(Some(&target.previous.metadata))?;
    let definition = ProjectModelRevisionDefinition::new(base, metadata);
    let mut candidate = model.model_library_manager.clone();
    let mut commit = candidate.replace_project_model_revision_in_library(
        library,
        target.source_id,
        target.library_revision,
        target.model_revision,
        card,
        target.model_digest,
        &definition,
    )?;
    let name = commit.model_name.clone();
    keep_points(&mut candidate, &mut commit, card, points);
    model.publish_project_model_candidate(candidate, commit, format!("save model {name}"))?;
    Ok((library.to_owned(), name))
}

/// Write `points` into `commit`, for the model it writes in place of the one
/// called `was`.
fn keep_points(
    candidate: &mut ModelLibraryManager,
    commit: &mut ProjectModelCommit,
    was: &str,
    points: &[DatasheetCurve],
) {
    commit.after.set_datasheet(was, Vec::new());
    commit
        .after
        .set_datasheet(&commit.model_name, points.to_vec());
    candidate.add_library(commit.after.clone());
}

/// The revision a save replaces: the one the library holds now.
struct Target {
    source_id: crate::product::ModelSourceId,
    library_revision: crate::product::ObjectRevision,
    model_revision: crate::product::ObjectRevision,
    model_digest: ContentDigest,
    previous: ProjectModelRevisionDefinition,
}

impl Target {
    fn of(library: &ModelLibrary, card: &str) -> Result<Self, String> {
        let ModelSourceAuthority::ProjectOwned {
            source_id,
            revision,
            ..
        } = library.source_authority
        else {
            return Err(format!("The project does not own {}.", library.name));
        };
        let model = library
            .models
            .get(card)
            .ok_or_else(|| format!("{} no longer holds {card}.", library.name))?;
        let metadata = library
            .model_definition_metadata
            .get(card)
            .cloned()
            .ok_or_else(|| format!("{} keeps no definition of {card}.", library.name))?;
        let previous = ProjectModelRevisionDefinition::new(
            ProjectModelDefinition::from_device_model(model),
            metadata,
        );
        let canonical = previous
            .canonical_source()
            .map_err(|error| error.to_string())?;
        let model_digest = ContentDigest::from_bytes(Sha256::digest(canonical.as_bytes()).into());
        let model_revision = previous
            .project_source_identity()
            .map_err(|error| error.to_string())?
            .map_or(revision, |identity| identity.revision);
        Ok(Self {
            source_id,
            library_revision: revision,
            model_revision,
            model_digest,
            previous,
        })
    }
}

/// The edit as the save left it: the model's own now, under the library and
/// name it was saved as. Its text stays as the engineer wrote it, and the
/// project keeps the card as written.
fn saved(edit: &mut ModelEdit, library: &str, name: &str) {
    edit.key = format!("{library}\u{1f}{name}");
    edit.name = name.to_owned();
    edit.card = name.to_owned();
    edit.library = Some(library.to_owned());
    edit.source_name = library.to_owned();
    edit.path = None;
    edit.new = false;
    edit.read_only = false;
    edit.saved = edit.text.to_string();
    edit.saved_points = std::sync::Arc::clone(&edit.points);
}

/// A library name for a model `name` the project does not hold yet: the
/// model's name and "project", numbered when that is taken.
fn library_name_for(manager: &ModelLibraryManager, name: &str) -> String {
    let stem = name
        .chars()
        .filter(|character| !character.is_control() && !matches!(character, '/' | '\\'))
        .take(100)
        .collect::<String>();
    let stem = if stem.trim().is_empty() {
        "model".to_owned()
    } else {
        stem.trim().to_owned()
    };
    let taken = |candidate: &str| {
        manager
            .libraries_sorted()
            .iter()
            .any(|library| library.name.eq_ignore_ascii_case(candidate))
    };
    let mut candidate = format!("{stem} project");
    let mut sequence = 2;
    while taken(&candidate) {
        candidate = format!("{stem} project {sequence}");
        sequence += 1;
    }
    candidate
}

/// Tick `library` for the open test when the test leaves it out, as one
/// step of the setup's history: a model the project owns is one its runs
/// read. Every test reads a new library unless it says otherwise, so this
/// is a step only for a name the test unticked before.
fn read_by_the_test(model: &mut Model, library: &str) -> Result<(), String> {
    if crate::state::model_library::reads_model_file(&model.sim_setup.model_file_choices, library) {
        return Ok(());
    }
    let before =
        model.setup_snapshot(crate::workbench::app_state::design_history::SetupParts::MODEL_FILES);
    let mut candidate = model.sim_setup.clone();
    for choice in &mut candidate.model_file_choices {
        if choice.file.eq_ignore_ascii_case(library) {
            choice.enabled = true;
        }
    }
    let receipt = candidate
        .commit_active_plan_configuration_change(format!("The test reads {library}."))
        .map_err(|error| error.to_string())?;
    model.sim_setup = candidate;
    model.record_setup_change(crate::state::SimulationPage::Models.label(), before);
    model.record_plan_receipt(receipt.status_line());
    Ok(())
}
