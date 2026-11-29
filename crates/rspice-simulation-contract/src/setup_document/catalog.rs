//! Atomic operations on the persisted active and inactive plan catalog.

use super::SimulationSetupDocument;
use crate::design_configuration::DesignConfiguration;
use crate::options::SimulationOptions;
use crate::plan_catalog::{
    MAX_PLAN_NAME_CHARACTERS, RemovedSimulationPlan, SimulationPlanCatalogError,
    SimulationPlanCloneOptions, SimulationPlanCloneOutcome, SimulationPlanImportDocument,
    SimulationPlanLineage, SimulationPlanName, StoredSimulationPlan, validate_model_binding_list,
};
use crate::plan_model::SimulationPlan;
use crate::plan_payload::SimulationPlanPayload;
use crate::run_set::{ReferencePoint as ReferencePvtPoint, RunSetState};
use rspice_vocabulary::product::SimulationPlanId;
use std::collections::HashSet;

impl SimulationSetupDocument {
    #[must_use]
    pub fn active_plan_name(&self) -> &SimulationPlanName {
        &self.active_plan_name
    }

    #[must_use]
    pub const fn active_plan_lineage(&self) -> SimulationPlanLineage {
        self.active_plan_lineage
    }

    #[must_use]
    pub fn inactive_plans(&self) -> &[StoredSimulationPlan] {
        &self.inactive_plans
    }

    /// The name of the plan `id`, the active one or one put away; `None`
    /// when the catalog no longer holds it.
    #[must_use]
    pub fn plan_name(&self, id: SimulationPlanId) -> Option<&SimulationPlanName> {
        if self
            .analysis_plan
            .as_ref()
            .is_some_and(|plan| plan.id() == id)
        {
            return Some(&self.active_plan_name);
        }
        self.inactive_plans
            .iter()
            .find(|plan| plan.id() == id)
            .map(StoredSimulationPlan::name)
    }

    /// `base`, else `base 2`, `base 3` and on: the first a test may take,
    /// no test holding it yet. Characters a name cannot hold are dropped and
    /// a long `base` is shortened to leave its number room; an empty one
    /// reads "Test".
    #[must_use]
    pub fn unused_plan_name(&self, base: &str) -> String {
        let taken = self
            .plan_order()
            .into_iter()
            .filter_map(|id| self.plan_name(id))
            .map(SimulationPlanName::uniqueness_key)
            .collect::<HashSet<_>>();
        let base = base
            .chars()
            .filter(|character| !character.is_control())
            .collect::<String>();
        let base = match base.trim() {
            "" => "Test",
            trimmed => trimmed,
        };
        (1_usize..)
            .map(|number| {
                let suffix = if number == 1 {
                    String::new()
                } else {
                    format!(" {number}")
                };
                let room = MAX_PLAN_NAME_CHARACTERS.saturating_sub(suffix.chars().count());
                let stem = base.chars().take(room).collect::<String>();
                format!("{}{suffix}", stem.trim_end())
            })
            .find(|name| !taken.contains(&name.to_lowercase()))
            .unwrap_or_default()
    }

    #[must_use]
    pub fn plan_count(&self) -> usize {
        usize::from(self.analysis_plan.is_some()) + self.inactive_plans.len()
    }

    /// Where the active test stands in the tests list.
    #[must_use]
    pub fn active_plan_position(&self) -> usize {
        self.active_plan_position.min(self.inactive_plans.len())
    }

    /// Every test in the order the tests list shows them, the active one in
    /// its place among them.
    #[must_use]
    pub fn plan_order(&self) -> Vec<SimulationPlanId> {
        let mut order = self
            .inactive_plans
            .iter()
            .map(StoredSimulationPlan::id)
            .collect::<Vec<_>>();
        if let Some(active) = &self.analysis_plan {
            order.insert(self.active_plan_position(), active.id());
        }
        order
    }

