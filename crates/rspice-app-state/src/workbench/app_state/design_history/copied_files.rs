//! Files from other folders that the project reads in its own folder from now
//! on, as one step of the one Undo.
//!
//! The step holds everything that names one of the files, as it was and as it
//! became, and the steps that took linked model files and libraries into the
//! project. Undo names the originals again and leaves the copies where they
//! are: another project in the folder may read them by then.

use super::*;
use crate::simulation::files_named::{ChangedFile, CopiedFiles, Names};
use rspice_simulation_contract::analysis_draft::AnalysisDraft;

#[derive(Debug, Clone)]
pub struct CopiedFilesRecord {
    description: String,
    /// The steps that changed the model files, the libraries and the stimuli.
    parts: Vec<ProjectDesignBody>,
    changes: Vec<(Names, Names)>,
    /// Files of the project that name others.
    files: Vec<ChangedFile>,
}

const READ_ONLY: &str = "The project is open read-only, so its files cannot change.";

impl Model {
    /// Have the project read the copies `copied`, as one step of Undo. When
    /// that fails nothing is changed, and the copies are taken away again.
    /// What the step leaves for the application is the answer.
    pub fn take_copied_files(&mut self, mut copied: CopiedFiles) -> Result<HistoryEffects, String> {
        if !self.project_open.is_open() {
            return Err("No project is open.".to_owned());
        }
        if self.safe_mode.project_read_only() {
            return Err(READ_ONLY.to_owned());
        }
        if self.canvas_gesture_in_progress() {
            return Err("Finish what you are drawing first.".to_owned());
        }
        self.workspace.save_active_schematic(&self.schematic);
        for (before, _) in &mut copied.changes {
            if !reads_as(self, before) {
                return Err("The project changed while its files were copied.".to_owned());
            }
        }
        let (stimuli, changes) = (std::mem::take(&mut copied.changes).into_iter())
            .partition(|(before, _)| matches!(before, Names::Stimulus { .. }));
        let history = &mut self.project_design_history;
        let redo = std::mem::take(&mut history.redo);
        let (held, committed) = (history.undo.len(), history.committed);
        let mut record = CopiedFilesRecord {
            description: match copied.names.as_slice() {
                [one] => format!("copy {one} into the project"),
                several => format!("copy {} files into the project", several.len()),
            },
            parts: Vec::new(),
            changes,
            files: copied.written.changed.clone(),
        };
        let mut effects = HistoryEffects::default();
        let published = self.publish_parts(&copied, stimuli);
        let steps = self.project_design_history.undo.drain(held..);
        record.parts = steps.map(|step| step.body).collect();
        let taken = match published {
            Ok(()) => record.cross(self, record.parts.len(), true, None, &mut effects),
            Err(why) => {
                record.take_back(self, record.parts.len(), true, None);
                Err(why)
            }
        };
        if let Err(why) = taken {
            let history = &mut self.project_design_history;
            history.redo = redo;
            history.committed = committed;
            return Err(why);
        }
        copied.written.keep();
        self.push_project_record(
            RecordHeader::project_only(),
            ProjectDesignBody::CopiedFiles(Box::new(record)),
        );
        Ok(effects)
    }

    /// Take up the model files, the libraries and the stimuli, each with the
    /// step of its own.
    fn publish_parts(
        &mut self,
        copied: &CopiedFiles,
        stimuli: Vec<(Names, Names)>,
    ) -> Result<(), String> {
        let refusal = |library: &String| self.embed_library_refusal(library);
        if let Some(refusal) = copied.libraries.iter().find_map(refusal) {
            return Err(refusal);
        }
        if !copied.model_files.is_empty() {
            let mut candidate = self.model_library_manager.clone();
            for (library, texts) in &copied.model_files {
                candidate.copy_changed_library_into_project(library, texts)?;
            }
            publish_model_library_set_candidate(self, candidate, String::new())?;
        }
        for library in &copied.libraries {
            self.embed_library(library)?;
        }
        if !stimuli.is_empty() {
            let mut library = self.workspace.content.stimulus_library.clone();
            for (_, after) in stimuli {
                if let Names::Stimulus { id, file } = after
                    && let Some(stimulus) = library.get_mut(id)
                {
                    stimulus.set_file_reference(&file);
                }
            }
            self.publish_stimulus_library(library, Vec::new(), String::new())?;
        }
        Ok(())
    }
}

