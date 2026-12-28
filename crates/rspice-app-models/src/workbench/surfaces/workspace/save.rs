//! Saving the model being edited where it is kept.
//!
//! A model written here, or a copy of a file's part, is written on its first
//! save into a model library of its own in the project, which a run reads
//! before the project's model files: a model card as the project's own card,
//! a subcircuit as its text. A model the project already owns gets a new
//! revision in its library.
//!
//! A part of a model file is saved into the file: the copy the project keeps
//! of it, or, for a file the project links, the file itself on disk, which is
//! not written when it changed after the project read it. Only the part's
//! own lines change; every other byte of the file stays as it was.
//!
//! Every save is one step of the project's history. Undo takes back what the
//! project keeps; a file on disk keeps what was written into it.
//!
//! The points read off the part's datasheet are saved with it, in the
//! project's record of the part's library: never in a file. What was typed
//! for a point and is none is saved nowhere, and the save says so.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rspice_model_library::{DatasheetCurve, PartTextEdit, ProjectModelCommit, splice_part_text_at};
use sha2::{Digest as _, Sha256};

use crate::product::ContentDigest;
use crate::state::model_library::{
    DeviceModel, ModelLibrary, ModelLibraryManager, ModelSourceAuthority, ProjectModelDefinition,
    ProjectModelRevisionDefinition,
};
use crate::workbench::app_state::design_history::publish_model_library_candidate;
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
        edit.saved_points = Arc::clone(&edit.points);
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
    opened_whole(edit, model)?;
    let held = edit
        .library
        .as_deref()
        .filter(|_| !edit.new)
        .and_then(|name| model.model_library_manager.get_library(name))
        .cloned();
    let Some(held) = held else {
        let (library, name) = if edit.subcircuit {
            create_subcircuit(model, &edit.text.to_string(), &edit.points)?
        } else {
            create(model, definition_of(&edit.text.to_string())?, &edit.points)?
        };
        saved(edit, &library, &name);
        return Ok(format!(
            "Saved {name} in the project's own models. Undo takes the save back.{left_out}"
        ));
    };
    let owned = held.source_authority.is_project_owned();
    // Only the points changed: the part keeps its text and its revision,
    // and the results drawn from it stay current.
    if edit.text.equals_str(&edit.saved) {
        model.publish_datasheet(&held.name, &edit.name, edit.points.to_vec())?;
        edit.saved_points = Arc::clone(&edit.points);
        return Ok(if owned {
            format!(
                "Saved {} in the project's own models. Undo takes the save back.{left_out}",
                edit.name
            )
        } else {
            format!(
                "Saved the datasheet points of {} in the project. Undo takes the save back.{left_out}",
                edit.name
            )
        });
    }
    if owned && !edit.subcircuit {
        let base = definition_of(&edit.text.to_string())?;
        let (library, name) = revise(model, &held.name, &edit.card, base, &edit.points)?;
        saved(edit, &library, &name);
        return Ok(format!(
            "Saved {name} in the project's own models. Undo takes the save back.{left_out}"
        ));
    }
    let said = write_in_place(edit, model, &held)?;
    Ok(format!("{said}{left_out}"))
}

