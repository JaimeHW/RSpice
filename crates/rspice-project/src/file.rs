//! Canonical project records, bounded decoding, load repairs and validation.

use crate::results::*;
use crate::{ProjectExecutionContext, ProjectLibraries, ProjectWorkspace};
use rspice_design::{
    configuration_set::ConfigurationSet,
    library::ViewType,
    project_sources::{CanonicalCellViewOwnerKey, canonical_cell_view_owner_key},
};
use rspice_design_model::cell_view::{CellViewRef, validate_cell_view_name_segment};
use rspice_model_library::lookup::NamedAs;
use rspice_model_library::shipped::{KeptDevice, device_kept};
use rspice_results::provenance::AnalysisResultSourceDomain;
use rspice_vocabulary::hierarchy_path::{InstancePath, InstancePathPattern, PatternSegment};
use rspice_vocabulary::product::{
    AnalysisInstanceId, DerivedAnalysisIdentity, ObjectRevision, RunId, SimulationPlanId,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug)]
struct ValidatedLibraryView {
    reference: CellViewRef,
    view_type: ViewType,
}

#[derive(Debug, Default)]
struct ValidatedLibraryIndex {
    exact: HashMap<String, ValidatedLibraryView>,
    canonical: HashMap<CanonicalCellViewOwnerKey, String>,
}

impl ValidatedLibraryIndex {
    fn get_exact(&self, key: &str) -> Option<&ValidatedLibraryView> {
        self.exact.get(key)
    }

    fn get_owner(&self, reference: &CellViewRef) -> Option<&ValidatedLibraryView> {
        let key =
            canonical_cell_view_owner_key(&reference.library, &reference.cell, &reference.view);
        self.canonical
            .get(&key)
            .and_then(|exact| self.exact.get(exact))
    }
}

/// How many repaired identities a load warning spells out before it says
/// "and N more". A warning nobody finishes reading has repaired nothing.
const MAX_NAMED_LOAD_REPAIRS: usize = 8;