    /// Whether the test `id` runs when the enabled tests run; `None` when
    /// the catalog does not hold it.
    #[must_use]
    pub fn plan_enabled(&self, id: SimulationPlanId) -> Option<bool> {
        if self
            .analysis_plan
            .as_ref()
            .is_some_and(|plan| plan.id() == id)
        {
            return Some(!self.active_plan_disabled);
        }
        self.inactive_plans
            .iter()
            .find(|plan| plan.id() == id)
            .map(StoredSimulationPlan::enabled)
    }

    /// Take the test `id` into the enabled tests' run, or leave it out.
    /// Returns whether it was enabled before.
    pub fn set_plan_enabled(
        &mut self,
        id: SimulationPlanId,
        enabled: bool,
    ) -> Result<bool, SimulationPlanCatalogError> {
        let before = self
            .plan_enabled(id)
            .ok_or(SimulationPlanCatalogError::PlanNotFound(id))?;
        if self
            .analysis_plan
            .as_ref()
            .is_some_and(|plan| plan.id() == id)
        {
            self.active_plan_disabled = !enabled;
        } else if let Some(plan) = self.inactive_plans.iter_mut().find(|plan| plan.id() == id) {
            plan.set_enabled(enabled);
        }
        Ok(before)
    }

    /// Move the test `id` to `position` in the tests list, the others
    /// keeping their order around it. Returns where it stood.
    pub fn move_plan(
        &mut self,
        id: SimulationPlanId,
        position: usize,
    ) -> Result<usize, SimulationPlanCatalogError> {
        let order = self.plan_order();
        let from = order
            .iter()
            .position(|candidate| *candidate == id)
            .ok_or(SimulationPlanCatalogError::PlanNotFound(id))?;
        if position >= order.len() {
            return Err(SimulationPlanCatalogError::PositionOutOfRange(position));
        }
        let mut slots = self.take_slots();
        let slot = slots.remove(from);
        slots.insert(position, slot);
        self.put_slots(slots);
        Ok(from)
    }

    /// Take the test `id` out of the catalog, whole, so that
    /// [`Self::restore_removed_plan`] can put it back. Deleting the active
    /// test opens the one after it, or the one before it when it is last;
    /// the project's only test is never deleted.
    pub fn remove_plan(
        &mut self,
        id: SimulationPlanId,
    ) -> Result<RemovedSimulationPlan, SimulationPlanCatalogError> {
        self.validate_plan_catalog()?;
        let order = self.plan_order();
        let position = order
            .iter()
            .position(|candidate| *candidate == id)
            .ok_or(SimulationPlanCatalogError::PlanNotFound(id))?;
        if order.len() <= 1 {
            return Err(SimulationPlanCatalogError::LastPlan);
        }
        let was_active = self
            .analysis_plan
            .as_ref()
            .is_some_and(|plan| plan.id() == id);
        let mut candidate = self.clone();
        if was_active {
            let neighbour = order
                .get(position + 1)
                .or_else(|| order.get(position - 1))
                .copied()
                .ok_or(SimulationPlanCatalogError::LastPlan)?;
            candidate.activate_plan(neighbour)?;
        }
        let mut slots = candidate.take_slots();
        let Slot::Stored(plan) = slots.remove(position) else {
            return Err(SimulationPlanCatalogError::PlanNotFound(id));
        };
        if plan.analysis_plan().has_executing_instances() {
            return Err(SimulationPlanCatalogError::PlanExecuting(id));
        }
        candidate.put_slots(slots);
        candidate.validate_plan_catalog()?;
        *self = candidate;
        Ok(RemovedSimulationPlan {
            position,
            was_active,
            plan,
        })
    }

