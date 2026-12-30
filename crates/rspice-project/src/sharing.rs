//! A project for another person: without what only this computer and the
//! person at it have, and without the models and results left out of it.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rspice_design::schematic::change::{Change, DrawnObject, Settings};
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::owned::Schematic;
use rspice_formats::project_results::{
    KeptResult, PersistedField, ProjectAnalysisResult, ProjectSimulationRun,
};
use rspice_model_library::{ModelSourceAuthority, is_portable_absolute_path};
use rspice_results::analysis_payload::AnalysisResultPayload;
use rspice_results::visualization_document::{KeptNames, KeptRun, SavedPane, WorkingViewSource};
use rspice_vocabulary::product::{AnalysisInstanceId, ContentDigest, DatasetId};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::file_names::{name_files_only, without_folders};
use crate::model_file_paths::BESIDE_PROJECT_FOLDER;
use crate::{ProjectFile, ProjectIoError, ProjectModelLibrary};

impl ProjectFile {
    /// Takes out the folders of this computer, edits not saved, the page the
    /// project is published as, the project of the cloud that it is, and the
    /// names of the people who worked on it.
    /// Libraries kept in folders of their own are put in the project, since
    /// the folders do not go with it.
    pub fn leave_this_computer(&mut self) -> Result<(), ProjectIoError> {
        self.workspace
            .leave_this_computer()
            .map_err(|error| ProjectIoError::InvalidData(error.to_string()))?;
        self.simulation_results_warning = None;
        self.load_repairs.clear();
        self.unsaved_library_files.clear();
        self.unsaved_model_edit = None;
        self.path_variables.clear();
        let referenced: Vec<String> = (self.libraries.references())
            .map(|reference| reference.name.clone())
            .collect();
        for name in referenced {
            self.libraries.remove_reference(&name);
        }
        self.libraries.sanitize_views_for_persistence();
        let models = self.execution_context.iter_mut();
        for library in models.flat_map(|context| &mut context.model_libraries) {
            library.leave_this_computer();
        }
        let results = std::mem::take(&mut self.simulation_results);
        *self = files_by_name(self)?;
        self.simulation_results = results;
        let mut decks = OneFolder::default();
        let mut renamed = HashMap::new();
        for run in self.simulation_results.runs.iter_mut() {
            let deck = run.facts.as_ref().map(|facts| facts.deck.clone());
            leave_this_computer(run)?;
            if let Some(facts) = &mut run.facts
                && let Some(deck) = deck.filter(|deck| !deck.is_empty())
            {
                facts.deck = decks.name(Path::new(&deck));
                renamed.insert(
                    WorkingViewSource::of_deck(&deck),
                    WorkingViewSource::of_deck(&facts.deck),
                );
            }
        }
        for view in &mut self.workspace.visualization_documents {
            if let Some(source) = view.working_view().and_then(|held| renamed.get(&held)) {
                view.follow_renamed_deck(*source);
            }
        }
        Ok(())
    }

    /// Takes the text and the values of a model file out of the project. The
    /// project still names the file, and reads it where the person who opens
    /// the project puts it: beside the project file.
    pub fn leave_out_model_file(&mut self, library: &str) {
        let models = self.execution_context.iter_mut();
        for library in models
            .flat_map(|context| &mut context.model_libraries)
            .filter(|held| held.name == library)
        {
            let name = library.root_path.as_deref().map_or_else(
                || library.name.clone(),
                |path| file_name(&path.to_string_lossy()).to_owned(),
            );
            library.root_path = Some(PathBuf::from(format!("{BESIDE_PROJECT_FOLDER}/{name}")));
            library.source_authority = ModelSourceAuthority::External;
            library.leave_out_text();
        }
    }

