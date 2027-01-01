//! Application reaction to a completed simulation task.

use super::*;
use rspice_results::harmonic_spectrum::distortion::shown_quantity;
use rspice_results::result_presentation::AnalysisPresentationKey;
use rspice_results_ui::signal_index::SignalIndex;
use rspice_simulation::runner::PartialRows;
use std::sync::Arc;

impl SimulationController {
    /// Keep `result` with its conversion done on this frame.
    #[cfg(test)]
    pub(super) fn accept_completion(
        &mut self,
        state: &mut impl RunHost,
        export_io: &(impl ExportWorkflowIo + ?Sized),
        result: Result<crate::simulation::SimulationResult, SimulationError>,
    ) {
        if let Err(error) = &result
            && let Some(conversion) = self.partial_conversion(&*state, error)
        {
            self.partial = Some(conversion.convert(|_| {}));
        }
        if let Some((head, conversion)) = self.begin_completion(state, result) {
            let converted = self.convert_here(conversion);
            self.end_completion(state, export_io, head, converted);
        }
    }

    /// Keep `result` as a frame finds it: the result is converted into
    /// the run's analysis away from it, and the frame that finds it converted
    /// keeps it. A point a family is assembled from is converted here, where
    /// the family is kept.
    pub(super) fn accept_completion_off_frame(
        &mut self,
        state: &mut impl RunHost,
        export_io: &(impl ExportWorkflowIo + ?Sized),
        result: Result<crate::simulation::SimulationResult, SimulationError>,
    ) {
        // What a transient had solved when it ended is as large as a result,
        // and is converted as one; its ending is taken once it has been.
        let result = match result {
            Err(error) => match self.partial_conversion(&*state, &error) {
                Some(conversion) => match convert_off_frame(conversion) {
                    Ok(converting) => {
                        self.finishing = Some(Finishing {
                            ending: Ending::Partial(error),
                            converting,
                        });
                        return;
                    }
                    Err(conversion) => {
                        self.partial = Some(conversion.convert(|_| {}));
                        Err(error)
                    }
                },
                None => Err(error),
            },
            solved => solved,
        };
        let Some((head, conversion)) = self.begin_completion(state, result) else {
            return;
        };
        let assembled = self
            .current_provenance
            .as_ref()
            .is_some_and(|provenance| self.point_families.reduces(provenance.source_instance_id()));
        let conversion = if assembled {
            conversion
        } else {
            match convert_off_frame(conversion) {
                Ok(converting) => {
                    self.finishing = Some(Finishing {
                        ending: Ending::Result(Box::new(head)),
                        converting,
                    });
                    return;
                }
                Err(conversion) => *conversion,
            }
        };
        let converted = self.convert_here(conversion);
        self.end_completion(state, export_io, head, converted);
    }