    /// Put a test [`Self::remove_plan`] took out back where it stood, and
    /// open it again when it was open.
    pub fn restore_removed_plan(
        &mut self,
        removed: RemovedSimulationPlan,
    ) -> Result<(), SimulationPlanCatalogError> {
        self.validate_plan_catalog()?;
        let id = removed.plan.id();
        if self.plan_identities().contains(&id) {
            return Err(SimulationPlanCatalogError::DuplicatePlanIdentity(id));
        }
        self.ensure_plan_name_available(removed.plan.name(), None)?;
        if removed.position > self.plan_count() {
            return Err(SimulationPlanCatalogError::PositionOutOfRange(
                removed.position,
            ));
        }
        let mut candidate = self.clone();
        let mut slots = candidate.take_slots();
        slots.insert(removed.position, Slot::Stored(removed.plan));
        candidate.put_slots(slots);
        if removed.was_active {
            candidate.activate_plan(id)?;
        }
        candidate.validate_plan_catalog()?;
        *self = candidate;
        Ok(())
    }

    /// Copy the test `id`, everything it sets up, as a new test named
    /// `name` standing right after it, and open the copy.
    pub fn duplicate_plan(
        &mut self,
        id: SimulationPlanId,
        name: impl Into<String>,
    ) -> Result<SimulationPlanCloneOutcome, SimulationPlanCatalogError> {
        let name = SimulationPlanName::new(name)?;
        self.ensure_plan_name_available(&name, None)?;
        let source = self.export_plan(id)?;
        let active = self
            .analysis_plan
            .as_ref()
            .ok_or(SimulationPlanCatalogError::ActivePlanUnavailable)?;
        if active.has_executing_instances() {
            return Err(SimulationPlanCatalogError::PlanExecuting(active.id()));
        }
        let existing_ids = self.plan_identities();
        let copy = loop {
            let candidate = source.analysis_plan.clone_as_new()?;
            if !existing_ids.contains(&candidate.id()) {
                break candidate;
            }
        };
        let analysis_identity_map = source
            .analysis_plan
            .instances()
            .iter()
            .zip(copy.instances())
            .map(|(source, copied)| (source.id(), copied.id()))
            .collect();
        let copy_id = copy.id();
        let source_position = self
            .plan_order()
            .iter()
            .position(|candidate| *candidate == id)
            .ok_or(SimulationPlanCatalogError::PlanNotFound(id))?;
        let enabled = self.plan_enabled(id).unwrap_or(true);

        let mut candidate = self.clone();
        candidate.store_active_plan()?;
        candidate.active_plan_position = source_position + 1;
        candidate.active_plan_disabled = !enabled;
        candidate.active_plan_name = name;
        candidate.active_plan_lineage = SimulationPlanLineage::default();
        candidate.analysis_plan = Some(copy);
        candidate.reference_pvt = source.reference_pvt;
        candidate.run_set = source.run_set;
        candidate.model_bindings = source.model_bindings;
        candidate.design_configuration = source.design_configuration;
        candidate.save_policy = source.save_policy;
        candidate.options = source.options;
        candidate.soa_checks = source.soa_checks;
        candidate.validate_plan_catalog()?;
        *self = candidate;
        Ok(SimulationPlanCloneOutcome {
            source_plan_id: id,
            source_revision: source.source_revision,
            cloned_plan_id: copy_id,
            contents: SimulationPlanCloneOptions::ALL_PLAN_CONTENTS,
            analysis_identity_map,
        })
    }

    /// Snapshot one catalog entry as a portable plan document without
    /// changing the active editor.
    pub fn export_plan(
        &self,
        id: SimulationPlanId,
    ) -> Result<SimulationPlanImportDocument, SimulationPlanCatalogError> {
        self.validate_plan_catalog()?;
        if let Some(plan) = self.analysis_plan.as_ref().filter(|plan| plan.id() == id) {
            return Ok(SimulationPlanImportDocument {
                source_plan_id: plan.id(),
                source_revision: plan.revision(),
                name: self.active_plan_name.clone(),
                analysis_plan: plan.clone(),
                reference_pvt: self.reference_pvt,
                run_set: self.run_set.clone(),
                model_bindings: self.model_bindings.clone(),
                design_configuration: self.design_configuration,
                save_policy: self.save_policy,
                options: self.options.clone(),
                soa_checks: self.soa_checks.clone(),
            });
        }
        let stored = self
            .inactive_plans
            .iter()
            .find(|plan| plan.id() == id)
            .ok_or(SimulationPlanCatalogError::PlanNotFound(id))?;
        Ok(stored.to_document())
    }