impl CopiedFilesRecord {
    pub(super) fn description(&self) -> &str {
        &self.description
    }

    pub(super) fn parts(&self) -> &[ProjectDesignBody] {
        &self.parts
    }

    /// About what the step holds beside its parts.
    pub(super) fn own_bytes(&self) -> usize {
        let of = |names: &Names| match names {
            Names::Sheet { texts, .. } => texts.iter().map(|(.., text)| text.len()).sum(),
            Names::Source(source) => held_bytes(&**source),
            _ => 0,
        };
        let changes = self.changes.iter();
        let files = self.files.iter();
        changes
            .map(|(before, after)| of(before) + of(after))
            .chain(files.map(|file| file.before.len() + file.after.len()))
            .sum()
    }

    pub(super) fn after_design_matches(&self, state: &Model) -> bool {
        (self.parts.iter()).all(|part| part.after_design_matches(state))
            && (self.changes.iter()).all(|(_, after)| stands(state, after))
    }

    pub(super) fn before_design_matches(&self, state: &Model) -> bool {
        (self.parts.iter()).all(|part| part.before_design_matches(state))
            && (self.changes.iter()).all(|(before, _)| stands(state, before))
    }

    pub(super) fn validate_mutation(&self, state: &Model) -> Result<(), String> {
        if !state.project_open.is_open() {
            return Err("No project is open.".to_owned());
        }
        if state.safe_mode.project_read_only() {
            return Err(READ_ONLY.to_owned());
        }
        Ok(())
    }

    pub(super) fn apply(
        &mut self,
        state: &mut Model,
        forward: bool,
        selected_model: Option<&str>,
        effects: &mut HistoryEffects,
    ) -> Result<(), String> {
        self.validate_mutation(state)?;
        self.cross(state, 0, forward, selected_model, effects)
    }

    /// Take every change from the one numbered `first` on, or with `forward`
    /// false all of them from the last to the first. When one fails, those
    /// before it are taken back.
    fn cross(
        &mut self,
        state: &mut Model,
        first: usize,
        forward: bool,
        selected_model: Option<&str>,
        effects: &mut HistoryEffects,
    ) -> Result<(), String> {
        let count = self.parts.len() + self.changes.len() + self.files.len();
        for at in first..count {
            let index = if forward { at } else { count - 1 - at };
            if let Err(why) = self.take(state, index, forward, selected_model, effects) {
                self.take_back(state, at, forward, selected_model);
                return Err(why);
            }
        }
        Ok(())
    }

    /// Take back the first `done` changes that were taken `forward` or back.
    fn take_back(
        &mut self,
        state: &mut Model,
        done: usize,
        forward: bool,
        selected_model: Option<&str>,
    ) {
        let count = self.parts.len() + self.changes.len() + self.files.len();
        for at in (0..done).rev() {
            let index = if forward { at } else { count - 1 - at };
            let mut effects = HistoryEffects::default();
            let taken = self.take(state, index, !forward, selected_model, &mut effects);
            if let Err(why) = taken {
                log::error!("a change could not be taken back: {why}");
            }
        }
    }

    fn take(
        &mut self,
        state: &mut Model,
        index: usize,
        forward: bool,
        selected_model: Option<&str>,
        effects: &mut HistoryEffects,
    ) -> Result<(), String> {
        let (parts, changes) = (self.parts.len(), self.changes.len());
        if index < parts {
            let part = &mut self.parts[index];
            return match forward {
                true => part.apply_after(state, selected_model, effects),
                false => part.apply_before(state, selected_model, effects),
            };
        }
        if index >= parts + changes {
            return self.files[index - parts - changes].write(!forward);
        }
        let (before, after) = &mut self.changes[index - parts];
        match forward {
            true => write(state, before, after, effects),
            false => write(state, after, before, effects),
        }
    }
}

/// Whether the project has `names` as it is there, as the Edit menu asks it
/// in every frame: a source by its revision.
fn stands(state: &Model, names: &Names) -> bool {
    match names {
        Names::Source(source) => (state.workspace.content.project_sources)
            .get_bundle(source.id())
            .is_some_and(|held| held.revision() == source.revision()),
        _ => reads_as(state, names),
    }
}