    /// Keeps of each result what `keep` answers, with the views of it, and
    /// nothing a run says of itself besides. A document that somebody saved
    /// keeps only its `panes`.
    pub fn keep_results(
        &mut self,
        keep: impl Fn(&ProjectSimulationRun, &ProjectAnalysisResult) -> Option<KeptResult>,
        panes: &HashSet<SavedPane>,
    ) -> Result<(), String> {
        let results = &mut *self.simulation_results;
        results.runs.left_out.clear();
        results.executed_decks = Default::default();
        results.imported_transient_checkpoints = Default::default();
        let mut reduced = HashSet::new();
        for run in results.runs.iter_mut() {
            let kept: Vec<Option<KeptResult>> = (run.analyses.iter())
                .map(|analysis| keep(run, analysis))
                .collect();
            run.note.clear();
            let is_whole = kept.iter().all(Option::is_some);
            let mut has_all_signals = true;
            let mut kept = kept.into_iter();
            run.analyses
                .retain_mut(|analysis| match kept.next().flatten() {
                    Some(KeptResult::Signals(signals)) => {
                        if analysis.keep_signals(&signals) {
                            has_all_signals = false;
                            reduced.extend(ids(analysis));
                        }
                        true
                    }
                    Some(KeptResult::Whole) => true,
                    None => false,
                });
            if is_whole && has_all_signals || run.analyses.is_empty() {
                continue;
            }
            if !is_whole {
                forget_left_out_tasks(run);
            }
            rspice_formats::project_results::seal_project_result_digests(run)?;
        }
        results.runs.retain(|run| !run.analyses.is_empty());
        let held: HashSet<_> = (results.runs.iter())
            .filter_map(|run| run.dataset_id)
            .collect();
        results.overlay_dataset_ids.retain(|id| held.contains(id));
        results
            .overlaid_signals
            .retain(|signal| held.contains(&signal.analysis().dataset_id()));
        if results
            .active_dataset_id
            .is_none_or(|id| !held.contains(&id))
        {
            let first = results.runs.iter().next();
            let ids = first.map(|run| (run.run_id, run.dataset_id));
            (results.active_run_stable_id, results.active_dataset_id) = ids.unwrap_or_default();
            results.active_analysis_sequence = None;
        }
        let kept: HashMap<DatasetId, KeptRun> = (results.runs.iter())
            .filter_map(|run| kept_run(run, &reduced))
            .collect();
        (self.workspace.visualization_documents)
            .retain_mut(|view| view.keep_results(&kept, panes).unwrap_or(false));
        self.result_signal_sets.clear();
        self.result_expressions.clear();
        Ok(())
    }
}

/// One drawing of a project, as the project for another person holds it.
pub fn drawing_for_another_person(drawing: &Schematic) -> Result<Schematic, ProjectIoError> {
    let mut shared = Schematic::from_document(drawing.document().clone());
    shared.forget_waiver_authors();
    files_by_name(&shared)
}

/// What somebody did to a drawing of a project, as it goes into the drawing
/// that another person holds.
pub fn change_for_another_person(change: &Change) -> Result<Change, ProjectIoError> {
    let mut shared = change.clone();
    for one in shared.objects_mut() {
        for placed in one.before.iter_mut().chain(&mut one.after) {
            placed.object = files_by_name(&placed.object)?;
        }
    }
    if let Some((before, after)) = shared.settings_mut() {
        for settings in [before, after] {
            settings.waivers.forget_authors();
        }
    }
    shared.drop_unchanged();
    Ok(shared)
}

/// What another person did to what was shared of the drawing `mine`, as it
/// goes into `mine`. What they left alone stays as `mine` has it, with what
/// they do not see: the folder of a file, or who accepted a finding. A file
/// that they name has no folder either, so that nobody can make this computer
/// open one that lies elsewhere.
pub fn change_by_another_person(
    mut change: Change,
    mine: &SchematicDocument,
) -> Result<Change, ProjectIoError> {
    let here = change.found_in(mine);
    for one in change.objects_mut() {
        for placed in one.before.iter_mut().chain(&mut one.after) {
            placed.object = files_by_name(&placed.object)?;
        }
        let Some(here) = here.get(&one.id) else {
            continue;
        };
        let shared: DrawnObject = files_by_name(here)?;
        for placed in one.before.iter_mut().chain(&mut one.after) {
            placed.object = with_mine(&placed.object, &shared, here)?;
        }
    }
    if let Some((before, after)) = change.settings_mut() {
        let here = Settings::of(mine);
        let mut shared = here.clone();
        shared.waivers.forget_authors();
        for settings in [before, after] {
            *settings = with_mine(settings, &shared, &here)?;
        }
    }
    Ok(change)
}

/// `theirs`, with `mine` wherever it still is what was `shared` of that.
fn with_mine<T: Clone + PartialEq + Serialize + DeserializeOwned>(
    theirs: &T,
    shared: &T,
    mine: &T,
) -> Result<T, ProjectIoError> {
    if theirs == shared {
        return Ok(mine.clone());
    }
    if shared == mine {
        return Ok(theirs.clone());
    }
    let value = |held: &T| {
        serde_json::to_value(held)
            .map_err(|error| ProjectIoError::SerializeError(error.to_string()))
    };
    let mut merged = value(theirs)?;
    keep(&mut merged, &value(shared)?, &value(mine)?);
    serde_json::from_value(merged).map_err(|error| ProjectIoError::InvalidData(error.to_string()))
}