    /// Create and activate a fresh root plan while retaining the current plan
    /// unchanged in the catalog.
    pub fn create_plan(
        &mut self,
        name: impl Into<String>,
    ) -> Result<SimulationPlanId, SimulationPlanCatalogError> {
        let name = SimulationPlanName::new(name)?;
        self.ensure_plan_name_available(&name, None)?;
        self.validate_plan_catalog()?;
        let active = self
            .analysis_plan
            .as_ref()
            .ok_or(SimulationPlanCatalogError::ActivePlanUnavailable)?;
        if active.has_executing_instances() {
            return Err(SimulationPlanCatalogError::PlanExecuting(active.id()));
        }

        let mut candidate = self.clone();
        candidate.store_active_plan()?;
        // A new test joins the list at its end.
        candidate.active_plan_position = candidate.inactive_plans.len();
        candidate.active_plan_disabled = false;
        let plan = SimulationPlan::new();
        let id = plan.id();
        candidate.active_plan_name = name;
        candidate.active_plan_lineage = SimulationPlanLineage::default();
        candidate.analysis_plan = Some(plan);
        candidate.reference_pvt = ReferencePvtPoint::default();
        candidate.run_set = RunSetState::default();
        candidate.model_bindings.clear();
        candidate.design_configuration = DesignConfiguration::UsedForRuns;
        candidate.save_policy = crate::output_policy::SimulationSavePolicy::default();
        candidate.options = SimulationOptions::default();
        candidate.soa_checks = None;
        candidate.validate_plan_catalog()?;
        *self = candidate;
        Ok(id)
    }

    /// Rename one plan without changing its stable identity or revision.
    pub fn rename_plan(
        &mut self,
        id: SimulationPlanId,
        name: impl Into<String>,
    ) -> Result<(), SimulationPlanCatalogError> {
        self.validate_plan_catalog()?;
        let name = SimulationPlanName::new(name)?;
        self.ensure_plan_name_available(&name, Some(id))?;
        let active = self
            .analysis_plan
            .as_ref()
            .ok_or(SimulationPlanCatalogError::ActivePlanUnavailable)?;
        if active.id() == id {
            if active.has_executing_instances() {
                return Err(SimulationPlanCatalogError::PlanExecuting(id));
            }
            self.active_plan_name = name;
            return Ok(());
        }
        let plan = self
            .inactive_plans
            .iter_mut()
            .find(|plan| plan.id() == id)
            .ok_or(SimulationPlanCatalogError::PlanNotFound(id))?;
        if plan.analysis_plan().has_executing_instances() {
            return Err(SimulationPlanCatalogError::PlanExecuting(id));
        }
        plan.rename(name);
        Ok(())
    }

    /// Recoverably archive one inactive plan.
    pub fn archive_plan(&mut self, id: SimulationPlanId) -> Result<(), SimulationPlanCatalogError> {
        self.validate_plan_catalog()?;
        if self
            .analysis_plan
            .as_ref()
            .is_some_and(|plan| plan.id() == id)
        {
            return Err(SimulationPlanCatalogError::ActivePlanCannotBeArchived(id));
        }
        let plan = self
            .inactive_plans
            .iter_mut()
            .find(|plan| plan.id() == id)
            .ok_or(SimulationPlanCatalogError::PlanNotFound(id))?;
        if plan.archived() {
            return Err(SimulationPlanCatalogError::PlanAlreadyArchived(id));
        }
        if plan.analysis_plan().has_executing_instances() {
            return Err(SimulationPlanCatalogError::PlanExecuting(id));
        }
        plan.set_archived(true);
        Ok(())
    }

