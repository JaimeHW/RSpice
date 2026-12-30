//! The project's stimuli as steps of the one Undo.
//!
//! Every change to the stimulus library, a new stimulus, a copy, a rename, a
//! type change, a field, a delete, is one step holding the library as it was
//! and as it became, beside every source the same gesture rewrote: a source
//! saved as a new stimulus, or the followers a delete gave their own values.
//! The step sits in the global order with the drawings' own steps, so Undo
//! takes back whichever was made last and a source is never left following a
//! stimulus the project does not hold.
//!
//! A follower's drawn type is the stimulus's, so a step that changes a
//! stimulus's type redraws every follower in every cell view the workspace
//! holds, in both directions: it is read from the library each time rather
//! than recorded, so a follower placed since is redrawn as well.
//!
//! A step stands on what its last move left. Undo refuses, saying why, when
//! the library or a source it rewrote changed since, when it would delete a
//! stimulus a source still follows, or when it would change the quantity of
//! one in use: each would leave a design that does not run, and the step
//! never overwrites the newer work to get there.
//!
//! A test's choice of a stimulus is a use as well. Deleting a stimulus that
//! tests choose drops their choices in the same step, so those tests drive
//! the sources as drawn and Undo gives the choices back with the stimulus.

use super::*;
use crate::product::SimulationPlanId;
use crate::state::stimulus_library::definition::StimulusId;
use crate::state::{Component, StimulusLibrary};
use rspice_design_model::stimulus::StimulusChoice;

/// What a stimulus step writes on a source: its type, its line fields and
/// the stimulus it follows. Everything else on the source is the drawing's.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SourceDrive {
    kind: ComponentType,
    value: String,
    params: String,
    follows: Option<StimulusId>,
}

impl SourceDrive {
    fn of(component: &Component) -> Self {
        Self {
            kind: component.kind,
            value: component.value.clone(),
            params: component.params.clone(),
            follows: component.follows,
        }
    }
}

/// One source a stimulus step rewrote, as it was and as it became.
#[derive(Debug, Clone)]
struct SourceChange {
    document: CellViewRef,
    component_id: u64,
    before: SourceDrive,
    after: SourceDrive,
}

/// One test whose stimulus choices a stimulus step rewrote, as they were
/// and as they became.
#[derive(Debug, Clone)]
struct ChoiceChange {
    test: SimulationPlanId,
    before: Vec<StimulusChoice>,
    after: Vec<StimulusChoice>,
}

/// One committed change to the project's stimuli.
#[derive(Debug, Clone)]
pub struct StimulusLibraryRecord {
    description: String,
    before: StimulusLibrary,
    after: StimulusLibrary,
    sources: Vec<SourceChange>,
    choices: Vec<ChoiceChange>,
    /// The files the step wrote into the project's data folder.
    files: Vec<KeptFile>,
    /// Where the project's newest step sat before this one, for a step
    /// withdrawn as if it had not been taken.
    committed_before: Option<UndoSequence>,
}

/// A table a change to the stimuli keeps in the project's data folder: where,
/// and the bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptFile {
    path: std::path::PathBuf,
    bytes: std::sync::Arc<[u8]>,
}

impl StimulusLibraryRecord {
    /// About what the step holds in memory: the stimuli it changed, which the
    /// project does not hold with it, and the files it wrote.
    pub(super) fn rest_bytes(&self) -> usize {
        let changed = |here: &StimulusLibrary, there: &StimulusLibrary| {
            let stimuli = here.definitions().iter();
            let own = stimuli.filter(|stimulus| {
                !there
                    .get(stimulus.id())
                    .is_some_and(|same| std::ptr::eq(same, &***stimulus))
            });
            own.map(|stimulus| held_bytes(&**stimulus)).sum::<usize>()
        };
        changed(&self.before, &self.after)
            + changed(&self.after, &self.before)
            + self
                .files
                .iter()
                .map(|file| file.bytes.len())
                .sum::<usize>()
            + spelled_bytes(&self.sources)
            + spelled_bytes(&self.choices)
    }
}

