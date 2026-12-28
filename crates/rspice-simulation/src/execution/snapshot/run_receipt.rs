//! The one builder of a prepared-run receipt, and its two callers.
//!
//! A snapshot exists to be dispatched, and dispatch's first act is to seal a
//! receipt from it. Preflight therefore has to seal the same receipt before it
//! reports a plan runnable — otherwise a plan clears preflight and is refused
//! at Run, which is exactly what happened while only dispatch built one.
//!
//! Both sides project their own task representation into the same facts and
//! call [`seal_prepared_run_receipt`], so what preflight validates is
//! bit-for-bit what dispatch seals rather than a second opinion about it.

use crate::execution::SimulationRunIntent;
use rspice_results::provenance::AnalysisResultSourceDomain;
use rspice_results::run_receipt::PreparedModelSourceIdentity;
use rspice_results::run_receipt::PreparedRunReceipt;
use rspice_results::run_receipt::PreparedRunTaskReceipt;
use rspice_results::run_receipt::SealedHierarchyMap;
use rspice_results::specification::PreparedSpecification;
use rspice_results::specification::PreparedSpecificationPolicy;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_vocabulary::product::{
    AnalysisInstanceId, ContentDigest, DerivedAnalysisIdentity, ObjectRevision, SimulationPlanId,
};

use super::{
    AuthorizedRunDispatch, PreparationError, PreparationStage, PreparedRunSnapshot,
    RunSourceReceipt,
};
use crate::execution_identity::analysis_kind_tag;

/// The run-wide facts a prepared-run receipt authenticates.
struct RunReceiptFacts<'a> {
    source_domain: AnalysisResultSourceDomain,
    simulation_plan_id: Option<SimulationPlanId>,
    project_revision: u64,
    snapshot_digest: ContentDigest,
    source_digest: ContentDigest,
    source_receipt: RunSourceReceipt,
    project_model_sources: &'a [PreparedModelSourceIdentity],
    specifications: &'a [PreparedSpecification],
    specification_policy: &'a PreparedSpecificationPolicy,
    configuration: Option<&'a rspice_results::run_receipt::RunConfiguration>,
}

/// The exact facts one task contributes to a prepared-run receipt.
struct ReceiptTaskFacts<'a> {
    instance_id: AnalysisInstanceId,
    /// How the run derived this task's identity, for a task the plan did not
    /// author. Sealed into the receipt so a restored project can re-derive the
    /// identity from the authored instance instead of failing to find it.
    derivation: Option<&'a DerivedAnalysisIdentity>,
    source_revision: ObjectRevision,
    dependencies: &'a [AnalysisInstanceId],
    spec: &'a AnalysisSpec,
    config_digest: ContentDigest,
    /// The point it is solved at, which its result carries too.
    pvt_point: Option<&'a rspice_results::provenance::AnalysisResultPvtPoint>,
}

fn seal_prepared_run_receipt<'a>(
    run: RunReceiptFacts<'_>,
    tasks: impl Iterator<Item = ReceiptTaskFacts<'a>>,
    hierarchy_map: SealedHierarchyMap,
) -> Result<PreparedRunReceipt, PreparationError> {
    let project_revision = ObjectRevision::new(run.project_revision).map_err(|_| {
        PreparationError::new(
            PreparationStage::Authorization,
            "The project's saved history is damaged; save the project and press Run again",
        )
    })?;
    let tasks = tasks
        .map(|task| {
            match task.derivation {
                Some(derivation) => PreparedRunTaskReceipt::new_derived(
                    derivation.clone(),
                    task.source_revision,
                    task.dependencies.to_vec(),
                    analysis_kind_tag(task.spec),
                    task.config_digest,
                ),
                None => PreparedRunTaskReceipt::new(
                    task.instance_id,
                    task.source_revision,
                    task.dependencies.to_vec(),
                    analysis_kind_tag(task.spec),
                    task.config_digest,
                ),
            }
            .map(|receipt| receipt.at_pvt_point(task.pvt_point.cloned()))
            .map_err(|error| PreparationError::new(PreparationStage::Authorization, error))
        })
        .collect::<Result<Vec<_>, _>>()?;
    PreparedRunReceipt::new(rspice_results::run_receipt::PreparedRunReceiptInput {
        source_domain: run.source_domain,
        simulation_plan_id: run.simulation_plan_id,
        project_revision,
        prepared_snapshot_digest: run.snapshot_digest,
        source_content_digest: run.source_digest,
        source_check_receipt: run.source_receipt.durable(),
        project_model_sources: run.project_model_sources.to_vec(),
        specifications: run.specifications.to_vec(),
        specification_policy: run.specification_policy.clone(),
        tasks,
    })
    .map(|receipt| {
        receipt
            .with_sealed_hierarchy_map(hierarchy_map)
            .with_configuration(run.configuration.cloned())
    })
    .map_err(|error| PreparationError::new(PreparationStage::Authorization, error))
}