    /// Restore an archived plan to the selectable catalog.
    pub fn restore_plan(&mut self, id: SimulationPlanId) -> Result<(), SimulationPlanCatalogError> {
        self.validate_plan_catalog()?;
        let plan = self
            .inactive_plans
            .iter_mut()
            .find(|plan| plan.id() == id)
            .ok_or(SimulationPlanCatalogError::PlanNotFound(id))?;
        if !plan.archived() {
            return Err(SimulationPlanCatalogError::PlanNotArchived(id));
        }
        plan.set_archived(false);
        Ok(())
    }

    /// Import a portable plan as a fresh local identity and activate it.
    /// Source lineage is retained, while analysis identities are remapped so
    /// imported references cannot collide with this project.
    pub fn import_plan(
        &mut self,
        mut document: SimulationPlanImportDocument,
    ) -> Result<SimulationPlanCloneOutcome, SimulationPlanCatalogError> {
        self.validate_plan_catalog()?;
        self.ensure_plan_name_available(&document.name, None)?;
        document.analysis_plan.prepare_after_restore();
        document.analysis_plan.validate_structure()?;
        validate_model_binding_list(&document.model_bindings)
            .map_err(SimulationPlanCatalogError::InvalidModelBindings)?;
        let current = self
            .analysis_plan
            .as_ref()
            .ok_or(SimulationPlanCatalogError::ActivePlanUnavailable)?;
        if current.has_executing_instances() {
            return Err(SimulationPlanCatalogError::PlanExecuting(current.id()));
        }
        let imported = document.analysis_plan.clone_as_new()?;
        let analysis_identity_map = document
            .analysis_plan
            .instances()
            .iter()
            .zip(imported.instances())
            .map(|(source, destination)| (source.id(), destination.id()))
            .collect::<Vec<_>>();
        let imported_id = imported.id();

        let mut candidate = self.clone();
        candidate.store_active_plan()?;
        // An imported test joins the list at its end.
        candidate.active_plan_position = candidate.inactive_plans.len();
        candidate.active_plan_disabled = false;
        candidate.active_plan_name = document.name;
        candidate.active_plan_lineage = SimulationPlanLineage::default();
        candidate.analysis_plan = Some(imported);
        candidate.reference_pvt = document.reference_pvt;
        candidate.run_set = document.run_set;
        candidate.model_bindings = document.model_bindings;
        candidate.design_configuration = document.design_configuration;
        candidate.save_policy = document.save_policy;
        candidate.options = document.options;
        candidate.soa_checks = document.soa_checks;
        candidate.validate_plan_catalog()?;
        *self = candidate;
        Ok(SimulationPlanCloneOutcome {
            source_plan_id: document.source_plan_id,
            source_revision: document.source_revision,
            cloned_plan_id: imported_id,
            contents: SimulationPlanCloneOptions::ALL_PLAN_CONTENTS,
            analysis_identity_map,
        })
    }