impl KeptFile {
    #[must_use]
    pub fn new(path: std::path::PathBuf, bytes: std::sync::Arc<[u8]>) -> Self {
        Self { path, bytes }
    }

    /// Where the file goes.
    #[must_use]
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Whether the file is to hold `bytes`.
    #[must_use]
    pub fn holds(&self, bytes: &[u8]) -> bool {
        *self.bytes == *bytes
    }

    /// Whether the file there holds these bytes now.
    fn is_there(&self) -> bool {
        std::fs::read(&self.path).is_ok_and(|held| *held == *self.bytes)
    }

    /// Write the file, unless it is there already. Refused when another
    /// file stands where it goes. Whether it was written.
    fn write(&self) -> Result<bool, String> {
        if self.is_there() {
            return Ok(false);
        }
        if self.path.exists() {
            return Err(format!(
                "'{}' holds another file now, so the table was not kept.",
                self.path.display()
            ));
        }
        if let Some(folder) = self.path.parent() {
            std::fs::create_dir_all(folder)
                .map_err(|error| format!("cannot create '{}': {error}", folder.display()))?;
        }
        std::fs::write(&self.path, &*self.bytes)
            .map_err(|error| format!("cannot write '{}': {error}", self.path.display()))?;
        Ok(true)
    }
}

impl Model {
    /// Make `library` the project's stimuli and rewrite each source in
    /// `sources` (the cell view it is drawn in, and the source as it is to
    /// be) as one step of Undo described by `description`. False when
    /// nothing changes.
    ///
    /// Refused, with the sentence to show, while the project is read-only,
    /// while a canvas gesture is still editing the drawing, when a stimulus
    /// would leave the library while a source not rewritten here still
    /// follows it or a test still chooses it, and when a stimulus in use
    /// would change quantity.
    pub fn publish_stimulus_library(
        &mut self,
        library: StimulusLibrary,
        sources: Vec<(CellViewRef, Component)>,
        description: impl Into<String>,
    ) -> Result<bool, String> {
        self.publish_stimulus_library_keeping(library, sources, Vec::new(), description)
    }

    /// [`Self::publish_stimulus_library`], keeping `files` in the project's
    /// data folder in the same step: written once every refusal has passed,
    /// taken away by Undo and written again by Redo. A file already there
    /// with the same bytes is the project's, and Undo leaves it.
    pub fn publish_stimulus_library_keeping(
        &mut self,
        library: StimulusLibrary,
        sources: Vec<(CellViewRef, Component)>,
        files: Vec<KeptFile>,
        description: impl Into<String>,
    ) -> Result<bool, String> {
        self.publish_stimulus_step(library, sources, Vec::new(), files, description.into())
    }