    /// Keep the result converted away from the frame, once it has been,
    /// waiting for it until `until`: says whether a completion is still being
    /// converted.
    pub(super) fn finish_converted(
        &mut self,
        state: &mut impl RunHost,
        export_io: &(impl ExportWorkflowIo + ?Sized),
        until: Option<crate::time_compat::Instant>,
    ) -> bool {
        let Some(finishing) = self.finishing.take() else {
            return false;
        };
        if !finishing.is_converted() && !until.is_some_and(|until| finishing.converts_by(until)) {
            self.finishing = Some(finishing);
            return true;
        }
        match finishing.converting.thread.join() {
            Ok(converted) => {
                match finishing.ending {
                    Ending::Result(head) => {
                        self.end_completion(state, export_io, *head, converted);
                    }
                    Ending::Partial(error) => {
                        self.partial = Some(converted);
                        // An ending is taken whole, and leaves nothing to convert.
                        let _ = self.begin_completion(state, Err(error));
                    }
                }
                false
            }
            // A conversion that failed fails the frame.
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }

    /// `conversion` converted on this frame, the point a family is
    /// assembled from kept as it is converted.
    fn convert_here(&mut self, conversion: Conversion) -> Converted {
        let instance = self
            .current_provenance
            .as_ref()
            .map(|provenance| provenance.source_instance_id());
        let families = &mut self.point_families;
        conversion.convert(|analysis| {
            if let Some(instance) = instance {
                families.capture_result(instance, analysis);
            }
        })
    }

    /// What the task had solved when it ended with `error`, with what
    /// converting it into the run's analysis takes, where the run keeps the
    /// waveforms of a task that is stopped or fails.
    fn partial_conversion(
        &mut self,
        state: &impl RunHost,
        error: &SimulationError,
    ) -> Option<Conversion> {
        let PartialRows { result, left_out } = self.runner.take_partial_transient()?;
        if !self.current_save_policy.retain_failure_diagnostics() {
            return None;
        }
        let stopped = matches!(error, SimulationError::Aborted);
        let mut message = if stopped {
            STOPPED_BY_USER_MESSAGE.to_owned()
        } else {
            Self::limit_refusal(state, error).unwrap_or_else(|| error.sentence())
        };
        if let Some(left_out) = left_out {
            if !message.ends_with('.') {
                message.push('.');
            }
            message.push(' ');
            message.push_str(&super::run_lines::rows_left_out_words(&left_out));
        }
        let (analysis_type, label) = self.followed_analysis(AnalysisType::Transient, "Transient");
        let mut conversion = self.conversion(result, analysis_type, &label, Some(message));
        conversion.label = label;
        conversion.stopped = stopped;
        Some(conversion)
    }

    /// What converting `result` into the run's analysis takes, owned so it
    /// can be converted away from the frame. The task's saved-output
    /// contracts go with it.
    fn conversion(
        &mut self,
        result: crate::simulation::SimulationResult,
        analysis_type: AnalysisType,
        label: &str,
        artifact_failure: Option<String>,
    ) -> Conversion {
        let (analysis_type, label) = match &self.current_config {
            Some(config) => (
                self.config_to_analysis_type(config),
                self.analysis_name(config).to_string(),
            ),
            None => (analysis_type, label.to_owned()),
        };
        let contracts = std::mem::take(&mut self.current_saved_output_contracts);
        let monte_carlo_draws = self.trial_draws();
        Conversion {
            result,
            analysis_type,
            label,
            pnoise: self
                .current_spec_options
                .as_ref()
                .and_then(|options| options.pnoise.clone()),
            carrier_hz: self.current_periodic_carrier_hz,
            swept: self
                .current_spec
                .as_ref()
                .filter(|spec| {
                    rspice_simulation::result_conversion::swept_variable_of(spec).is_some()
                })
                .cloned(),
            op_digest: self.current_op_effective_source_content_digest,
            artifact_failure,
            save_policy: self.current_save_policy,
            contracts,
            // Asked once the contracts are taken.
            deck_outputs: self
                .previews_every_column()
                .then(|| self.current_deck_outputs.clone()),
            provenance: self.current_provenance.clone(),
            monte_carlo_draws,
            stopped: false,
        }
    }

    /// What the task drew, as the record of its trial, where it solved a
    /// Monte Carlo trial and drew anything it could name. Taken from the
    /// runner whatever the task was, so the next task starts with none.
    fn trial_draws(&self) -> Option<rspice_results::monte_carlo_draws::MonteCarloDraws> {
        let drawn = self.runner.take_trial_draws();
        let trial = self
            .current_provenance
            .as_ref()?
            .pvt_point()?
            .trial()?
            .number;
        // The record numbers its trials from zero, as the engine draws them.
        let row = usize::try_from(trial.checked_sub(1)?).ok()?;
        rspice_results::monte_carlo_draws::MonteCarloDraws::of_trial(row, &drawn)
            .inspect_err(|error| log::warn!("Trial {trial} keeps no record of its draws: {error}"))
            .ok()
            .flatten()
    }

    /// Everything a completed task says up to converting its result: what
    /// it reported, and the result with what converting it takes. A failure
    /// is handled whole here, and leaves nothing to convert.
    fn begin_completion(
        &mut self,
        state: &mut impl RunHost,
        result: Result<crate::simulation::SimulationResult, SimulationError>,
    ) -> Option<(CompletionHead, Conversion)> {
        self.view_current_for = None;
        // What the task raised and went on past. Taken on every outcome, so
        // an aborted task's notices cannot be read as the next task's. Each
        // goes with the place in the run's log of the line that stated it,
        // which the task's last lines have reached by now.
        let notices: Vec<_> = self
            .runner
            .drain_engine_notices()
            .into_iter()
            .map(|notice| {
                let line = notice
                    .line
                    .and_then(|ordinal| self.current_engine_lines.get(&ordinal).copied());
                (notice, line)
            })
            .collect();
        match result {
            Ok(sim_result) => {
                log::info!(
                    "Analysis {}/{} completed! Result type: {:?}",
                    self.current_analysis_idx,
                    self.total_analyses,
                    std::mem::discriminant(&sim_result)
                );

                // Log completion to console
                let current_label = self
                    .current_analysis_label
                    .clone()
                    .or_else(|| {
                        self.current_spec
                            .as_ref()
                            .map(|spec| Self::analysis_name_for_spec(spec).to_owned())
                    })
                    .or_else(|| {
                        self.current_config
                            .as_ref()
                            .map(|config| self.analysis_name(config).to_owned())
                    })
                    .unwrap_or_else(|| "Analysis".to_owned());
                let figures = super::run_lines::analysis_figures(
                    &current_label,
                    self.current_task_clock
                        .as_ref()
                        .map(task_pool::TaskClock::elapsed),
                    &sim_result,
                );
                self.run_line(state.model_mut(), LogSeverity::Info, figures);

                // A sweep that kept the points it solved is a result; the
                // points it lost are counted here, where the reader is
                // looking at the run.
                if let Some(lost) = super::run_lines::failed_members(&sim_result) {
                    self.run_line(
                        state.model_mut(),
                        LogSeverity::Warning,
                        format!("{current_label}: {lost}"),
                    );
                }

                // A short FFT record is a successful result with no
                // spectrum. It is stated in the run's log as well as on the
                // sheet, because the reader is looking at the run here.
                if let crate::simulation::SimulationResult::Fft { spectrum, .. } = &sim_result
                    && let Some(notice) =
                        rspice_simulation::result_conversion::incomplete_history_notice(spectrum)
                {
                    self.run_line(state.model_mut(), LogSeverity::Warning, notice);
                }

                // Convert SimulationResult to AnalysisResult and add to run
                let analysis_type = self
                    .current_spec
                    .as_ref()
                    .map(|spec| self.spec_to_analysis_type(spec))
                    .or_else(|| {
                        self.current_config
                            .as_ref()
                            .map(|cfg| self.config_to_analysis_type(cfg))
                    })
                    .unwrap_or(AnalysisType::DcOp);
                let target_run_id = self.target_run_id();

                // A resume bound to this transient takes the checkpoint image
                // it captured at the resume's time, so the images it published
                // as it ran travel with its result.
                let transient_checkpoints = self.runner.take_task_transient_checkpoints();
                let produced_artifact = self.current_artifact_producer.as_ref()
                    .map_or(Ok(None), |producer| {
                        producer.capture_with_transient_checkpoints(
                            &sim_result,
                            &transient_checkpoints,
                            // A task started early had its needs met
                            // already, so none of them reads this result.
                            self.pending_analyses
                                .iter()
                                .filter_map(task_pool::PendingTask::queued),
                        )
                    })
                    .map_err(|error| format!(
                        "{current_label}: the result could not be passed to the analyses that depend on it: {error}"
                    ));
                let (produced_artifact, artifact_failure) = match produced_artifact {
                    Ok(artifact) => (artifact, None),
                    Err(message) => {
                        self.run_line(state.model_mut(), LogSeverity::Error, message.clone());
                        (None, Some(message))
                    }
                };

                // Prepare external and derived evidence while the raw
                // solver result is available, but publish neither until
                // the immutable analysis has crossed the exact run's
                // retention boundary successfully.
                let prepared_touchstone_export = target_run_id.and_then(|run_id| {
                    match self.prepare_touchstone_export(&sim_result, run_id) {
                        Ok(prepared) => prepared,
                        Err(error) => {
                            self.run_line(
                                state.model_mut(),
                                LogSeverity::Warning,
                                format!("Touchstone export skipped: {error}"),
                            );
                            None
                        }
                    }
                });
                let prepared_bias_save = target_run_id
                    .and_then(|_| self.prepare_bias_save(&sim_result, state.model().design_file()));
                self.apply_result_side_effects(state, &sim_result);
                // A transient its results storage stopped keeps the rows it
                // wrote: its result stands, and the stop is said beside it.
                let storage_stop = self.results_storage_stop(&sim_result, &current_label);
                // A recorded FFT carries the quality of the transient it
                // transformed, which that transient has already reported.
                let solved_transient = match &sim_result {
                    crate::simulation::SimulationResult::Fft { .. } => None,
                    solved => solved.transient_convergence().cloned(),
                };
                let truncation_line = match sim_result.transient_convergence() {
                    Some(quality) if quality.has_lte_exceptions() => self.placed_run_line(
                        state.model_mut(),
                        LogSeverity::Warning,
                        format!(
                            "{current_label}: accepted points exceeded the local truncation-error criterion. Review convergence details in the result inspector."
                        ),
                    ),
                    _ => None,
                };

                let artifact_failed = artifact_failure.is_some();
                let conversion =
                    self.conversion(sim_result, analysis_type, &current_label, artifact_failure);
                return Some((
                    CompletionHead {
                        label: current_label,
                        target_run_id,
                        notices,
                        produced_artifact,
                        artifact_failed,
                        prepared_touchstone_export,
                        prepared_bias_save,
                        storage_stop,
                        solved_transient,
                        truncation_line,
                    },
                    conversion,
                ));
            }
            Err(SimulationError::Aborted) => {
                log::info!("Analysis aborted; retaining any accepted transient prefix");
                self.stopped_short = true;
                let partial = if self.holds_partial() {
                    let (analysis_type, label) =
                        self.followed_analysis(AnalysisType::Transient, "Transient");
                    self.current_provenance.take().map(|provenance| {
                        let mut analysis = self.partial_failure_analysis(
                            analysis_type,
                            &label,
                            STOPPED_BY_USER_MESSAGE,
                            provenance,
                        );
                        forget_figures(&mut analysis);
                        analysis
                    })
                } else {
                    None
                };
                // The finished tasks after this one are kept behind it, so
                // it keeps its place in the run even with nothing to keep.
                let kept = partial.or_else(|| self.stopped_in_its_place(state.model()));
                self.seal_ended_task(state, kept);
                if self.pending_analyses.is_empty() {
                    self.finish_simulation_batch(state);
                } else {
                    self.start_next_analysis(state);
                }
            }
            Err(e) => {
                let attribution = e.attribution().cloned();

                // Mark run as partially failed and add failed analysis entry
                let failed_label = self
                    .current_analysis_label
                    .clone()
                    .or_else(|| {
                        self.current_spec
                            .as_ref()
                            .map(|spec| Self::analysis_name_for_spec(spec).to_owned())
                    })
                    .or_else(|| {
                        self.current_config
                            .as_ref()
                            .map(|config| self.analysis_name(config).to_owned())
                    })
                    .unwrap_or_else(|| "Analysis".to_owned());
                // A limit the run went past is said in the reader's words,
                // never the engine's. Any other failure reads as the engine's
                // sentence wherever it is shown, and the run's log keeps its
                // whole account.
                let limit = Self::limit_refusal(state, &e);
                let why = limit.clone().unwrap_or_else(|| e.sentence());
                let refusal = Self::refusal_console_line(&failed_label, &e);
                let console_line = refusal.clone().unwrap_or_else(|| {
                    let account = limit.unwrap_or_else(|| e.to_string());
                    format!("{failed_label} failed: {account}")
                });
                Self::report_failed_analysis(
                    state,
                    &failed_label,
                    &console_line,
                    refusal.as_deref().unwrap_or(&why),
                    &attribution,
                    self.target_run_id(),
                );
                // A clamp the analysis raised before it failed is part of
                // the account of the failure.
                if let Some(run_sequence) = self.target_run_id() {
                    let facts = state.slot_facts();
                    state.model_mut().publish_run_notices(
                        &failed_label,
                        notices,
                        None,
                        &[],
                        run_sequence,
                        facts,
                    );
                }
                let failed_type = self
                    .current_spec
                    .as_ref()
                    .map(|spec| self.spec_to_analysis_type(spec))
                    .or_else(|| {
                        self.current_config
                            .as_ref()
                            .map(|cfg| self.config_to_analysis_type(cfg))
                    })
                    .unwrap_or(AnalysisType::DcOp);
                let failed_analysis = if let Some(provenance) = self.current_provenance.take() {
                    let mut analysis =
                        self.partial_failure_analysis(failed_type, &failed_label, why, provenance);
                    analysis.failure_attribution = attribution;
                    analysis.failure_capability = match &e {
                        SimulationError::UnsupportedCapability { capability, .. } => {
                            Some(capability.clone())
                        }
                        _ => None,
                    };
                    Some(analysis)
                } else {
                    self.run_line(
                        state.model_mut(),
                        LogSeverity::Error,
                        format!(
                            "{failed_label} finished without the task it belongs to; its result was not kept"
                        ),
                    );
                    None
                };
                self.seal_ended_task(state, failed_analysis);

                // Continue with remaining analyses (commercial behavior: don't abort batch)
                if !self.pending_analyses.is_empty() {
                    log::info!(
                        "Analysis failed, continuing with {} remaining",
                        self.pending_analyses.len()
                    );
                    self.start_next_analysis(state);
                } else {
                    state.model_mut().simulation.execution.status =
                        "Completed with errors".to_string();
                    self.finish_simulation_batch(state);
                }
            }
        }
        None
    }

    /// Keep `ended`, what is left of a task that was stopped or failed, in
    /// its run, and show it.
    fn seal_ended_task(&mut self, state: &mut impl RunHost, ended: Option<AnalysisResult>) {
        let run_id = self.target_run_id();
        let errors = self.seal_failed_run(state.model_mut(), run_id, ended, None);
        let kept = errors.is_empty();
        self.report_seal_errors(state.model_mut(), errors);
        if let (Some(view), Some(run_id)) = (self.partial_view.take(), run_id) {
            self.show_kept(state, run_id, Some(view).filter(|_| kept));
        }
    }

    /// Show what the last completion left of the run: the analysis it kept
    /// from the view's copy built with it, letting go of what the view showed
    /// away from the frame.
    fn show_kept(&mut self, state: &mut impl RunHost, run_id: u64, view: Option<KeptView>) {
        let (index, shown, looked_over) = match view {
            Some(view) => {
                let index = state
                    .model()
                    .simulation
                    .retained
                    .run_by_sequence(run_id)
                    .and_then(|run| {
                        run.analyses.iter().rposition(|analysis| {
                            analysis.provenance.as_ref().is_some_and(|provenance| {
                                provenance.source_instance_id() == view.instance
                            })
                        })
                    });
                (index, view.shown, view.looked_over)
            }
            None => (None, None, None),
        };
        // What looking the result over found is the kept analysis's; the
        // viewers are told once this frame has changed the runs for the last
        // time.
        if let (Some(index), Some(looked_over)) = (index, looked_over)
            && let Some(run) = state.model().simulation.retained.run_by_sequence(run_id)
        {
            self.looked_over.push(looked_over.found_of(run, index));
        }
        match (index, shown) {
            (Some(index), Some(shown)) => {
                let previous = state
                    .model_mut()
                    .simulation
                    .refresh_run_samples_with(run_id, index, shown);
                self.release(previous);
            }
            (_, shown) => {
                state.model_mut().simulation.refresh_run_samples(run_id);
                self.release(shown);
            }
        }
        self.view_current_for = Some(run_id);
    }

    /// Keep a converted result in its run, show it, and go on to the run's
    /// next task or close the run.
    fn end_completion(
        &mut self,
        state: &mut impl RunHost,
        export_io: &(impl ExportWorkflowIo + ?Sized),
        head: CompletionHead,
        converted: Converted,
    ) {
        let CompletionHead {
            label: current_label,
            target_run_id,
            notices,
            produced_artifact,
            artifact_failed,
            mut prepared_touchstone_export,
            mut prepared_bias_save,
            storage_stop,
            solved_transient,
            truncation_line,
        } = head;
        let Converted {
            analysis: mut analysis_result,
            shown,
            looked_over,
            samples,
        } = converted;
        // The Console has had the prose as the engine logged it; the
        // run's batch gets the conditions, one record each for the
        // whole run.
        if let Some(run_sequence) = target_run_id {
            let facts = state.slot_facts();
            state.model_mut().publish_run_notices(
                &current_label,
                notices,
                solved_transient
                    .as_deref()
                    .map(|transient| (transient, truncation_line)),
                &analysis_result.measurements,
                run_sequence,
                facts,
            );
            if let Some(stop) = &storage_stop {
                self.report_results_storage_stop(state, stop, run_sequence);
            }
            // What the run's checks reported is filed beside them,
            // one row each. A testbench that reported an error
            // completed all the same: its results stand, and the
            // run's check verdict, not its lifecycle, says it failed.
            if !analysis_result.checks.is_empty() {
                state.model_mut().publish_run_checks(
                    &current_label,
                    &analysis_result.checks,
                    run_sequence,
                    facts,
                );
            }
            // Said once for the run: its other points and trials run the
            // same circuit.
            let said = state
                .model()
                .simulation
                .retained
                .run_by_sequence(run_sequence)
                .is_some_and(|run| {
                    run.analyses
                        .iter()
                        .any(|analysis| analysis.checks.soa_checked_nothing())
                });
            if analysis_result.checks.soa_checked_nothing()
                && !said
                && let Some(unchecked) = &analysis_result.checks.soa_unchecked
                && let Some(line) = rspice_results::soa_evidence::soa_coverage(false, unchecked)
            {
                self.run_line(state.model_mut(), LogSeverity::Warning, line);
            }
        }
        let retention_error = analysis_result.error_message.clone();
        let mut retained = None;
        if let Some(provenance) = self.current_provenance.take() {
            // One member of a Monte Carlo study or a sweep is named after
            // the trial or point it solved, as its task is, and a
            // small-signal result after the transient time it was linearized
            // at, where its title does not name it already.
            for named in [
                provenance.family_member().map(|member| member.titled("")),
                provenance.transient_state().map(|state| state.titled("")),
            ]
            .into_iter()
            .flatten()
            {
                if !analysis_result.label.ends_with(&named) {
                    analysis_result.label.push_str(&named);
                }
            }
            let completed_instance = provenance.source_instance_id();
            let kept = self.retain_completed_analysis(
                state.model_mut(),
                target_run_id,
                analysis_result,
                provenance,
                samples,
            );
            if kept.is_ok() {
                retained = Some(completed_instance);
            }
            match kept {
                Ok(true) => {
                    if let Some(artifact) = produced_artifact {
                        self.execution_artifacts
                            .insert(completed_instance, artifact);
                    }
                    if let Some(prepared) = prepared_touchstone_export.take() {
                        self.commit_touchstone_export(state.model_mut(), export_io, prepared);
                    }
                    if let Some(prepared) = prepared_bias_save.take() {
                        self.commit_bias_save(state.model_mut(), export_io, prepared);
                    }
                }
                // The artifact failure has its own line above.
                Ok(false) if artifact_failed => {}
                Ok(false) => {
                    self.run_line(
                        state.model_mut(),
                        LogSeverity::Error,
                        format!(
                            "{current_label} failed: {}",
                            retention_error
                                .as_deref()
                                .unwrap_or("its result was not kept")
                        ),
                    );
                }
                Err(error) => {
                    self.run_line(
                        state.model_mut(),
                        LogSeverity::Error,
                        format!("{current_label}: the result was not kept: {error}"),
                    );
                    let errors = self.seal_failed_run(state.model_mut(), target_run_id, None, None);
                    self.report_seal_errors(state.model_mut(), errors);
                    self.clear_pending_tasks();
                }
            }
        } else {
            self.run_line(
                state.model_mut(),
                LogSeverity::Error,
                format!(
                    "{current_label} finished without the task it belongs to; its result was not kept"
                ),
            );
            let errors = self.seal_failed_run(state.model_mut(), target_run_id, None, None);
            self.report_seal_errors(state.model_mut(), errors);
        }

        // Display the just-completed analysis.
        match (target_run_id, retained) {
            (Some(run_id), Some(instance)) => self.show_kept(
                state,
                run_id,
                Some(KeptView {
                    instance,
                    shown,
                    looked_over,
                }),
            ),
            (Some(run_id), None) => {
                self.show_kept(state, run_id, None);
                self.release(shown);
            }
            (None, _) => self.release(shown),
        }

        // The run reached its plan's storage budget: the analyses it
        // has not started stop there, as on Stop, and what it kept
        // stands.
        if storage_stop
            .as_ref()
            .is_some_and(|stop| stop.budget.is_some())
            && !self.pending_analyses.is_empty()
        {
            let unstarted = self.pending_analyses.len();
            self.clear_pending_tasks();
            self.run_line(
                state.model_mut(),
                LogSeverity::Error,
                format!(
                    "{unstarted} {} not run: the run reached its storage limit",
                    if unstarted == 1 {
                        "analysis was"
                    } else {
                        "analyses were"
                    }
                ),
            );
        }

        // A Monte Carlo run that stops once its yield is known stops here
        // once it is.
        self.stop_monte_carlo_once_known(state);

        // =========================================================
        // Multi-analysis chaining: start next or finish batch
        // =========================================================
        if !self.pending_analyses.is_empty() {
            log::info!(
                "Starting next analysis ({} remaining)",
                self.pending_analyses.len()
            );
            self.start_next_analysis(state);
        } else {
            // All analyses complete - finalize the batch.
            self.finish_simulation_batch(state);
        }
    }

    /// What `error` says, in `state`'s words, when the run went past one of
    /// the engine's limits, or that the machine has not the memory for the
    /// run when the limit was one sized to it; `None` for every other
    /// failure.
    pub(super) fn limit_refusal(state: &impl RunHost, error: &SimulationError) -> Option<String> {
        let (resource, requested, limit) = match error {
            SimulationError::ResourceLimit {
                resource,
                requested,
                limit,
            } => (resource, *requested, *limit),
            _ => return None,
        };
        let refusal = rspice_core::ResourceLimitError {
            resource: rspice_core::ResourceKind::from_name(resource)?,
            requested,
            limit,
        };
        let machine = rspice_simulation::execution::run_memory::machine_memory();
        Some(
            rspice_simulation::execution::run_memory::sized_refusal(&refusal, machine)
                .unwrap_or_else(|| state.resource_refusal(&refusal)),
        )
    }

    /// The console line for a deliberate refusal: the analysis the author
    /// ran, the instance it declined for, the reason, and the token —
    /// `Not supported in <label>: '<instance>' — <reason> [token]`. A reason
    /// written as whole sentences names what it declined and says what to do,
    /// so it is the line itself, after the analysis's name where it does not
    /// begin with it. `None` for every failure that is not a refusal.
    pub(super) fn refusal_console_line(label: &str, error: &SimulationError) -> Option<String> {
        let SimulationError::UnsupportedCapability {
            capability,
            instance,
            message,
            ..
        } = error
        else {
            return None;
        };
        // The core rendering is `unsupported capability [token] ...: reason`,
        // or the reason alone where the engine wrote it as the whole message.
        let tokened = message.split_once(&format!("[{capability}]"));
        let reason = tokened
            .and_then(|(_, rest)| rest.split_once(": "))
            .map_or(message.as_str(), |(_, reason)| reason);
        let sentences = tokened.is_none()
            || (reason.starts_with(|c: char| c.is_uppercase()) && reason.ends_with('.'));
        if sentences {
            let named = reason
                .get(..label.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(label))
                && !reason[label.len()..].starts_with(|c: char| c.is_alphanumeric());
            return Some(if named {
                reason.to_owned()
            } else {
                format!("{label}: {reason}")
            });
        }
        Some(match instance {
            Some(instance) => {
                format!("Not supported in {label}: '{instance}' \u{2014} {reason} [{capability}]")
            }
            None => format!("Not supported in {label}: {reason} [{capability}]"),
        })
    }
}

/// What a completed task said before its result was converted, kept for
/// when the converted result is.
pub(super) struct CompletionHead {
    label: String,
    target_run_id: Option<u64>,
    notices: Vec<(rspice_core::notice::RecordedNotice, Option<usize>)>,
    produced_artifact: Option<rspice_simulation::execution_artifact::ExecutionArtifactEnvelope>,
    artifact_failed: bool,
    prepared_touchstone_export: Option<super::touchstone::PreparedTouchstoneExport>,
    prepared_bias_save: Option<super::bias_save::PreparedBiasSave>,
    storage_stop: Option<crate::state::ResultsStorageStop>,
    solved_transient:
        Option<Arc<rspice_results::convergence_quality::TransientConvergenceEvidence>>,
    truncation_line: Option<usize>,
}

/// A completed task's result with what converting it into the run's
/// analysis takes.
pub(super) struct Conversion {
    result: crate::simulation::SimulationResult,
    analysis_type: AnalysisType,
    label: String,
    pnoise: Option<rspice_simulation::periodic::PnoiseRunConfig>,
    carrier_hz: Option<f64>,
    /// The task's analysis, when it is a sweep over a variable at one
    /// frequency, whose result reads against the swept values.
    swept: Option<AnalysisSpec>,
    op_digest: Option<crate::product::ContentDigest>,
    artifact_failure: Option<String>,
    save_policy: crate::simulation::execution::SavePolicy,
    contracts: Vec<PreparedSavedOutput>,
    /// The outputs a manual deck plots, when it plots only those.
    deck_outputs: Option<crate::simulation::execution::DeckOutputs>,
    /// The task the result is of, which the run keeps it as.
    provenance: Option<AnalysisResultProvenance>,
    /// What the task's trial drew, where it solved one.
    monte_carlo_draws: Option<rspice_results::monte_carlo_draws::MonteCarloDraws>,
    /// The result is what a task the reader stopped had solved.
    stopped: bool,
}

/// A converted result, the view's copy of its waveforms when that copy is
/// what the run will keep, and what looking it over away from the frame
/// found.
pub(super) struct Converted {
    analysis: AnalysisResult,
    shown: Option<ShownWaveforms>,
    looked_over: Option<LookedOver>,
    /// Whether keeping it has samples to put in the results store.
    samples: super::Samples,
}

/// How the view shows an analysis its run has just kept.
pub(super) struct KeptView {
    /// The task the analysis is the result of.
    instance: crate::product::AnalysisInstanceId,
    shown: Option<ShownWaveforms>,
    looked_over: Option<LookedOver>,
}

impl Converted {
    /// The analysis for the run to keep as the task `instance`'s, and how the
    /// view shows it.
    pub(super) fn into_kept(
        self,
        instance: crate::product::AnalysisInstanceId,
    ) -> (AnalysisResult, KeptView) {
        let view = KeptView {
            instance,
            shown: self.shown,
            looked_over: self.looked_over,
        };
        (self.analysis, view)
    }
}

/// What the frames that show a finished result would otherwise work out of
/// every signal it has, worked out as it is converted.
struct LookedOver {
    /// Its signals by name.
    index: Arc<SignalIndex>,
    /// What validating its evidence answers. None for a result whose
    /// samples the run has still to store, or an imported one, which the
    /// validator reads otherwise once it is kept.
    verdict: Option<Result<(), Arc<str>>>,
    /// The digest of its data, which the digest of its run's is taken of.
    /// None for a result whose samples the run has still to store.
    digest: Option<crate::product::ContentDigest>,
    /// The task it was validated as, and whether it held a transient
    /// checkpoint then: kept otherwise, the verdict is not the kept result's.
    provenance: AnalysisResultProvenance,
    checkpoint: bool,
}

impl LookedOver {
    /// Look over `analysis`, the result of the task `provenance` names,
    /// whose samples are all `stored` or not.
    fn of(
        analysis: &mut AnalysisResult,
        provenance: AnalysisResultProvenance,
        stored: bool,
    ) -> Self {
        let index = Arc::new(SignalIndex::of(&analysis.data));
        // The run keeps the result as its task's: validated as it is kept.
        analysis.data.provenance = Some(provenance.clone());
        let verdict = (stored && analysis.import_source.is_none())
            .then(|| {
                analysis
                    .validate_retained_evidence()
                    .map_err(Arc::<str>::from)
            })
            // A verdict that waits on reading a stored trace is asked again.
            .filter(|verdict| {
                !verdict
                    .as_ref()
                    .is_err_and(|cause| rspice_results::waveform::is_pending_read(cause))
            });
        let digest = stored.then(|| crate::state::run_store::analysis_digest(&analysis.data));
        let checkpoint = analysis.transient_checkpoint.is_some();
        Self {
            index,
            verdict,
            digest,
            provenance,
            checkpoint,
        }
    }