    /// Clone the active plan and activate the clone in one atomic operation.
    ///
    /// The source becomes an inactive named plan. Result data is not part of
    /// `SimulationSetupDocument`, so no result dataset or manifest can be duplicated by
    /// this transaction.
    pub fn clone_active_plan(
        &mut self,
        new_name: impl Into<String>,
        contents: SimulationPlanCloneOptions,
    ) -> Result<SimulationPlanCloneOutcome, SimulationPlanCatalogError> {
        let new_name = SimulationPlanName::new(new_name)?;
        self.ensure_plan_name_available(&new_name, None)?;
        self.validate_plan_catalog()?;

        let source = self
            .analysis_plan
            .as_ref()
            .ok_or(SimulationPlanCatalogError::ActivePlanUnavailable)?;
        if source.has_executing_instances() {
            return Err(SimulationPlanCatalogError::PlanExecuting(source.id()));
        }

        let existing_ids = self.plan_identities();
        let cloned_plan = loop {
            let candidate = if contents.copy_analyses {
                source.clone_as_new()?
            } else {
                SimulationPlan::empty()
            };
            if !existing_ids.contains(&candidate.id()) {
                break candidate;
            }
        };
        let source_id = source.id();
        let source_revision = source.revision();
        let cloned_id = cloned_plan.id();
        let analysis_identity_map = source
            .instances()
            .iter()
            .zip(cloned_plan.instances())
            .map(|(source, cloned)| (source.id(), cloned.id()))
            .collect();
        let cloned_lineage =
            SimulationPlanLineage::cloned_from_with_contents(source_id, source_revision, contents);
        let cloned_reference_pvt = if contents.copy_pvt_and_model_bindings {
            self.reference_pvt
        } else {
            ReferencePvtPoint::default()
        };
        let cloned_run_set = if contents.copy_pvt_and_model_bindings {
            self.run_set.clone()
        } else {
            RunSetState::default()
        };
        let cloned_model_bindings = if contents.copy_pvt_and_model_bindings {
            self.model_bindings.clone()
        } else {
            Vec::new()
        };
        let cloned_save_policy = if contents.copy_advanced_options {
            self.save_policy
        } else {
            crate::output_policy::SimulationSavePolicy::default()
        };
        let cloned_options = if contents.copy_advanced_options {
            self.options.clone()
        } else {
            SimulationOptions::default()
        };

        let mut candidate = self.clone();
        let source_position = candidate.active_plan_position();
        candidate.store_active_plan()?;
        candidate.active_plan_position = source_position + 1;
        candidate.active_plan_name = new_name;
        candidate.active_plan_lineage = cloned_lineage;
        candidate.analysis_plan = Some(cloned_plan);
        candidate.reference_pvt = cloned_reference_pvt;
        candidate.run_set = cloned_run_set;
        candidate.model_bindings = cloned_model_bindings;
        // The design under test is what a clone is a variant of, whatever
        // else it leaves behind, so it always names the same configuration.
        candidate.design_configuration = self.design_configuration;
        candidate.save_policy = cloned_save_policy;
        candidate.options = cloned_options;
        // A clone checks its design against the same limits.
        candidate.soa_checks = self.soa_checks.clone();
        candidate.validate_plan_catalog()?;
        *self = candidate;
        Ok(SimulationPlanCloneOutcome {
            source_plan_id: source_id,
            source_revision,
            cloned_plan_id: cloned_id,
            contents,
            analysis_identity_map,
        })
    }

    /// Activate an existing plan without changing either plan's durable
    /// identity or revision. The replaced active plan is retained in the same
    /// catalog slot, preserving deterministic presentation order.
    pub fn activate_plan(
        &mut self,
        id: SimulationPlanId,
    ) -> Result<(), SimulationPlanCatalogError> {
        self.validate_plan_catalog()?;
        let active = self
            .analysis_plan
            .as_ref()
            .ok_or(SimulationPlanCatalogError::ActivePlanUnavailable)?;
        if active.id() == id {
            return Ok(());
        }
        if active.has_executing_instances() {
            return Err(SimulationPlanCatalogError::PlanExecuting(active.id()));
        }
        let index = self
            .inactive_plans
            .iter()
            .position(|plan| plan.id() == id)
            .ok_or(SimulationPlanCatalogError::PlanNotFound(id))?;
        if self.inactive_plans[index]
            .analysis_plan()
            .has_executing_instances()
        {
            return Err(SimulationPlanCatalogError::PlanExecuting(id));
        }
        if self.inactive_plans[index].archived() {
            return Err(SimulationPlanCatalogError::PlanArchived(id));
        }

        // Every test keeps its place in the list: the one put away stands
        // where the active one stood, and the one opened where it stood.
        let mut candidate = self.clone();
        let position = candidate.active_plan_position();
        let target_position = if index < position { index } else { index + 1 };
        let target = candidate.inactive_plans.remove(index);
        let current = take_active_plan_for_storage(&mut candidate)?;
        let at = if position < target_position {
            position
        } else {
            position - 1
        };
        candidate.inactive_plans.insert(at, current);
        candidate.active_plan_position = target_position;
        candidate.active_plan_disabled = !target.enabled();
        candidate.active_plan_lineage = target.lineage();
        let target = target.into_document();
        candidate.active_plan_name = target.name;
        candidate.analysis_plan = Some(target.analysis_plan);
        candidate.reference_pvt = target.reference_pvt;
        candidate.run_set = target.run_set;
        candidate.model_bindings = target.model_bindings;
        candidate.design_configuration = target.design_configuration;
        candidate.save_policy = target.save_policy;
        candidate.options = target.options;
        candidate.soa_checks = target.soa_checks;
        candidate.validate_plan_catalog()?;
        *self = candidate;
        Ok(())
    }