    /// [`Self::publish_stimulus_library_keeping`], rewriting in the same step
    /// the test choices in `choices`.
    fn publish_stimulus_step(
        &mut self,
        library: StimulusLibrary,
        sources: Vec<(CellViewRef, Component)>,
        choices: Vec<ChoiceChange>,
        files: Vec<KeptFile>,
        description: String,
    ) -> Result<bool, String> {
        if self.safe_mode.project_read_only() {
            return Err(READ_ONLY.to_owned());
        }
        // A step taken now would be folded into the gesture's own undo
        // record when it lands, as an Undo taken then would be.
        if self.canvas_gesture_in_progress() {
            return Err(
                "Finish or cancel the active schematic gesture before changing the stimuli."
                    .to_owned(),
            );
        }
        let mut changes = Vec::new();
        for (document, candidate) in sources {
            let placed = placed_source(self, &document, candidate.id).ok_or_else(|| {
                format!(
                    "{} is no longer in {}.",
                    candidate.spice_instance_name(),
                    document.display_path()
                )
            })?;
            let (before, after) = (SourceDrive::of(&placed), SourceDrive::of(&candidate));
            if before != after {
                if document_read_only(self, &document) {
                    return Err(format!(
                        "{} cannot change: '{}' is read-only.",
                        candidate.spice_instance_name(),
                        document.display_path()
                    ));
                }
                changes.push(SourceChange {
                    document,
                    component_id: candidate.id,
                    before,
                    after,
                });
            }
        }
        let mut record = StimulusLibraryRecord {
            description,
            before: self.workspace.content.stimulus_library.clone(),
            after: library,
            sources: changes,
            choices,
            files: Vec::new(),
            committed_before: self.project_design_history.committed,
        };
        if record.before == record.after
            && record.sources.is_empty()
            && record.choices.is_empty()
            && files.is_empty()
        {
            return Ok(false);
        }
        if let Some(refusal) = record.consequence_refusal(self, true) {
            return Err(refusal);
        }
        for file in files {
            match file.write() {
                Ok(true) => record.files.push(file),
                Ok(false) => {}
                Err(refusal) => {
                    record.remove_files(self);
                    return Err(refusal);
                }
            }
        }
        record.write(self, true);
        self.push_project_record(
            RecordHeader::project_only(),
            ProjectDesignBody::StimulusLibrary(Box::new(record)),
        );
        Ok(true)
    }

    /// Take back the change to the stimuli just published, as if it had not
    /// been made, files and all, and leave nothing to Redo: for a gesture
    /// that brought stimuli in and then could not finish. False when the
    /// project's newest step is not a change to the stimuli.
    pub fn withdraw_stimulus_step(&mut self) -> bool {
        if !self.next_project_step_is_stimulus_library(true) {
            return false;
        }
        let Some(ProjectDesignRecord {
            body: ProjectDesignBody::StimulusLibrary(record),
            ..
        }) = self.project_design_history.undo.pop()
        else {
            return false;
        };
        record.write(self, false);
        record.remove_files(self);
        self.project_design_history.committed = record.committed_before;
        true
    }

    /// Delete `stimulus`, giving every source that follows it, in every cell
    /// view the workspace holds, the stimulus's values as its own and
    /// dropping every test's choice of it in the same step, and count those
    /// sources.
    ///
    /// Refused, naming the source, when a follower cannot have its own copy:
    /// a file follower whose file is not on disk would lose its data.
    pub fn delete_stimulus(&mut self, stimulus: StimulusId) -> Result<usize, String> {
        self.delete_stimuli(&[stimulus])
    }

    /// Delete every stimulus `stimuli` names as one step, as
    /// [`Self::delete_stimulus`] deletes one, and count the sources given
    /// their values as their own.
    pub fn delete_stimuli(&mut self, stimuli: &[StimulusId]) -> Result<usize, String> {
        let mut library = self.workspace.content.stimulus_library.clone();
        let mut names = Vec::new();
        let mut sources = Vec::new();
        for &stimulus in stimuli {
            let deleted = library
                .delete(stimulus)
                .ok_or_else(|| "This project no longer has that stimulus.".to_owned())?;
            names.push(deleted.name().to_owned());
            for user in self.stimulus_users(stimulus) {
                let Some(mut source) = placed_source(self, &user.cell_view, user.component_id)
                else {
                    continue;
                };
                if let Some(refusal) = self.local_copy_refusal(&source) {
                    return Err(refusal);
                }
                self.workspace
                    .content
                    .stimulus_library
                    .make_local_copy(&mut source)?;
                sources.push((user.cell_view, source));
            }
        }
        let mut choices: Vec<ChoiceChange> = Vec::new();
        for &stimulus in stimuli {
            for test in self.workspace.content.plans_choosing(stimulus) {
                if choices.iter().any(|change| change.test == test) {
                    continue;
                }
                let Some(plan) = self.workspace.content.plan_data(test) else {
                    continue;
                };
                let before = plan.stimulus_choices.clone();
                let after = before
                    .iter()
                    .filter(|choice| !stimuli.contains(&choice.stimulus))
                    .cloned()
                    .collect();
                choices.push(ChoiceChange {
                    test,
                    before,
                    after,
                });
            }
        }
        let count = sources.len();
        let description = match names.as_slice() {
            [one] => format!("delete stimulus {one}"),
            several => format!("delete {} stimuli", several.len()),
        };
        self.publish_stimulus_step(library, sources, choices, Vec::new(), description)?;
        Ok(count)
    }