/// Whether the project names the same files there.
fn reads_as(state: &Model, names: &Names) -> bool {
    let content = &state.workspace.content;
    match names {
        Names::Bias {
            test,
            analysis,
            file,
        } => {
            let setup = &state.sim_setup;
            let plans = (setup.analysis_plan.iter())
                .chain(setup.inactive_plans.iter().map(|plan| plan.analysis_plan()));
            (plans.filter(|plan| plan.id() == *test))
                .flat_map(|plan| plan.instances())
                .filter(|held| held.id() == *analysis)
                .any(|held| {
                    matches!(held.draft(), AnalysisDraft::OperatingPoint(form) if form.bias_load == *file)
                })
        }
        Names::Sheet { sheet, texts } => {
            let key = sheet.key();
            let drawings = state.schematic_documents();
            let held =
                (drawings.into_iter()).find(|(held, _)| held.key().eq_ignore_ascii_case(&key));
            held.is_some_and(|(_, held)| {
                (texts.iter()).all(|(id, of, text)| of.read(held, *id) == Some(text))
            })
        }
        Names::Source(source) => (content.project_sources)
            .get_bundle(source.id())
            .is_some_and(|held| held.reads_as(source)),
        Names::Stimulus { id, file } => (content.stimulus_library)
            .get(*id)
            .is_some_and(|held| held.file_reference() == *file),
        Names::Deck { id, file } => (content.decks.iter())
            .any(|deck| deck.id == *id && deck.is_file(file, content.project.data_root())),
        Names::ModelFile { .. } | Names::Library { .. } => true,
    }
}

/// Have the project name what `to` names where it has `from`. A source gets a
/// revision of its own each time, which both keep.
fn write(
    state: &mut Model,
    from: &mut Names,
    to: &mut Names,
    effects: &mut HistoryEffects,
) -> Result<(), String> {
    match to {
        Names::Bias {
            test,
            analysis,
            file,
        } => state
            .sim_setup
            .edit_plan_analysis(*test, *analysis, |draft| {
                if let AnalysisDraft::OperatingPoint(form) = draft {
                    form.bias_load.clone_from(file);
                }
            })
            .map_err(|error| error.to_string()),
        Names::Sheet { sheet, texts } => {
            if document_read_only(state, sheet) {
                return Err(format!(
                    "“{}” is read-only, and names a file in another folder.",
                    sheet.display_path()
                ));
            }
            let key = sheet.key();
            if let Some(mut buffer) = state.workspace.schematic_editor_mut(&key) {
                for (id, of, text) in &*texts {
                    buffer.editor.set_file_text(*id, *of, text);
                }
            }
            if state.workspace.content.active_schematic_reference() == *sheet {
                for (id, of, text) in &*texts {
                    state.schematic.set_file_text(*id, *of, text);
                }
            }
            for open in &mut state.workspace.content.open_views {
                if open.reference.key().eq_ignore_ascii_case(&key) {
                    open.dirty = true;
                }
            }
            Ok(())
        }
        Names::Source(source) => {
            let content = &mut state.workspace.content;
            let held = |content: &rspice_project::ProjectWorkspace| {
                let held = content.project_sources.get_bundle(source.id()).cloned();
                held.ok_or_else(|| "The Verilog source is no longer in the project.".to_owned())
            };
            let before = held(content)?;
            (content.project_sources)
                .read_bundle_as(source.id(), source)
                .map_err(|error| error.to_string())?;
            content.project_sources_dirty = true;
            effects.void_veriloga_evidence = true;
            let after = held(content)?;
            for open in &mut content.open_views {
                if after.cell_views().any(|view| *view == open.reference) {
                    open.dirty = true;
                }
            }
            *from = Names::Source(Box::new(before));
            *to = Names::Source(Box::new(after));
            Ok(())
        }
        Names::Deck { id, file } => {
            let content = &mut state.workspace.content;
            let folder = content.project.data_root();
            let deck = crate::state::ProjectDeck::for_file(file, folder);
            if let Some(held) = content.decks.iter_mut().find(|held| held.id == *id) {
                held.source = deck.source;
                content.decks_dirty = true;
                effects.moved_decks = true;
            }
            Ok(())
        }
        Names::Stimulus { .. } | Names::ModelFile { .. } | Names::Library { .. } => Ok(()),
    }
}