    /// Advance the active plan revision for a committed variables, outputs,
    /// specifications, PVT, model-binding, or other plan-owned configuration
    /// change. This invalidates revision-pinned preflight evidence without
    /// pretending an analysis instance was edited.
    pub fn commit_active_plan_configuration_change(
        &mut self,
        detail: impl Into<String>,
    ) -> Result<crate::plan_model::SimulationPlanConfigurationReceipt, SimulationPlanCatalogError>
    {
        self.validate_plan_catalog()?;
        let plan = self
            .analysis_plan
            .as_mut()
            .ok_or(SimulationPlanCatalogError::ActivePlanUnavailable)?;
        let receipt = plan.commit_configuration_change(detail)?;
        Ok(receipt)
    }

    /// [`Self::commit_active_plan_configuration_change`] for a change to the
    /// active plan's payload, from `before` to `after` (`None` where the plan
    /// held none). Where a run keeps the same under both
    /// ([`SimulationPlanPayload::runs_keep_the_same`]) the change is only to
    /// what is read from its runs, so a run made before it stays current.
    pub fn commit_active_plan_payload_change(
        &mut self,
        detail: impl Into<String>,
        before: Option<&SimulationPlanPayload>,
        after: Option<&SimulationPlanPayload>,
    ) -> Result<crate::plan_model::SimulationPlanConfigurationReceipt, SimulationPlanCatalogError>
    {
        let none = SimulationPlanPayload::default();
        if !before
            .unwrap_or(&none)
            .runs_keep_the_same(after.unwrap_or(&none))
        {
            return self.commit_active_plan_configuration_change(detail);
        }
        self.validate_plan_catalog()?;
        let plan = self
            .analysis_plan
            .as_mut()
            .ok_or(SimulationPlanCatalogError::ActivePlanUnavailable)?;
        let receipt = plan.commit_reading_change(detail)?;
        Ok(receipt)
    }

    /// Validate names, identities, lineage, and every active/inactive analysis
    /// graph. Editable incompleteness is permitted; structural corruption is
    /// rejected.
    pub fn validate_plan_catalog(&self) -> Result<(), SimulationPlanCatalogError> {
        let active = self
            .analysis_plan
            .as_ref()
            .ok_or(SimulationPlanCatalogError::ActivePlanUnavailable)?;
        active.validate_structure()?;

        let mut names = HashSet::with_capacity(self.plan_count());
        names.insert(self.active_plan_name.uniqueness_key());
        let mut ids = HashSet::with_capacity(self.plan_count());
        ids.insert(active.id());
        if !self.active_plan_lineage.is_valid() {
            return Err(SimulationPlanCatalogError::InvalidLineage(active.id()));
        }
        validate_model_binding_list(&self.model_bindings)
            .map_err(SimulationPlanCatalogError::InvalidModelBindings)?;
        self.save_policy
            .validate()
            .map_err(SimulationPlanCatalogError::InvalidSavePolicy)?;

        for stored in &self.inactive_plans {
            if !names.insert(stored.name().uniqueness_key()) {
                return Err(SimulationPlanCatalogError::DuplicateName(
                    stored.name().to_string(),
                ));
            }
            if !ids.insert(stored.id()) {
                return Err(SimulationPlanCatalogError::DuplicatePlanIdentity(
                    stored.id(),
                ));
            }
            if !stored.lineage().is_valid() {
                return Err(SimulationPlanCatalogError::InvalidLineage(stored.id()));
            }
            validate_model_binding_list(stored.model_bindings())
                .map_err(SimulationPlanCatalogError::InvalidModelBindings)?;
            stored
                .save_policy()
                .validate()
                .map_err(SimulationPlanCatalogError::InvalidSavePolicy)?;
            stored.analysis_plan().validate_structure()?;
        }
        Ok(())
    }