/// The result domain a run of this intent produces.
///
/// Dispatch and preflight both need it, and it decides which receipt shape is
/// legal, so it is stated once.
pub const fn result_source_domain(intent: SimulationRunIntent) -> AnalysisResultSourceDomain {
    match intent {
        SimulationRunIntent::SimulateRunSet => AnalysisResultSourceDomain::SimulationPlan,
        SimulationRunIntent::ManualDeck => AnalysisResultSourceDomain::ManualDeck,
    }
}

impl PreparedRunSnapshot {
    /// The effective specifications in the same order as the prepared receipt.
    /// Preparation can bind circuit values absent from an authored analysis card.
    pub fn prepared_specs(&self) -> impl ExactSizeIterator<Item = &AnalysisSpec> {
        self.tasks.iter().map(|task| &task.task.spec)
    }

    /// The exact receipt dispatch will seal for this snapshot.
    ///
    /// Preflight runs this before reporting a plan runnable. Every check the
    /// receipt layer performs — the closed canonical tag protocol, dependency
    /// ordering, model-source and specification uniqueness, the hierarchy map
    /// — therefore fails as a named preflight blocker rather than as a refusal
    /// after the operator has already been told the run was queued.
    pub fn prepared_run_receipt(&self) -> Result<PreparedRunReceipt, PreparationError> {
        seal_prepared_run_receipt(
            RunReceiptFacts {
                source_domain: result_source_domain(self.intent),
                simulation_plan_id: self.simulation_plan_id,
                project_revision: self.project_revision,
                snapshot_digest: self.digest,
                source_digest: self.source_digest,
                source_receipt: self.receipt,
                project_model_sources: &self.project_model_sources,
                specifications: &self.specifications,
                specification_policy: &self.specification_policy,
                configuration: self.configuration.as_ref(),
            },
            self.tasks.iter().map(|task| ReceiptTaskFacts {
                instance_id: task.instance_id,
                derivation: task.derivation.as_ref(),
                source_revision: task.source_revision,
                dependencies: &task.dependencies,
                spec: &task.task.spec,
                config_digest: task.config_digest,
                pvt_point: task.pvt_point.as_ref(),
            }),
            self.hierarchy_map.clone(),
        )
    }
}

impl AuthorizedRunDispatch {
    pub fn prepared_run_receipt(
        &self,
        source_domain: AnalysisResultSourceDomain,
    ) -> Result<PreparedRunReceipt, PreparationError> {
        seal_prepared_run_receipt(
            RunReceiptFacts {
                source_domain,
                simulation_plan_id: self.simulation_plan_id,
                project_revision: self.project_revision,
                snapshot_digest: self.digest,
                source_digest: self.source_digest,
                source_receipt: self.source_receipt,
                project_model_sources: &self.project_model_sources,
                specifications: &self.specifications,
                specification_policy: &self.specification_policy,
                configuration: self.configuration.as_ref(),
            },
            self.tasks.iter().map(|task| ReceiptTaskFacts {
                instance_id: task.instance_id,
                derivation: task.derivation.as_ref(),
                source_revision: task.source_revision,
                dependencies: &task.dependencies,
                spec: &task.task.spec,
                config_digest: task.config_digest,
                pvt_point: task.pvt_point.as_ref(),
            }),
            self.hierarchy_map.clone(),
        )
    }
}