    /// Why [`Self::delete_stimuli`] would refuse `stimuli`, where that is
    /// known without reading a file: the project is read-only, a canvas
    /// gesture is still editing the drawing, or a source that follows one of
    /// them is drawn in a read-only drawing, where its own copy cannot be
    /// written. Nothing changes here: Delete is greyed with it.
    pub fn stimuli_delete_refusal(&self, stimuli: &[StimulusId]) -> Option<String> {
        if let Some(refusal) = self.stimuli_refusal() {
            return Some(refusal.to_owned());
        }
        if self.canvas_gesture_in_progress() {
            return Some(
                "Finish or cancel the active schematic gesture before changing the stimuli."
                    .to_owned(),
            );
        }
        stimuli.iter().find_map(|&stimulus| {
            self.stimulus_users(stimulus).into_iter().find_map(|user| {
                super::document_read_only(self, &user.cell_view).then(|| {
                    let source = placed_source(self, &user.cell_view, user.component_id)
                        .map(|source| source.spice_instance_name())
                        .unwrap_or_default();
                    format!(
                        "{source} cannot change: '{}' is read-only.",
                        user.cell_view.display_path()
                    )
                })
            })
        })
    }

    /// The sentence every change to the stimuli is refused with while the
    /// project is open read-only, or `None` while they can change.
    #[must_use]
    pub fn stimuli_refusal(&self) -> Option<&'static str> {
        self.safe_mode.project_read_only().then_some(READ_ONLY)
    }

    /// Whether the project history's next step `undo` (or redo) is a change
    /// to the stimuli: what Undo and Redo take on the Stimulus Library.
    #[must_use]
    pub fn next_project_step_is_stimulus_library(&self, undo: bool) -> bool {
        let stack = if undo {
            &self.project_design_history.undo
        } else {
            &self.project_design_history.redo
        };
        stack
            .last()
            .is_some_and(|record| matches!(record.body, ProjectDesignBody::StimulusLibrary(_)))
    }

    /// Drop every change to the stimuli from the project's history, both
    /// ways, as opening a project drops them all: a revert put the library
    /// back as it was saved, so none of them stands on what it left, and
    /// Undo would stop at the first instead of reaching the steps under it.
    pub fn forget_stimulus_steps(&mut self) {
        let history = &mut self.project_design_history;
        for stack in [&mut history.undo, &mut history.redo] {
            stack.retain(|record| !matches!(record.body, ProjectDesignBody::StimulusLibrary(_)));
        }
    }
}

/// The sentence a read-only project answers a library change with.
const READ_ONLY: &str = "The project is open read-only, so its stimuli cannot be changed.";

impl StimulusLibraryRecord {
    pub(super) fn description(&self) -> &str {
        &self.description
    }

    pub(super) fn after_design_matches(&self, state: &Model) -> bool {
        self.stands_on(state, true)
    }

    pub(super) fn before_design_matches(&self, state: &Model) -> bool {
        self.stands_on(state, false)
    }

