//! Operations over [`SimulationState`].

use super::*;
use crate::product::{DatasetId, RunId};
use rspice_results::saved_output::SavedOutputReceipt;

impl SimulationState {
    /// Lifecycle of the exact execution currently owned by the controller.
    #[must_use]
    pub fn active_execution_lifecycle(&self) -> Option<SimulationRunLifecycle> {
        let identity = self.execution.active_execution?;
        self.retained
            .runs
            .iter()
            .find(|run| run.execution_identity() == Some(identity))
            .map(|run| run.lifecycle)
    }

    /// Whether a new identity-bound cancellation request can be accepted.
    #[must_use]
    pub fn can_request_abort_active_run(&self) -> bool {
        if self.execution.preparing_candidate {
            return !self.execution.trigger_abort;
        }
        self.execution.active_execution.is_some()
            && self.execution.abort_request.is_none()
            && matches!(
                self.active_execution_lifecycle(),
                Some(SimulationRunLifecycle::Preparing | SimulationRunLifecycle::Running)
            )
    }

    /// Whether the active execution is already waiting for cancellation
    /// acknowledgement from the runner.
    #[must_use]
    pub fn cancellation_is_pending(&self) -> bool {
        (self.execution.preparing_candidate && self.execution.trigger_abort)
            || self
                .execution
                .active_execution
                .is_some_and(|identity| self.execution.abort_request == Some(identity))
            || matches!(
                self.active_execution_lifecycle(),
                Some(SimulationRunLifecycle::Cancelling)
            )
    }

    /// Materialize one authenticated deferred output from the immutable
    /// retained source analysis. Stable identities are used so a UI action
    /// cannot target a different row after history reorder or pruning.
    pub fn materialize_deferred_saved_output(
        &mut self,
        run_id: RunId,
        analysis_id: u64,
        receipt_index: usize,
    ) -> Result<(), String> {
        let run_index = self
            .retained
            .runs
            .iter()
            .position(|run| run.run_id == run_id)
            .ok_or_else(|| "saved-output dataset is no longer retained".to_owned())?;
        let analysis_index = self.retained.runs[run_index]
            .analyses
            .iter()
            .position(|analysis| analysis.id == analysis_id)
            .ok_or_else(|| "saved-output analysis is no longer retained".to_owned())?;
        rspice_simulation::output_contract::materialization::materialize_deferred_saved_output(
            &mut self.retained.runs[run_index].analyses[analysis_index].data,
            receipt_index,
        )?;
        self.retained.runs[run_index].validate_provenance()?;

        if self.view.active_run_idx == Some(run_index)
            && self.view.active_analysis_idx == Some(analysis_index)
        {
            self.sync_selected_analysis_waveforms();
        } else {
            self.view.data_version = self.view.data_version.wrapping_add(1);
        }
        Ok(())
    }

    /// Atomically replace yield evidence and its stable dataset authority.
    /// Empty result sets cannot retain stale provenance from a prior run.
    ///
    /// This is a new generation of the retained evidence. The distribution
    /// sheet resolves its spec limits, its yield verdict and the consistency
    /// check behind them once per data version, so replacing the evidence
    /// underneath that memo without moving the version left the sheet showing
    /// the previous run's limits against the new population.
    pub fn replace_yield_evidence(
        &mut self,
        results: Vec<YieldResult>,
        provenance: Option<YieldAnalysisProvenance>,
    ) {
        self.retained.yield_evidence.replace(results, provenance);
        self.view.data_version = self.view.data_version.wrapping_add(1);
    }

    /// Yield evidence for the currently selected result dataset. Callers use
    /// this instead of displaying evidence from whichever run happened to
    /// complete most recently.
    #[must_use]
    pub fn yield_results_for_active_dataset(&self) -> Option<&[YieldResult]> {
        self.active_run().and_then(|run| {
            self.retained
                .yield_evidence
                .for_run_ids(run.run_id, run.dataset_id)
        })
    }

    /// The Monte Carlo analysis whose trials the yield evidence judges: the
    /// active analysis when it is one, otherwise the active run's last
    /// successful one.
    #[must_use]
    pub fn yield_analysis(&self) -> Option<&AnalysisResult> {
        let is_campaign = |analysis: &&AnalysisResult| {
            analysis.success
                && matches!(
                    analysis.family_metadata,
                    Some(
                        rspice_results::family_metadata::AnalysisResultFamilyMetadata::MonteCarlo { .. }
                    )
                )
        };
        self.active_analysis()
            .filter(is_campaign)
            .or_else(|| self.active_run()?.analyses.iter().rev().find(is_campaign))
    }

    /// Judge the yield analysis's trials against the active plan's limits,
    /// unless the held evidence was judged from exactly these.
    ///
    /// Yield is derived and never stored: the trials and the limits both
    /// persist, so judging them again after a load, a finished run, a run
    /// selection or a limit edited by any route gives every reader of the
    /// evidence the yield of the limits as they stand. A run another plan owns,
    /// or a manual deck, is judged against no limits, as every Verify page
    /// judges it.
    pub fn refresh_yield_evidence(
        &mut self,
        setup: &rspice_simulation_contract::setup_state::SimulationSetup,
        workspace: &rspice_project::ProjectWorkspace,
    ) {
        let plan_id = setup.stable_analysis_plan().ok().map(|plan| plan.id());
        let payload = plan_id.and_then(|plan_id| workspace.plan_data(plan_id));
        let (specs, definitions) = if self.evidence_domain(plan_id).answers_a_plan_limit() {
            payload.map_or((workspace.specs.as_slice(), &[][..]), |payload| {
                (
                    payload.specs.as_slice(),
                    payload.specification_definitions.as_slice(),
                )
            })
        } else {
            (&[][..], &[][..])
        };
        let judged = self.active_run().zip(self.yield_analysis());
        // Corners & sweeps' Monte Carlo keeps each trial as an analysis of its
        // own, at its own point; a run with no campaign analysis is judged
        // over those.
        let trials = self
            .active_run()
            .filter(|_| judged.is_none())
            .map(|run| (run, run_mode_trials(run)))
            .filter(|(_, trials)| !trials.is_empty());
        let key = judged
            .map(|(run, analysis)| (run.dataset_id, analysis.id))
            .or_else(|| {
                let (run, trials) = trials.as_ref()?;
                Some((run.dataset_id, trials.iter().map(|trial| trial.id).max()?))
            });
        if self
            .retained
            .yield_evidence
            .is_judged_from(key, specs, definitions)
        {
            return;
        }
        let (results, provenance) = match (judged, &trials) {
            (Some((run, analysis)), _) => (
                rspice_results::yield_analysis::judge_monte_carlo(
                    &analysis.data,
                    &prepared_limits(specs, definitions),
                ),
                rspice_results::yield_analysis::monte_carlo_provenance(
                    run.run_id,
                    run.dataset_id,
                    &analysis.data,
                ),
            ),
            (None, Some((run, trials))) => {
                let trials = trials.iter().map(|trial| &trial.data).collect::<Vec<_>>();
                (
                    rspice_results::yield_analysis::judge_monte_carlo_trials(
                        &trials,
                        &prepared_limits(specs, definitions),
                    ),
                    rspice_results::yield_analysis::monte_carlo_trials_provenance(
                        run.run_id,
                        run.dataset_id,
                        &trials,
                    ),
                )
            }
            (None, None) => (Vec::new(), None),
        };
        self.retained.yield_evidence.replace_judged(
            results,
            provenance,
            rspice_results::yield_analysis::YieldBasis::new(key, specs, definitions),
        );
        self.view.data_version = self.view.data_version.wrapping_add(1);
    }

    /// Judge the selected run against the active plan's limits and read its
    /// checks, unless both were built from exactly these inputs.
    ///
    /// Every verification view reads this one sheet, so no two can disagree
    /// about a run. It is built again only when the selected run, its
    /// evidence or the plan's limits change, by any route; a frame that
    /// changes none of them judges nothing. A run another plan owns, or a
    /// manual deck, is shown with its values and no verdict.
    pub fn refresh_verification(
        &mut self,
        setup: &rspice_simulation_contract::setup_state::SimulationSetup,
        workspace: &rspice_project::ProjectWorkspace,
    ) {
        let plan_id = setup.stable_analysis_plan().ok().map(|plan| plan.id());
        let payload = plan_id.and_then(|plan_id| workspace.plan_data(plan_id));
        let (specs, definitions, policy) =
            payload.map_or((workspace.specs.as_slice(), &[][..], None), |payload| {
                (
                    payload.specs.as_slice(),
                    payload.specification_definitions.as_slice(),
                    Some(&payload.specification_policy),
                )
            });
        // The outputs the test gained after the selected run are read from
        // it first, so the sheet judges a limit on one as the run would have.
        let outputs = payload.map_or(&[][..], |payload| payload.saved_outputs.as_slice());
        let mut late = std::mem::take(&mut self.retained.late_outputs);
        late.refresh(
            plan_id.and_then(|plan_id| self.active_run_for_plan(plan_id)),
            outputs,
        );
        self.retained.late_outputs = late;
        let late = self.retained.late_outputs.revision();
        let run = self.active_run().map(|run| VerifiedRun::of(run, plan_id));
        if self.retained.verification.is_built_from(
            run.as_ref(),
            plan_id,
            specs,
            definitions,
            policy,
            late,
        ) {
            return;
        }
        let specifications = prepared_limits(specs, definitions);
        let prepared_policy = policy
            .and_then(|policy| {
                rspice_results::specification::PreparedSpecificationPolicy::new(policy.clone()).ok()
            })
            .unwrap_or_default();
        let judged_late = definitions.iter().any(|definition| {
            definition
                .output
                .is_some_and(|output| self.retained.late_outputs.holds(output))
        });
        let with_late = judged_late.then(|| self.active_run()).flatten().map(|run| {
            let mut data = run.data.clone();
            for (position, receipt) in self.retained.late_outputs.of_run(run.dataset_id) {
                if let Some(analysis) = data.analyses.get_mut(position) {
                    // A reading of an output edited since stands in for
                    // what the run kept of it.
                    let receipts = &mut analysis.data.saved_output_receipts;
                    receipts.retain(|kept| kept.output_id != receipt.output_id);
                    receipts.push(receipt.clone());
                }
            }
            data
        });
        let retained = with_late
            .as_ref()
            .or_else(|| self.active_run().map(|run| &run.data));
        let sheet = rspice_results::verification::Sheet::build::<AnalysisResult, RetainedTrace>(
            &specifications,
            &prepared_policy,
            retained,
            plan_id,
        );
        let checks = retained.map_or_else(
            rspice_results::verification::Checks::default,
            rspice_results::verification::Checks::of::<AnalysisResult, RetainedTrace>,
        );
        let memo = &mut self.retained.verification;
        memo.basis = Some(VerificationBasis {
            run,
            plan_id,
            specs: specs.to_vec(),
            definitions: definitions.to_vec(),
            policy: policy.cloned(),
            late,
        });
        memo.sheet = Some(sheet);
        memo.checks = checks;
        memo.revision = memo.revision.wrapping_add(1);
    }