    /// What was found, told to the viewers, of the analysis at `index` of
    /// `run`, which the run kept this result as.
    ///
    /// Keeping a result changes no more of what was found than its
    /// checkpoint, which it fills only where the result held none: kept with
    /// the one it held, it is the result looked over.
    fn found_of(self, run: &crate::state::SimulationRun, index: usize) -> RunEvent {
        let kept = &run.analyses[index];
        let as_validated = kept.provenance() == Some(&self.provenance)
            && kept.transient_checkpoint.is_some() == self.checkpoint;
        RunEvent::AnalysisLookedOver {
            analysis: AnalysisPresentationKey::new(run.dataset_id, kept),
            index: self.index,
            verdict: self.verdict.filter(|_| as_validated),
            digest: self.digest.filter(|_| as_validated),
        }
    }
}

impl Conversion {
    /// [`Self::convert`], and the result looked over as the run keeps it,
    /// for a conversion away from the frame.
    fn convert_and_look_over(mut self) -> Converted {
        let provenance = self.provenance.take();
        let mut converted = self.convert(|_| {});
        converted.looked_over = provenance.map(|provenance| {
            let stored = converted.shown.is_some();
            LookedOver::of(&mut converted.analysis, provenance, stored)
        });
        converted
    }

    /// The run's analysis of the result, `capture` reading it before the
    /// task's saved-output policy prunes it.
    fn convert(self, capture: impl FnOnce(&AnalysisResult)) -> Converted {
        let mut analysis =
            super::results_convert::analysis_of(self.result, self.analysis_type, &self.label);
        // A Monte Carlo analysis the trial ran keeps its own trials' draws.
        if analysis.monte_carlo_draws.is_none() {
            analysis.monte_carlo_draws = self.monte_carlo_draws;
        }
        rspice_simulation::result_conversion::retain_periodic_noise_metadata(
            &mut analysis.data,
            self.pnoise.as_ref(),
            self.carrier_hz,
        );
        rspice_simulation::result_conversion::retain_swept_variable(
            &mut analysis.data,
            self.swept.as_ref(),
        );
        if let Some(AnalysisResultPayload::OperatingPoint {
            effective_source_content_digest,
            ..
        }) = analysis.result_payload.as_mut()
        {
            *effective_source_content_digest = self.op_digest;
        }
        if let Some(message) = self.artifact_failure {
            analysis.success = false;
            analysis.error_message = Some(message);
        }
        capture(&analysis);
        crate::simulation::output_contract::apply_saved_output_policy(
            &mut analysis,
            self.save_policy,
            &self.contracts,
        );
        if self.stopped {
            forget_figures(&mut analysis);
        }
        if let Some(outputs) = &self.deck_outputs {
            // A deck names `V(out)`; a distortion run holds its level at the
            // fundamental and each product over it.
            let kind = analysis.analysis_type;
            let held: HashSet<&str> = match kind {
                AnalysisType::Disto => analysis
                    .waveforms
                    .iter()
                    .map(|waveform| waveform.name.as_str())
                    .collect(),
                _ => HashSet::new(),
            };
            let plotted: Vec<bool> = analysis
                .waveforms
                .iter()
                .map(|waveform| {
                    let name = waveform.name.as_str();
                    let named = shown_quantity(kind, name, |other| held.contains(other));
                    outputs.plots(named.unwrap_or(name))
                })
                .collect();
            for (waveform, plotted) in analysis.waveforms.iter_mut().zip(plotted) {
                waveform.visible = plotted;
            }
        }
        // Samples held in memory move into the results store as the run
        // keeps them, so a copy of them now is not what the view would show.
        // Found here, where the result is converted: keeping one with none
        // in memory walks none of its signals to find that out again.
        let stored = !crate::state::run_store::holds_samples_in_memory(&analysis.data);
        let shown = stored.then(|| ShownWaveforms::new(analysis.waveforms.clone()));
        Converted {
            analysis,
            shown,
            looked_over: None,
            samples: if stored {
                super::Samples::Stored
            } else {
                super::Samples::ToStore
            },
        }
    }
}

/// What a completion goes on with once its conversion is done.
enum Ending {
    /// The task came to its result: what it said before the conversion.
    Result(Box<CompletionHead>),
    /// The task was stopped or failed, with this error, and what it had
    /// solved is being converted.
    Partial(SimulationError),
}

/// A completion whose result is being converted away from the frame.
pub(super) struct Finishing {
    ending: Ending,
    converting: Converting,
}

/// A result being converted on a thread of its own.
struct Converting {
    thread: std::thread::JoinHandle<Converted>,
    /// Nothing is sent on it: it closes as the conversion ends, so a frame
    /// can wait for that and no longer than it may.
    ended: std::sync::mpsc::Receiver<std::convert::Infallible>,
}

impl Finishing {
    /// Whether the result is converted, ready for a frame to keep.
    pub(super) fn is_converted(&self) -> bool {
        self.converting.thread.is_finished()
    }