    pub(super) fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        if state.safe_mode.project_read_only() {
            return Err(READ_ONLY.to_owned());
        }
        self.consequence_refusal(state, operation == "redone")
            .map_or(Ok(()), Err)
    }

    pub(super) fn apply_before(&mut self, state: &mut Model) -> Result<(), String> {
        self.cross(state, false)
    }

    pub(super) fn apply_after(&mut self, state: &mut Model) -> Result<(), String> {
        self.cross(state, true)
    }

    /// Take the step `forward` (redo) or back (undo), when it still stands on
    /// what its last move left.
    fn cross(&self, state: &mut Model, forward: bool) -> Result<(), String> {
        let operation = if forward { "redone" } else { "undone" };
        if !self.stands_on(state, !forward) {
            return Err(format!(
                "The stimulus change cannot be {operation} because the stimuli or the sources \
                 it changed have changed since."
            ));
        }
        self.validate_mutation(state, operation)?;
        if forward {
            for (written, file) in self.files.iter().enumerate() {
                if let Err(refusal) = file.write() {
                    remove_unread(state, &self.files[..written]);
                    return Err(format!("The stimulus change cannot be redone: {refusal}"));
                }
            }
            self.write(state, true);
        } else {
            self.write(state, false);
            self.remove_files(state);
        }
        Ok(())
    }

    /// Take away the files this step wrote, those still holding what it
    /// wrote and read by no stimulus the project holds now.
    fn remove_files(&self, state: &Model) {
        remove_unread(state, &self.files);
    }

    /// Whether the library and every source and test this step rewrote are
    /// as the step left them on its `after` side (or its `before` side).
    fn stands_on(&self, state: &Model, after: bool) -> bool {
        let library = if after { &self.after } else { &self.before };
        state.workspace.content.stimulus_library == *library
            && self.sources.iter().all(|change| {
                let drive = if after { &change.after } else { &change.before };
                placed_source(state, &change.document, change.component_id)
                    .is_some_and(|placed| SourceDrive::of(&placed) == *drive)
            })
            && self.choices.iter().all(|change| {
                let choices = if after { &change.after } else { &change.before };
                state
                    .workspace
                    .content
                    .plan_data(change.test)
                    .is_some_and(|payload| payload.stimulus_choices == *choices)
            })
    }

    /// Why moving to the `forward` side (or back) would leave a design that
    /// does not run: a stimulus leaving the library that a source or a test
    /// this step does not rewrite still follows or chooses, or a stimulus in
    /// use changing quantity.
    fn consequence_refusal(&self, state: &Model, forward: bool) -> Option<String> {
        let (from, to) = if forward {
            (&self.before, &self.after)
        } else {
            (&self.after, &self.before)
        };
        for held in from.definitions() {
            let changed_quantity = to.get(held.id()).map(|kept| kept.kind() != held.kind());
            if changed_quantity == Some(false) {
                continue;
            }
            let users = state
                .stimulus_users(held.id())
                .into_iter()
                .filter(|user| !self.rewrites_away(user, held.id(), forward))
                .map(|user| format!("{} in {}", user.reference, user.cell_view.display_path()))
                .collect::<Vec<_>>();
            let tests = state
                .tests_choosing(held.id())
                .into_iter()
                .filter(|choosing| !self.clears_choice(choosing.test, held.id(), forward))
                .map(|choosing| format!("test '{}'", choosing.name))
                .collect::<Vec<_>>();
            let (users, who) = if !users.is_empty() {
                (users, "sources follow")
            } else if !tests.is_empty() {
                (tests, "tests choose")
            } else {
                continue;
            };
            let users = users.join(", ");
            return Some(if changed_quantity == Some(true) {
                format!(
                    "'{}' cannot change between voltage and current while {who} it ({users}).",
                    held.name()
                )
            } else {
                format!(
                    "'{}' cannot be deleted while {who} it ({users}).",
                    held.name()
                )
            });
        }
        None
    }

    /// Whether this step, moving `forward` (or back), rewrites `user` to
    /// follow something other than `stimulus`.
    fn rewrites_away(&self, user: &StimulusUser, stimulus: StimulusId, forward: bool) -> bool {
        self.sources.iter().any(|change| {
            let target = if forward {
                &change.after
            } else {
                &change.before
            };
            change.component_id == user.component_id
                && change
                    .document
                    .key()
                    .eq_ignore_ascii_case(&user.cell_view.key())
                && target.follows != Some(stimulus)
        })
    }

    /// Whether this step, moving `forward` (or back), leaves `test` without
    /// its choice of `stimulus`.
    fn clears_choice(&self, test: SimulationPlanId, stimulus: StimulusId, forward: bool) -> bool {
        self.choices.iter().any(|change| {
            let target = if forward {
                &change.after
            } else {
                &change.before
            };
            change.test == test && target.iter().all(|choice| choice.stimulus != stimulus)
        })
    }

    /// Write this step's `after` side (or its `before` side): the library,
    /// each source and test it rewrote, and every follower of a stimulus
    /// whose type moved redrawn as that type.
    fn write(&self, state: &mut Model, after: bool) {
        let (from, library) = if after {
            (&self.before, &self.after)
        } else {
            (&self.after, &self.before)
        };
        let retyped = library
            .definitions()
            .iter()
            .filter(|held| {
                from.get(held.id())
                    .is_some_and(|was| was.component_type() != held.component_type())
            })
            .map(|held| held.id())
            .collect::<Vec<_>>();
        state.workspace.content.stimulus_library = library.clone();
        for change in &self.sources {
            let drive = if after { &change.after } else { &change.before };
            write_source(state, change, drive);
        }
        // Each test's choices change as a change to the test: its runs are
        // no longer current, and its own Undo cannot reach past this step to
        // bring back a choice of a stimulus the library does not have.
        for change in &self.choices {
            let choices = if after { &change.after } else { &change.before };
            state.rewrite_test_choices(
                change.test,
                choices,
                "A stimulus this test chooses changed in the library.",
            );
        }
        for stimulus in retyped {
            state.retype_followers(stimulus);
        }
    }
}