    pub fn prepare_plan_catalog_after_restore(&mut self) {
        for plan in &mut self.inactive_plans {
            plan.prepare_after_restore();
        }
    }

    /// Put the active test away among the inactive ones, at its place in
    /// the list, leaving no test active.
    fn store_active_plan(&mut self) -> Result<(), SimulationPlanCatalogError> {
        let position = self.active_plan_position();
        let stored = take_active_plan_for_storage(self)?;
        self.inactive_plans.insert(position, stored);
        Ok(())
    }

    /// Every test in list order, the active one as a placeholder; the
    /// inactive tests are taken out until [`Self::put_slots`].
    fn take_slots(&mut self) -> Vec<Slot> {
        let mut slots = std::mem::take(&mut self.inactive_plans)
            .into_iter()
            .map(Slot::Stored)
            .collect::<Vec<_>>();
        if self.analysis_plan.is_some() {
            let position = self.active_plan_position.min(slots.len());
            slots.insert(position, Slot::Active);
        }
        slots
    }

    fn put_slots(&mut self, slots: Vec<Slot>) {
        self.active_plan_position = 0;
        for (position, slot) in slots.into_iter().enumerate() {
            match slot {
                Slot::Active => self.active_plan_position = position,
                Slot::Stored(plan) => self.inactive_plans.push(plan),
            }
        }
    }

    fn plan_identities(&self) -> HashSet<SimulationPlanId> {
        self.analysis_plan
            .iter()
            .map(SimulationPlan::id)
            .chain(self.inactive_plans.iter().map(StoredSimulationPlan::id))
            .collect()
    }

    fn ensure_plan_name_available(
        &self,
        name: &SimulationPlanName,
        except_id: Option<SimulationPlanId>,
    ) -> Result<(), SimulationPlanCatalogError> {
        let key = name.uniqueness_key();
        let active_conflicts = self
            .analysis_plan
            .as_ref()
            .is_some_and(|plan| Some(plan.id()) != except_id)
            && self.active_plan_name.uniqueness_key() == key;
        let inactive_conflicts = self
            .inactive_plans
            .iter()
            .any(|plan| Some(plan.id()) != except_id && plan.name().uniqueness_key() == key);
        if active_conflicts || inactive_conflicts {
            Err(SimulationPlanCatalogError::DuplicateName(name.to_string()))
        } else {
            Ok(())
        }
    }
}

fn take_active_plan_for_storage(
    setup: &mut SimulationSetupDocument,
) -> Result<StoredSimulationPlan, SimulationPlanCatalogError> {
    let plan = setup
        .analysis_plan
        .take()
        .ok_or(SimulationPlanCatalogError::ActivePlanUnavailable)?;
    let document = SimulationPlanImportDocument {
        source_plan_id: plan.id(),
        source_revision: plan.revision(),
        name: setup.active_plan_name.clone(),
        analysis_plan: plan,
        reference_pvt: setup.reference_pvt,
        run_set: setup.run_set.clone(),
        model_bindings: setup.model_bindings.clone(),
        design_configuration: setup.design_configuration,
        save_policy: setup.save_policy,
        options: setup.options.clone(),
        soa_checks: setup.soa_checks.clone(),
    };
    let mut stored = StoredSimulationPlan::from_document(document, setup.active_plan_lineage);
    stored.set_enabled(!setup.active_plan_disabled);
    Ok(stored)
}

/// One place in the tests list.
enum Slot {
    Active,
    Stored(StoredSimulationPlan),
}

#[cfg(test)]
mod tests;