/// Write `edit` into the file of `held` it was read from, in place: the
/// project's own text of a subcircuit, the project's copy of a model file,
/// or a linked model file on disk. Returns what the status line says of it.
fn write_in_place(
    edit: &mut ModelEdit,
    model: &mut Model,
    held: &ModelLibrary,
) -> Result<String, String> {
    let text = edit.text.to_string();
    let card = one_definition(&text, edit.subcircuit)?;
    if let Some(site) = &edit.site {
        let catalog = model.parts_index();
        let current = catalog
            .part_named(&held.name, &edit.name)
            .and_then(|p| p.site.as_ref());
        let prefix = edit
            .saved
            .lines()
            .take_while(|l| l.trim().is_empty() || l.trim_start().starts_with('*'))
            .count();
        if edit.path.as_ref() != Some(&site.member.path)
            || !current.is_some_and(|now| {
                now.member == site.member
                    && now.section == site.section
                    && Some(now.first_line) == site.first_line.checked_add(prefix)
            })
        {
            return Err(format!(
                "The section or file for {} has changed. Open the model again before saving.",
                edit.name
            ));
        }
    }
    let member = edit
        .path
        .as_ref()
        .or(held.root_path.as_ref())
        .filter(|path| held.source_contents.iter().any(|kept| kept.path == **path))
        .cloned()
        .ok_or_else(|| {
            format!(
                "The project keeps no text of {}. Reload the model file, then save again.",
                held.name
            )
        })?;
    let linked = held.source_authority == ModelSourceAuthority::External;
    let owned = held.source_authority.is_project_owned();
    let file = if owned {
        held.name.clone()
    } else {
        member.file_name().map_or_else(
            || held.name.clone(),
            |name| name.to_string_lossy().into_owned(),
        )
    };
    let kept = held
        .source_contents
        .iter()
        .find(|content| content.path == member)
        .map(|content| content.bytes.as_slice())
        .unwrap_or_default();
    let bytes = splice_part_text_at(
        kept,
        &file,
        PartTextEdit {
            card: &edit.card,
            subcircuit: edit.subcircuit,
            was: &edit.saved,
            text: &text,
        },
        edit.site.as_ref(),
    )?;
    let mut after = held.with_member_bytes(&member, bytes.clone())?;
    keeps_every_definition(held, &after, edit.subcircuit, &card, &file)?;
    // The part goes on under the name its text gives it, its points with
    // it; one size bin of a family keeps the family's name.
    let part = if edit.name == edit.card {
        card.clone()
    } else {
        edit.name.clone()
    };
    if part != edit.name {
        after.set_datasheet(&edit.name, Vec::new());
    }
    after.set_datasheet(&part, edit.points.to_vec());
    let mut candidate = model.model_library_manager.clone();
    candidate.add_library(after.clone());
    let updated = after
        .source_closure
        .iter()
        .find(|pin| pin.path == member)
        .cloned();
    if linked {
        let read = digest_read(held, &member, &file)?;
        replace_linked_file(&member, &file, read, &bytes).map_err(|why| match why {
            NotReplaced::Changed => format!(
                "{file} changed on disk after the project read it. Read it again with Reload \
                 model file, then save the model."
            ),
            NotReplaced::Failed(why) => why,
        })?;
    }
    let description = format!("save model {part}");
    let published = if owned {
        let commit = ProjectModelCommit {
            library_name: held.name.clone(),
            model_name: part.clone(),
            before: Some(held.clone()),
            after,
            affects_execution: true,
        };
        model.publish_project_model_candidate(candidate, commit, description)
    } else {
        publish_model_library_candidate(model, candidate, &held.name, description)
    };
    if let Err(refusal) = published {
        // The project keeps the file as it was read, so the file goes
        // back to that too.
        if linked {
            let written = ContentDigest::from_bytes(Sha256::digest(&bytes).into());
            replace_linked_file(&member, &file, written, kept).map_err(|why| match why {
                NotReplaced::Changed => {
                    format!("{refusal} {file} changed during save. Its newer contents were kept.")
                }
                NotReplaced::Failed(why) => format!("{refusal} {why}"),
            })?;
        }
        return Err(refusal);
    }
    edit.key = format!("{}\u{1f}{part}", held.name);
    if let (Some(site), Some(pin)) = (&mut edit.site, updated) {
        site.member = pin;
    }
    edit.name.clone_from(&part);
    edit.card = card;
    edit.saved = text;
    edit.saved_points = Arc::clone(&edit.points);
    Ok(if linked {
        format!("Saved {part} in {file}.")
    } else if owned {
        format!("Saved {part} in the project's own models. Undo takes the save back.")
    } else {
        format!("Saved {part} in the project's copy of {file}. Undo takes the save back.")
    })
}

