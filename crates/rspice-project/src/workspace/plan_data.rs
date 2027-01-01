//! Per-plan payload data: specs, design variables, saved outputs and the
//! stimulus each test chooses for a source.
//!
//! Each simulation plan owns its own payload, and these operations keep that
//! ownership exact — reading or editing one plan's data never reaches into
//! another's, and cloning a plan deep-copies the payload so the two cannot
//! drift into sharing state.

use super::*;
use rspice_design_model::stimulus::{StimulusChoice, StimulusId, TestbenchSource};
use rspice_simulation_contract::plan_payload::AnalysisNamers;
use rspice_simulation_contract::setup_state::SimulationSetup;

impl ProjectWorkspace {
    /// Resolve the payload owned by one named plan, active or not.
    ///
    /// The lookup is by identity alone and never falls back to the active
    /// plan: a plan that owns no payload record answers `None`, so a caller
    /// that projects many plans at once reports each plan's own data or
    /// nothing, rather than borrowing the active plan's numbers for a row
    /// carrying a different plan's name.
    pub fn plan_data(&self, plan_id: SimulationPlanId) -> Option<&SimulationPlanPayload> {
        self.simulation_plan_payloads
            .iter()
            .find(|record| record.plan_id == plan_id)
            .map(|record| &record.payload)
    }

    /// Mutable counterpart to [`ProjectWorkspace::plan_data`], with the same
    /// identity-only resolution.
    pub fn plan_data_mut(
        &mut self,
        plan_id: SimulationPlanId,
    ) -> Option<&mut SimulationPlanPayload> {
        self.simulation_plan_payloads
            .iter_mut()
            .find(|record| record.plan_id == plan_id)
            .map(|record| &mut record.payload)
    }

    /// Take `analysis`, which the test `plan_id` no longer has, out of the
    /// outputs, specifications and tolerances of the test that name it, and
    /// return what named it.
    pub fn forget_analysis(
        &mut self,
        plan_id: SimulationPlanId,
        analysis: AnalysisInstanceId,
    ) -> AnalysisNamers {
        self.plan_data_mut(plan_id)
            .map(|payload| payload.forget_analyses(|named| named == analysis))
            .unwrap_or_default()
    }

    /// The tests of `setup` whose outputs, specifications or tolerances name
    /// an analysis the test does not have, with what names one.
    pub fn naming_absent_analyses(
        &self,
        setup: &SimulationSetup,
    ) -> Vec<(SimulationPlanId, AnalysisNamers)> {
        self.simulation_plan_payloads
            .iter()
            .filter_map(|record| {
                let plan = setup.plan_analyses(record.plan_id)?;
                let named = record
                    .payload
                    .naming_analyses(|analysis| plan.instance(analysis).is_none());
                (!named.is_empty()).then_some((record.plan_id, named))
            })
            .collect()
    }

    /// Take every analysis a test of `setup` does not have out of what names
    /// one in it, and say what was changed, a sentence for each test.
    pub fn forget_absent_analyses(&mut self, setup: &SimulationSetup) -> Vec<String> {
        let mut said = Vec::new();
        for (plan_id, named) in self.naming_absent_analyses(setup) {
            let (Some(plan), Some(payload)) =
                (setup.plan_analyses(plan_id), self.plan_data_mut(plan_id))
            else {
                continue;
            };
            payload.forget_analyses(|analysis| plan.instance(analysis).is_none());
            let test = setup
                .plan_name(plan_id)
                .map_or_else(String::new, ToString::to_string);
            said.push(format!(
                "In the test {test}, {} named an analysis the test does not have, and no longer \
                 does. An output left with no analysis is not saved until one is chosen for it.",
                named.listed()
            ));
        }
        said
    }

    /// The tests whose reference run cannot stand among `results`, each with
    /// why it cannot.
    pub fn reference_runs_that_cannot_stand(
        &self,
        results: &crate::results::ProjectSimulationResults,
    ) -> Vec<(SimulationPlanId, &'static str)> {
        self.simulation_plan_payloads
            .iter()
            .filter_map(|record| {
                let run = record.payload.regression_baseline_run?;
                let refused = results.reference_run_refusal(record.plan_id, run)?;
                Some((record.plan_id, refused))
            })
            .collect()
    }