/// Remove each of `files` that still holds the bytes kept there and that no
/// stimulus `state` holds reads.
fn remove_unread(state: &Model, files: &[KeptFile]) {
    let root = state.workspace.content.project.data_root();
    let read: Vec<std::path::PathBuf> = state
        .workspace
        .content
        .stimulus_library
        .definitions()
        .iter()
        .filter(|stimulus| stimulus.reads_a_file())
        .map(|stimulus| {
            crate::simulation::table_route::resolved(&stimulus.file_reference(), root).into()
        })
        .collect();
    for file in files {
        if file.is_there() && !read.iter().any(|path| path == file.path()) {
            // A file that cannot be removed stays, read by nothing.
            let _ = std::fs::remove_file(file.path());
        }
    }
}

/// The source `component_id` as `document` holds it, read where
/// [`Model::stimulus_users`] reads it: the drawing in front while it is that
/// cell view's schematic, else the workspace's copy. A cell's symbol in front
/// keeps its schematic loaded, but that copy is not the one saved or
/// netlisted.
fn placed_source(state: &Model, document: &CellViewRef, component_id: u64) -> Option<Component> {
    let key = document.key();
    state
        .schematic_documents()
        .into_iter()
        .find(|(held, _)| held.key().eq_ignore_ascii_case(&key))?
        .1
        .components
        .iter()
        .find(|component| component.id == component_id)
        .cloned()
}

/// Write `drive` onto the source `change` names in the workspace's copy of
/// its cell view, which the save and the netlist read, and in the loaded
/// drawing too when it is that cell view's, as a follower's retype does; mark
/// the view unsaved.
fn write_source(state: &mut Model, change: &SourceChange, drive: &SourceDrive) {
    let SourceDrive {
        kind,
        value,
        params,
        follows,
    } = drive;
    let key = change.document.key();
    if let Some(mut buffer) = state.workspace.schematic_editor_mut(&key) {
        buffer
            .editor
            .set_source_drive(change.component_id, *kind, value, params, *follows);
    }
    if state.workspace.content.active_schematic_reference() == change.document {
        state
            .schematic
            .set_source_drive(change.component_id, *kind, value, params, *follows);
    }
    for open in &mut state.workspace.content.open_views {
        if open.reference.key().eq_ignore_ascii_case(&key) {
            open.dirty = true;
        }
    }
}