/// Refuse a save after which `file`, read again as `after`, would not define
/// `card` or would have more definitions a run passes over than it has as
/// `held`.
fn keeps_every_definition(
    held: &ModelLibrary,
    after: &ModelLibrary,
    subcircuit: bool,
    card: &str,
    file: &str,
) -> Result<(), String> {
    let defines = if subcircuit {
        after
            .subcircuits
            .values()
            .any(|block| block.name.eq_ignore_ascii_case(card))
    } else {
        after
            .top_level_models
            .values()
            .chain(
                after
                    .section_models
                    .values()
                    .flat_map(|cards| cards.values()),
            )
            .any(|kept| kept.name.eq_ignore_ascii_case(card))
    };
    let passed_over = after
        .skipped_definitions
        .iter()
        .find(|skipped| {
            !held
                .skipped_definitions
                .iter()
                .any(|before| before.name == skipped.name && before.reason == skipped.reason)
        })
        .filter(|_| after.skipped_definitions.len() > held.skipped_definitions.len());
    match passed_over {
        Some(skipped) => Err(format!(
            "With this text a run would pass over {} in {file}. {}",
            skipped.name, skipped.reason
        )),
        None if !defines => Err(format!("With this text {file} would not define {card}.")),
        None => Ok(()),
    }
}

/// Refuse to save an edit whose text, as it was opened, does not read as the
/// card it was opened from: what was typed since went into a part of it.
fn opened_whole(edit: &ModelEdit, model: &Model) -> Result<(), String> {
    let catalog = model.parts_index();
    let Some((part, library)) = catalog
        .part(&edit.key)
        .filter(|part| !edit.subcircuit && part.text.as_deref() == Some(edit.saved.as_str()))
        .and_then(|part| Some((part, part.file(&model.model_library_manager)?)))
        .filter(|(_, library)| !library.source_authority.is_project_owned())
    else {
        return Ok(());
    };
    let cards = match &part.section {
        Some(section) => library.section_models.get(section),
        None => Some(&library.top_level_models),
    };
    let Some(card) = cards.and_then(|cards| cards.get(&part.card)) else {
        return Ok(());
    };
    let read = rspice_core::library::LibParser::new(PathBuf::new()).parse_string(&edit.saved);
    let same = read.top_level_models.first().is_some_and(|opened| {
        let opened = DeviceModel::from_parsed(opened, Path::new("model.lib"), None);
        opened.spice_type == card.spice_type
            && opened.spice_level == card.spice_level
            && opened.parameters == card.parameters
            && opened.string_parameters == card.string_parameters
    });
    if same {
        Ok(())
    } else {
        Err(format!(
            "The text opened for {} is not the whole of its model card in {}, so it cannot be \
             saved.",
            edit.name, part.source_name
        ))
    }
}

/// The digest of the linked file `member` of `held`, named `file`, as the
/// project read it.
fn digest_read(held: &ModelLibrary, member: &Path, file: &str) -> Result<ContentDigest, String> {
    held.source_closure
        .iter()
        .find(|read| read.path == member)
        .map(|read| read.digest)
        .ok_or_else(|| {
            format!(
                "The project keeps no record of {file}. Reload the model file, then save again."
            )
        })
}

/// Why a linked model file was not replaced.
enum NotReplaced {
    /// It holds other bytes than those to be replaced.
    Changed,
    Failed(String),
}