    /// What `run` gives the output `output`, analysis position by
    /// position: the readings taken of it since the run was shown, for an
    /// output its test gained or edited after it ran, else the values it
    /// kept.
    #[must_use]
    pub fn output_receipts<'a>(
        &'a self,
        run: &'a SimulationRun,
        output: crate::product::SavedOutputId,
    ) -> Vec<(usize, &'a SavedOutputReceipt)> {
        let late: Vec<_> = self
            .late_output_receipts(run)
            .filter(|(_, receipt)| receipt.output_id == output)
            .collect();
        if !late.is_empty() {
            return late;
        }
        run.analyses
            .iter()
            .enumerate()
            .flat_map(|(position, analysis)| {
                analysis
                    .saved_output_receipts
                    .iter()
                    .filter(move |receipt| receipt.output_id == output)
                    .map(move |receipt| (position, receipt))
            })
            .collect()
    }

    /// The scalar at the nominal point, or the first scalar when a study
    /// has no nominal. Use the same receipt for the value and its unit.
    #[must_use]
    pub fn nominal_scalar_output<'a>(
        &'a self,
        run: &'a SimulationRun,
        output: crate::product::SavedOutputId,
    ) -> Option<&'a SavedOutputReceipt> {
        let mut first = None;
        for (position, receipt) in self.output_receipts(run, output) {
            if receipt.value().is_none() {
                continue;
            }
            let nominal = run
                .analyses
                .get(position)
                .and_then(|analysis| analysis.provenance())
                .and_then(|provenance| provenance.pvt_point())
                .is_none_or(|point| point.is_nominal());
            if nominal {
                return Some(receipt);
            }
            first.get_or_insert(receipt);
        }
        first
    }

    /// The readings taken of `run` for the outputs its test gained after it
    /// ran, analysis position by position; none for a run not shown.
    pub fn late_output_receipts<'a>(
        &'a self,
        run: &SimulationRun,
    ) -> impl Iterator<Item = (usize, &'a SavedOutputReceipt)> {
        self.retained.late_outputs.of_run(run.dataset_id)
    }

    /// The selected run judged against the active plan's limits, as the
    /// last [`Self::refresh_verification`] built it; `None` before the
    /// first.
    #[must_use]
    pub fn verification_sheet(&self) -> Option<&rspice_results::verification::Sheet> {
        self.retained.verification.sheet.as_ref()
    }

    /// Every check the selected run evaluated, as the last
    /// [`Self::refresh_verification`] read them.
    #[must_use]
    pub fn verification_checks(&self) -> &rspice_results::verification::Checks {
        &self.retained.verification.checks
    }

    /// Changes each time the sheet and checks are built again, so a view
    /// that keeps anything drawn from them knows when to draw it again.
    #[must_use]
    pub fn verification_revision(&self) -> u64 {
        self.retained.verification.revision
    }

    /// Request cancellation of the exact execution active at this instant, or
    /// of the optimization that is preparing its next candidate. No other
    /// abort request is emitted when the controller has no authoritative
    /// active execution.
    pub fn request_abort_active_run(&mut self) -> Result<(), String> {
        if self.execution.preparing_candidate {
            self.execution.trigger_abort = true;
            return Ok(());
        }
        let identity = self
            .execution
            .active_execution
            .ok_or_else(|| "there is no active simulation execution to cancel".to_owned())?;
        if let Some(requested) = self.execution.abort_request {
            return Err(if requested == identity {
                "simulation cancellation is already pending".to_owned()
            } else {
                "a cancellation request for another simulation execution is still pending"
                    .to_owned()
            });
        }
        let run = self
            .retained
            .runs
            .iter()
            .find(|run| run.execution_identity() == Some(identity))
            .ok_or_else(|| {
                format!(
                    "active simulation execution {} / {} has no retained run",
                    identity.job_id, identity.run_id
                )
            })?;
        if run.lifecycle == SimulationRunLifecycle::Cancelling {
            return Err(format!(
                "simulation run {} cancellation is already in progress",
                run.id
            ));
        }
        if !matches!(
            run.lifecycle,
            SimulationRunLifecycle::Preparing | SimulationRunLifecycle::Running
        ) {
            return Err(format!(
                "simulation run {} has already finished and cannot be cancelled",
                run.id
            ));
        }
        self.execution.abort_request = Some(identity);
        self.execution.trigger_abort = true;
        Ok(())
    }

    // =========================================================================
    // Multi-Run Results Management (Cadence Spectre PSF-style)
    // =========================================================================

    /// Allocate a fixture run without preparing a simulation.
    #[cfg(any(test, feature = "test-support"))]
    pub fn start_run(&mut self) -> &mut SimulationRun {
        self.start_run_with_receipt(None)
            .expect("fixture run sequence is available")
    }

    /// Allocate a run for external evidence; the importer seals its provenance
    /// and payload before publishing it. Exhaustion does not mutate history.
    pub fn start_imported_run(&mut self) -> Result<&mut SimulationRun, String> {
        self.start_run_with_receipt(None)
    }

    /// Start a run already sealed by the exact consumed prepared snapshot.
    /// Sequence exhaustion leaves history, selection, and retention unchanged.
    pub fn start_prepared_run(
        &mut self,
        receipt: PreparedRunReceipt,
    ) -> Result<&mut SimulationRun, String> {
        self.start_run_with_receipt(Some(receipt))
    }

    fn start_run_with_receipt(
        &mut self,
        receipt: Option<PreparedRunReceipt>,
    ) -> Result<&mut SimulationRun, String> {
        let next_run_id = self.retained.next_run_id.checked_add(1).ok_or_else(|| {
            "The project run sequence is exhausted; start a new project to add another run."
                .to_owned()
        })?;
        let plan_scoped = receipt
            .as_ref()
            .and_then(PreparedRunReceipt::simulation_plan_id)
            .is_some();
        self.retained.next_run_id = next_run_id;
        let run = match receipt {
            Some(receipt) => SimulationRun::new_prepared(self.retained.next_run_id, receipt),
            None => SimulationRun::new(self.retained.next_run_id),
        };

        // Insert at front (newest first)
        self.retained.runs.insert(0, run);

        // Set as active run
        self.view.active_run_idx = Some(0);
        self.view.active_analysis_idx = None;

        // Prune history if needed
        if !plan_scoped {
            self.prune_runs_history();
        }
        self.prune_overlay_dataset_ids();

        // Return mutable reference to the new run
        Ok(&mut self.retained.runs[0])
    }

    /// Complete the current run and update legacy waveforms for compatibility
    ///
    /// This syncs the new run-based results with the legacy flat waveforms list
    /// so existing waveform viewer code continues to work.
    ///
    /// The analysis already shown stays shown: the reader may have chosen it
    /// while the run streamed. A run with none shown yet shows its first.
    pub fn complete_run(&mut self) {
        if let Some(run_idx) = self.view.active_run_idx
            && let Some(run) = self.retained.runs.get(run_idx)
            && !run.analyses.is_empty()
        {
            match self.view.active_analysis_idx {
                Some(index) if index < run.analyses.len() => {
                    self.sync_selected_analysis_waveforms();
                }
                _ => {
                    self.select_analysis(0);
                }
            }
        }
    }

    /// Select a run by index
    ///
    /// Returns true if the run exists and was selected.
    ///
    /// Selecting the run already shown, on an analysis it holds, changes
    /// nothing: a window or document that is already on its run is drawn on
    /// every frame, and re-selecting it reset the analysis to the first and
    /// moved the data version each time. Another run shows the analysis it
    /// showed when it was last left, else its first. A run with no analyses
    /// clears the displayed waveforms so the viewer cannot show stale traces.
    pub fn select_run(&mut self, run_idx: usize) -> bool {
        let Some(run) = self.retained.runs.get(run_idx) else {
            return false;
        };
        let analyses = run.analyses.len();
        if self.view.active_run_idx == Some(run_idx)
            && self
                .view
                .active_analysis_idx
                .is_some_and(|index| index < analyses)
        {
            return true;
        }
        let analysis = self
            .view
            .remembered_analyses
            .get(&run.run_id)
            .copied()
            .filter(|index| *index < analyses)
            .or_else(|| (analyses > 0).then_some(0));
        self.remember_shown_analysis();
        self.view.active_run_idx = Some(run_idx);
        self.view.active_analysis_idx = analysis;
        self.sync_selected_analysis_waveforms();
        true
    }

    /// Show one analysis of one run, moving the data version once. Selecting
    /// the run and then the analysis moved it twice and showed the run's
    /// first analysis in between.
    pub fn select_run_analysis(&mut self, run_idx: usize, analysis_idx: usize) -> bool {
        let Some(run) = self.retained.runs.get(run_idx) else {
            return false;
        };
        if analysis_idx >= run.analyses.len() {
            return false;
        }
        if self.view.active_run_idx == Some(run_idx)
            && self.view.active_analysis_idx == Some(analysis_idx)
        {
            return true;
        }
        if self.view.active_run_idx != Some(run_idx) {
            self.remember_shown_analysis();
        }
        self.view.active_run_idx = Some(run_idx);
        self.view.active_analysis_idx = Some(analysis_idx);
        self.sync_selected_analysis_waveforms();
        true
    }

    /// Note the analysis the shown run is on, for when it is shown again.
    fn remember_shown_analysis(&mut self) {
        if let Some(run) = self.active_run()
            && let Some(analysis) = self.view.active_analysis_idx
        {
            let run_id = run.run_id;
            self.view.remembered_analyses.insert(run_id, analysis);
        }
    }

    /// Select an analysis within the current run
    ///
    /// Returns true if the analysis exists and was selected.
    pub fn select_analysis(&mut self, analysis_idx: usize) -> bool {
        if let Some(run_idx) = self.view.active_run_idx
            && let Some(run) = self.retained.runs.get(run_idx)
            && analysis_idx < run.analyses.len()
        {
            self.view.active_analysis_idx = Some(analysis_idx);
            self.sync_selected_analysis_waveforms();
            return true;
        }
        false
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn select_latest_analysis(&mut self) -> bool {
        let Some(run_idx) = self.view.active_run_idx else {
            return false;
        };
        let Some(last_idx) = self
            .retained
            .runs
            .get(run_idx)
            .and_then(|run| run.analyses.len().checked_sub(1))
        else {
            return false;
        };
        self.view.active_analysis_idx = Some(last_idx);
        self.sync_selected_analysis_waveforms();
        true
    }

    /// Get the currently active run (if any)
    pub fn active_run(&self) -> Option<&SimulationRun> {
        self.view
            .active_run_idx
            .and_then(|idx| self.retained.runs.get(idx))
    }

    // =========================================================================
    // Run overlay (signal owns hue, run owns weight)
    // =========================================================================

    /// Select a run by its legacy display sequence.
    pub fn select_run_by_sequence(&mut self, run_sequence: u64) -> bool {
        let Some(run_idx) = self
            .retained
            .runs
            .iter()
            .position(|run| run.id == run_sequence)
        else {
            return false;
        };
        self.select_run(run_idx)
    }

    /// New samples arrived for a run addressed by display sequence: redraw
    /// them if the run is shown, and select nothing.
    ///
    /// Every live update, checkpoint and finished analysis used to select
    /// the run's newest analysis, so while a run streamed no other run could
    /// stay on screen and the reader's choice of analysis was undone each
    /// time. A shown run with no analysis shown yet shows its first, so a run
    /// that has just started shows what it streams. A run that is not shown
    /// only moves the data version, for whatever reads it elsewhere.
    pub fn refresh_run_samples(&mut self, run_sequence: u64) -> bool {
        if self.shown_analysis_of(run_sequence).is_none() {
            return false;
        }
        self.sync_selected_analysis_waveforms();
        true
    }

    /// [`Self::refresh_run_samples`] for analysis `analysis_index` of the run, with `shown`
    /// the view's copy of that analysis's waveforms, built away from the frame: when the view
    /// shows that analysis, `shown` is installed whole and what the view showed comes back;
    /// otherwise `shown` itself comes back. Either way the caller lets go of what comes back
    /// where its size costs no frame.
    pub fn refresh_run_samples_with(
        &mut self,
        run_sequence: u64,
        analysis_index: usize,
        shown: ShownWaveforms,
    ) -> ShownWaveforms {
        match self.shown_analysis_of(run_sequence) {
            Some(index) if index == analysis_index => self.view.install_waveforms(shown),
            Some(_) => {
                self.sync_selected_analysis_waveforms();
                shown
            }
            None => shown,
        }
    }

    /// The analysis the view shows of the run `run_sequence`, when it shows that run: its first
    /// once it has one and none is chosen. A run that is not shown only moves the data version.
    fn shown_analysis_of(&mut self, run_sequence: u64) -> Option<usize> {
        let shown = self
            .retained
            .runs
            .iter()
            .position(|run| run.id == run_sequence)
            .filter(|index| self.view.active_run_idx == Some(*index));
        let Some(run_idx) = shown else {
            self.view.data_version = self.view.data_version.wrapping_add(1);
            return None;
        };
        let analyses = self.retained.runs[run_idx].analyses.len();
        if analyses == 0 {
            return None;
        }
        if self
            .view
            .active_analysis_idx
            .is_none_or(|index| index >= analyses)
        {
            self.view.active_analysis_idx = Some(0);
        }
        self.view.active_analysis_idx
    }

    /// Whether a dataset is currently overlaid onto the active dataset.
    pub fn is_dataset_overlaid(&self, dataset_id: DatasetId) -> bool {
        self.view.overlay_dataset_ids.contains(&dataset_id)
    }

    /// Toggle a dataset in or out of the overlay set. The active dataset is
    /// always drawn and cannot be overlaid onto itself; toggling it is a no-op.
    /// Returns the new membership state.
    pub fn toggle_dataset_overlay(&mut self, dataset_id: DatasetId) -> bool {
        if self
            .active_run()
            .is_some_and(|run| run.dataset_id == dataset_id)
        {
            return false;
        }
        if let Some(pos) = self
            .view
            .overlay_dataset_ids
            .iter()
            .position(|id| *id == dataset_id)
        {
            self.view.overlay_dataset_ids.remove(pos);
            self.view.data_version = self.view.data_version.wrapping_add(1);
            false
        } else if self.retained.run_by_dataset_id(dataset_id).is_some() {
            self.view.overlay_dataset_ids.push(dataset_id);
            self.view.data_version = self.view.data_version.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// The datasets drawn behind the active one: those overlaid one by one,
    /// then the [`overlay_previous`](SimulationViewState::overlay_previous)
    /// runs of the active run's plan just before it in the history.
    pub fn overlaid_dataset_ids(&self) -> Vec<DatasetId> {
        let mut ids = self.view.overlay_dataset_ids.clone();
        let plan_of = |run: &SimulationRun| {
            run.prepared_receipt()
                .and_then(|receipt| receipt.simulation_plan_id())
        };
        if let Some(active) = self.view.active_run_idx
            && let Some(plan) = self.retained.runs.get(active).and_then(plan_of)
        {
            // The history lists the newest run first: the runs before the
            // active one come after it.
            let previous = self
                .retained
                .runs
                .iter()
                .skip(active + 1)
                .filter(|run| plan_of(run) == Some(plan))
                .take(self.view.overlay_previous);
            for run in previous {
                if !ids.contains(&run.dataset_id) {
                    ids.push(run.dataset_id);
                }
            }
        }
        ids
    }

    /// The runs to draw: the active run first (full weight), then every
    /// overlaid run in history order (reduced weight). The active run never
    /// repeats even when its ID is also in the overlay set.
    pub fn display_runs(&self) -> Vec<&SimulationRun> {
        let mut out = Vec::new();
        let active_id = self.active_run().map(|run| run.dataset_id);
        if let Some(run) = self.active_run() {
            out.push(run);
        }
        let overlaid = self.overlaid_dataset_ids();
        for run in &self.retained.runs {
            if Some(run.dataset_id) != active_id && overlaid.contains(&run.dataset_id) {
                out.push(run);
            }
        }
        out
    }

    /// Forget the view's references to runs that left the history: the
    /// overlays, and the analysis each run was last shown on.
    fn prune_overlay_dataset_ids(&mut self) {
        let runs = &self.retained.runs;
        self.view
            .overlay_dataset_ids
            .retain(|id| runs.iter().any(|run| run.dataset_id == *id));
        self.view
            .remembered_analyses
            .retain(|id, _| runs.iter().any(|run| run.run_id == *id));
    }

    /// Get the currently active analysis (if any)
    pub fn active_analysis(&self) -> Option<&AnalysisResult> {
        self.active_run().and_then(|run| {
            self.view
                .active_analysis_idx
                .and_then(|idx| run.analyses.get(idx))
        })
    }

    /// Get mutable reference to the currently active run
    #[cfg(any(test, feature = "test-support"))]
    pub fn active_run_mut(&mut self) -> Option<&mut SimulationRun> {
        self.view
            .active_run_idx
            .and_then(|idx| self.retained.runs.get_mut(idx))
    }

    /// The selected immutable dataset only when it belongs to `plan_id`.
    /// Legacy datasets predate prepared receipts and remain readable; every
    /// current prepared dataset is fail-closed against its frozen plan owner.
    pub fn active_run_for_plan(
        &self,
        plan_id: crate::product::SimulationPlanId,
    ) -> Option<&SimulationRun> {
        self.active_run()
            .filter(|run| run.evidence_domain(Some(plan_id)).answers_a_plan_limit())
    }

    /// How the selected dataset relates to the plan whose limits are being read.
    ///
    /// The one owner of that question. Two surfaces answer a limit against the
    /// selected dataset — the studio's requirements page and Verify's cockpit —
    /// and they used to decide independently whether the dataset was theirs to
    /// judge, so the same run could be evidence on one and silently absent from
    /// the other. Both now classify it here and say which case they are in.
    #[must_use]
    pub fn evidence_domain(
        &self,
        plan_id: Option<crate::product::SimulationPlanId>,
    ) -> EvidenceDomain {
        self.active_run().map_or(EvidenceDomain::NoDataset, |run| {
            run.evidence_domain(plan_id)
        })
    }

    /// Clear all runs history
    pub fn clear_runs(&mut self) {
        if self.execution.has_active_execution() {
            return;
        }
        let cleared = std::mem::take(&mut *self.retained.runs);
        self.retained
            .runs
            .record_deleted(cleared.iter().map(|run| run.run_id));
        self.retained.deleted_runs.extend(cleared);
        let left_out = std::mem::take(&mut self.retained.left_out_runs);
        self.retained.deleted_left_out_runs.extend(left_out);
        let decks = std::mem::take(&mut self.retained.executed_decks);
        self.retained.deleted_decks.extend(decks.iter().cloned());
        self.view.active_run_idx = None;
        self.view.active_analysis_idx = None;
        self.view.overlay_dataset_ids.clear();
        self.replace_yield_evidence(Vec::new(), None);
        self.sync_selected_analysis_waveforms();
        // Don't reset next_run_id to preserve uniqueness
    }

    /// Delete every retained run `keep` does not accept, and return how many
    /// went. The shown run stays shown when it is kept; otherwise the newest
    /// kept run is shown. Decks, overlays and yield evidence that belonged to
    /// a deleted run go with it. Nothing is deleted while an execution owns
    /// the history.
    pub fn delete_runs(&mut self, keep: impl Fn(&SimulationRun) -> bool) -> usize {
        if self.execution.has_active_execution() {
            return 0;
        }
        let shown = self.active_run().map(|run| run.run_id);
        if self.retained.runs.iter().all(&keep) {
            return 0;
        }
        let (kept, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut *self.retained.runs)
            .into_iter()
            .partition(|run| keep(run));
        *self.retained.runs = kept;
        self.retained
            .runs
            .record_deleted(gone.iter().map(|run| run.run_id));
        let deleted = gone.len();
        let decks = &self.retained.executed_decks;
        let held: Vec<ExecutedDeck> = gone
            .iter()
            .filter_map(|run| decks.get(run.id).cloned())
            .collect();
        self.retained.deleted_decks.extend(held);
        self.retained.deleted_runs.extend(gone);
        self.prune_overlay_dataset_ids();
        self.prune_executed_decks();
        self.prune_yield_evidence_provenance();
        match shown.and_then(|id| self.retained.runs.iter().position(|run| run.run_id == id)) {
            Some(index) => self.view.active_run_idx = Some(index),
            None => {
                // The index left behind names whichever run moved into it.
                self.view.active_run_idx = None;
                self.view.active_analysis_idx = None;
                if !self.select_run(0) {
                    self.sync_selected_analysis_waveforms();
                }
            }
        }
        deleted
    }

    /// Delete the records of the runs that could not be read, and return how
    /// many went. Nothing is deleted while an execution owns the history.
    pub fn delete_left_out_runs(&mut self) -> usize {
        if self.execution.has_active_execution() {
            return 0;
        }
        let gone = std::mem::take(&mut self.retained.left_out_runs);
        let deleted = gone.len();
        let decks = &self.retained.executed_decks;
        let held: Vec<ExecutedDeck> = gone
            .iter()
            .filter_map(|run| decks.get(run.id?).cloned())
            .collect();
        self.retained.deleted_decks.extend(held);
        self.retained.deleted_left_out_runs.extend(gone);
        self.prune_executed_decks();
        deleted
    }

    /// Put every run deleted or cleared since the project opened back into
    /// the history, each where its sequence places it among the runs there,
    /// with its samples and the decks it executed; return how many came
    /// back. Yield evidence needs no holding: it is judged again from the
    /// run shown.
    /// Nothing is restored while an execution owns the history.
    pub fn restore_deleted_runs(&mut self) -> usize {
        if self.execution.has_active_execution()
            || (self.retained.deleted_runs.is_empty()
                && self.retained.deleted_left_out_runs.is_empty())
        {
            return 0;
        }
        let restored = std::mem::take(&mut self.retained.deleted_runs);
        let left_out = std::mem::take(&mut self.retained.deleted_left_out_runs);
        let count = restored.len() + left_out.len();
        self.retained.left_out_runs.extend(left_out);
        let decks = std::mem::take(&mut self.retained.deleted_decks);
        self.put_runs_back(restored, decks);
        count
    }

    /// Put `runs` into the history, each where its sequence places it, with
    /// the `decks` they executed, which rejoin the archive in run order under
    /// its ceilings. The run shown stays shown.
    pub fn put_runs_back(&mut self, runs: Vec<SimulationRun>, held: Vec<ExecutedDeck>) {
        let shown = self.active_run().map(|run| run.run_id);
        if !held.is_empty() {
            let mut decks: Vec<ExecutedDeck> = self
                .retained
                .executed_decks
                .iter()
                .cloned()
                .chain(held)
                .collect();
            decks.sort_by_key(|deck| deck.run_id);
            let mut archive = ExecutedDeckArchive::default();
            for deck in decks {
                archive.retain(deck);
            }
            self.retained.executed_decks = archive;
        }
        for run in runs {
            let at = self
                .retained
                .runs
                .iter()
                .position(|kept| kept.id < run.id)
                .unwrap_or(self.retained.runs.len());
            self.retained.next_run_id = self.retained.next_run_id.max(run.id);
            self.retained.runs.insert(at, run);
        }
        // The runs put back moved the ones made before them down the list.
        match shown.and_then(|id| self.retained.runs.iter().position(|run| run.run_id == id)) {
            Some(index) => self.view.active_run_idx = Some(index),
            None if !self.select_run(0) => self.sync_selected_analysis_waveforms(),
            None => {}
        }
    }

    /// Put every sample a retained run still holds in memory into results
    /// store segments, so a file written next names segments and holds no
    /// samples. A history already in the store is left untouched, its
    /// revision with it. Fails with the first run the store cannot take.
    pub fn store_retained_samples(&mut self) -> Result<(), String> {
        let holding: Vec<usize> = self
            .retained
            .runs
            .iter()
            .enumerate()
            .filter(|(_, run)| run.holds_samples_in_memory())
            .map(|(index, _)| index)
            .collect();
        for index in holding {
            let run = &mut self.retained.runs[index];
            let label = run.label.clone();
            run.store_samples()
                .map_err(|error| format!("{label}: {error}"))?;
        }
        Ok(())
    }

    /// Replace persisted run history and rebuild every derived selection cache.
    ///
    /// Project files persist stable run and dataset IDs plus a run-local
    /// analysis sequence rather than fragile vector indices. On restore, this
    /// method maps that composite reference back to the current history layout
    /// and falls back to the first available analysis when no selection exists.
    pub fn restore_run_history(
        &mut self,
        runs: Vec<SimulationRun>,
        next_run_id: u64,
        active_run_id: Option<RunId>,
        active_dataset_id: Option<DatasetId>,
        active_analysis_sequence: Option<u64>,
        overlay_dataset_ids: Vec<DatasetId>,
    ) {
        self.retained.runs = runs.into();
        self.retained.left_out_runs.clear();
        self.retained.deleted_left_out_runs.clear();
        self.retained.deleted_runs.clear();
        self.retained.deleted_decks.clear();
        // Loading a project must not apply the retired project-global limit to
        // a history now owned by multiple simulation plans. Each plan applies
        // its own policy when it next creates or explicitly edits retention.

        let max_run_id = self
            .retained
            .runs
            .iter()
            .map(|run| run.id)
            .max()
            .unwrap_or(0);
        self.retained.next_run_id = next_run_id.max(max_run_id);

        self.view.active_run_idx = match (active_run_id, active_dataset_id) {
            (Some(run_id), Some(dataset_id)) => self
                .retained
                .runs
                .iter()
                .position(|run| run.run_id == run_id && run.dataset_id == dataset_id),
            (Some(run_id), None) => self
                .retained
                .runs
                .iter()
                .position(|run| run.run_id == run_id),
            (None, Some(dataset_id)) => self
                .retained
                .runs
                .iter()
                .position(|run| run.dataset_id == dataset_id),
            (None, None) => None,
        }
        .or_else(|| (!self.retained.runs.is_empty()).then_some(0));

        self.view.active_analysis_idx = self.view.active_run_idx.and_then(|run_idx| {
            let run = &self.retained.runs[run_idx];
            active_analysis_sequence
                .and_then(|id| run.analyses.iter().position(|analysis| analysis.id == id))
                .or_else(|| (!run.analyses.is_empty()).then_some(0))
        });

        let active_id = self.active_run().map(|run| run.dataset_id);
        self.view.overlay_dataset_ids.clear();
        for id in overlay_dataset_ids {
            if Some(id) != active_id
                && self.retained.runs.iter().any(|run| run.dataset_id == id)
                && !self.view.overlay_dataset_ids.contains(&id)
            {
                self.view.overlay_dataset_ids.push(id);
            }
        }

        // Whatever this session had run is not this history. Its decks are
        // dropped here rather than left to be addressed by a run sequence the
        // opened project gave to a different run; the project's own retained
        // decks are installed afterwards.
        self.prune_executed_decks();
        self.sync_selected_analysis_waveforms();
    }

    /// Keep the runs that belong to no test within the project's limit on
    /// kept runs. A test's runs are counted against its own limit, as its
    /// next run starts.
    ///
    /// Three runs are never discarded: a golden baseline, a run a saved result
    /// document reads, and the newest run in the history. When those alone
    /// exceed the limit the history stays over it, because the alternative is
    /// destroying a signed-off baseline, a document's data or the dataset a
    /// run has just produced, and none is what "retain fewer" asks for.
    fn prune_runs_history(&mut self) {
        let limit = self.retained.effective_retained_dataset_limit();
        let selected_run_id = self.active_run().map(|run| run.run_id);
        let held = &self.retained.held_by_documents;
        let dropped = self.retained.runs.prune_runs(limit, held);
        self.note_dropped(None, limit, dropped);
        // Pinning makes pruning remove from the middle, so the index-based
        // selection is re-resolved from the identity it pointed at rather than
        // left to land on whichever run shifted into that slot.
        if let Some(run_id) = selected_run_id {
            self.view.active_run_idx = self
                .retained
                .runs
                .iter()
                .position(|run| run.run_id == run_id);
            if self.view.active_run_idx.is_none() {
                self.view.active_analysis_idx = None;
            }
        }
        self.prune_executed_decks();
        self.prune_yield_evidence_provenance();
    }

    /// Keep for the Console which runs the limit on kept runs dropped.
    fn note_dropped(
        &mut self,
        test: Option<crate::product::SimulationPlanId>,
        limit: usize,
        dropped: Vec<SimulationRun>,
    ) {
        if !dropped.is_empty() {
            let names = dropped.iter().map(|run| run.name().to_owned()).collect();
            self.retained
                .dropped_by_limit
                .push(crate::state::DroppedRuns { test, limit, names });
        }
    }

    pub fn prune_plan_runs(&mut self, plan_id: crate::product::SimulationPlanId, limit: usize) {
        let selected_run_id = self.active_run().map(|run| run.run_id);
        let held = &self.retained.held_by_documents;
        let dropped = self
            .retained
            .runs
            .prune_plan_runs(plan_id, limit, selected_run_id, held);
        self.note_dropped(Some(plan_id), limit.max(1), dropped);
        if let Some(run_id) = selected_run_id {
            self.view.active_run_idx = self
                .retained
                .runs
                .iter()
                .position(|run| run.run_id == run_id);
            if self.view.active_run_idx.is_none() {
                self.view.active_analysis_idx = None;
            }
        }
        self.prune_overlay_dataset_ids();
        self.prune_executed_decks();
        self.prune_yield_evidence_provenance();
    }

    /// Classify a retained run for retention.
    ///
    /// Returns whether the run is in the history. Deliberately does **not**
    /// prune: releasing a baseline says the dataset is no longer special, not
    /// that it should be discarded now, and the oldest pruneable dataset is
    /// usually the one just released — so pruning here would destroy it on the
    /// same click, with no undo and no confirmation. It becomes eligible at the
    /// next run, which is when retention discards anything else. Until then
    /// the project may hold more than its limit.
    pub fn set_run_retention(&mut self, run_id: RunId, retention: RunRetention) -> bool {
        self.retained.runs.set_run_retention(run_id, retention)
    }

    fn sync_selected_analysis_waveforms(&mut self) {
        let selected_waveforms = self
            .view
            .active_run_idx
            .and_then(|run_idx| self.retained.runs.get(run_idx))
            .and_then(|run| {
                self.view
                    .active_analysis_idx
                    .and_then(|analysis_idx| run.analyses.get(analysis_idx))
            })
            .map(|analysis| analysis.waveforms.clone())
            .unwrap_or_default();

        self.view.replace_waveforms(selected_waveforms);
    }

    /// Drop the executed decks of runs that are no longer in the history.
    ///
    /// Retention discards a dataset; the deck that dataset's engine read is
    /// part of what it cost and part of what it explained, so it goes at the
    /// same moment. Keeping it would leave a deck addressable only by a run
    /// sequence nothing resolves — and would spend the archive's ceiling, and
    /// the project's storage, on it.
    fn prune_executed_decks(&mut self) {
        let runs = &self.retained.runs;
        let left_out = &self.retained.left_out_runs;
        self.retained.executed_decks.retain_runs(|run_id| {
            runs.iter().any(|run| run.id == run_id)
                || left_out.iter().any(|run| run.id == Some(run_id))
        });
    }

    fn prune_yield_evidence_provenance(&mut self) {
        let is_retained = self.retained.yield_provenance().is_some_and(|provenance| {
            self.retained.runs.iter().any(|run| {
                run.run_id == provenance.source_run_id
                    && run.dataset_id == provenance.source_dataset_id
            })
        });
        if self.retained.yield_provenance().is_some() && !is_retained {
            self.replace_yield_evidence(Vec::new(), None);
        }
    }
}

/// The analyses of `run` that are Monte Carlo trials of Corners & sweeps:
/// each at a point that drew a trial. The nominal point's are none of them.
fn run_mode_trials(run: &SimulationRun) -> Vec<&AnalysisResult> {
    run.analyses
        .iter()
        .filter(|analysis| {
            analysis
                .provenance()
                .and_then(|provenance| provenance.pvt_point())
                .and_then(rspice_results::provenance::AnalysisResultPvtPoint::trial)
                .is_some()
        })
        .collect()
}

/// A plan's limits as the judge holds them: its governed definitions when it
/// has them, otherwise its legacy rows. A row that does not validate is
/// judged by nothing, as the run that sealed it would refuse it.
fn prepared_limits(
    specs: &[rspice_results::specification::SpecEntry],
    definitions: &[rspice_results::specification::SpecificationDefinition],
) -> Vec<rspice_results::specification::PreparedSpecification> {
    use rspice_results::specification::PreparedSpecification;
    if definitions.is_empty() {
        specs
            .iter()
            .filter_map(|entry| PreparedSpecification::new(entry.clone()).ok())
            .collect()
    } else {
        definitions
            .iter()
            .filter_map(|definition| {
                PreparedSpecification::from_definition(definition.clone()).ok()
            })
            .collect()
    }
}

/// The selected run's verification sheet and checks, and what they were
/// built from. Derived, never saved: the runs and the plan's limits both
/// persist, so a loaded project builds it again.
#[derive(Debug, Clone, Default)]
pub struct VerificationMemo {
    basis: Option<VerificationBasis>,
    sheet: Option<rspice_results::verification::Sheet>,
    checks: rspice_results::verification::Checks,
    revision: u64,
}

impl VerificationMemo {
    fn is_built_from(
        &self,
        run: Option<&VerifiedRun>,
        plan_id: Option<crate::product::SimulationPlanId>,
        specs: &[rspice_results::specification::SpecEntry],
        definitions: &[rspice_results::specification::SpecificationDefinition],
        policy: Option<&rspice_results::specification::SpecificationPolicy>,
        late: u64,
    ) -> bool {
        self.basis.as_ref().is_some_and(|basis| {
            basis.run.as_ref() == run
                && basis.plan_id == plan_id
                && basis.specs == specs
                && basis.definitions == definitions
                && basis.policy.as_ref() == policy
                && basis.late == late
        })
    }
}

/// The inputs one sheet was built from, compared by value because a limit
/// can change by any route that edits the plan.
#[derive(Debug, Clone, PartialEq)]
struct VerificationBasis {
    run: Option<VerifiedRun>,
    plan_id: Option<crate::product::SimulationPlanId>,
    specs: Vec<rspice_results::specification::SpecEntry>,
    definitions: Vec<rspice_results::specification::SpecificationDefinition>,
    policy: Option<rspice_results::specification::SpecificationPolicy>,
    /// The revision of the readings of outputs the test gained after the
    /// run.
    late: u64,
}

/// What of a run its sheet reads: which run, whose evidence it is, how far
/// it got, and what each analysis retained. A run still running gains
/// analyses; one that finishes changes its lifecycle.
#[derive(Debug, Clone, PartialEq)]
struct VerifiedRun {
    run_id: RunId,
    dataset_id: DatasetId,
    lifecycle: SimulationRunLifecycle,
    evidence: EvidenceDomain,
    /// Per analysis: its sequence, whether it succeeded, and how many
    /// measurements, family members and checks it retained.
    analyses: Vec<(u64, bool, usize, usize, usize)>,
}

impl VerifiedRun {
    fn of(run: &SimulationRun, plan_id: Option<crate::product::SimulationPlanId>) -> Self {
        Self {
            run_id: run.run_id,
            dataset_id: run.dataset_id,
            lifecycle: run.lifecycle,
            evidence: run.evidence_domain(plan_id),
            analyses: run
                .analyses
                .iter()
                .map(|analysis| {
                    (
                        analysis.id,
                        analysis.success,
                        analysis.measurements.len(),
                        analysis
                            .family_metadata
                            .as_ref()
                            .map_or(0, |metadata| metadata.member_measurements().len()),
                        analysis.checks.hdl.len()
                            + analysis.checks.assertions.len()
                            + usize::from(analysis.checks.finish.is_some()),
                    )
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_receipt(plan_id: crate::product::SimulationPlanId, byte: u8) -> PreparedRunReceipt {
        PreparedRunReceipt::new(crate::state::PreparedRunReceiptInput {
            source_domain: AnalysisResultSourceDomain::SimulationPlan,
            simulation_plan_id: Some(plan_id),
            project_revision: crate::product::ObjectRevision::INITIAL,
            prepared_snapshot_digest: crate::product::ContentDigest::from_bytes([byte; 32]),
            source_content_digest: crate::product::ContentDigest::from_bytes(
                [byte.wrapping_add(1); 32],
            ),
            source_check_receipt: PreparedSourceCheckReceipt::SchematicDrc(
                crate::product::ContentDigest::from_bytes([byte.wrapping_add(2); 32]),
            ),
            project_model_sources: Vec::new(),
            specifications: Vec::new(),
            specification_policy:
                rspice_results::specification::PreparedSpecificationPolicy::default(),
            tasks: vec![
                PreparedRunTaskReceipt::new(
                    crate::product::AnalysisInstanceId::new(),
                    crate::product::ObjectRevision::INITIAL,
                    Vec::new(),
                    0,
                    crate::product::ContentDigest::from_bytes([byte.wrapping_add(3); 32]),
                )
                .expect("task receipt"),
            ],
        })
        .expect("plan receipt")
    }

    #[test]
    fn run_sequence_allocates_the_last_value_once_and_rejects_exhaustion_atomically() {
        let plan = crate::product::SimulationPlanId::new();
        let mut state = SimulationState::default();
        state.retained.next_run_id = u64::MAX - 2;
        let previous = state
            .start_prepared_run(plan_receipt(plan, 1))
            .unwrap()
            .run_id;
        let last = state.start_prepared_run(plan_receipt(plan, 11)).unwrap();
        assert_eq!(last.id, u64::MAX);
        assert_ne!(last.run_id, previous);
        state.select_run(1);
        state
            .view
            .overlay_dataset_ids
            .push(state.retained.runs[0].dataset_id);
        state.retained.retained_dataset_limit = Some(1);
        let revision = state.retained.runs.revision();
        let overlays = state.view.overlay_dataset_ids.clone();
        let data_version = state.view.data_version;

        for _ in 0..2 {
            let error = state
                .start_prepared_run(plan_receipt(plan, 21))
                .unwrap_err();
            assert!(error.contains("run sequence is exhausted"));
            assert_eq!(state.retained.next_run_id, u64::MAX);
            assert_eq!(state.retained.runs.revision(), revision);
            assert_eq!(state.retained.runs.len(), 2);
            assert_eq!(state.view.active_run_idx, Some(1));
            assert_eq!(state.active_run().unwrap().run_id, previous);
            assert_eq!(state.view.overlay_dataset_ids, overlays);
            assert_eq!(state.retained.retained_dataset_limit, Some(1));
            assert_eq!(state.view.data_version, data_version);
        }
        state.clear_runs();
        assert!(state.start_prepared_run(plan_receipt(plan, 31)).is_err());
        assert!(state.retained.runs.is_empty());
        assert_eq!(state.retained.next_run_id, u64::MAX);
    }

    #[test]
    fn plan_retention_prunes_only_the_owning_plans_datasets() {
        let plan_a = crate::product::SimulationPlanId::new();
        let plan_b = crate::product::SimulationPlanId::new();
        let mut state = SimulationState::default();
        state.start_prepared_run(plan_receipt(plan_a, 1)).unwrap();
        state.start_prepared_run(plan_receipt(plan_b, 11)).unwrap();
        state.start_prepared_run(plan_receipt(plan_a, 21)).unwrap();
        state.start_prepared_run(plan_receipt(plan_b, 31)).unwrap();
        state.start_prepared_run(plan_receipt(plan_a, 41)).unwrap();

        state.prune_plan_runs(plan_a, 2);

        assert_eq!(state.retained.retained_plan_dataset_count(plan_a), 2);
        assert_eq!(state.retained.retained_plan_dataset_count(plan_b), 2);
        assert_eq!(state.retained.runs.len(), 4);
    }

    /// A run outside every test, a deck's or an imported one, pushes out only
    /// runs outside every test, and what a limit drops is named.
    #[test]
    fn a_run_outside_every_test_drops_no_run_of_a_test() {
        let tests = [(); 2].map(|()| crate::product::SimulationPlanId::new());
        let mut state = SimulationState::default();
        state.retained.retained_dataset_limit = Some(3);
        for byte in [1, 11, 21] {
            for test in tests {
                state.start_prepared_run(plan_receipt(test, byte)).unwrap();
            }
        }
        let of_tests: Vec<_> = state.retained.runs.iter().map(|run| run.run_id).collect();
        for _ in 0..3 {
            state.start_imported_run().unwrap();
        }
        assert_eq!(state.retained.runs.len(), 9);
        assert_eq!(state.retained.dropped_by_limit, []);

        let oldest = state.retained.runs[2].name().to_owned();
        state.start_imported_run().unwrap();
        let kept: Vec<_> = state.retained.runs.iter().map(|run| run.run_id).collect();
        assert_eq!(kept.len(), 9);
        assert_eq!(kept[3..], of_tests, "every run of a test stays");
        let dropped = |test, limit, name: String| crate::state::DroppedRuns {
            test,
            limit,
            names: vec![name],
        };
        assert_eq!(
            std::mem::take(&mut state.retained.dropped_by_limit),
            [dropped(None, 3, oldest)]
        );

        let oldest = state.retained.runs.last().unwrap().name().to_owned();
        state.prune_plan_runs(tests[0], 2);
        assert_eq!(state.retained.retained_plan_dataset_count(tests[1]), 3);
        assert_eq!(
            state.retained.dropped_by_limit,
            [dropped(Some(tests[0]), 2, oldest)]
        );
    }

    #[test]
    fn clearing_run_history_releases_its_executed_decks_without_mutating_snapshots() {
        let mut state = SimulationState::default();
        let run = state.start_run();
        let sequence = run.id;
        let execution = run.execution_identity().unwrap();
        let deck: std::sync::Arc<str> = std::sync::Arc::from("retained deck\n.end\n");
        let storage = std::sync::Arc::downgrade(&deck);
        state
            .retained
            .executed_decks
            .retain(crate::state::ExecutedDeck {
                run_id: sequence,
                points: vec![crate::state::ExecutedDeckPoint::new("TT", deck, Vec::new())],
            });
        let snapshot = state.clone();
        for worker_active in [true, false] {
            state.execution.is_running = worker_active;
            state.execution.active_execution = (!worker_active).then_some(execution);
            state.clear_runs();
            assert_eq!(state.retained.runs.len(), 1);
            assert!(
                state
                    .retained
                    .executed_decks
                    .shares_content_with(&snapshot.retained.executed_decks)
            );
        }
        state.execution.active_execution = None;
        state.clear_runs();
        assert!(state.retained.runs.is_empty());
        assert_eq!(state.retained.next_run_id, sequence);
        assert_eq!(state.retained.executed_decks.iter().count(), 0);
        assert!(state.retained.executed_decks.get(sequence).is_none());
        assert!(snapshot.retained.executed_decks.get(sequence).is_some());
        drop(snapshot);
        assert!(
            storage.upgrade().is_some(),
            "the holding area keeps the cleared run's deck for a restore"
        );
        state.restore_run_history(Vec::new(), sequence, None, None, None, Vec::new());
        assert!(
            storage.upgrade().is_none(),
            "once the holding area empties, no orphaned deck storage remains"
        );
        state.clear_runs();
        assert_eq!(state.start_run().id, sequence + 1);
        assert_eq!(state.retained.executed_decks.iter().count(), 0);
    }

    #[test]
    fn discarding_a_dataset_discards_the_deck_its_engine_read() {
        let plan = crate::product::SimulationPlanId::new();
        let mut state = SimulationState::default();
        let mut sequences = Vec::new();
        for byte in [1_u8, 21, 41] {
            let run = state.start_prepared_run(plan_receipt(plan, byte)).unwrap();
            let sequence = run.id;
            sequences.push(sequence);
            let deck: std::sync::Arc<str> = std::sync::Arc::from(format!("run {sequence}\n.end\n"));
            state
                .retained
                .executed_decks
                .retain(crate::state::ExecutedDeck {
                    run_id: sequence,
                    points: vec![crate::state::ExecutedDeckPoint::new(
                        "TT 27C",
                        deck,
                        Vec::new(),
                    )],
                });
        }
        assert!(
            sequences
                .iter()
                .all(|id| state.retained.executed_decks.get(*id).is_some())
        );

        state.prune_plan_runs(plan, 1);

        assert_eq!(state.retained.retained_plan_dataset_count(plan), 1);
        let kept = state
            .retained
            .runs
            .first()
            .expect("one dataset survives")
            .id;
        assert!(
            state.retained.executed_decks.get(kept).is_some(),
            "the surviving dataset keeps the deck that explains it"
        );
        assert!(
            sequences.iter().filter(|id| **id != kept).all(|id| state
                .retained
                .executed_decks
                .get(*id)
                .is_none()),
            "and a discarded dataset leaves no deck nothing can open"
        );
    }

    #[test]
    fn deferred_saved_output_materializes_by_stable_identity_and_refreshes_selection() {
        let mut analysis =
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                RetainedTrace::new("out", vec![0.0, 1.0], vec![0.0, 2.0], "#fff"),
            ]);
        analysis.saved_output_receipts.push(SavedOutputReceipt {
            scalar_unit: None,
            source_bindings: Some(crate::state::SavedOutputSourceBindings {
                axis: crate::state::SavedOutputAxis::Waveform {
                    name: "out".to_owned(),
                },
                references: [(
                    "v(out)".to_owned(),
                    crate::state::SavedOutputBoundSource::Waveform {
                        name: "out".to_owned(),
                    },
                )]
                .into(),
            }),
            output_id: crate::product::SavedOutputId::new(),
            output_revision: crate::product::ObjectRevision::INITIAL,
            analysis_id: crate::product::AnalysisInstanceId::new(),
            contract_digest: crate::product::ContentDigest::from_bytes([0x7a; 32]),
            name: "output_voltage".to_owned(),
            source_expression: "V(out)".to_owned(),
            complex_policy: crate::state::ComplexExpressionPolicy::Magnitude,
            output_kind: crate::state::SavedOutputKind::RawVoltageOrCurrent,
            save: false,
            display_intent: crate::state::SavedOutputDisplayIntent::Plot,
            status: SavedOutputMaterializationStatus::Deferred,
        });
        let mut run = SimulationRun::new(1);
        let run_id = run.run_id;
        run.add_analysis(analysis);
        run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
            .expect("legacy fixture is explicitly classified");
        let mut state = SimulationState {
            retained: crate::state::RetainedSimulationState {
                runs: vec![run].into(),
                ..Default::default()
            },
            view: crate::state::SimulationViewState {
                active_run_idx: Some(0),
                active_analysis_idx: Some(0),
                ..Default::default()
            },
            ..SimulationState::default()
        };
        let version = state.view.data_version;

        state
            .materialize_deferred_saved_output(run_id, 1, 0)
            .expect("retained source materializes");

        assert_eq!(state.retained.runs[0].analyses[0].waveforms.len(), 2);
        assert_eq!(state.view.waveforms.len(), 2);
        assert!(state.view.data_version > version);
        assert!(matches!(
            state.retained.runs[0].analyses[0].saved_output_receipts[0].status,
            SavedOutputMaterializationStatus::Materialized {
                sample_count: 2,
                ..
            }
        ));
    }

    /// The limit Preferences sets stands in for a project that names none,
    /// and gives way to one that does.
    #[test]
    fn the_preferred_retention_limit_applies_until_the_project_states_one() {
        let mut state = SimulationState::default();
        state.retained.preferred_dataset_limit = Some(5);
        for _ in 0..8 {
            state.start_run();
        }
        assert_eq!(state.retained.runs.len(), 5);

        state.retained.retained_dataset_limit = Some(7);
        assert_eq!(state.retained.effective_retained_dataset_limit(), 7);
    }

    #[test]
    fn a_retention_limit_of_zero_still_keeps_the_run_just_produced() {
        let mut state = SimulationState::default();
        state.start_run();

        state.retained.retained_dataset_limit = Some(0);
        state.prune_runs_history();

        assert_eq!(state.retained.effective_retained_dataset_limit(), 1);
        assert_eq!(
            state.retained.runs.len(),
            1,
            "retaining nothing is never the intent"
        );
    }

    #[test]
    fn a_twenty_first_run_does_not_discard_a_run_a_saved_document_reads() {
        let mut state = SimulationState::default();
        let read = state.start_run();
        let (read_run, read_dataset) = (read.run_id, read.dataset_id);
        state.retained.held_by_documents.insert(read_dataset);
        let second = state.start_run().run_id;
        for _ in 0..MAX_RUN_HISTORY - 1 {
            state.start_run();
        }

        assert_eq!(state.retained.runs.len(), MAX_RUN_HISTORY);
        assert!(
            state.retained.run_by_stable_id(read_run).is_some(),
            "the document's run outlives the limit"
        );
        assert!(
            state.retained.run_by_stable_id(second).is_none(),
            "the oldest run no document reads goes in its place"
        );
    }

    #[test]
    fn plan_retention_keeps_a_run_a_saved_document_reads() {
        let plan = crate::product::SimulationPlanId::new();
        let mut state = SimulationState::default();
        let read = state.start_prepared_run(plan_receipt(plan, 1)).unwrap();
        let (read_run, read_dataset) = (read.run_id, read.dataset_id);
        state.retained.held_by_documents.insert(read_dataset);
        state.start_prepared_run(plan_receipt(plan, 21)).unwrap();
        state.start_prepared_run(plan_receipt(plan, 41)).unwrap();

        state.prune_plan_runs(plan, 1);

        assert!(state.retained.run_by_stable_id(read_run).is_some());
        assert_eq!(
            state.retained.retained_plan_dataset_count(plan),
            2,
            "the newest and the document's run; the run between them goes"
        );
    }

    #[test]
    fn deleting_runs_keeps_the_shown_run_or_shows_the_newest_one_left() {
        let mut state = SimulationState::default();
        let oldest = state.start_run().run_id;
        state.start_run();
        let newest = state.start_run().run_id;
        let shown = |state: &SimulationState| state.active_run().map(|run| run.run_id);
        let index = state
            .retained
            .runs
            .iter()
            .position(|run| run.run_id == oldest)
            .unwrap();
        assert!(state.select_run(index));

        assert_eq!(state.delete_runs(|run| run.run_id != newest), 1);
        assert_eq!(shown(&state), Some(oldest), "the shown run stays shown");

        assert_eq!(state.delete_runs(|run| run.run_id != oldest), 1);
        assert_eq!(state.retained.runs.len(), 1);
        assert_eq!(
            shown(&state),
            state.retained.runs.first().map(|run| run.run_id),
            "the newest run left is shown in place of the one deleted"
        );

        assert_eq!(state.delete_runs(|_| false), 1);
        assert_eq!(shown(&state), None);
        assert!(state.view.active_analysis_idx.is_none());
    }

    #[test]
    fn a_deleted_run_restores_with_the_same_digest_where_its_sequence_places_it() {
        let mut state = SimulationState::default();
        for _ in 0..3 {
            let run = state.start_run();
            let id = run.id;
            run.keep_analysis(
                AnalysisResult::new(1, AnalysisType::Ac, "AC").with_waveforms(vec![
                    crate::state::RetainedTrace::new(
                        "V(out)",
                        vec![1.0, 10.0, 100.0],
                        vec![1.0, 0.5, id as f64],
                        "#ffffff",
                    ),
                ]),
            );
        }
        let order = |state: &SimulationState| {
            state
                .retained
                .runs
                .iter()
                .map(|run| (run.id, run.dataset_content_digest()))
                .collect::<Vec<_>>()
        };
        let before = order(&state);
        let middle = state.retained.runs[1].run_id;
        let sequences: Vec<u64> = state.retained.runs.iter().map(|run| run.id).collect();
        // The archive holds decks oldest first, as runs seal them.
        for &run_id in sequences.iter().rev() {
            state
                .retained
                .executed_decks
                .retain(crate::state::ExecutedDeck {
                    run_id,
                    points: vec![crate::state::ExecutedDeckPoint::new(
                        "TT",
                        std::sync::Arc::from(format!("run {run_id}\n.end\n")),
                        Vec::new(),
                    )],
                });
        }
        let decks = |state: &SimulationState| {
            state
                .retained
                .executed_decks
                .iter()
                .map(|deck| (deck.run_id, deck.points[0].deck.to_string()))
                .collect::<Vec<_>>()
        };
        let all_decks = decks(&state);

        assert_eq!(state.delete_runs(|run| run.run_id != middle), 1);
        assert_eq!(state.retained.runs.len(), 2);
        assert_eq!(state.retained.deleted_runs.len(), 1);
        assert_eq!(decks(&state).len(), 2, "the deleted run's deck leaves");
        assert_eq!(state.restore_deleted_runs(), 1);
        assert_eq!(
            order(&state),
            before,
            "the run is back between its neighbours"
        );
        assert_eq!(
            decks(&state),
            all_decks,
            "with the deck it ran, in run order"
        );
        let y = &state.retained.runs[1].analyses[0].waveforms[0].y;
        assert!(y.is_stored());
        assert_eq!(
            y.read_range(0..3).unwrap().as_ref(),
            [1.0, 0.5, before[1].0 as f64]
        );

        state.clear_runs();
        assert!(state.retained.runs.is_empty());
        assert_eq!(state.restore_deleted_runs(), 3);
        assert_eq!(order(&state), before, "a cleared history comes back whole");
        assert_eq!(decks(&state), all_decks, "decks and all");
        assert_eq!(state.restore_deleted_runs(), 0, "nothing is held twice");

        state.delete_runs(|_| false);
        state.restore_run_history(Vec::new(), 3, None, None, None, Vec::new());
        assert!(
            state.retained.deleted_runs.is_empty() && state.retained.deleted_decks.is_empty(),
            "another history empties the holding area"
        );
    }

    #[test]
    fn a_golden_baseline_survives_a_limit_lowered_beneath_it() {
        let mut state = SimulationState::default();
        let baseline = state.start_run().run_id;
        for _ in 0..3 {
            state.start_run();
        }
        assert!(state.set_run_retention(baseline, RunRetention::GoldenBaseline));
        let newest = state.retained.runs.first().expect("newest run").run_id;

        state.retained.retained_dataset_limit = Some(1);
        state.prune_runs_history();

        assert_eq!(
            state
                .retained
                .runs
                .iter()
                .map(|run| run.run_id)
                .collect::<Vec<_>>(),
            vec![newest, baseline],
            "pruning stops at the baseline and at the run just produced"
        );
        assert_eq!(state.retained.pinned_run_count(), 1);
    }

    #[test]
    fn pruning_discards_the_oldest_pruneable_dataset_not_the_oldest_dataset() {
        let mut state = SimulationState::default();
        let baseline = state.start_run().run_id;
        let oldest_pruneable = state.start_run().run_id;
        let newest = state.start_run().run_id;
        assert!(state.set_run_retention(baseline, RunRetention::GoldenBaseline));

        state.retained.retained_dataset_limit = Some(2);
        state.prune_runs_history();

        assert_eq!(
            state
                .retained
                .runs
                .iter()
                .map(|run| run.run_id)
                .collect::<Vec<_>>(),
            vec![newest, baseline],
            "a baseline at the tail is skipped for the oldest dataset that may be discarded"
        );
        assert!(
            !state
                .retained
                .runs
                .iter()
                .any(|run| run.run_id == oldest_pruneable)
        );
    }

    #[test]
    fn pinning_every_retained_slot_still_keeps_the_run_just_produced() {
        let mut state = SimulationState::default();
        let first = state.start_run().run_id;
        let second = state.start_run().run_id;
        state.retained.retained_dataset_limit = Some(2);
        state.prune_runs_history();
        for baseline in [first, second] {
            assert!(state.set_run_retention(baseline, RunRetention::GoldenBaseline));
        }

        let produced = state.start_run().run_id;

        assert_eq!(
            state
                .retained
                .runs
                .iter()
                .map(|run| run.run_id)
                .collect::<Vec<_>>(),
            vec![produced, second, first],
            "the dataset a run just produced is never the one discarded"
        );
    }

    #[test]
    fn releasing_a_baseline_does_not_discard_it_on_the_same_click() {
        let mut state = SimulationState::default();
        let baseline = state.start_run().run_id;
        state.start_run();
        assert!(state.set_run_retention(baseline, RunRetention::GoldenBaseline));
        state.retained.retained_dataset_limit = Some(1);
        state.prune_runs_history();
        assert_eq!(
            state.retained.runs.len(),
            2,
            "the baseline blocks the limit"
        );

        assert!(state.set_run_retention(baseline, RunRetention::Pruneable));

        // Releasing says the dataset is no longer special, not that it should
        // be destroyed now. The released baseline is usually the oldest
        // pruneable run, so pruning here would delete exactly the dataset the
        // reader just touched, with no undo.
        assert_eq!(
            state.retained.runs.len(),
            2,
            "releasing a pin must not destroy the dataset it released"
        );
        assert_eq!(state.retained.pinned_run_count(), 0);

        // It is merely eligible now: the next run collects it, which is when
        // retention discards anything else.
        state.start_run();
        assert_eq!(state.retained.runs.len(), 1);
    }

    #[test]
    fn retention_cannot_be_classified_for_a_run_outside_the_history() {
        let mut state = SimulationState::default();
        state.start_run();

        assert!(!state.set_run_retention(RunId::new(), RunRetention::GoldenBaseline));
        assert_eq!(state.retained.pinned_run_count(), 0);
    }

    #[test]
    fn the_selected_dataset_follows_pruning_that_discards_a_newer_one() {
        let mut state = SimulationState::default();
        let oldest = state.start_run().run_id;
        let selected = state.start_run().run_id;
        state.start_run();
        state.start_run();
        for baseline in [oldest, selected] {
            assert!(state.set_run_retention(baseline, RunRetention::GoldenBaseline));
        }
        assert!(
            state.select_run_by_sequence(2),
            "the baseline is selectable"
        );

        state.retained.retained_dataset_limit = Some(3);
        state.prune_runs_history();

        assert_eq!(
            state.active_run().map(|run| run.run_id),
            Some(selected),
            "selection is identity, not the index a middle removal shifted"
        );
    }

    #[test]
    fn abort_request_is_bound_to_exact_active_execution_identity() {
        let mut state = SimulationState::default();
        let run = state.start_run();
        run.mark_running().expect("fixture enters running state");
        let identity = run
            .execution_identity()
            .expect("current run has job identity");
        state.execution.active_execution = Some(identity);

        state
            .request_abort_active_run()
            .expect("active execution can be cancelled");

        assert_eq!(state.execution.abort_request, Some(identity));
        assert!(state.execution.trigger_abort);
        assert_eq!(
            state
                .retained
                .run_by_stable_id(identity.run_id)
                .unwrap()
                .lifecycle,
            SimulationRunLifecycle::Running,
            "the controller owns the authoritative transition to Cancelling"
        );
    }

    #[test]
    fn stable_execution_identity_outlives_instantaneous_runner_activity() {
        let mut state = SimulationState::default();
        let run = state.start_run();
        run.mark_running().unwrap();
        let identity = run.execution_identity().unwrap();
        state.execution.active_execution = Some(identity);
        state.execution.is_running = false;

        assert!(state.execution.has_active_execution());
        assert_eq!(
            state.active_execution_lifecycle(),
            Some(SimulationRunLifecycle::Running)
        );
        assert!(state.can_request_abort_active_run());
    }

    #[test]
    fn duplicate_cancellation_requests_are_rejected_until_acknowledged() {
        let mut state = SimulationState::default();
        let run = state.start_run();
        run.mark_running().unwrap();
        let identity = run.execution_identity().unwrap();
        state.execution.active_execution = Some(identity);

        state.request_abort_active_run().unwrap();

        assert!(state.cancellation_is_pending());
        assert!(!state.can_request_abort_active_run());
        assert_eq!(
            state.request_abort_active_run().unwrap_err(),
            "simulation cancellation is already pending"
        );
    }

    #[test]
    fn abort_request_fails_closed_without_active_execution_identity() {
        let mut state = SimulationState::default();
        state.start_run().mark_running().unwrap();

        assert!(state.request_abort_active_run().is_err());
        assert!(!state.execution.trigger_abort);
        assert!(state.execution.abort_request.is_none());
    }

    #[test]
    fn active_execution_history_cannot_be_cleared() {
        let mut state = SimulationState::default();
        let run = state.start_run();
        run.mark_running().unwrap();
        let identity = run.execution_identity().unwrap();
        state.execution.active_execution = Some(identity);
        state.execution.is_running = true;

        state.clear_runs();

        assert_eq!(state.retained.runs.len(), 1);
        assert_eq!(state.execution.active_execution, Some(identity));
    }

    #[test]
    fn newest_retained_result_skips_empty_in_progress_run_records() {
        let mut retained = SimulationRun::new(1);
        retained.add_analysis(AnalysisResult::new(
            1,
            AnalysisType::Transient,
            "retained TRAN",
        ));
        let empty_newer = SimulationRun::new(2);
        let mut state = SimulationState::default();
        state.retained.runs = vec![empty_newer, retained].into();

        assert!(
            state.retained.has_results(),
            "run history itself is not empty"
        );
        assert!(state.retained.has_retained_result_dataset());
        assert_eq!(state.retained.newest_retained_result_run_index(), Some(1));
    }

    #[test]
    fn empty_run_history_does_not_advertise_a_result_dataset() {
        let mut state = SimulationState::default();
        state.retained.runs.push(SimulationRun::new(1));

        assert!(state.retained.has_results());
        assert!(!state.retained.has_retained_result_dataset());
        assert_eq!(state.retained.newest_retained_result_run_index(), None);
    }

    #[test]
    fn stable_restore_rebuilds_selection_overlays_and_waveform_cache() {
        let mut run_one = SimulationRun::new(1);
        run_one.add_analysis(
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN one").with_waveforms(vec![
                RetainedTrace::new("V(one)", vec![0.0, 1.0], vec![0.0, 1.0], "#00aaff"),
            ]),
        );
        let overlay_dataset_id = run_one.dataset_id;

        let mut run_two = SimulationRun::new(2);
        run_two.add_analysis(
            AnalysisResult::new(1, AnalysisType::Ac, "AC two").with_waveforms(vec![
                RetainedTrace::new("V(two)", vec![1.0, 10.0], vec![2.0, 3.0], "#ffaa00"),
            ]),
        );
        let active_run_id = run_two.run_id;
        let active_dataset_id = run_two.dataset_id;
        let active_analysis_sequence = run_two.analyses[0].id;

        let mut state = SimulationState::default();
        state.restore_run_history(
            vec![run_one, run_two],
            2,
            Some(active_run_id),
            Some(active_dataset_id),
            Some(active_analysis_sequence),
            vec![
                overlay_dataset_id,
                overlay_dataset_id,
                active_dataset_id,
                DatasetId::new(),
            ],
        );

        assert_eq!(
            state.active_run().map(|run| run.run_id),
            Some(active_run_id)
        );
        assert_eq!(
            state.active_analysis().map(|analysis| analysis.id),
            Some(active_analysis_sequence)
        );
        assert_eq!(state.view.overlay_dataset_ids, vec![overlay_dataset_id]);
        assert_eq!(state.view.waveforms[0].name, "V(two)");
        assert_eq!(
            state
                .display_runs()
                .into_iter()
                .map(|run| run.dataset_id)
                .collect::<Vec<_>>(),
            vec![active_dataset_id, overlay_dataset_id]
        );
    }

    #[test]
    fn overlay_commands_accept_only_existing_non_active_stable_ids() {
        let active = SimulationRun::new(1);
        let active_id = active.dataset_id;
        let overlay = SimulationRun::new(2);
        let overlay_id = overlay.dataset_id;
        let mut state = SimulationState::default();
        state.retained.runs = vec![active, overlay].into();
        state.view.active_run_idx = Some(0);

        assert!(!state.toggle_dataset_overlay(active_id));
        assert!(!state.toggle_dataset_overlay(DatasetId::new()));
        assert!(state.toggle_dataset_overlay(overlay_id));
        assert!(state.is_dataset_overlaid(overlay_id));
        assert!(!state.toggle_dataset_overlay(overlay_id));
        assert!(!state.is_dataset_overlaid(overlay_id));
    }

    #[test]
    fn replacing_yield_evidence_keeps_dataset_authority_in_sync() {
        let run = SimulationRun::new(1);
        let monte_carlo = AnalysisResult::new(1, AnalysisType::MonteCarlo, "Monte Carlo")
            .with_family_metadata(
                rspice_results::family_metadata::AnalysisResultFamilyMetadata::MonteCarlo {
                    seed: 19,
                    runs_requested: 3,
                    runs_completed: 2,
                    failures: 1,
                    all_converged: false,
                    variables: Vec::new(),
                    member_measurements: Vec::new(),
                },
            );
        let provenance = rspice_results::yield_analysis::monte_carlo_provenance(
            run.run_id,
            run.dataset_id,
            &monte_carlo.data,
        )
        .expect("Monte Carlo result creates yield provenance");
        let source_dataset_id = run.dataset_id;
        let result = YieldResult {
            spec: rspice_results::yield_analysis::YieldSpec::lower("V(out)", 0.9, "V"),
            total_runs: 2,
            pass_count: 1,
            fail_count: 1,
            yield_percent: 50.0,
            stats: rspice_results::yield_analysis::DistributionStats::default(),
            trail: vec![true, false],
            samples: vec![1.0, 0.8],
        };
        let mut state = SimulationState::default();
        state.retained.runs.push(run);
        state.view.active_run_idx = Some(0);

        // Replacing the evidence is a new generation of it. The distribution
        // sheet resolves its spec limits, its yield verdict and the
        // consistency check behind them once per data version, so replacing
        // the population underneath that memo without moving the version left
        // the sheet showing the previous run's limits against the new one.
        let version = state.view.data_version;
        state.replace_yield_evidence(vec![result], Some(provenance));
        assert_ne!(
            state.view.data_version, version,
            "the yield evidence was replaced at the generation its memo already describes"
        );
        assert_eq!(state.retained.yield_provenance(), Some(provenance));
        assert_eq!(provenance.seed, 19);
        assert_eq!(provenance.runs_requested, 3);
        assert_eq!(provenance.runs_completed, 2);
        assert_eq!(
            provenance.sampling_mode,
            rspice_results::yield_analysis::MonteCarloSamplingMode::PseudoRandom
        );
        assert_eq!(
            state
                .yield_results_for_active_dataset()
                .expect("active dataset owns evidence")
                .len(),
            1
        );
        assert!(
            state
                .retained
                .yield_results_for_dataset(DatasetId::new())
                .is_none()
        );

        state.replace_yield_evidence(Vec::new(), Some(provenance));
        assert!(state.retained.yield_evidence.results().is_empty());
        assert_eq!(state.retained.yield_provenance(), None);

        state.replace_yield_evidence(
            vec![YieldResult {
                spec: rspice_results::yield_analysis::YieldSpec::lower("V(out)", 0.9, "V"),
                total_runs: 1,
                pass_count: 1,
                fail_count: 0,
                yield_percent: 100.0,
                stats: rspice_results::yield_analysis::DistributionStats::default(),
                trail: vec![true],
                samples: vec![1.0],
            }],
            Some(provenance),
        );
        assert!(
            state
                .retained
                .yield_results_for_dataset(source_dataset_id)
                .is_some()
        );
    }

    /// A Monte Carlo analysis whose trials measured `gain`.
    fn gain_trials(values: &[f64]) -> AnalysisResult {
        use rspice_results::family_measurements::{
            FamilyMeasurementEvidence, FamilyMemberId, FamilyMemberMeasurements,
        };
        let members = values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                FamilyMemberMeasurements::new(
                    FamilyMemberId::MonteCarloTrial {
                        index,
                        seed: 31 + index as u64,
                    },
                    vec![FamilyMeasurementEvidence {
                        unit: None,
                        name: "gain".to_owned(),
                        value: Some(*value),
                        passed: true,
                        error: None,
                    }],
                )
            })
            .collect();
        AnalysisResult::new(1, AnalysisType::MonteCarlo, "Monte Carlo")
            .with_family_metadata(
                rspice_results::family_metadata::AnalysisResultFamilyMetadata::MonteCarlo {
                    seed: 31,
                    runs_requested: values.len(),
                    runs_completed: values.len(),
                    failures: 0,
                    all_converged: true,
                    variables: Vec::new(),
                    member_measurements: members,
                },
            )
            .with_provenance(
                AnalysisResultProvenance::new(
                    crate::product::AnalysisInstanceId::new(),
                    crate::product::ObjectRevision::INITIAL,
                    crate::product::ContentDigest::from_bytes([0x31; 32]),
                    Vec::new(),
                )
                .expect("valid provenance"),
            )
    }

    fn gain_floor(minimum: f64) -> rspice_results::specification::SpecEntry {
        rspice_results::specification::SpecEntry {
            measurement: "gain".to_owned(),
            expression: String::new(),
            min: Some(minimum),
            max: None,
            unit: "dB".to_owned(),
            scope: rspice_results::specification::SpecPointScope::AllPoints,
        }
    }

    fn state_with(run: SimulationRun) -> SimulationState {
        let mut state = SimulationState::default();
        state.retained.runs = vec![run].into();
        state.view.active_run_idx = Some(0);
        state
    }

    /// Corners & sweeps' Monte Carlo run: the nominal point measured
    /// `nominal`, then one analysis per trial, each at its own point.
    fn run_mode_trials(nominal: f64, values: &[f64]) -> SimulationRun {
        let mut run = SimulationRun::new(1);
        let source = crate::product::AnalysisInstanceId::new();
        for (trial, value) in
            std::iter::once((None, nominal)).chain((1..).map(Some).zip(values.iter().copied()))
        {
            let point =
                rspice_results::provenance::AnalysisResultPvtPoint::new(
                    "TT",
                    Some(1.8),
                    27.0,
                    None,
                    trial.is_none(),
                )
                .expect("valid point")
                .with_trial(trial.map(|number| {
                    rspice_results::provenance::AnalysisResultTrial { number, seed: 31 }
                }));
            let mut analysis = AnalysisResult::new(1, AnalysisType::Ac, "AC").with_provenance(
                AnalysisResultProvenance::new(
                    source,
                    crate::product::ObjectRevision::INITIAL,
                    crate::product::ContentDigest::from_bytes([0x31; 32]),
                    Vec::new(),
                )
                .expect("valid provenance")
                .with_pvt_point(Some(point)),
            );
            analysis.success = true;
            analysis.measurements = vec![rspice_core::MeasureResult {
                name: "gain".to_owned(),
                value: Some(value),
                raw_value: Some(value),
                error: None,
                passed: true,
                expected: None,
                tolerance: None,
                failure_limit: None,
                failure_limit_exceeded: false,
                event_axis: None,
                units: None,
            }];
            run.add_analysis(analysis);
        }
        run
    }

    /// Corners & sweeps' Monte Carlo keeps each trial as an analysis of its
    /// own; its run's yield is judged over those trials as a campaign
    /// analysis's are, the nominal point none of them.
    #[test]
    fn a_corners_and_sweeps_monte_carlo_run_yields_over_its_trials() {
        let mut state = state_with(run_mode_trials(8.0, &[12.0, 8.5, 11.0, 10.5]));
        let setup = rspice_simulation_contract::setup_state::SimulationSetup::default();
        let mut workspace = rspice_project::ProjectWorkspace::default();
        workspace.specs = vec![gain_floor(10.0)];

        state.refresh_yield_evidence(&setup, &workspace);
        let results = state
            .yield_results_for_active_dataset()
            .expect("the run's trials were judged");
        assert_eq!((results[0].pass_count, results[0].total_runs), (3, 4));
        assert_eq!(results[0].trail, [true, false, true, true]);
        let provenance = state.retained.yield_provenance().expect("provenance");
        assert_eq!((provenance.seed, provenance.runs_completed), (31, 4));

        workspace.specs = vec![gain_floor(11.0)];
        state.refresh_yield_evidence(&setup, &workspace);
        let results = state.yield_results_for_active_dataset().expect("judged");
        assert_eq!(
            (results[0].pass_count, results[0].total_runs),
            (2, 4),
            "a tightened limit judges the same trials again"
        );
    }

    /// A Monte Carlo run and the limits beside it are the yield: entering,
    /// tightening or removing a limit re-judges the retained trials, and
    /// asking again with nothing changed is not a new generation.
    #[test]
    fn monte_carlo_yield_follows_the_plans_limits() {
        let mut run = SimulationRun::new(1);
        run.add_analysis(gain_trials(&[12.0, 8.5, 11.0, 10.5]));
        let mut state = state_with(run);
        let setup = rspice_simulation_contract::setup_state::SimulationSetup::default();
        let mut workspace = rspice_project::ProjectWorkspace::default();
        workspace.specs = vec![gain_floor(10.0)];

        state.refresh_yield_evidence(&setup, &workspace);
        let results = state
            .yield_results_for_active_dataset()
            .expect("the active run was judged");
        assert_eq!(results.len(), 1);
        assert_eq!((results[0].pass_count, results[0].total_runs), (3, 4));
        assert_eq!(results[0].yield_percent, 75.0);
        assert_eq!(results[0].trail, [true, false, true, true]);
        let provenance = state.retained.yield_provenance().expect("provenance");
        assert_eq!(provenance.seed, 31);
        assert_eq!(
            provenance.source_dataset_id,
            state.retained.runs[0].dataset_id
        );

        let revision = state.retained.yield_evidence.revision();
        let version = state.view.data_version;
        state.refresh_yield_evidence(&setup, &workspace);
        assert!(
            state.retained.yield_evidence.revision() == revision
                && state.view.data_version == version,
            "nothing changed, so nothing was judged again"
        );

        workspace.specs = vec![gain_floor(11.0)];
        state.refresh_yield_evidence(&setup, &workspace);
        let results = state.yield_results_for_active_dataset().expect("judged");
        assert_eq!((results[0].pass_count, results[0].total_runs), (2, 4));
        assert_ne!(state.view.data_version, version);

        workspace.specs.clear();
        state.refresh_yield_evidence(&setup, &workspace);
        assert_eq!(
            state.yield_results_for_active_dataset().map(<[_]>::len),
            Some(0),
            "judged against no limits: the run still owns its (empty) evidence"
        );
    }

    /// The controller's replacement at a run's end, and a run whose dataset
    /// another plan owns, are each a reason to judge again, and the second
    /// is judged against no limits at all.
    #[test]
    fn a_run_another_plan_owns_is_judged_against_no_limits() {
        let mut run = SimulationRun::new_prepared(
            1,
            plan_receipt(crate::product::SimulationPlanId::new(), 41),
        );
        run.add_analysis(gain_trials(&[12.0, 8.5]));
        let mut state = state_with(run);
        let setup = rspice_simulation_contract::setup_state::SimulationSetup::default();
        let mut workspace = rspice_project::ProjectWorkspace::default();
        workspace.specs = vec![gain_floor(10.0)];

        state.refresh_yield_evidence(&setup, &workspace);
        assert_eq!(
            state.yield_results_for_active_dataset().map(<[_]>::len),
            Some(0)
        );

        let version = state.view.data_version;
        state.replace_yield_evidence(Vec::new(), None);
        state.refresh_yield_evidence(&setup, &workspace);
        assert!(
            state.view.data_version > version.wrapping_add(1),
            "a replacement that did not state its basis is judged again"
        );
    }

    /// The verification sheet is built again when a limit is edited, and a
    /// frame that changes nothing it reads builds nothing.
    #[test]
    fn the_verification_sheet_follows_the_limits_and_nothing_else() {
        let mut run = SimulationRun::new(1);
        run.add_analysis(gain_trials(&[12.0, 8.5, 11.0, 10.5]));
        let mut state = state_with(run);
        let setup = rspice_simulation_contract::setup_state::SimulationSetup::default();
        let mut workspace = rspice_project::ProjectWorkspace::default();
        workspace.specs = vec![gain_floor(10.0)];
        let yield_of = |state: &SimulationState| {
            let count = state
                .verification_sheet()
                .expect("the sheet was built")
                .rows[0]
                .statistics
                .as_ref()
                .and_then(|statistics| statistics.yield_count)
                .expect("a limited row has a yield");
            (count.passing, count.total)
        };

        assert!(state.verification_sheet().is_none());
        state.refresh_verification(&setup, &workspace);
        assert_eq!(yield_of(&state), (3, 4));
        assert!(state.verification_checks().rows.is_empty());
        let revision = state.verification_revision();

        // A frame in which the waveforms moved on and nothing the sheet
        // reads did.
        state.view.data_version = state.view.data_version.wrapping_add(1);
        state.refresh_yield_evidence(&setup, &workspace);
        state.refresh_verification(&setup, &workspace);
        assert_eq!(
            state.verification_revision(),
            revision,
            "nothing it reads changed, so nothing was judged again"
        );

        workspace.specs = vec![gain_floor(11.0)];
        state.refresh_verification(&setup, &workspace);
        assert_ne!(state.verification_revision(), revision);
        assert_eq!(yield_of(&state), (2, 4));
    }
}