/// The first edge that closes a loop in the instantiation graph, as
/// `(owner, master)` positions into the same node list the edges index.
fn first_instantiation_back_edge(edges: &[Vec<usize>]) -> Option<(usize, usize)> {
    const UNVISITED: u8 = 0;
    const ON_PATH: u8 = 1;
    const SETTLED: u8 = 2;

    let mut color = vec![UNVISITED; edges.len()];
    for start in 0..edges.len() {
        if color[start] != UNVISITED {
            continue;
        }
        color[start] = ON_PATH;
        let mut stack = vec![(start, 0_usize)];
        while let Some((owner, next_index)) = stack.pop() {
            let Some(master) = edges[owner].get(next_index).copied() else {
                color[owner] = SETTLED;
                continue;
            };
            stack.push((owner, next_index + 1));
            match color[master] {
                UNVISITED => {
                    color[master] = ON_PATH;
                    stack.push((master, 0));
                }
                ON_PATH => return Some((owner, master)),
                _ => {}
            }
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl ProjectVersion {
    pub const fn current() -> Self {
        Self {
            major: 1,
            minor: 0,
            patch: 0,
        }
    }

    pub fn is_compatible(self) -> bool {
        self.major == Self::current().major
    }
}

impl Default for ProjectVersion {
    fn default() -> Self {
        Self::current()
    }
}

impl std::fmt::Display for ProjectVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectFile {
    pub version: ProjectVersion,
    pub workspace: ProjectWorkspace,
    pub libraries: ProjectLibraries,
    #[serde(default, skip_serializing_if = "ProjectSimulationResults::is_empty")]
    pub simulation_results: ProjectSimulationResults,
    /// The reader's saved signal sets, in the order the browser lists them.
    /// What the reader made of a run is its view's, among the workspace's
    /// visualization documents.
    #[serde(
        default,
        rename = "result_signal_sets",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub result_signal_sets: Vec<rspice_results::result_presentation::SignalSet>,
    /// Authoritative execution inputs. Absent only in projects written before
    /// project-owned simulation plans were introduced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_context: Option<ProjectExecutionContext>,
    #[serde(skip)]
    pub simulation_results_warning: Option<String>,
    /// What opening this project had to repair before it could be worked in,
    /// such as what the hierarchical placements had to give up to address
    /// anything. Like the results warning it describes this load rather than
    /// the project, so it is never written back.
    #[serde(skip)]
    pub load_repair_warning: Option<String>,
    /// Edits to libraries kept in folders of their own not yet saved to
    /// their folders: held by a recovery checkpoint and a copy made of one,
    /// and by a project saved while such a library could not be read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsaved_library_files: Vec<crate::UnsavedLibraryFile>,
    /// The model being edited in the Models workspace with changes not
    /// saved: held by a recovery checkpoint and a copy made of one, never by
    /// a save.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsaved_model_edit: Option<crate::UnsavedModelEdit>,
    /// The path variables Preferences defined when the project was taken
    /// to be saved: a linked model file under one is written as `$NAME/...`.
    /// They are this computer's, so they are never written.
    #[serde(skip)]
    pub path_variables: std::collections::BTreeMap<String, String>,
}

impl ProjectFile {
    pub fn new(workspace: ProjectWorkspace, libraries: ProjectLibraries) -> Self {
        Self {
            version: ProjectVersion::current(),
            workspace,
            libraries,
            simulation_results: ProjectSimulationResults::default(),
            result_signal_sets: Vec::new(),
            execution_context: None,
            simulation_results_warning: None,
            load_repair_warning: None,
            unsaved_library_files: Vec::new(),
            unsaved_model_edit: None,
            path_variables: std::collections::BTreeMap::new(),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn new_with_simulation_results(
        workspace: ProjectWorkspace,
        libraries: ProjectLibraries,
        simulation_results: ProjectSimulationResults,
    ) -> Self {
        Self {
            version: ProjectVersion::current(),
            workspace,
            libraries,
            simulation_results,
            result_signal_sets: Vec::new(),
            execution_context: None,
            simulation_results_warning: None,
            load_repair_warning: None,
            unsaved_library_files: Vec::new(),
            unsaved_model_edit: None,
            path_variables: std::collections::BTreeMap::new(),
        }
    }

    pub fn new_with_execution_context(
        mut workspace: ProjectWorkspace,
        libraries: ProjectLibraries,
        simulation_results: ProjectSimulationResults,
        execution_context: ProjectExecutionContext,
    ) -> Self {
        workspace.seed_plan_data(&execution_context.simulation_plan);
        Self {
            version: ProjectVersion::current(),
            workspace,
            libraries,
            simulation_results,
            result_signal_sets: Vec::new(),
            execution_context: Some(execution_context),
            simulation_results_warning: None,
            load_repair_warning: None,
            unsaved_library_files: Vec::new(),
            unsaved_model_edit: None,
            path_variables: std::collections::BTreeMap::new(),
        }
    }

    /// Attach the reader's saved signal sets to a snapshot.
    #[must_use]
    pub fn with_result_signal_sets(
        mut self,
        signal_sets: Vec<rspice_results::result_presentation::SignalSet>,
    ) -> Self {
        self.result_signal_sets = signal_sets;
        self
    }

    pub fn validate(&self) -> Result<(), ProjectIoError> {
        if !self.version.is_compatible() {
            return Err(ProjectIoError::IncompatibleVersion {
                file_version: self.version,
                app_version: ProjectVersion::current(),
            });
        }
        self.workspace
            .project
            .validate()
            .map_err(|error| ProjectIoError::InvalidData(error.to_string()))?;
        self.workspace
            .validate_simulation_configuration()
            .map_err(|error| ProjectIoError::InvalidData(error.to_string()))?;
        let view_index = self.validate_library_tree()?;
        self.validate_project_source_owners(&view_index)?;
        self.validate_workspace_references(&view_index)?;
        if let Some(context) = &self.execution_context {
            context.validate().map_err(|error| {
                ProjectIoError::InvalidData(format!("execution context is invalid: {error}"))
            })?;
        }
        self.validate_simulation_configuration_references()?;
        Ok(())
    }

    /// Bring every hierarchical placement in the loaded workspace back to
    /// something that addresses the project it arrived in, and say what that
    /// cost. Never refuses: this returns repairs, not errors.
    ///
    /// It asks whether every instance names a master that exists and whether
    /// the graph closes on itself. A schematic placement outlives the master
    /// it names by design: deleting a cell leaves its placements drawn,
    /// exactly so a reader can see what was lost. Refusing the load would
    /// mean a project that opened yesterday cannot be opened today.
    ///
    /// So a missing master leaves its placements unresolved, an instantiation
    /// loop has the edge that closes it cut, and both are reported to the
    /// reader rather than applied behind their back.
    fn validate_schematic_instance_masters(&mut self) -> Vec<String> {
        let mut repairs = Vec::new();
        let mut missing = Vec::new();
        for schematic in self.workspace.schematic_buffers.values_mut() {
            missing.extend(schematic.revalidate_instance_bindings(self.libraries.catalog()));
        }
        missing.sort_unstable();
        missing.dedup();
        if !missing.is_empty() {
            let named = missing
                .iter()
                .take(MAX_NAMED_LOAD_REPAIRS)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            let rest = missing.len().saturating_sub(MAX_NAMED_LOAD_REPAIRS);
            let tail = if rest > 0 {
                format!(" and {rest} more")
            } else {
                String::new()
            };
            repairs.push(format!(
                "Instances in this project name masters it no longer holds ({named}{tail}). They were opened unresolved, so nothing netlists them until those masters exist again."
            ));
        }
        repairs.extend(self.cut_schematic_instantiation_cycles());
        repairs
    }

    /// Cut every edge that makes the schematic hierarchy close on itself, and
    /// name both ends of each one. Cutting one edge can expose another, so
    /// this runs until the graph is acyclic.
    fn cut_schematic_instantiation_cycles(&mut self) -> Vec<String> {
        // Sorted so which edge a loop loses is a property of the project, not
        // of a hash order that changes between runs.
        let mut owners = self
            .workspace
            .schematic_buffers
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        owners.sort_unstable();
        let index = owners
            .iter()
            .enumerate()
            .map(|(position, key)| (key.clone(), position))
            .collect::<HashMap<_, _>>();
        let mut edges = owners
            .iter()
            .map(|key| {
                let mut masters = self.workspace.schematic_buffers[key]
                    .document()
                    .components
                    .iter()
                    .filter_map(|component| component.library_cell.as_ref())
                    .filter_map(|binding| {
                        index
                            .get(
                                &CellViewRef::new(&binding.library, &binding.cell, &binding.view)
                                    .key(),
                            )
                            .copied()
                    })
                    .collect::<Vec<_>>();
                masters.sort_unstable();
                masters.dedup();
                masters
            })
            .collect::<Vec<_>>();

        let mut repairs = Vec::new();
        while let Some((owner, master)) = first_instantiation_back_edge(&edges) {
            edges[owner].retain(|candidate| *candidate != master);
            let master_key = owners[master].clone();
            let schematic = self
                .workspace
                .schematic_buffers
                .get_mut(&owners[owner])
                .expect("the buffer the cycle graph was built from remains present");
            schematic.remove_cyclic_master_placements(&master_key);
            repairs.push(format!(
                "'{}' instantiated '{master_key}', which reaches back to it. That placement was removed so the hierarchy can be walked.",
                owners[owner]
            ));
        }
        repairs
    }

    fn validate_simulation_configuration_references(&self) -> Result<(), ProjectIoError> {
        let setup = self
            .execution_context
            .as_ref()
            .map(|context| &context.simulation_plan);
        let find_plan = |plan_id: SimulationPlanId| {
            setup.and_then(|setup| {
                setup
                    .analysis_plan
                    .as_ref()
                    .filter(|plan| plan.id() == plan_id)
                    .or_else(|| {
                        setup
                            .inactive_plans()
                            .iter()
                            .find(|plan| plan.id() == plan_id)
                            .map(rspice_simulation_contract::plan_catalog::StoredSimulationPlan::analysis_plan)
                    })
            })
        };

        for record in &self.workspace.simulation_plan_payloads {
            let plan_id = record.plan_id;
            let plan = find_plan(plan_id).ok_or_else(|| {
                ProjectIoError::InvalidData(format!(
                    "workspace.simulation_plan_payloads[{plan_id}] has no owning simulation plan"
                ))
            })?;
            for (index, output) in record.payload.saved_outputs.iter().enumerate() {
                if let rspice_simulation_contract::saved_output::SavedOutputCompatibility::Chosen {
                    analyses,
                } = &output.compatible_analyses
                    && let Some(analysis_id) = analyses
                        .iter()
                        .find(|analysis| plan.instance(**analysis).is_none())
                {
                    return Err(ProjectIoError::InvalidData(format!(
                        "workspace.simulation_plan_payloads[{plan_id}].saved_outputs[{index}].compatible_analyses.analysis_id references analysis {analysis_id}, which is absent from its owning plan"
                    )));
                }
            }
            for (index, specification) in
                record.payload.specification_definitions.iter().enumerate()
            {
                if let Some(analysis_id) = specification.producing_analysis
                    && plan.instance(analysis_id).is_none()
                {
                    return Err(ProjectIoError::InvalidData(format!(
                        "workspace.simulation_plan_payloads[{plan_id}].specification_definitions[{index}].producing_analysis references analysis {analysis_id}, which is absent from its owning plan"
                    )));
                }
            }
            for (index, tolerance) in record.payload.regression_tolerances.iter().enumerate() {
                if tolerance.target.source_domain
                    == rspice_results::provenance::AnalysisResultSourceDomain::SimulationPlan
                    && plan.instance(tolerance.target.source_instance_id).is_none()
                {
                    return Err(ProjectIoError::InvalidData(format!(
                        "workspace.simulation_plan_payloads[{plan_id}].regression_tolerances[{index}].target.source_instance_id references analysis {}, which is absent from its owning plan",
                        tolerance.target.source_instance_id
                    )));
                }
            }
        }

        if let Some(setup) = setup {
            let plan_ids = setup
                .analysis_plan
                .iter()
                .map(rspice_simulation_contract::plan_model::SimulationPlan::id)
                .chain(setup.inactive_plans().iter().map(|plan| plan.id()));
            for plan_id in plan_ids {
                if self.workspace.plan_data(plan_id).is_none() {
                    return Err(ProjectIoError::InvalidData(format!(
                        "simulation plan {plan_id} has no plan-owned configuration payload"
                    )));
                }
            }
        } else if !self.workspace.simulation_plan_payloads.is_empty() {
            return Err(ProjectIoError::InvalidData(
                "simulation plan payloads are present without an execution context".to_owned(),
            ));
        }
        Ok(())
    }

    /// Forget each regression baseline that is not a run of `results` fit to be one, and say
    /// why, so a test never compares with a run the project does not hold.
    fn clear_ineligible_regression_baselines(&mut self) -> Vec<String> {
        let Self {
            workspace,
            simulation_results,
            ..
        } = self;
        workspace
            .simulation_plan_payloads
            .iter_mut()
            .filter_map(|record| {
                let error = Self::check_regression_baseline(simulation_results, record).err()?;
                record.payload.regression_baseline_run = None;
                Some(error)
            })
            .collect()
    }

    fn check_regression_baseline(
        results: &ProjectSimulationResults,
        record: &rspice_simulation_contract::plan_payload::SimulationPlanPayloadRecord,
    ) -> Result<(), String> {
        if let Some(run_id) = record.payload.regression_baseline_run {
            let run = results
                .runs
                .iter()
                .find(|run| run.run_id == Some(run_id))
                .ok_or_else(|| {
                    format!(
                        "simulation plan {} references regression baseline {run_id}, which is absent from retained result history",
                        record.plan_id
                    )
                })?;
            let receipt = run.prepared_receipt.as_ref().ok_or_else(|| {
                format!("regression baseline {run_id} has no current prepared-run authority")
            })?;
            if run.provenance_mode.as_ref() != Some(&ProjectRunProvenanceMode::PreparedTaskBound)
                || receipt.source_domain == AnalysisResultSourceDomain::LegacyUnclassified
            {
                return Err(format!(
                    "regression baseline {run_id} is legacy or unclassified"
                ));
            }
            if receipt.source_domain != AnalysisResultSourceDomain::SimulationPlan
                || receipt.simulation_plan_id != Some(record.plan_id)
            {
                return Err(format!(
                    "regression baseline {run_id} does not belong to simulation plan {}",
                    record.plan_id
                ));
            }
            if run.analyses.len() != receipt.tasks.len()
                || run.analyses.iter().any(|analysis| !analysis.success)
            {
                return Err(format!(
                    "regression baseline {run_id} is incomplete or unsuccessful"
                ));
            }
            if !run.retention.is_pinned() {
                return Err(format!(
                    "regression baseline {run_id} is not pinned against retention pruning"
                ));
            }
        }
        Ok(())
    }

    /// Validate the cross-document edge from retained results to the exact
    /// simulation-plan identity that produced them. Execution context and
    /// result history are independently well-formed documents, but a project
    /// may persist them only as one referentially closed engineering record.
    ///
    /// Closure is over *authored* instances, and a run may dispatch more tasks
    /// than the plan authored — see [`authored_instance_for_task`] for the one
    /// rule that closes a derived task over the instance it derived from.
    ///
    /// A run that fails it, or its own check, is left out of the history, never the others with
    /// it. What was refused, in order.
    pub fn leave_out_refused_runs(
        simulation_results: &mut ProjectSimulationResults,
        simulation_plan: Option<&rspice_simulation_contract::setup_state::SimulationSetup>,
        project_revision: ObjectRevision,
    ) -> Vec<RefusedRun> {
        simulation_results.leave_out_refused_runs(|run_idx, run| {
            Self::check_run_plan_references(run_idx, run, simulation_plan, project_revision)
        })
    }

    fn leave_out_own_refused_runs(&mut self) -> Vec<RefusedRun> {
        Self::leave_out_refused_runs(
            &mut self.simulation_results,
            self.execution_context
                .as_ref()
                .map(|context| &context.simulation_plan),
            self.workspace.project.revision(),
        )
    }

    fn check_run_plan_references(
        run_idx: usize,
        run: &ProjectSimulationRun,
        simulation_plan: Option<&rspice_simulation_contract::setup_state::SimulationSetup>,
        project_revision: ObjectRevision,
    ) -> Result<(), String> {
        if let Some(receipt) = run.prepared_receipt.as_ref() {
            if receipt.project_revision > project_revision {
                return Err(format!(
                    "runs[{run_idx}].prepared_receipt.project_revision {} is newer than project revision {}",
                    receipt.project_revision.get(),
                    project_revision.get()
                ));
            }
            match receipt.source_domain {
                AnalysisResultSourceDomain::SimulationPlan => {
                    let plan_id = receipt.simulation_plan_id.ok_or_else(|| {
                        format!(
                            "runs[{run_idx}].prepared_receipt has simulation-plan provenance without a plan identity"
                        )
                    })?;
                    let plans = simulation_plan.ok_or_else(|| {
                        "simulation-plan result history has no persisted simulation plan".to_owned()
                    })?;
                    let persisted = plans
                        .stable_analysis_plan()
                        .ok()
                        .filter(|plan| plan.id() == plan_id)
                        .or_else(|| {
                            plans
                                .inactive_plans()
                                .iter()
                                .find(|stored| stored.id() == plan_id)
                                .map(|stored| stored.analysis_plan())
                        });
                    let produced_task_ids = run
                        .analyses
                        .iter()
                        .filter_map(|analysis| analysis.provenance.as_ref())
                        .map(|provenance| provenance.source_instance_id)
                        .collect::<HashSet<_>>();
                    let held = TaskHolder {
                        run_idx,
                        run_id: run.run_id,
                        produced_task_ids: &produced_task_ids,
                    };
                    // The plan the run kept as it started, read only for a
                    // task the persisted plan does not account for.
                    let mut kept = None;
                    if persisted.is_none()
                        && kept
                            .get_or_insert_with(|| kept_plan(run, plan_id))
                            .is_none()
                    {
                        return Err(format!(
                            "runs[{run_idx}].prepared_receipt.simulation_plan_id {plan_id} is absent from the persisted plan catalog"
                        ));
                    }
                    for (task_idx, task) in receipt.tasks.iter().enumerate() {
                        let prefix = format!("runs[{run_idx}].prepared_receipt.tasks[{task_idx}]");
                        let authored_id = authored_instance_for_task(&prefix, task)?;
                        let judged = persisted.map_or_else(
                            || {
                                Err(format!(
                                    "runs[{run_idx}].prepared_receipt.simulation_plan_id {plan_id} is absent from the persisted plan catalog"
                                ))
                            },
                            |plan| held.authored_by(plan, &prefix, task, authored_id),
                        );
                        if judged.is_ok() {
                            continue;
                        }
                        // A run of a test or analyses changed since the last
                        // save is held to the plan it was prepared from,
                        // which its record keeps whole as the run started:
                        // its results are kept before the plan is saved, as
                        // ADE keeps a run's results whether or not its state
                        // was saved.
                        let kept = kept.get_or_insert_with(|| kept_plan(run, plan_id));
                        if kept.as_ref().is_some_and(|plan| {
                            held.authored_by(plan, &prefix, task, authored_id).is_ok()
                        }) {
                            continue;
                        }
                        return judged;
                    }
                }
                AnalysisResultSourceDomain::ManualDeck => {
                    if receipt.simulation_plan_id.is_some() {
                        return Err(format!(
                            "runs[{run_idx}].prepared_receipt manual source must not claim a simulation plan"
                        ));
                    }
                    let mut occurrences = HashMap::<u8, usize>::new();
                    for (task_idx, task) in receipt.tasks.iter().enumerate() {
                        // A manual deck authors no plan instance, so there is
                        // nothing for a task of one to be derived from: its
                        // identity comes from the expanded source itself.
                        if task.derived_from.is_some() {
                            return Err(format!(
                                "runs[{run_idx}].prepared_receipt.tasks[{task_idx}] is a manual-deck task and cannot derive from a plan instance"
                            ));
                        }
                        let occurrence = occurrences.entry(task.analysis_kind_tag).or_default();
                        let expected =
                            rspice_vocabulary::product::manual_deck_analysis_instance_id_from_tag(
                                receipt.source_content_digest,
                                task.analysis_kind_tag,
                                *occurrence,
                            );
                        *occurrence += 1;
                        if task.source_instance_id != expected {
                            return Err(format!(
                                "runs[{run_idx}].prepared_receipt.tasks[{task_idx}].source_instance_id is not derived from the retained manual source identity"
                            ));
                        }
                        if task.source_revision != receipt.project_revision {
                            return Err(format!(
                                "runs[{run_idx}].prepared_receipt.tasks[{task_idx}].source_revision does not match the authenticated manual-run project revision"
                            ));
                        }
                    }
                }
                AnalysisResultSourceDomain::LegacyUnclassified => {
                    return Err(format!(
                        "runs[{run_idx}].prepared_receipt cannot use a legacy-unclassified source"
                    ));
                }
            }
        }
        Ok(())
    }

    fn validate_library_tree(&self) -> Result<ValidatedLibraryIndex, ProjectIoError> {
        let mut view_index = ValidatedLibraryIndex::default();
        let mut canonical_libraries = HashMap::new();
        let mut canonical_cells = HashMap::new();
        let mut first_invalid_name = None;
        let mut libraries = self.libraries.libraries_by_key().collect::<Vec<_>>();
        libraries.sort_by_key(|(key, _)| *key);

        for (library_key, library) in libraries {
            if library.name != library_key {
                return Err(ProjectIoError::InvalidData(format!(
                    "library map key '{library_key}' does not match embedded library name '{}'",
                    library.name
                )));
            }
            record_invalid_lcv_name(
                &mut first_invalid_name,
                &format!("library '{library_key}'"),
                library_key,
            );
            let canonical_library = canonical_cell_view_owner_key(library_key, "", "");
            if let Some(existing) =
                canonical_libraries.insert(canonical_library, library_key.to_owned())
            {
                return Err(ProjectIoError::InvalidData(format!(
                    "library tree contains canonical library identity collision between '{existing}' and '{library_key}'"
                )));
            }

            let mut cells = library.cells.iter().collect::<Vec<_>>();
            cells.sort_by_key(|(key, _)| *key);
            for (cell_key, cell) in cells {
                if cell.name != *cell_key {
                    return Err(ProjectIoError::InvalidData(format!(
                        "cell map key '{library_key}/{cell_key}' does not match embedded cell name '{}'",
                        cell.name
                    )));
                }
                record_invalid_lcv_name(
                    &mut first_invalid_name,
                    &format!("cell '{library_key}/{cell_key}'"),
                    cell_key,
                );
                let canonical_cell = canonical_cell_view_owner_key(library_key, cell_key, "");
                if let Some(existing) =
                    canonical_cells.insert(canonical_cell, format!("{library_key}/{cell_key}"))
                {
                    return Err(ProjectIoError::InvalidData(format!(
                        "library tree contains canonical cell identity collision between '{existing}' and '{library_key}/{cell_key}'"
                    )));
                }

                let mut views = cell.views.iter().collect::<Vec<_>>();
                views.sort_by_key(|(key, _)| *key);
                for (view_key, view) in views {
                    if view.name != *view_key {
                        return Err(ProjectIoError::InvalidData(format!(
                            "view map key '{library_key}/{cell_key}/{view_key}' does not match embedded view name '{}'",
                            view.name
                        )));
                    }
                    record_invalid_lcv_name(
                        &mut first_invalid_name,
                        &format!("view '{library_key}/{cell_key}/{view_key}'"),
                        view_key,
                    );

                    let reference = CellViewRef::new(library_key, cell_key, view_key);
                    let key = reference.key();
                    if let Some(existing) = view_index.exact.get(&key) {
                        return Err(ProjectIoError::InvalidData(format!(
                            "library tree generates duplicate cell-view key '{key}' for {} and {}; slash-delimited persisted keys must be injective",
                            format_lcv_segments(&existing.reference),
                            format_lcv_segments(&reference)
                        )));
                    }
                    let canonical = canonical_cell_view_owner_key(
                        &reference.library,
                        &reference.cell,
                        &reference.view,
                    );
                    if let Some(existing_key) = view_index.canonical.get(&canonical) {
                        let existing = view_index
                            .exact
                            .get(existing_key)
                            .expect("canonical library index points at an exact view");
                        return Err(ProjectIoError::InvalidData(format!(
                            "library tree contains canonical cell-view identity collision between {} and {}",
                            format_lcv_segments(&existing.reference),
                            format_lcv_segments(&reference)
                        )));
                    }
                    view_index.canonical.insert(canonical, key.clone());
                    view_index.exact.insert(
                        key,
                        ValidatedLibraryView {
                            reference,
                            view_type: view.view_type,
                        },
                    );
                }
            }
        }

        if let Some(message) = first_invalid_name {
            return Err(ProjectIoError::InvalidData(message));
        }
        Ok(view_index)
    }

    fn validate_project_source_owners(
        &self,
        view_index: &ValidatedLibraryIndex,
    ) -> Result<(), ProjectIoError> {
        let mut owned_veriloga_views = HashSet::new();
        // A shared source serves each of its views as it serves its owner's,
        // so each must be a Verilog-A view of the library like the owner's.
        for (bundle, reference) in
            self.workspace
                .project_sources
                .iter_bundles()
                .flat_map(|bundle| {
                    bundle
                        .cell_views()
                        .map(move |reference| (bundle, reference))
                })
        {
            let view = view_index.get_owner(reference).ok_or_else(|| {
                ProjectIoError::InvalidData(format!(
                    "project source bundle {} owns missing cell view '{}'",
                    bundle.id(),
                    reference.key()
                ))
            })?;
            if view.reference != *reference {
                return Err(ProjectIoError::InvalidData(format!(
                    "project source bundle {} owner '{}' does not match the canonical library/view identity '{}'",
                    bundle.id(),
                    reference.key(),
                    view.reference.key()
                )));
            }
            if !view.view_type.is_hdl_source() {
                return Err(ProjectIoError::InvalidData(format!(
                    "project source bundle {} owns {} view '{}'; cell-owned Verilog-family source requires a Verilog, Verilog-A or Verilog-AMS view",
                    bundle.id(),
                    view.view_type.display_name(),
                    reference.key()
                )));
            }
            owned_veriloga_views.insert(canonical_cell_view_owner_key(
                &reference.library,
                &reference.cell,
                &reference.view,
            ));
        }
        for view in view_index.exact.values() {
            if !view.view_type.is_hdl_source() {
                continue;
            }
            let owner_key = canonical_cell_view_owner_key(
                &view.reference.library,
                &view.reference.cell,
                &view.reference.view,
            );
            if !owned_veriloga_views.contains(&owner_key) {
                return Err(ProjectIoError::InvalidData(format!(
                    "{} cell view '{}' has no project source bundle; every Verilog, Verilog-A or Verilog-AMS view must own exactly one persisted source closure",
                    view.view_type.caption(),
                    view.reference.key()
                )));
            }
        }
        Ok(())
    }

    fn validate_workspace_references(
        &self,
        view_index: &ValidatedLibraryIndex,
    ) -> Result<(), ProjectIoError> {
        let mut required_schematic_buffers = HashSet::new();

        validate_lcv_name(
            "workspace.project.root_library",
            &self.workspace.project.root_library,
        )?;
        validate_lcv_name(
            "workspace.project.top_cell",
            &self.workspace.project.top_cell,
        )?;
        validate_lcv_name(
            "workspace.project.top_view",
            &self.workspace.project.top_view,
        )?;
        // A top cell in a library read from a folder of its own stands while
        // that folder is not there to read, as every reference into it does.
        let root_is_referenced = self
            .libraries
            .is_referenced(&self.workspace.project.root_library);
        match self
            .libraries
            .get_library(&self.workspace.project.root_library)
        {
            None if root_is_referenced => {}
            None => {
                return Err(ProjectIoError::InvalidData(format!(
                    "workspace.project.root_library '{}' was not found",
                    self.workspace.project.root_library
                )));
            }
            Some(root_library)
                if root_library
                    .get_cell(&self.workspace.project.top_cell)
                    .is_none()
                    && !root_is_referenced =>
            {
                return Err(ProjectIoError::InvalidData(format!(
                    "workspace.project.top_cell '{}' was not found in root library '{}'",
                    self.workspace.project.top_cell, self.workspace.project.root_library
                )));
            }
            Some(_) => {}
        }

        for (index, configuration) in self
            .workspace
            .configuration_sets
            .configurations()
            .iter()
            .enumerate()
        {
            let view_type = self.validate_library_reference(
                &format!("workspace.configuration_sets.configurations[{index}].root"),
                configuration.root(),
            )?;
            let Some(view_type) = view_type else {
                validate_configured_scopes(index, configuration)?;
                continue;
            };
            if !matches!(view_type, ViewType::Schematic | ViewType::Testbench) {
                return Err(ProjectIoError::InvalidData(format!(
                    "workspace.configuration_sets.configurations[{index}].root references {} view '{}'; a simulation root must be a schematic or testbench",
                    view_type.display_name(),
                    configuration.root().key()
                )));
            }
            validate_configured_scopes(index, configuration)?;
            required_schematic_buffers.insert(configuration.root().key());
        }

        let active_view_type =
            self.validate_library_reference("workspace.active_view", &self.workspace.active_view)?;
        if !self
            .workspace
            .open_views
            .iter()
            .any(|open_view| open_view.reference == self.workspace.active_view)
        {
            return Err(ProjectIoError::InvalidData(format!(
                "workspace.active_view references '{}', but workspace.open_views does not contain it",
                self.workspace.active_key()
            )));
        }
        if active_view_type.is_some_and(project_view_requires_schematic_buffer) {
            required_schematic_buffers.insert(self.workspace.active_key());
        }
        let mut open_view_keys = HashSet::new();
        for (index, open_view) in self.workspace.open_views.iter().enumerate() {
            let open_key = open_view.reference.key();
            if !open_view_keys.insert(open_key.clone()) {
                return Err(ProjectIoError::InvalidData(format!(
                    "workspace.open_views contains duplicate cell-view key '{open_key}' at index {index}"
                )));
            }
            let library_view_type = self.validate_library_reference(
                &format!("workspace.open_views[{index}]"),
                &open_view.reference,
            )?;
            let Some(library_view_type) = library_view_type else {
                continue;
            };
            if library_view_type != open_view.view_type {
                return Err(ProjectIoError::InvalidData(format!(
                    "workspace.open_views[{index}] references '{}', but persisted view type '{}' does not match library view type '{}'",
                    open_view.reference.key(),
                    open_view.view_type.display_name(),
                    library_view_type.display_name()
                )));
            }
            if project_view_requires_schematic_buffer(open_view.view_type) {
                required_schematic_buffers.insert(open_view.reference.key());
            }
            // Every master the document's occurrence passes through is a
            // persisted reference in its own right, and an occurrence that
            // names a cell the libraries no longer hold addresses nothing.
            for (level, master) in open_view.occurrence.masters().enumerate() {
                self.validate_library_reference(
                    &format!("workspace.open_views[{index}].occurrence[{level}]"),
                    master,
                )?;
            }
        }

        let mut schematic_buffer_keys = self
            .workspace
            .schematic_buffers
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        schematic_buffer_keys.sort_unstable();
        for key in schematic_buffer_keys {
            let Some(view) = view_index.get_exact(key) else {
                let message = if persisted_lcv_key_is_well_formed(key) {
                    format!(
                        "workspace schematic/testbench buffer '{key}' is orphaned because no library view owns that key"
                    )
                } else {
                    format!(
                        "workspace schematic/testbench buffer key '{key}' is malformed; expected exactly three valid library/cell/view segments"
                    )
                };
                return Err(ProjectIoError::InvalidData(message));
            };
            if !project_view_requires_schematic_buffer(view.view_type) {
                return Err(ProjectIoError::InvalidData(format!(
                    "workspace schematic buffer '{key}' targets {} view {}, which cannot own schematic/testbench data",
                    view.view_type.display_name(),
                    format_lcv_segments(&view.reference)
                )));
            }
        }

        let mut required_schematic_buffers =
            required_schematic_buffers.into_iter().collect::<Vec<_>>();
        required_schematic_buffers.sort_unstable();
        for key in required_schematic_buffers {
            if !self.workspace.schematic_buffers.contains_key(&key) {
                return Err(ProjectIoError::InvalidData(format!(
                    "workspace references schematic/testbench buffer '{key}', but no backing buffer was found"
                )));
            }
        }
        Ok(())
    }

    /// The view type `reference` names, after checking that it names a view
    /// the project holds. A cellview of a library read from a folder of its
    /// own may be absent, while that folder or file is not there to read or
    /// when the project is written without it: such a reference is kept as
    /// it stands, with no type to check against.
    fn validate_library_reference(
        &self,
        context: &str,
        reference: &CellViewRef,
    ) -> Result<Option<ViewType>, ProjectIoError> {
        for (field, value) in [
            ("library", reference.library.as_str()),
            ("cell", reference.cell.as_str()),
            ("view", reference.view.as_str()),
        ] {
            validate_lcv_name(&format!("{context}.{field}"), value)?;
        }
        let key = reference.key();
        if self.libraries.is_referenced(&reference.library)
            && self
                .libraries
                .get_library(&reference.library)
                .and_then(|library| library.get_cell(&reference.cell))
                .and_then(|cell| cell.get_view(&reference.view))
                .is_none()
        {
            return Ok(None);
        }
        let library = self
            .libraries
            .get_library(&reference.library)
            .ok_or_else(|| {
                ProjectIoError::InvalidData(format!(
                    "{context} references '{key}', but library '{}' was not found",
                    reference.library
                ))
            })?;
        let cell = library.get_cell(&reference.cell).ok_or_else(|| {
            ProjectIoError::InvalidData(format!(
                "{context} references '{key}', but cell '{}' was not found in library '{}'",
                reference.cell, reference.library
            ))
        })?;
        let view = cell.get_view(&reference.view).ok_or_else(|| {
            ProjectIoError::InvalidData(format!(
                "{context} references '{key}', but view '{}' was not found in cell '{}'",
                reference.view, reference.cell
            ))
        })?;
        Ok(Some(view.view_type))
    }
}

fn record_invalid_lcv_name(first_error: &mut Option<String>, context: &str, value: &str) {
    if first_error.is_none()
        && let Err(error) = validate_cell_view_name_segment(value)
    {
        *first_error = Some(format!(
            "persisted {context} name '{value}' violates the cell-view name contract: {error}"
        ));
    }
}

fn validate_lcv_name(context: &str, value: &str) -> Result<(), ProjectIoError> {
    validate_cell_view_name_segment(value).map_err(|error| {
        ProjectIoError::InvalidData(format!(
            "persisted {context} name '{value}' violates the cell-view name contract: {error}"
        ))
    })
}

/// Refuse a project whose configured scopes could never be netlisted.
///
/// The catalog rewrites the pre-implicit-root spelling while it deserializes,
/// so a path that still fails to parse here is corrupt rather than old. Beyond
/// parsing, a scope that names an exact instance has to be one the engine can
/// address: engine node names are ASCII and the design root is not an instance,
/// so a concrete scope that fails either test would only be discovered at
/// netlist time — by which point the project is already open and the user is
/// several edits past the file that broke it.
fn validate_configured_scopes(
    index: usize,
    configuration: &ConfigurationSet,
) -> Result<(), ProjectIoError> {
    let field = format!("workspace.configuration_sets.configurations[{index}]");
    let dut = InstancePath::parse(configuration.dut_path()).map_err(|error| {
        ProjectIoError::InvalidData(format!(
            "{field}.dut_path '{}' is not a hierarchical instance path: {error}",
            configuration.dut_path()
        ))
    })?;
    if !dut.is_root() {
        dut.to_engine_name().map_err(|error| {
            ProjectIoError::InvalidData(format!(
                "{field}.dut_path '{dut}' cannot be netlisted: {error}"
            ))
        })?;
    }

    for (scoped_index, scoped) in configuration.overrides().iter().enumerate() {
        let scope = format!("{field}.overrides[{scoped_index}].instance_path");
        let pattern = InstancePathPattern::parse(&scoped.instance_path).map_err(|error| {
            ProjectIoError::InvalidData(format!(
                "{scope} '{}' is not a hierarchy scope: {error}",
                scoped.instance_path
            ))
        })?;
        if pattern.specificity() != pattern.depth() {
            continue;
        }
        if pattern.is_root() {
            return Err(ProjectIoError::InvalidData(format!(
                "{scope} names the design root; an override must name at least one instance"
            )));
        }
        let mut instance = InstancePath::root();
        for segment in pattern.segments() {
            let PatternSegment::Name(name) = segment else {
                continue;
            };
            instance = instance.child(name).map_err(|error| {
                ProjectIoError::InvalidData(format!(
                    "{scope} '{pattern}' is not a hierarchical instance path: {error}"
                ))
            })?;
        }
        instance.to_engine_name().map_err(|error| {
            ProjectIoError::InvalidData(format!("{scope} '{pattern}' cannot be netlisted: {error}"))
        })?;
    }
    Ok(())
}

fn persisted_lcv_key_is_well_formed(key: &str) -> bool {
    let mut segments = key.split('/');
    let Some(library) = segments.next() else {
        return false;
    };
    let Some(cell) = segments.next() else {
        return false;
    };
    let Some(view) = segments.next() else {
        return false;
    };
    segments.next().is_none()
        && [library, cell, view]
            .into_iter()
            .all(|segment| validate_cell_view_name_segment(segment).is_ok())
}

fn format_lcv_segments(reference: &CellViewRef) -> String {
    format!(
        "(library={:?}, cell={:?}, view={:?})",
        reference.library, reference.cell, reference.view
    )
}

fn project_view_requires_schematic_buffer(view_type: ViewType) -> bool {
    matches!(view_type, ViewType::Schematic | ViewType::Testbench)
}

/// The plan the run `run` kept as it started, when it is the plan
/// `plan_id` its receipt names: the test it was prepared from, written whole
/// into the run's record.
fn kept_plan(
    run: &ProjectSimulationRun,
    plan_id: SimulationPlanId,
) -> Option<rspice_simulation_contract::plan_model::SimulationPlan> {
    let kept = run.setup.as_ref().filter(|kept| kept.test == plan_id)?;
    let setup = rspice_simulation_contract::run_setup::TestSetup::read(kept).ok()?;
    let plan = setup.document.analysis_plan;
    (plan.id() == plan_id).then_some(plan)
}

/// A run whose receipt's tasks are held to a plan.
struct TaskHolder<'a> {
    run_idx: usize,
    run_id: Option<RunId>,
    /// The authored identities the run holds results of.
    produced_task_ids: &'a HashSet<AnalysisInstanceId>,
}

impl TaskHolder<'_> {
    /// Whether `plan` authored the analysis `task` ran, `authored_id`, at the
    /// revision it ran and of the kind its tag names: an analysis the plan
    /// holds, or one it retired that keeps this run among its results.
    fn authored_by(
        &self,
        plan: &rspice_simulation_contract::plan_model::SimulationPlan,
        prefix: &str,
        task: &ProjectPreparedRunTaskReceipt,
        authored_id: AnalysisInstanceId,
    ) -> Result<(), String> {
        let run_idx = self.run_idx;
        let (kind, created_revision, latest_revision, is_retired) = if let Some(instance) =
            plan.instance(authored_id)
        {
            (
                instance.kind(),
                instance.created_revision(),
                plan.revision(),
                false,
            )
        } else if let Some(tombstone) = plan
            .tombstones()
            .iter()
            .find(|tombstone| tombstone.id() == authored_id)
        {
            if self.produced_task_ids.contains(&task.source_instance_id) {
                let run_id = self.run_id.ok_or_else(|| {
                    format!("runs[{run_idx}] has prepared provenance but no stable run id")
                })?;
                if !tombstone.prior_run_ids().contains(&run_id) {
                    return Err(format!(
                        "{prefix}.source_instance_id identifies retired analysis {authored_id}, but run {run_id} is not retained by its tombstone"
                    ));
                }
            }
            (
                tombstone.kind(),
                tombstone.created_revision(),
                tombstone.removed_revision(),
                true,
            )
        } else {
            return Err(format!(
                "{prefix}.source_instance_id {authored_id} is absent from the persisted plan and its tombstones"
            ));
        };
        let outside_lifetime = task.source_revision < created_revision
            || if is_retired {
                task.source_revision >= latest_revision
            } else {
                task.source_revision > latest_revision
            };
        if outside_lifetime {
            let interval = if is_retired {
                format!("{}..{}", created_revision.get(), latest_revision.get())
            } else {
                format!("{}..={}", created_revision.get(), latest_revision.get())
            };
            return Err(format!(
                "{prefix}.source_revision {} is outside the retained analysis revision interval {interval}",
                task.source_revision.get()
            ));
        }
        // A derived task runs an analysis the plan never authored — a
        // declared space's points run its base analysis, and a PSS's
        // spectrum is a different kind entirely — so only an authored task's
        // tag can be held to the authored kind. Binding the tag into the
        // derivation material instead would authenticate nothing: the
        // derivation is public and a forged record chooses its own role and
        // tag together. What keeps a derived tag honest is the closed
        // canonical protocol the receipt layer enforces, and the positional
        // result-prefix check that pairs each retained result with the task
        // whose family it claims.
        if task.derived_from.is_none() && !kind.prepares_tag(task.analysis_kind_tag) {
            return Err(format!(
                "{prefix}.analysis_kind_tag does not match persisted {kind} analysis"
            ));
        }
        Ok(())
    }
}

/// The authored plan instance a persisted receipt task must be closed over.
///
/// This is the whole rule that lets an expanded run be persisted without
/// weakening what the closure check exists to stop. A task the plan authored
/// answers for itself. A task the run derived answers for the instance its
/// derivation roots at, and only if that derivation actually produces the
/// identity the task claims — recomputed here through the same fold that
/// minted it. The caller then applies every remaining check to the authored
/// instance, so a derived task is admitted on exactly the authority its
/// producer has and never on its own say-so.
///
/// The anti-forgery property therefore survives transitively: a receipt can
/// only name identities that root at instances the plan authored, and a forged
/// derivation record buys nothing an honest expansion of the same producer
/// could not have minted.
fn authored_instance_for_task(
    prefix: &str,
    task: &ProjectPreparedRunTaskReceipt,
) -> Result<AnalysisInstanceId, String> {
    let Some(derived) = task.derived_from.as_ref() else {
        return Ok(task.source_instance_id);
    };
    let path =
        DerivedAnalysisIdentity::from_roles(derived.authored_instance_id, derived.roles.clone())
            .map_err(|error| format!("{prefix}.derived_from is not a derivation path: {error}"))?;
    if path.instance_id() != task.source_instance_id {
        return Err(format!(
            "{prefix}.source_instance_id {} is not the identity its derivation from analysis {} produces",
            task.source_instance_id, derived.authored_instance_id
        ));
    }
    Ok(derived.authored_instance_id)
}

/// How a project file that does not read as a project is damaged, in the
/// reader's terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileDamage {
    /// The file stops before the project does: a write that was cut short.
    Truncated,
    /// The file is not text a project is written in.
    Unreadable,
    /// The file reads, but part of what it holds is not a project this
    /// RSpice knows: a newer RSpice wrote it, or it was changed by hand.
    Content,
}

impl FileDamage {
    /// What is wrong, as the reader is told it. Where a checkpoint of the
    /// file can be opened instead is the application's to add: only it knows
    /// whether the file has one and which page lists it.
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Truncated => {
                "The project file is damaged or incomplete: it ends before the project does."
            }
            Self::Unreadable => "The project file is damaged: it does not read as a project.",
            Self::Content => {
                "The project file holds something this RSpice cannot read: a newer RSpice saved \
                 it, or it is damaged. If a newer RSpice saved it, update RSpice to open it."
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum ProjectIoError {
    #[cfg(not(target_arch = "wasm32"))]
    Cancelled,
    NotFound(PathBuf),
    IncompatibleVersion {
        file_version: ProjectVersion,
        app_version: ProjectVersion,
    },
    /// The file does not read as a project. `cause` is the reader's own
    /// account, for the log; the message says `damage` in the reader's terms.
    ParseError {
        damage: FileDamage,
        cause: String,
    },
    SerializeError(String),
    InvalidData(String),
    Io(String),
    /// The file places parts this RSpice no longer has: what each was and
    /// what replaces it, the whole message.
    RemovedParts(String),
}

impl std::fmt::Display for ProjectIoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Cancelled => f.write_str("Operation cancelled"),
            Self::NotFound(path) => write!(f, "Project file not found: {}", path.display()),
            // Which side is newer decides what the reader can do about it.
            Self::IncompatibleVersion {
                file_version,
                app_version,
            } if file_version.major > app_version.major => write!(
                f,
                "This project was saved by a newer RSpice (file format {file_version}; this \
                 version reads {app_version}). Update RSpice to open it."
            ),
            Self::IncompatibleVersion {
                file_version,
                app_version,
            } => write!(
                f,
                "This project was saved by an older RSpice (file format {file_version}; this \
                 version reads {app_version}) and cannot be converted. Open it in the RSpice \
                 that saved it."
            ),
            Self::ParseError { damage, .. } => f.write_str(damage.sentence()),
            Self::SerializeError(error) => write!(f, "Project serialize error: {}", error),
            Self::InvalidData(error) => write!(f, "Project data error: {}", error),
            Self::Io(error) => write!(f, "Project I/O error: {}", error),
            Self::RemovedParts(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ProjectIoError {}

impl ProjectIoError {
    /// A project file whose JSON did not read, as `error` says why.
    pub fn unreadable_json(error: &serde_json::Error) -> Self {
        let damage = match error.classify() {
            serde_json::error::Category::Eof => FileDamage::Truncated,
            serde_json::error::Category::Data => FileDamage::Content,
            serde_json::error::Category::Syntax | serde_json::error::Category::Io => {
                FileDamage::Unreadable
            }
        };
        Self::ParseError {
            damage,
            cause: error.to_string(),
        }
    }

    /// A file `contents` holds that did not read as a project because, as
    /// its JSON shows, it places parts this RSpice no longer has; None for
    /// any other file, whose reader's error says what is wrong with it.
    pub fn removed_parts_in(contents: &str) -> Option<Self> {
        rspice_design::schematic::removed_parts::removed_parts_refusal(contents)
            .map(Self::RemovedParts)
    }

    /// The technical cause behind the message, for the log: what the
    /// reader of the file said, where the message says what is wrong.
    pub fn cause(&self) -> Option<&str> {
        match self {
            Self::ParseError { cause, .. } => Some(cause),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ProjectIoError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

impl ProjectFile {
    /// The project as its file holds it: a library read from a folder of its
    /// own keeps only its reference there, and its cells, drawings and
    /// sources are its folder's.
    pub fn without_referenced_libraries(&self) -> Self {
        let mut file = self.clone();
        let names = file
            .libraries
            .references()
            .map(|reference| reference.name.clone())
            .collect::<Vec<_>>();
        for name in &names {
            file.workspace.remove_library_parts(&file.libraries, name);
        }
        file.libraries = file.libraries.without_referenced_content();
        file
    }

    /// Rewrite each library path relative to the project for a project file
    /// that moves from the folder `from` to the folder `to`, so every path
    /// still names the folder it named.
    pub fn rebase_library_references(&mut self, from: &Path, to: &Path) -> Result<(), String> {
        let host = rspice_design::library::folder::HostPlatform::current();
        let names = self
            .libraries
            .references()
            .map(|reference| reference.name.clone())
            .collect::<Vec<_>>();
        for name in names {
            let Some(reference) = self.libraries.reference_mut(&name) else {
                continue;
            };
            reference.path = reference.path.rebased(from, to, host).map_err(|error| {
                format!("The path of library '{name}' cannot follow the project: {error}")
            })?;
        }
        Ok(())
    }
}

/// A project checked for saving, as its file holds it: what a save writes.
pub struct SavableProject<'a> {
    project: std::borrow::Cow<'a, ProjectFile>,
    /// The runs the file does not hold as runs that open again, each with why.
    pub refused_runs: Vec<RefusedRun>,
}

impl ProjectFile {
    /// The RSpice library's devices the project's drawings name, each with the
    /// text the project keeps of it, else this build's.
    fn devices_named(&self) -> Vec<KeptDevice> {
        let Some(context) = &self.execution_context else {
            return Vec::new();
        };
        let mut names = std::collections::BTreeSet::new();
        for schematic in self.workspace.schematic_buffers.values() {
            names.extend(
                (schematic.document().components.iter())
                    .filter_map(|component| component.named_definition())
                    .filter(|definition| definition.named_as != NamedAs::Subcircuit)
                    .map(|definition| definition.name.to_ascii_uppercase()),
            );
        }
        (names.iter())
            .filter_map(|name| device_kept(name, &context.library_devices))
            .collect()
    }

    /// The project as its file holds it, once it passes every check a save
    /// makes, so nothing is written for a project that cannot be saved.
    pub fn savable(&self) -> Result<SavableProject<'_>, ProjectIoError> {
        let project = if self.libraries.references().next().is_some() {
            std::borrow::Cow::Owned(self.without_referenced_libraries())
        } else {
            std::borrow::Cow::Borrowed(self)
        };
        project.validate()?;
        // A run that would not open again never keeps the design or the other runs from being
        // saved: the file takes its record as one left out, and the save names it. A project
        // whose runs all pass is written from where it stands.
        let mut results = project.simulation_results.clone();
        let refused_runs = Self::leave_out_refused_runs(
            &mut results,
            project
                .execution_context
                .as_ref()
                .map(|context| &context.simulation_plan),
            project.workspace.project.revision(),
        );
        let baselines_stand = project
            .workspace
            .simulation_plan_payloads
            .iter()
            .all(|record| Self::check_regression_baseline(&results, record).is_ok());
        let project = if refused_runs.is_empty() && baselines_stand {
            project
        } else {
            let mut written = project.into_owned();
            written.simulation_results = results;
            written.clear_ineligible_regression_baselines();
            std::borrow::Cow::Owned(written)
        };
        let devices = project.devices_named();
        let project = if (project.execution_context.as_ref())
            .is_some_and(|context| context.library_devices != devices)
        {
            let mut written = project.into_owned();
            if let Some(context) = written.execution_context.as_mut() {
                context.library_devices = devices;
            }
            std::borrow::Cow::Owned(written)
        } else {
            project
        };
        // A linked model file is written by its path from the folder the
        // file is saved in, or under a path variable, so the project and its
        // files can move together.
        let project = if project
            .execution_context
            .as_ref()
            .is_some_and(ProjectExecutionContext::has_linked_files)
        {
            let mut written = project.into_owned();
            let folder = written
                .workspace
                .project
                .path
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf);
            let variables = std::mem::take(&mut written.path_variables);
            if let Some(context) = written.execution_context.as_mut() {
                context.write_linked_files(folder.as_deref(), &variables);
            }
            std::borrow::Cow::Owned(written)
        } else {
            project
        };
        Ok(SavableProject {
            project,
            refused_runs,
        })
    }
}

impl SavableProject<'_> {
    /// Write the file to `writer` as it is made, a piece at a time, so the
    /// whole file is never held in memory. Its runs are written as the
    /// results store segments they read; a run holding samples in memory
    /// fails the write rather than putting them in the file.
    pub fn write_to(&self, writer: &mut dyn std::io::Write) -> std::io::Result<()> {
        rspice_formats::project_results::saving_file(|| {
            serde_json::to_writer_pretty(&mut *writer, &*self.project)
        })?;
        writer.write_all(b"\n")
    }
}

pub fn serialize_project_file(project: &ProjectFile) -> Result<String, ProjectIoError> {
    let savable = project.savable()?;
    let mut contents = Vec::new();
    savable
        .write_to(&mut contents)
        .map_err(|error| ProjectIoError::SerializeError(error.to_string()))?;
    String::from_utf8(contents).map_err(|error| ProjectIoError::SerializeError(error.to_string()))
}

pub fn decode_project_text(
    contents: &str,
    source_path: Option<&Path>,
) -> Result<DecodedProject, ProjectIoError> {
    let parse = || serde_json::from_str::<ProjectFile>(contents);
    let project = match keep_segments_beside(source_path) {
        Some(folders) => rspice_results::store_reader::reading_segments_from(folders, parse),
        None => parse(),
    }
    .map_err(|error| {
        ProjectIoError::removed_parts_in(contents)
            .unwrap_or_else(|| ProjectIoError::unreadable_json(&error))
    })?;
    finish_decoding(project, source_path)
}

/// A stored run's results are read from the segments the project keeps
/// beside its file, so the folders are named before the file is parsed: its
/// own, `results/<file stem>`, first, then every other folder of `results`
/// beside it, where a project renamed or copied outside RSpice left them. A
/// segment is read from a folder only when its rows are the digest its run
/// names. Returns those folders, first to last, for the file to be read
/// from ([`rspice_results::store_reader::reading_segments_from`]): read from
/// them alone, a folder another project named, or a segment another run of
/// the same rows has open, never stands in for one of this project's.
pub(crate) fn keep_segments_beside(source_path: Option<&Path>) -> Option<Vec<PathBuf>> {
    use rspice_formats::project_results::keep_segments_in;
    let path = source_path?;
    let own = crate::results::segment_folder(path);
    if let Some(results) = own.parent()
        && let Ok(entries) = std::fs::read_dir(results)
    {
        let mut others: Vec<_> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|folder| folder.is_dir() && *folder != own)
            .collect();
        others.sort();
        // Each folder named goes before the ones named earlier.
        others
            .iter()
            .rev()
            .for_each(|folder| keep_segments_in(folder));
        keep_segments_in(&own);
        return Some(std::iter::once(own).chain(others).collect());
    }
    keep_segments_in(&own);
    Some(vec![own])
}

/// What to say of the runs a project's file holds that were left out of its history.
pub fn left_out_runs_warning(left_out: &[LeftOutRun]) -> Option<String> {
    let runs = left_out
        .iter()
        .map(|run| format!("{} ({})", run.label, run.reason))
        .collect::<Vec<_>>();
    match runs.as_slice() {
        [] => None,
        [run] => Some(format!(
            "One run could not be read and is not in the run history: {run}. Its record and its \
             results stay in the project file until the run history is cleared."
        )),
        runs => Some(format!(
            "{} runs could not be read and are not in the run history: {}. Their records and \
             their results stay in the project file until the run history is cleared.",
            runs.len(),
            runs.join("; ")
        )),
    }
}

/// Restore, repair and check a project just parsed from its file.
pub(crate) fn finish_decoding(
    mut project: ProjectFile,
    source_path: Option<&Path>,
) -> Result<DecodedProject, ProjectIoError> {
    // A file that reads can still bind catalog cells this build no longer
    // has; it is refused as one holding a removed kind is, and left as it is.
    let removed = rspice_design::schematic::removed_parts::removed_placements_in(
        project
            .workspace
            .schematic_buffers
            .values()
            .map(|schematic| schematic.document()),
    );
    if !removed.is_empty() {
        return Err(ProjectIoError::RemovedParts(
            rspice_design::schematic::removed_parts::removed_parts_message(&removed),
        ));
    }
    let mut load_repairs = Vec::new();
    // A linked model file is found from the folder the file is read from,
    // or, for a file read from no folder, the one it was saved in.
    let folder = source_path
        .or(project.workspace.project.path.as_deref())
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    if let Some(context) = &mut project.execution_context {
        context.place_linked_files(folder.as_deref());
    }
    project.workspace.restore_occurrences();
    let unresolved_generated_bindings: usize = project
        .workspace
        .schematic_buffers
        .values()
        .map(|schematic| schematic.unresolved_generated_binding_count())
        .sum();
    if unresolved_generated_bindings > 0 {
        load_repairs.push(format!(
            "Preserved {unresolved_generated_bindings} generated Verilog-A binding(s) as unresolved because their persisted identity was not an exact catalog match."
        ));
    }
    if let Some(context) = &mut project.execution_context {
        context.prepare_after_restore().map_err(|error| {
            ProjectIoError::InvalidData(format!("execution context restore failed: {error}"))
        })?;
    }
    project.validate()?;
    load_repairs.extend(project.validate_schematic_instance_masters());
    project.load_repair_warning = (!load_repairs.is_empty()).then(|| load_repairs.join(" "));
    project.leave_out_own_refused_runs();
    let mut warnings = Vec::new();
    warnings.extend(left_out_runs_warning(
        &project.simulation_results.runs.left_out,
    ));
    let unread = project.simulation_results.runs_without_results();
    if !unread.is_empty() {
        let runs: Vec<_> = unread
            .iter()
            .map(|(run, reason)| format!("{run} ({reason})"))
            .collect();
        // A browser has no folder for Locate results to look in: a run it does not keep is
        // not here, and its reason says so.
        let until = if cfg!(target_arch = "wasm32") {
            ""
        } else {
            " until Locate results finds their results store"
        };
        warnings.push(format!(
            "The results of {} cannot be read. Those runs show no samples{until}; the other runs opened.",
            runs.join("; ")
        ));
    }
    let cleared = project.clear_ineligible_regression_baselines();
    if !cleared.is_empty() {
        warnings.push(format!(
            "{} no longer {} a baseline to compare with, because the run chosen as one is not fit to be: {}.",
            if cleared.len() == 1 { "A test".to_owned() } else { format!("{} tests", cleared.len()) },
            if cleared.len() == 1 { "has" } else { "have" },
            cleared.join("; ")
        ));
    }
    project.simulation_results_warning = (!warnings.is_empty()).then(|| warnings.join(" "));
    match source_path {
        Some(path) => project.workspace.project.set_path(path.to_path_buf()),
        None => project.workspace.project.path = None,
    }
    Ok(DecodedProject { file: project })
}

/// Canonical content as opened.
#[derive(Debug, Clone)]
pub struct DecodedProject {
    pub file: ProjectFile,
}