/// Put `bytes` in place of the linked file `path`, named `file`, whole or not
/// at all, provided it still holds the bytes of `read`: what changed there
/// would be written over. A link is followed to the file it names.
#[cfg(not(target_arch = "wasm32"))]
fn replace_linked_file(
    path: &Path,
    file: &str,
    read: ContentDigest,
    bytes: &[u8],
) -> Result<(), NotReplaced> {
    use rspice_app_services::io::durable_file::{
        CompareExchangeError, ExpectedContent, compare_exchange_bytes,
    };
    let access = std::fs::metadata(path)
        .map_err(|error| NotReplaced::Failed(format!("{file} cannot be read: {error}.")))?;
    if access.permissions().readonly() {
        return Err(NotReplaced::Failed(format!(
            "{file} is marked read-only, so the model was not saved into it."
        )));
    }
    compare_exchange_bytes(path, ExpectedContent::Digest(*read.as_bytes()), bytes).map_err(
        |error| match error {
            CompareExchangeError::Conflict { .. } => NotReplaced::Changed,
            error => NotReplaced::Failed(format!("{file} could not be written: {error}.")),
        },
    )
}

/// A browser has no file of this computer to write.
#[cfg(target_arch = "wasm32")]
fn replace_linked_file(_: &Path, _: &str, _: ContentDigest, _: &[u8]) -> Result<(), NotReplaced> {
    Err(NotReplaced::Failed(
        "A browser cannot write a model file of this computer.".to_owned(),
    ))
}

/// The name `text` defines, when it is a part's text as the project keeps
/// it: one `.model` card, or for a subcircuit one `.subckt` block to its
/// `.ends`, with comments and nothing else.
fn one_definition(text: &str, subcircuit: bool) -> Result<String, String> {
    let only = if subcircuit {
        "The text must be one subcircuit, from .subckt to .ends, and nothing else."
    } else {
        "The text must be one model card and nothing else."
    };
    // A file the text would read is something else, and is never read.
    let reads_a_file = text.lines().any(|line| {
        line.split_whitespace().next().is_some_and(|word| {
            [".inc", ".include", ".lib", ".endl"]
                .iter()
                .any(|directive| word.eq_ignore_ascii_case(directive))
        })
    });
    if reads_a_file {
        return Err(only.to_owned());
    }
    let parsed = rspice_core::library::LibParser::new(PathBuf::new()).parse_string(text);
    if let Some(error) = parsed.errors.first() {
        return Err(match error.line {
            Some(line) => format!("Line {line}: {}", error.message),
            None => error.message.clone(),
        });
    }
    if !parsed.sections.is_empty() || !parsed.encrypted.is_empty() {
        return Err(only.to_owned());
    }
    match (
        subcircuit,
        parsed.top_level_models.as_slice(),
        parsed.top_level_subcircuits.as_slice(),
    ) {
        (false, [card], []) => Ok(card.name.clone()),
        (true, [], [block]) => Ok(block.name.clone()),
        _ => Err(only.to_owned()),
    }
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
    let body = super::card::part_text(text, &card.name, false)
        .ok_or_else(|| "The text must be one model card.".to_owned())?;
    let span = body.first_line..body.first_line + body.text.lines().count();
    for (line, value) in text.lines().enumerate() {
        if !span.contains(&line) && !value.trim().is_empty() && !value.trim_start().starts_with('*')
        {
            return Err(format!(
                "Line {}: only comments are allowed outside the model card.",
                line + 1
            ));
        }
    }
    // The editor owns the leading comment block as well as trailing notes.
    if body.first_line != 0 {
        definition.description.clear();
    }
    definition.source_text = Some(text.to_owned());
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

/// Write `text`, one subcircuit, as it is typed into a library of its own,
/// which every test reads, with the datasheet `points`. Returns the library
/// and the subcircuit's name.
fn create_subcircuit(
    model: &mut Model,
    text: &str,
    points: &[DatasheetCurve],
) -> Result<(String, String), String> {
    let name = one_definition(text, true)?;
    let library = library_name_for(&model.model_library_manager, &name);
    let mut kept = ModelLibrary::project_text(&library, text)?;
    kept.set_datasheet(&name, points.to_vec());
    let mut candidate = model.model_library_manager.clone();
    candidate.add_library(kept.clone());
    let commit = ProjectModelCommit {
        library_name: library.clone(),
        model_name: name.clone(),
        before: None,
        after: kept,
        affects_execution: true,
    };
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
    edit.site = None;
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