    /// Leave each test of `refused` with no reference run, and say so, a
    /// sentence for each. Its tolerances stay for the next reference.
    pub fn clear_reference_runs(
        &mut self,
        setup: Option<&SimulationSetup>,
        refused: &[(SimulationPlanId, &'static str)],
    ) -> Vec<String> {
        refused
            .iter()
            .map(|(plan_id, reason)| {
                if let Some(payload) = self.plan_data_mut(*plan_id) {
                    payload.regression_baseline_run = None;
                }
                let test = setup
                    .and_then(|setup| setup.plan_name(*plan_id))
                    .map_or_else(String::new, ToString::to_string);
                format!(
                    "The test {test} no longer has a reference run, because {reason}. Choose \
                     another in Verify."
                )
            })
            .collect()
    }

    /// Seed every plan's payload: the active plan's from the workspace's
    /// specification list, an inactive plan's empty. Existing plan-owned
    /// data always wins.
    pub fn seed_plan_data(
        &mut self,
        plan: &rspice_simulation_contract::setup_state::SimulationSetup,
    ) {
        if let Some(active) = &plan.analysis_plan {
            self.migrate_active_plan_data(active.id());
        }
        for inactive in plan.inactive_plans() {
            self.migrate_inactive_plan_data(inactive.id());
        }
    }

    pub fn migrate_active_plan_data(&mut self, plan_id: SimulationPlanId) {
        if self.plan_data(plan_id).is_none() {
            self.simulation_plan_payloads
                .push(SimulationPlanPayloadRecord {
                    plan_id,
                    payload: SimulationPlanPayload {
                        specs: self.specs.clone(),
                        ..SimulationPlanPayload::default()
                    },
                });
        }
        if let Some(payload) = self.plan_data_mut(plan_id)
            && payload.specification_definitions.is_empty()
            && !payload.specs.is_empty()
        {
            payload.specification_definitions = payload
                .specs
                .iter()
                .enumerate()
                .map(|(index, entry)| SpecificationDefinition::from_legacy(plan_id, index, entry))
                .collect();
        }
        self.sync_legacy_specs_projection(plan_id);
    }

    /// Seed a retained inactive plan without copying the active plan's legacy
    /// specification projection into a different ownership boundary.
    pub fn migrate_inactive_plan_data(&mut self, plan_id: SimulationPlanId) {
        if self.plan_data(plan_id).is_none() {
            self.simulation_plan_payloads
                .push(SimulationPlanPayloadRecord {
                    plan_id,
                    payload: SimulationPlanPayload::default(),
                });
        }
    }

    pub fn ensure_active_plan_data(
        &mut self,
        plan_id: SimulationPlanId,
    ) -> &mut SimulationPlanPayload {
        self.migrate_active_plan_data(plan_id);
        self.plan_data_mut(plan_id)
            .expect("migration inserts the requested plan payload")
    }

    pub fn active_specs(&self, plan_id: SimulationPlanId) -> &[SpecEntry] {
        self.plan_data(plan_id)
            .map_or(self.specs.as_slice(), |payload| payload.specs.as_slice())
    }

    pub fn replace_active_specs(&mut self, plan_id: SimulationPlanId, specs: Vec<SpecEntry>) {
        let payload = self.ensure_active_plan_data(plan_id);
        let mut previous = std::mem::take(&mut payload.specification_definitions);
        payload.specification_definitions = specs
            .iter()
            .map(|entry| {
                previous
                    .iter()
                    .position(|definition| {
                        definition
                            .measurement
                            .eq_ignore_ascii_case(&entry.measurement)
                    })
                    .map(|position| {
                        let mut definition = previous.remove(position);
                        definition.apply_legacy_projection(entry);
                        definition
                    })
                    .unwrap_or_else(|| SpecificationDefinition::new_from_projection(entry))
            })
            .collect();
        payload.specs = specs.clone();
        self.specs = specs;
    }

    /// Replace the canonical governed requirement set and refresh its legacy
    /// scalar projection atomically.
    ///
    /// Governed editors must use this boundary. Routing a definition through
    /// `replace_active_specs` would necessarily discard comparison kind,
    /// producer binding, guard band, role, source, or waiver information that
    /// the scalar compatibility projection cannot represent.
    pub fn replace_active_specification_definitions(
        &mut self,
        plan_id: SimulationPlanId,
        definitions: Vec<SpecificationDefinition>,
    ) {
        let specs = definitions
            .iter()
            .map(SpecificationDefinition::projected_entry)
            .collect::<Vec<_>>();
        let payload = self.ensure_active_plan_data(plan_id);
        payload.specification_definitions = definitions;
        payload.specs = specs.clone();
        self.specs = specs;
    }

    pub fn sync_legacy_specs_projection(&mut self, plan_id: SimulationPlanId) {
        if let Some(specs) = self.plan_data(plan_id).map(|payload| payload.specs.clone()) {
            self.specs = specs;
        }
    }

    pub fn add_design_variable(
        &mut self,
        plan_id: SimulationPlanId,
        variable: DesignVariable,
    ) -> Result<(), SimulationConfigurationError> {
        variable.validate().map_err(|message| {
            SimulationConfigurationError::InvalidDesignVariable {
                plan_id,
                index: self
                    .plan_data(plan_id)
                    .map_or(0, |payload| payload.design_variables.len()),
                message,
            }
        })?;
        let payload = self.ensure_active_plan_data(plan_id);
        if payload
            .design_variables
            .iter()
            .any(|existing| existing.name.eq_ignore_ascii_case(&variable.name))
        {
            return Err(SimulationConfigurationError::DesignVariableNameConflict {
                plan_id,
                name: variable.name,
            });
        }
        payload.design_variables.push(variable);
        Ok(())
    }

    /// Add a batch of design variables to one plan as a single transaction.
    ///
    /// The batch is the unit of acceptance. Every candidate is validated, and
    /// every name is checked against both the plan's existing registry and the
    /// rows that precede it in the batch, before any of them is adopted — a
    /// spec sheet that names one variable twice, or names one the plan already
    /// owns, is refused whole rather than leaving the registry holding
    /// whichever rows happened to come first. The refusal names the offending
    /// variable, because a batch import has no other way to say which row is
    /// wrong.
    pub fn add_design_variables(
        &mut self,
        plan_id: SimulationPlanId,
        variables: Vec<DesignVariable>,
    ) -> Result<(), SimulationConfigurationError> {
        let mut candidate = self.clone();
        for variable in variables {
            // Accumulating into the candidate is what makes a name repeated
            // inside the batch collide: by the time the second row is checked,
            // the first is already in the registry it is checked against.
            candidate.add_design_variable(plan_id, variable)?;
        }
        candidate.validate_simulation_configuration()?;

        *self = candidate;
        Ok(())
    }

    /// Replace the expression of one plan-owned design variable as a single
    /// validated workspace transaction.
    ///
    /// The stable identity and all engineering metadata are retained. The
    /// variable revision advances exactly once for every committed update.
    /// Validation runs against a complete cloned workspace before assignment,
    /// so a malformed expression, range violation, revision exhaustion, or
    /// unrelated configuration invariant leaves the source workspace intact.
    pub fn update_design_variable_expression(
        &mut self,
        plan_id: SimulationPlanId,
        variable_id: DesignVariableId,
        expression: impl Into<String>,
    ) -> Result<ObjectRevision, SimulationConfigurationError> {
        let revisions =
            self.update_design_variable_expressions(plan_id, &[(variable_id, expression.into())])?;
        Ok(revisions[0].1)
    }

    /// Atomically replace multiple expressions in one active-plan payload.
    /// Every target is resolved and validated in the same candidate workspace,
    /// which avoids partial commits and scales independently of update count.
    pub fn update_design_variable_expressions(
        &mut self,
        plan_id: SimulationPlanId,
        updates: &[(DesignVariableId, String)],
    ) -> Result<Vec<(DesignVariableId, ObjectRevision)>, SimulationConfigurationError> {
        let mut candidate = self.clone();
        let payload = candidate
            .plan_data_mut(plan_id)
            .ok_or(SimulationConfigurationError::PlanPayloadMissing { plan_id })?;
        let mut seen = std::collections::HashSet::with_capacity(updates.len());
        let mut revisions = Vec::with_capacity(updates.len());
        for (variable_id, expression) in updates {
            if !seen.insert(*variable_id) {
                return Err(
                    SimulationConfigurationError::DuplicateDesignVariableUpdate {
                        plan_id,
                        variable_id: *variable_id,
                    },
                );
            }
            let index = payload
                .design_variables
                .iter()
                .position(|variable| variable.id == *variable_id)
                .ok_or(SimulationConfigurationError::DesignVariableNotFound {
                    plan_id,
                    variable_id: *variable_id,
                })?;
            let variable = &mut payload.design_variables[index];
            let next_revision = variable.revision.next().map_err(|source| {
                SimulationConfigurationError::DesignVariableRevision {
                    plan_id,
                    variable_id: *variable_id,
                    source,
                }
            })?;
            variable.expression.clone_from(expression);
            variable.revision = next_revision;
            variable.validate().map_err(|message| {
                SimulationConfigurationError::InvalidDesignVariable {
                    plan_id,
                    index,
                    message,
                }
            })?;
            revisions.push((*variable_id, next_revision));
        }
        candidate.validate_simulation_configuration()?;

        *self = candidate;
        Ok(revisions)
    }

    /// Replace every user-editable field of one plan-owned design variable as
    /// a single validated workspace transaction.
    ///
    /// The replacement's identity and revision are intentionally ignored:
    /// persisted identity belongs to the existing record. A semantic no-op
    /// returns the current revision without publishing a transaction; an
    /// actual replacement advances exactly once. Validation runs against a cloned
    /// workspace, so invalid fields, a name conflict, revision exhaustion, or
    /// any project-level invariant failure leaves the source workspace intact.
    pub fn replace_design_variable(
        &mut self,
        plan_id: SimulationPlanId,
        variable_id: DesignVariableId,
        mut replacement: DesignVariable,
    ) -> Result<ObjectRevision, SimulationConfigurationError> {
        let mut candidate = self.clone();
        let payload = candidate
            .plan_data_mut(plan_id)
            .ok_or(SimulationConfigurationError::PlanPayloadMissing { plan_id })?;
        let index = payload
            .design_variables
            .iter()
            .position(|variable| variable.id == variable_id)
            .ok_or(SimulationConfigurationError::DesignVariableNotFound {
                plan_id,
                variable_id,
            })?;
        if payload
            .design_variables
            .iter()
            .enumerate()
            .any(|(other_index, variable)| {
                other_index != index && variable.name.eq_ignore_ascii_case(&replacement.name)
            })
        {
            return Err(SimulationConfigurationError::DesignVariableNameConflict {
                plan_id,
                name: replacement.name,
            });
        }

        let current_revision = payload.design_variables[index].revision;
        replacement.id = variable_id;
        replacement.revision = current_revision;
        replacement.validate().map_err(|message| {
            SimulationConfigurationError::InvalidDesignVariable {
                plan_id,
                index,
                message,
            }
        })?;
        if replacement == payload.design_variables[index] {
            return Ok(current_revision);
        }

        let next_revision = current_revision.next().map_err(|source| {
            SimulationConfigurationError::DesignVariableRevision {
                plan_id,
                variable_id,
                source,
            }
        })?;
        replacement.revision = next_revision;
        payload.design_variables[index] = replacement;
        candidate.validate_simulation_configuration()?;

        *self = candidate;
        Ok(next_revision)
    }

    /// Remove one plan-owned design variable atomically.
    ///
    /// The removed value is returned so command layers can build an exact undo
    /// or recovery receipt without reconstructing engineering metadata.
    pub fn remove_design_variable(
        &mut self,
        plan_id: SimulationPlanId,
        variable_id: DesignVariableId,
    ) -> Result<DesignVariable, SimulationConfigurationError> {
        let mut candidate = self.clone();
        let payload = candidate
            .plan_data_mut(plan_id)
            .ok_or(SimulationConfigurationError::PlanPayloadMissing { plan_id })?;
        let index = payload
            .design_variables
            .iter()
            .position(|variable| variable.id == variable_id)
            .ok_or(SimulationConfigurationError::DesignVariableNotFound {
                plan_id,
                variable_id,
            })?;
        let removed = payload.design_variables.remove(index);
        candidate.validate_simulation_configuration()?;

        *self = candidate;
        Ok(removed)
    }

    /// Duplicate one plan-owned variable under a caller-supplied unique name.
    ///
    /// The copy receives a fresh stable identity and starts at the initial
    /// revision. All engineering metadata is retained and the existing add
    /// path supplies field and case-insensitive name validation. The returned
    /// identity allows callers to select the committed copy immediately.
    pub fn duplicate_design_variable(
        &mut self,
        plan_id: SimulationPlanId,
        variable_id: DesignVariableId,
        name: impl Into<String>,
    ) -> Result<DesignVariableId, SimulationConfigurationError> {
        let source = self
            .plan_data(plan_id)
            .ok_or(SimulationConfigurationError::PlanPayloadMissing { plan_id })?
            .design_variables
            .iter()
            .find(|variable| variable.id == variable_id)
            .cloned()
            .ok_or(SimulationConfigurationError::DesignVariableNotFound {
                plan_id,
                variable_id,
            })?;
        let mut duplicate = source;
        duplicate.id = DesignVariableId::new();
        duplicate.revision = ObjectRevision::INITIAL;
        duplicate.name = name.into();
        let duplicate_id = duplicate.id;

        let mut candidate = self.clone();
        candidate.add_design_variable(plan_id, duplicate)?;
        candidate.validate_simulation_configuration()?;

        *self = candidate;
        Ok(duplicate_id)
    }

    pub fn add_saved_output(
        &mut self,
        plan_id: SimulationPlanId,
        output: SavedOutput,
    ) -> Result<(), SimulationConfigurationError> {
        output
            .validate()
            .map_err(|message| SimulationConfigurationError::InvalidSavedOutput {
                plan_id,
                index: self
                    .plan_data(plan_id)
                    .map_or(0, |payload| payload.saved_outputs.len()),
                message,
            })?;
        let payload = self.ensure_active_plan_data(plan_id);
        if payload
            .saved_outputs
            .iter()
            .any(|existing| existing.name.eq_ignore_ascii_case(&output.name))
        {
            return Err(SimulationConfigurationError::SavedOutputNameConflict {
                plan_id,
                name: output.name,
            });
        }
        payload.saved_outputs.push(output);
        Ok(())
    }

    /// Replace every user-editable field of one plan-owned saved output as a
    /// single validated workspace transaction.
    ///
    /// Identity and revision belong to the existing record, so the
    /// replacement's own values for those are ignored. A semantic no-op
    /// returns the current revision without advancing it; an actual change
    /// advances exactly once. Validation runs against a cloned workspace, so a
    /// malformed expression, a name that collides with another output, or any
    /// project-level invariant failure leaves the source workspace intact.
    pub fn replace_saved_output(
        &mut self,
        plan_id: SimulationPlanId,
        output_id: SavedOutputId,
        mut replacement: SavedOutput,
    ) -> Result<ObjectRevision, SimulationConfigurationError> {
        let mut candidate = self.clone();
        let payload = candidate
            .plan_data_mut(plan_id)
            .ok_or(SimulationConfigurationError::PlanPayloadMissing { plan_id })?;
        let index = payload
            .saved_outputs
            .iter()
            .position(|output| output.id == output_id)
            .ok_or(SimulationConfigurationError::SavedOutputNotFound { plan_id, output_id })?;
        if payload
            .saved_outputs
            .iter()
            .enumerate()
            .any(|(other_index, output)| {
                other_index != index && output.name.eq_ignore_ascii_case(&replacement.name)
            })
        {
            return Err(SimulationConfigurationError::SavedOutputNameConflict {
                plan_id,
                name: replacement.name,
            });
        }

        let current_revision = payload.saved_outputs[index].revision;
        replacement.id = output_id;
        replacement.revision = current_revision;
        replacement.validate().map_err(|message| {
            SimulationConfigurationError::InvalidSavedOutput {
                plan_id,
                index,
                message,
            }
        })?;
        if replacement == payload.saved_outputs[index] {
            return Ok(current_revision);
        }

        let next_revision = current_revision.next().map_err(|source| {
            SimulationConfigurationError::SavedOutputRevision {
                plan_id,
                output_id,
                source,
            }
        })?;
        replacement.revision = next_revision;
        payload.saved_outputs[index] = replacement;
        candidate.validate_simulation_configuration()?;

        *self = candidate;
        Ok(next_revision)
    }

    /// Remove one plan-owned saved output by its stable identity.
    ///
    /// Atomic with respect to validation: the removal is applied to a
    /// candidate and only adopted once the whole configuration still
    /// validates, so a removal that would leave the plan inconsistent — a
    /// specification bound to the output, say — leaves the plan untouched.
    pub fn remove_saved_output(
        &mut self,
        plan_id: SimulationPlanId,
        output_id: SavedOutputId,
    ) -> Result<SavedOutput, SimulationConfigurationError> {
        let mut candidate = self.clone();
        let payload = candidate
            .plan_data_mut(plan_id)
            .ok_or(SimulationConfigurationError::PlanPayloadMissing { plan_id })?;
        let index = payload
            .saved_outputs
            .iter()
            .position(|output| output.id == output_id)
            .ok_or(SimulationConfigurationError::SavedOutputNotFound { plan_id, output_id })?;
        let removed = payload.saved_outputs.remove(index);
        candidate.validate_simulation_configuration()?;

        *self = candidate;
        Ok(removed)
    }

    /// Duplicate one plan-owned saved output under a caller-supplied unique
    /// name.
    ///
    /// The copy receives a fresh stable identity and starts at the initial
    /// revision, so it is a new record rather than a second reference to the
    /// existing one. Its analyses and its Plot and Save ticks are kept, which
    /// is the point: the expression
    /// is what the caller intends to change afterwards. The existing add path
    /// supplies field and case-insensitive name validation, and the returned
    /// identity allows callers to select the committed copy immediately.
    pub fn duplicate_saved_output(
        &mut self,
        plan_id: SimulationPlanId,
        output_id: SavedOutputId,
        name: impl Into<String>,
    ) -> Result<SavedOutputId, SimulationConfigurationError> {
        let source = self
            .plan_data(plan_id)
            .ok_or(SimulationConfigurationError::PlanPayloadMissing { plan_id })?
            .saved_outputs
            .iter()
            .find(|output| output.id == output_id)
            .cloned()
            .ok_or(SimulationConfigurationError::SavedOutputNotFound { plan_id, output_id })?;
        let mut duplicate = source;
        duplicate.id = SavedOutputId::new();
        duplicate.revision = ObjectRevision::INITIAL;
        duplicate.name = name.into();
        let duplicate_id = duplicate.id;

        let mut candidate = self.clone();
        candidate.add_saved_output(plan_id, duplicate)?;
        candidate.validate_simulation_configuration()?;

        *self = candidate;
        Ok(duplicate_id)
    }

    /// Copy or initialize the payload for a newly cloned plan. The insertion
    /// is atomic with respect to validation: no target record is created on
    /// any error. The source's reference run is never copied: it is a run of
    /// that test, and the clone has none of its own yet. Returns the copy of
    /// each output, for what else of the test reads them.
    pub fn clone_plan_data(
        &mut self,
        source_plan_id: SimulationPlanId,
        cloned_plan_id: SimulationPlanId,
        copy_variables_outputs_specs: bool,
        copy_regression_tolerances: bool,
        analysis_identity_map: &[(AnalysisInstanceId, AnalysisInstanceId)],
    ) -> Result<HashMap<SavedOutputId, SavedOutputId>, SimulationConfigurationError> {
        if self.plan_data(cloned_plan_id).is_some() {
            return Err(SimulationConfigurationError::PlanPayloadAlreadyExists {
                plan_id: cloned_plan_id,
            });
        }
        let source = (copy_variables_outputs_specs || copy_regression_tolerances)
            .then(|| {
                self.plan_data(source_plan_id).cloned().ok_or(
                    SimulationConfigurationError::PlanPayloadMissing {
                        plan_id: source_plan_id,
                    },
                )
            })
            .transpose()?;
        let remap = analysis_identity_map
            .iter()
            .copied()
            .collect::<HashMap<_, _>>();
        let (
            design_variables,
            saved_outputs,
            save_blocks,
            specs,
            specification_definitions,
            specification_policy,
            stimulus_choices,
            output_map,
        ) = if copy_variables_outputs_specs {
            let source = source.as_ref().expect("copy request resolves source above");
            let design_variables = source
                .design_variables
                .iter()
                .map(|variable| variable.cloned_for_new_plan())
                .collect::<Vec<_>>();
            let saved_outputs = source
                .saved_outputs
                .iter()
                .map(|output| output.cloned_for_new_plan(&remap))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|analysis_id| {
                    SimulationConfigurationError::MissingClonedAnalysisMapping { analysis_id }
                })?;
            let output_map = cloned_output_map(&source.saved_outputs, &saved_outputs);
            let definitions = if source.specification_definitions.is_empty() {
                source
                    .specs
                    .iter()
                    .enumerate()
                    .map(|(index, entry)| {
                        SpecificationDefinition::from_legacy(cloned_plan_id, index, entry)
                    })
                    .collect()
            } else {
                source
                    .specification_definitions
                    .iter()
                    .enumerate()
                    .map(|(index, definition)| {
                        definition.cloned_for_new_plan(cloned_plan_id, index, &remap, &output_map)
                    })
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|analysis_id| {
                        SimulationConfigurationError::MissingClonedAnalysisMapping { analysis_id }
                    })?
            };
            (
                design_variables,
                saved_outputs,
                source.save_blocks.clone(),
                source.specs.clone(),
                definitions,
                source.specification_policy.clone(),
                source.stimulus_choices.clone(),
                output_map,
            )
        } else {
            (
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                SpecificationPolicy::default(),
                Vec::new(),
                HashMap::new(),
            )
        };
        let regression_tolerances = if copy_regression_tolerances {
            let source = source.as_ref().expect("copy request resolves source above");
            source
                .regression_tolerances
                .iter()
                .map(|rule| rule.cloned_for_new_plan(&remap))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|analysis_id| {
                    SimulationConfigurationError::MissingClonedAnalysisMapping { analysis_id }
                })?
        } else {
            Vec::new()
        };
        let payload = SimulationPlanPayload {
            design_variables,
            saved_outputs,
            save_blocks,
            specs,
            specification_definitions,
            specification_policy,
            regression_baseline_run: None,
            regression_tolerances,
            stimulus_choices,
        };
        self.simulation_plan_payloads
            .push(SimulationPlanPayloadRecord {
                plan_id: cloned_plan_id,
                payload,
            });
        self.sync_legacy_specs_projection(cloned_plan_id);
        Ok(output_map)
    }

    /// Import a portable payload under a fresh local plan identity while
    /// remapping every analysis-scoped reference. The reference run is left
    /// out: it is a run of the test the payload was written from. Returns the
    /// output each of the payload's became.
    pub fn import_plan_data(
        &mut self,
        cloned_plan_id: SimulationPlanId,
        source: &SimulationPlanPayload,
        analysis_identity_map: &[(AnalysisInstanceId, AnalysisInstanceId)],
    ) -> Result<HashMap<SavedOutputId, SavedOutputId>, SimulationConfigurationError> {
        if self.plan_data(cloned_plan_id).is_some() {
            return Err(SimulationConfigurationError::PlanPayloadAlreadyExists {
                plan_id: cloned_plan_id,
            });
        }
        let remap = analysis_identity_map
            .iter()
            .copied()
            .collect::<HashMap<_, _>>();
        let design_variables = source
            .design_variables
            .iter()
            .map(|variable| variable.cloned_for_new_plan())
            .collect::<Vec<_>>();
        let saved_outputs =
            source
                .saved_outputs
                .iter()
                .map(|output| output.cloned_for_new_plan(&remap))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|analysis_id| {
                    SimulationConfigurationError::MissingClonedAnalysisMapping { analysis_id }
                })?;
        let output_map = cloned_output_map(&source.saved_outputs, &saved_outputs);
        let specification_definitions = if source.specification_definitions.is_empty() {
            source
                .specs
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    SpecificationDefinition::from_legacy(cloned_plan_id, index, entry)
                })
                .collect()
        } else {
            source
                .specification_definitions
                .iter()
                .enumerate()
                .map(|(index, definition)| {
                    definition.cloned_for_new_plan(cloned_plan_id, index, &remap, &output_map)
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(|analysis_id| {
                    SimulationConfigurationError::MissingClonedAnalysisMapping { analysis_id }
                })?
        };
        let regression_tolerances =
            source
                .regression_tolerances
                .iter()
                .map(|rule| rule.cloned_for_new_plan(&remap))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|analysis_id| {
                    SimulationConfigurationError::MissingClonedAnalysisMapping { analysis_id }
                })?;
        self.simulation_plan_payloads
            .push(SimulationPlanPayloadRecord {
                plan_id: cloned_plan_id,
                payload: SimulationPlanPayload {
                    design_variables,
                    saved_outputs,
                    save_blocks: source.save_blocks.clone(),
                    specs: source.specs.clone(),
                    specification_definitions,
                    specification_policy: source.specification_policy.clone(),
                    regression_baseline_run: None,
                    regression_tolerances,
                    stimulus_choices: source.stimulus_choices.clone(),
                },
            });
        self.sync_legacy_specs_projection(cloned_plan_id);
        Ok(output_map)
    }

    /// Make `choice` the plan's choice for its source, in place of any the
    /// plan held for that source.
    pub fn choose_stimulus(&mut self, plan_id: SimulationPlanId, choice: StimulusChoice) {
        let payload = self.ensure_active_plan_data(plan_id);
        match payload
            .stimulus_choices
            .iter_mut()
            .find(|held| held.source == choice.source)
        {
            Some(held) => *held = choice,
            None => payload.stimulus_choices.push(choice),
        }
    }

    /// Drop the plan's choice for `source`, so its runs drive the source as
    /// drawn. Returns the choice dropped, if the plan held one.
    pub fn clear_stimulus_choice(
        &mut self,
        plan_id: SimulationPlanId,
        source: &TestbenchSource,
    ) -> Option<StimulusChoice> {
        let choices = &mut self.plan_data_mut(plan_id)?.stimulus_choices;
        let index = choices.iter().position(|held| held.source == *source)?;
        Some(choices.remove(index))
    }

    /// The plans that choose `stimulus` for a source, in the order they are
    /// kept.
    pub fn plans_choosing(&self, stimulus: StimulusId) -> Vec<SimulationPlanId> {
        self.simulation_plan_payloads
            .iter()
            .filter(|record| {
                record
                    .payload
                    .stimulus_choices
                    .iter()
                    .any(|choice| choice.stimulus == stimulus)
            })
            .map(|record| record.plan_id)
            .collect()
    }

    /// Each plan's stimulus choices, in the order the plans are kept: one
    /// pass for a reader that needs every stimulus's choosers at once.
    pub fn stimulus_choices_by_test(
        &self,
    ) -> impl Iterator<Item = (SimulationPlanId, &[StimulusChoice])> {
        self.simulation_plan_payloads
            .iter()
            .map(|record| (record.plan_id, record.payload.stimulus_choices.as_slice()))
    }
}

/// Each source output's identity paired with its cloned copy's, for what in a
/// clone names an output: its specifications.
///
/// The mapping is built by position, which is exact because both clone paths
/// produce the cloned outputs by mapping the source slice in order.
fn cloned_output_map(
    source_outputs: &[SavedOutput],
    cloned_outputs: &[SavedOutput],
) -> HashMap<SavedOutputId, SavedOutputId> {
    source_outputs
        .iter()
        .zip(cloned_outputs)
        .map(|(source, cloned)| (source.id, cloned.id))
        .collect()
}