    /// Wait for the conversion until `until`: whether it has ended by then.
    fn converts_by(&self, until: crate::time_compat::Instant) -> bool {
        let left = until.saturating_duration_since(crate::time_compat::Instant::now());
        self.converting.ended.recv_timeout(left) != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    }
}

/// Convert `conversion` on a thread of its own; the frames of a run in
/// progress ask the thread for it. Without a thread, the conversion comes
/// back unconverted.
#[cfg(not(target_arch = "wasm32"))]
fn convert_off_frame(conversion: Conversion) -> Result<Converting, Box<Conversion>> {
    // The thread takes the conversion from here, so a thread that could not
    // start leaves it to be handed back.
    let job = Arc::new(std::sync::Mutex::new(Some(Box::new(conversion))));
    let taken = Arc::clone(&job);
    let (running, ended) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("run completion".to_owned())
        .spawn(move || {
            let _running = running;
            let conversion = *taken
                .lock()
                .ok()
                .and_then(|mut job| job.take())
                .expect("a started thread holds its conversion");
            conversion.convert_and_look_over()
        });
    let converting = spawned.map(|thread| Converting { thread, ended });
    converting.map_err(|_| {
        job.lock()
            .ok()
            .and_then(|mut job| job.take())
            .expect("a thread that did not start leaves its conversion")
    })
}

/// The page has one thread: a result is converted on the frame.
#[cfg(target_arch = "wasm32")]
fn convert_off_frame(conversion: Conversion) -> Result<Converting, Box<Conversion>> {
    Err(Box::new(conversion))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simulation::controller::test_host::RunTestHost;

    /// An analysis the engine failed reaches the Problems page through the
    /// controller's own failure path: one finding, about that analysis in
    /// that run, in the engine's words. Nothing drove this path into the
    /// store before, so removing the publication broke no test.
    #[test]
    fn a_failed_analysis_is_published_as_a_finding_about_its_run() {
        let mut state = RunTestHost::default();
        let mut controller = SimulationController::new();
        let export_io = super::super::test_execution::MockExportWorkflowIo::default();
        let run_sequence = state.model.simulation.start_run().id;
        let run = state
            .model
            .simulation
            .retained
            .run_by_sequence_mut(run_sequence)
            .expect("the test run is retained");
        run.mark_running()
            .expect("the test run enters running state");
        state.model.simulation.execution.active_execution = run.execution_identity();
        controller.current_run_id = Some(run_sequence);
        controller.current_analysis_label = Some("Transient".to_owned());
        controller.current_provenance = Some(
            AnalysisResultProvenance::new(
                crate::product::AnalysisInstanceId::new(),
                crate::product::ObjectRevision::INITIAL,
                crate::product::ContentDigest::from_bytes([0x39; 32]),
                Vec::new(),
            )
            .expect("synthetic prepared-task provenance is valid"),
        );
        controller.current_analysis_idx = 1;
        controller.total_analyses = 1;

        controller.accept_completion(
            &mut state,
            &export_io,
            Err(SimulationError::SolverError("singular matrix".to_owned())),
        );

        let published = state.model.diagnostics.published_run_failures(run_sequence);
        assert_eq!(published.len(), 1, "{published:?}");
        assert_eq!(published[0].0, format!("Transient · run {run_sequence}"));
        // The finding and the failed task read as the engine's sentence; the
        // run's log keeps the label of the category it fell in.
        assert_eq!(published[0].1, "Singular matrix.", "{published:?}");
        let run = state
            .model
            .simulation
            .retained
            .run_by_sequence(run_sequence)
            .expect("the test run is retained");
        assert_eq!(
            run.analyses
                .iter()
                .map(|analysis| analysis.error_message.as_deref())
                .collect::<Vec<_>>(),
            [Some("Singular matrix.")]
        );
        assert!(
            run.log
                .lines()
                .iter()
                .any(|line| line.message == "Transient failed: singular matrix"),
            "{:?}",
            run.log.lines()
        );
    }

    /// A run whose transient carried `checks`, completed through the
    /// controller, and the run's sequence.
    fn complete_with_checks(
        checks: rspice_simulation::results::SimulationChecks,
    ) -> (RunTestHost, u64) {
        let mut state = RunTestHost::default();
        let mut controller = SimulationController::new();
        let export_io = super::super::test_execution::MockExportWorkflowIo::default();
        let run_sequence = state.model.simulation.start_run().id;
        let run = state
            .model
            .simulation
            .retained
            .run_by_sequence_mut(run_sequence)
            .expect("the test run is retained");
        run.mark_running()
            .expect("the test run enters running state");
        state.model.simulation.execution.active_execution = run.execution_identity();
        controller.current_run_id = Some(run_sequence);
        controller.current_analysis_label = Some("Transient".to_owned());
        controller.current_provenance = Some(
            AnalysisResultProvenance::new(
                crate::product::AnalysisInstanceId::new(),
                crate::product::ObjectRevision::INITIAL,
                crate::product::ContentDigest::from_bytes([0x3a; 32]),
                Vec::new(),
            )
            .expect("synthetic prepared-task provenance is valid"),
        );
        controller.current_analysis_idx = 1;
        controller.total_analyses = 1;
        let mut waveforms = std::collections::HashMap::new();
        waveforms.insert(
            "V(out)".to_owned(),
            rspice_simulation::results::SampledWaveform {
                name: "V(out)".to_owned(),
                x_values: Vec::new().into(),
                y_values: vec![0.0, 1.0].into(),
                y_unit: "V".to_owned(),
                is_complex: false,
                y_imag: None,
            },
        );
        let hdl_output = checks.hdl.clone();
        controller.accept_completion(
            &mut state,
            &export_io,
            Ok(crate::simulation::SimulationResult::Transient {
                spectra: Vec::new(),
                checks,
                hdl_output,
                module_variables: Vec::new(),
                time: vec![0.0, 1.0e-9].into(),
                waveforms,
                measurements: Vec::new(),
                periodic_state: None,
                convergence: Default::default(),
                events: Default::default(),
                store: None,
            }),
        );
        (state, run_sequence)
    }

    fn hdl_record(
        severity: rspice_core::config::HdlSeverity,
        time: f64,
        line: u32,
        text: &str,
    ) -> rspice_core::config::HdlOutputRecord {
        use rspice_core::config::{HdlOrigin, HdlOutputRecord, HdlPoint, HdlStream};
        HdlOutputRecord {
            point: HdlPoint::Transient { time },
            tick: 1,
            seconds: time,
            stream: HdlStream::Diagnostic { severity },
            text: format!("{text}\n"),
            origin: HdlOrigin {
                scope: "tb".to_owned(),
                file: "tb.v".to_owned(),
                line,
                card: None,
            },
        }
    }

    /// One Problems row: its code, level, scope, source line, message and
    /// route.
    type CheckRow = (
        String,
        rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticLevel,
        String,
        Option<String>,
        String,
        Option<rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticRoute>,
    );

    /// One row per check.
    fn check_rows(state: &RunTestHost, run_sequence: u64) -> Vec<CheckRow> {
        state
            .model
            .diagnostics
            .published_run_records(run_sequence)
            .into_iter()
            .map(|record| {
                (
                    record.canonical.code.to_string(),
                    record.level,
                    record.subject.object.clone(),
                    record.subject.source_line.clone(),
                    record.message.clone(),
                    record.route.clone(),
                )
            })
            .collect()
    }

    /// A run whose SOA limits apply to no device of its circuit says so,
    /// rather than pass checks it never made.
    #[test]
    fn a_run_whose_soa_limits_apply_to_nothing_warns() {
        let (state, run_sequence) =
            complete_with_checks(rspice_simulation::results::SimulationChecks {
                soa_unchecked: Some(Vec::new()),
                ..Default::default()
            });
        let run = state
            .model
            .simulation
            .retained
            .run_by_sequence(run_sequence);
        let run = run.expect("the run is kept");
        assert_eq!(
            run.check_verdict(),
            Some(rspice_results::analysis_result::CheckVerdict::Warned)
        );
        let said = run
            .log
            .lines()
            .iter()
            .filter(|line| {
                line.severity == LogSeverity::Warning
                    && line.message.starts_with("No SOA limit was checked")
            })
            .count();
        assert_eq!(said, 1);
    }

    /// A testbench that called `$error` and `$warning`, violated an
    /// error-level `.ASSERT` and ended on `$fatal` gives exactly four
    /// Problems rows, each with its severity, its time, its scope and its
    /// source line. Its analysis completed: the run is Completed with its
    /// results kept, and its check verdict is Failed. The `$fatal` is one row
    /// although the engine reports it both as a record and as the finish.
    #[test]
    fn a_testbench_s_checks_are_one_problems_row_each_and_fail_its_verdict() {
        use rspice_app_state::workbench::app_state::diagnostic_store::{
            DiagnosticLevel, DiagnosticRoute,
        };
        use rspice_core::analysis::{AssertViolation, AssertionReport};
        use rspice_core::config::HdlSeverity;
        use rspice_core::netlist::{AssertAnalysis, AssertLevel, NetlistSourceLocation};
        use rspice_core::{ModelFinish, ModelFinishPoint, ModelFinishSource, ModelFinishTask};

        let checks = rspice_simulation::results::SimulationChecks {
            hdl: vec![
                hdl_record(HdlSeverity::Error, 2.0e-9, 9, "out stuck low"),
                hdl_record(HdlSeverity::Warning, 3.0e-9, 11, "slow edge"),
                hdl_record(HdlSeverity::Fatal, 5.0e-9, 14, "giving up"),
            ],
            assertions: vec![AssertionReport {
                name: "a".into(),
                analysis: AssertAnalysis::Tran,
                target: "V(out)".into(),
                instance: None,
                level: AssertLevel::Error,
                message: None,
                origin: NetlistSourceLocation::in_memory(5),
                violations: vec![AssertViolation {
                    start: Some(1.0e-9),
                    end: None,
                    extreme: Some(1.0),
                    at: Some(1.0e-9),
                }],
                unknown_stretches: 0,
                error: None,
                after_stop: None,
            }],
            finish: Some(ModelFinish {
                instance: "tb".into(),
                model: "tb".into(),
                site: 0,
                point: ModelFinishPoint::Transient { time: 5.0e-9 },
                diagnostic_level: 1,
                task: ModelFinishTask::Fatal,
                source: Some(ModelFinishSource {
                    file: "tb.v".into(),
                    line: 14,
                }),
                message: Some("giving up".into()),
            }),
            soa: Vec::new(),
            soa_unchecked: None,
            cut_short: None,
        };
        let (state, run_sequence) = complete_with_checks(checks);

        let deck_line = Some(DiagnosticRoute::Repair(
            crate::state::PreflightRemediation::NetlistSource { line: Some(5) },
        ));
        assert_eq!(
            check_rows(&state, run_sequence),
            [
                (
                    "HDL-ERROR".to_owned(),
                    DiagnosticLevel::Error,
                    "tb".to_owned(),
                    Some("tb.v:9".to_owned()),
                    "$error at t = 2 ns: out stuck low".to_owned(),
                    None,
                ),
                (
                    "HDL-WARNING".to_owned(),
                    DiagnosticLevel::Warning,
                    "tb".to_owned(),
                    Some("tb.v:11".to_owned()),
                    "$warning at t = 3 ns: slow edge".to_owned(),
                    None,
                ),
                (
                    "HDL-FATAL".to_owned(),
                    DiagnosticLevel::Error,
                    "tb".to_owned(),
                    Some("tb.v:14".to_owned()),
                    "$fatal at t = 5 ns: giving up".to_owned(),
                    None,
                ),
                (
                    "ASSERT-VIOLATED".to_owned(),
                    DiagnosticLevel::Error,
                    "a".to_owned(),
                    Some("line 5".to_owned()),
                    "1 violation, first [1 ns, open), extreme 1 at 1 ns".to_owned(),
                    deck_line,
                ),
            ]
        );
        let run = state
            .model
            .simulation
            .retained
            .run_by_sequence(run_sequence)
            .expect("the run is retained");
        assert_eq!(
            run.lifecycle,
            crate::state::SimulationRunLifecycle::Completed
        );
        assert!(run.success, "the analysis completed");
        assert!(run.analyses[0].success, "its results stay available");
        assert_eq!(
            run.check_verdict(),
            Some(rspice_results::analysis_result::CheckVerdict::Failed)
        );
    }

    /// A call that reports again and again is one row, stating its first
    /// report and how many there were. A call in the module RSpice wrote for
    /// a PSpice CONSTRAINT is the device's, at the device's card, and is
    /// repaired there.
    #[test]
    fn a_repeated_call_is_one_row_and_a_pspice_device_s_is_at_its_card() {
        use rspice_app_state::workbench::app_state::diagnostic_store::{
            DiagnosticLevel, DiagnosticRoute,
        };
        use rspice_core::config::{HdlCard, HdlSeverity};

        let setup = "D changed 1 ns before CLK rose; the setup time is 3 ns.";
        let device = |time: f64| {
            let mut record = hdl_record(HdlSeverity::Warning, time, 41, setup);
            record.origin.scope = "U2".to_owned();
            record.origin.file = "rspice_pspice_constraint_00000000000000a1.v".to_owned();
            record.origin.card = Some(HdlCard {
                device: "U2".to_owned(),
                path: None,
                line: 7,
                check: Some(rspice_core::config::PspiceCheck::Setup),
            });
            record
        };
        let checks = rspice_simulation::results::SimulationChecks {
            hdl: vec![
                hdl_record(HdlSeverity::Warning, 2.0e-9, 11, "slow edge"),
                device(20.0e-9),
                hdl_record(HdlSeverity::Warning, 4.0e-9, 11, "slow edge"),
                device(40.0e-9),
                hdl_record(HdlSeverity::Warning, 6.0e-9, 11, "slow edge"),
            ],
            assertions: Vec::new(),
            finish: None,
            soa: Vec::new(),
            soa_unchecked: None,
            cut_short: None,
        };
        let (state, run_sequence) = complete_with_checks(checks);
        assert_eq!(
            check_rows(&state, run_sequence),
            [
                (
                    "HDL-WARNING".to_owned(),
                    DiagnosticLevel::Warning,
                    "tb".to_owned(),
                    Some("tb.v:11".to_owned()),
                    "$warning at t = 2 ns, the first of 3 times: slow edge".to_owned(),
                    None,
                ),
                (
                    "PSPICE-SETUP-HOLD".to_owned(),
                    DiagnosticLevel::Warning,
                    "U2".to_owned(),
                    Some("line 7".to_owned()),
                    format!("Setup time violated at t = 20 ns, the first of 2 times: {setup}"),
                    Some(DiagnosticRoute::Repair(
                        crate::state::PreflightRemediation::NetlistSource { line: Some(7) },
                    )),
                ),
            ]
        );
        // The device's check is filed with its other findings, not as HDL.
        let producers = state
            .model
            .diagnostics
            .published_run_records(run_sequence)
            .into_iter()
            .map(|record| record.canonical.source.to_string())
            .collect::<Vec<_>>();
        assert_eq!(producers, ["rspice.engine.hdl", "rspice.engine.boundary"]);
    }

    /// A run whose checks reported nothing files no row and claims no
    /// verdict: having checked nothing, it has passed nothing.
    #[test]
    fn a_run_without_checks_files_no_row_and_claims_no_verdict() {
        let (state, run_sequence) = complete_with_checks(Default::default());
        assert!(check_rows(&state, run_sequence).is_empty());
        let run = state
            .model
            .simulation
            .retained
            .run_by_sequence(run_sequence)
            .expect("the run is retained");
        assert_eq!(
            run.lifecycle,
            crate::state::SimulationRunLifecycle::Completed
        );
        assert_eq!(run.check_verdict(), None);
    }

    /// Warnings alone warn: the rows are warnings and the verdict is Warned.
    /// A `$finish` that ended the run is no row and does not fail it.
    #[test]
    fn warnings_alone_give_a_warned_verdict() {
        use rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticLevel;
        use rspice_core::config::HdlSeverity;
        use rspice_core::{ModelFinish, ModelFinishPoint, ModelFinishTask};

        let checks = rspice_simulation::results::SimulationChecks {
            hdl: vec![hdl_record(HdlSeverity::Warning, 3.0e-9, 11, "slow edge")],
            assertions: Vec::new(),
            finish: Some(ModelFinish {
                instance: "tb".into(),
                model: "tb".into(),
                site: 0,
                point: ModelFinishPoint::Transient { time: 6.0e-9 },
                diagnostic_level: 1,
                task: ModelFinishTask::Finish,
                source: None,
                message: None,
            }),
            soa: Vec::new(),
            soa_unchecked: None,
            cut_short: None,
        };
        let (state, run_sequence) = complete_with_checks(checks);
        let rows = check_rows(&state, run_sequence);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].1, DiagnosticLevel::Warning);
        let run = state
            .model
            .simulation
            .retained
            .run_by_sequence(run_sequence)
            .expect("the run is retained");
        assert_eq!(
            run.check_verdict(),
            Some(rspice_results::analysis_result::CheckVerdict::Warned)
        );
    }
}