/// Put `mine` back wherever `drawn` still is what was `shared` of it.
fn keep(drawn: &mut Value, shared: &Value, mine: &Value) {
    if drawn == shared {
        *drawn = mine.clone();
        return;
    }
    match (drawn, shared, mine) {
        (Value::Object(drawn), Value::Object(shared), Value::Object(mine)) => {
            for (field, value) in drawn {
                if let (Some(shared), Some(mine)) = (shared.get(field), mine.get(field)) {
                    keep(value, shared, mine);
                }
            }
        }
        (Value::Array(drawn), Value::Array(shared), Value::Array(mine))
            if shared.len() == mine.len() =>
        {
            let id = |value: &Value| value.get("id").map(Value::to_string);
            let by_id: BTreeMap<String, usize> = (shared.iter().enumerate())
                .filter_map(|(at, value)| Some((id(value)?, at)))
                .collect();
            for value in drawn {
                let at = match id(value) {
                    Some(id) => by_id.get(&id).copied(),
                    None => shared.iter().position(|shared| shared == value),
                };
                if let Some(at) = at {
                    keep(value, &shared[at], &mine[at]);
                }
            }
        }
        _ => {}
    }
}

/// Makes one run of a project what the project for another person holds.
pub fn result_for_another_person(run: &mut ProjectSimulationRun) -> Result<(), ProjectIoError> {
    leave_this_computer(run)
}

/// The analysis that made a result, and the one of the test it stands for.
fn ids(result: &ProjectAnalysisResult) -> impl Iterator<Item = AnalysisInstanceId> + use<> {
    let from = result.provenance.as_ref();
    let made = from.map(|from| from.source_instance_id);
    let authored = from.and_then(|from| from.authored_source_instance_id);
    made.into_iter().chain(authored)
}

/// The run as the views of it read it. `reduced` are the analyses that lost
/// some of their signals.
fn kept_run(
    run: &ProjectSimulationRun,
    reduced: &HashSet<AnalysisInstanceId>,
) -> Option<(DatasetId, KeptRun)> {
    let PersistedField::Value(content_digest) = run.dataset_content_digest else {
        return None;
    };
    let mut names: HashMap<AnalysisInstanceId, HashSet<String>> = HashMap::new();
    for result in &run.analyses {
        for id in ids(result).filter(|id| reduced.contains(id)) {
            names.entry(id).or_default().extend(signals_of(result));
        }
    }
    let signals = names.into_iter();
    Some((
        run.dataset_id?,
        KeptRun {
            content_digest,
            analyses: run.analyses.iter().flat_map(ids).collect(),
            signals: signals
                .map(|(id, names)| (id, KeptNames::new(names)))
                .collect(),
        },
    ))
}

/// The names that a view knows the signals of `result` by.
fn signals_of(result: &ProjectAnalysisResult) -> Vec<String> {
    let columns = result.waveforms.iter().map(|column| column.name.clone());
    let mut names: Vec<String> = columns.collect();
    if let Some(AnalysisResultPayload::TransientEvents {
        digital_traces,
        real_traces,
        digital_buses,
        ..
    }) = result.result_payload.as_ref()
    {
        names.extend((digital_traces.iter()).map(|trace| format!("D({})", trace.node_name)));
        names.extend((real_traces.iter()).map(|trace| format!("E({})", trace.node_name)));
        for bus in digital_buses {
            names.push(format!("D({})", bus.name));
            names.push(format!("D({}[{}:{}])", bus.name, bus.msb, bus.lsb));
        }
    }
    names
}

/// `held` with every file it names in a text named without its folders.
fn files_by_name<T: Serialize + DeserializeOwned>(held: &T) -> Result<T, ProjectIoError> {
    let mut value = serde_json::to_value(held)
        .map_err(|error| ProjectIoError::SerializeError(error.to_string()))?;
    name_files_only(&mut value);
    serde_json::from_value(value).map_err(|error| ProjectIoError::InvalidData(error.to_string()))
}

fn leave_this_computer(run: &mut ProjectSimulationRun) -> Result<(), ProjectIoError> {
    run.log = Default::default();
    run.facts = files_by_name(&run.facts)?;
    run.setup = files_by_name(&run.setup)?;
    let mut changed = false;
    for analysis in &mut run.analyses {
        let source = match &mut analysis.import_source {
            PersistedField::Value(source) => Some(&mut source.source_name),
            PersistedField::Missing | PersistedField::Null => None,
        };
        for text in source.into_iter().chain(&mut analysis.error_message) {
            if let Cow::Owned(named) = without_folders(text) {
                *text = named;
                changed = true;
            }
        }
    }
    if changed {
        rspice_formats::project_results::seal_project_result_digests(run)
            .map_err(ProjectIoError::InvalidData)?;
    }
    Ok(())
}

/// Takes the tasks whose results are left out of `run` out of its account of
/// what it ran, and out of what the results kept say they were made from.
fn forget_left_out_tasks(run: &mut ProjectSimulationRun) {
    let kept: HashSet<_> = (run.analyses.iter())
        .filter_map(|analysis| analysis.provenance.as_ref())
        .map(|from| from.source_instance_id)
        .collect();
    if let PersistedField::Value(receipt) = &mut run.prepared_receipt {
        (receipt.tasks).retain(|task| kept.contains(&task.source_instance_id));
        for task in &mut receipt.tasks {
            task.dependency_ids.retain(|id| kept.contains(id));
        }
    }
    for from in (run.analyses.iter_mut()).filter_map(|analysis| analysis.provenance.as_mut()) {
        let made_from = from.dependency_ids.len();
        from.dependency_ids.retain(|id| kept.contains(id));
        if from.dependency_ids.len() < made_from {
            from.transient_state = None;
        }
    }
    if (run.analyses.iter()).all(|analysis| analysis.monte_carlo_draws.is_none()) {
        run.monte_carlo_draws.clear();
    }
}

/// The name a file goes by, on any kind of computer.
fn file_name(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if name.is_empty() { "file" } else { name }
}

/// Gives each file a name of its own in one folder.
#[derive(Default)]
struct OneFolder {
    names: HashMap<PathBuf, String>,
    taken: HashSet<String>,
}

impl OneFolder {
    fn place(&mut self, path: &Path) -> PathBuf {
        let name = self.name(path);
        PathBuf::from(format!("{BESIDE_PROJECT_FOLDER}/{name}"))
    }

    fn name(&mut self, path: &Path) -> String {
        match self.names.get(path) {
            Some(name) => name.clone(),
            None => {
                let given = file_name(&path.to_string_lossy()).to_owned();
                let mut name = given.clone();
                let mut number = 2;
                while !self.taken.insert(name.to_lowercase()) {
                    name = format!("{number}-{given}");
                    number += 1;
                }
                self.names.insert(path.to_path_buf(), name.clone());
                name
            }
        }
    }
}

impl ProjectModelLibrary {
    fn leave_this_computer(&mut self) {
        if self.source_authority.is_project_owned() {
            return;
        }
        self.name_includes_by_file();
        let mut folder = OneFolder::default();
        self.map_source_paths(|path| folder.place(path));
        for skipped in &mut self.skipped_definitions {
            if let Some(path) = skipped.file.as_mut() {
                *path = PathBuf::from(file_name(&path.to_string_lossy()));
            }
        }
    }

    /// Names every file the text reads by a full path by its file name, in
    /// the text as well: the file stands beside the one that reads it.
    fn name_includes_by_file(&mut self) {
        let mut rewritten = HashMap::<PathBuf, ContentDigest>::new();
        for content in &mut self.source_contents {
            let Ok(mut text) = content.bytes.read().map(str::to_owned) else {
                continue;
            };
            let mut changed = false;
            for edge in &mut self.source_edges {
                let full = Path::new(&edge.requested_path);
                if edge.owner != content.path || !is_portable_absolute_path(full) {
                    continue;
                }
                let name = file_name(&edge.requested_path).to_owned();
                text = text.replace(&edge.requested_path, &name);
                edge.requested_path = name;
                changed = true;
            }
            if changed {
                content.bytes = text.into_bytes().into();
                rewritten.insert(content.path.clone(), content.bytes.digest());
            }
        }
        for pin in &mut self.source_closure {
            if let Some(digest) = rewritten.get(&pin.path) {
                pin.digest = *digest;
            }
        }
        if let ModelSourceAuthority::RetainedImport { digest, .. } = &mut self.source_authority
            && let Some(root) = self.root_path.as_ref().and_then(|root| rewritten.get(root))
        {
            *digest = *root;
        }
    }

    /// Holds nothing of its file but where it is.
    pub(crate) fn leave_out_text(&mut self) {
        self.source_closure.clear();
        self.source_contents.clear();
        self.source_edges.clear();
        self.models.clear();
        self.top_level_models.clear();
        self.section_models.clear();
        self.subcircuits.clear();
        self.model_definition_metadata.clear();
        self.datasheets.clear();
        self.corners.clear();
        self.declared_sections.clear();
        self.skipped_definitions.clear();
    }
}
