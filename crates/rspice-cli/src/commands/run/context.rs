//! The per-run state one concrete deck is executed against, and the
//! dispatcher that turns each authored card into a call.
//!
//! [`RunContext`] is what a card's runner reads: the engine, the parsed deck,
//! the resolved output destination and format, the canonical identities the
//! planner assigned to every artifact this run may publish, and the results
//! and measurements it has published so far. It decides nothing about what a
//! directive means -- that is `rspice-core`'s -- and nothing about how an
//! artifact is named, which is [`super::naming`]'s.

// This module was split out of `run.rs` and still works against the run
// command's own context, errors, and helpers, so it takes the parent's
// imports rather than restating them.
use super::naming::{
    analysis_output_tag, analysis_output_tag_multiplicities, command_line_analysis_identity,
    output_tag_analysis_kind, planned_fft_ids, planned_fft_instances,
};
use super::*;

/// A Xyce `.SENS` study's points, or the error that refused it.
pub(super) type XyceDcSensitivity =
    Result<Vec<rspice_core::engine::DcSweepSensitivityPoint>, rspice_core::engine::SimulationError>;

pub(super) struct RunContext<'a> {
    pub(super) engine: &'a Engine,
    pub(super) prepared_op: Option<&'a rspice_core::execution::PreparedOperatingPoint>,
    pub(super) netlist: &'a Netlist,
    pub(super) args: &'a RunArgs,
    /// Resolved output format: CLI flag, else config `output.format`, else raw.
    pub(super) format: OutputFormat,
    /// Resolved output path; relative paths land in config `output.output_directory`.
    pub(super) output: Option<std::path::PathBuf>,
    /// CLI `--progress` or config `output.show_progress`.
    pub(super) show_progress: bool,
    /// CLI `--compress` or config `simulation.compress_waveforms`.
    pub(super) compress: bool,
    /// CLI `--compress-tol`, else config `simulation.compression_tolerance`.
    pub(super) compress_tol: f64,
    /// More than one analysis card runs; output files get per-analysis tags.
    multi_analysis: bool,
    control_outputs: bool,
    run_label: Option<String>,
    /// Canonical identity of the concrete STEP/TEMP coordinate, when this is
    /// an axis-expanded run. Scalar runs deliberately retain `None`.
    pub(super) coordinate: Option<ArtifactCoordinate>,
    /// Number of authored analysis instances that publish under each output
    /// tag. A tag registered here must resolve to a planned identity.
    output_tag_multiplicities: std::collections::HashMap<&'static str, usize>,
    /// Canonical plan-owned output identities, consumed in authored analysis
    /// order by the per-analysis exporters.
    planned_output_ids: std::cell::RefCell<
        std::collections::HashMap<
            &'static str,
            std::collections::VecDeque<rspice_core::execution::AnalysisInstanceId>,
        >,
    >,
    /// Canonical transient identities used by checkpoint and post-processing
    /// namespaces, indexed by zero-based authored transient ordinal.
    planned_transient_ids: Vec<rspice_core::execution::AnalysisInstanceId>,
    /// The upstream periodic instance the canonical plan bound each dependent
    /// analysis to, in planned order.
    ///
    /// A `.PAC`, `.PNOISE` or `.ENVELOPE` card linearizes around the periodic
    /// operating point of a specific `.PSS`/`.HB` instance. The plan decides
    /// which one; reading that binding here is what keeps a deck with two
    /// carriers attaching each dependent card to the same carrier the browser
    /// runner and the engine adapter attach it to.
    planned_upstreams: Vec<(AnalysisInstanceId, AnalysisInstanceId)>,
    /// Every planned `.FOUR` operand and `.FFT` card, named by the canonical
    /// plan and bound to the transient it post-processes.
    planned_post_processes: Vec<PlannedPostProcess>,
    /// Canonical `.FFT` identities in authored order, one per authored
    /// transient FFT request, projected from `planned_post_processes`.
    planned_fft_ids: Vec<String>,
    pub(super) planned_namespace_error: std::cell::RefCell<Option<String>>,
    /// The canonical coordinate this concrete deck run belongs to, retained so
    /// a typed result document can name it. Scalar decks have none.
    pub(super) run_coordinate: Option<RunCoordinate>,
    /// Structural fingerprint of the elaborated circuit. An axis coordinate
    /// arrives with the one its materialization computed; a scalar deck
    /// computes it on demand, and only when a format that carries it is
    /// requested.
    pub(super) topology: std::cell::RefCell<Option<rspice_core::execution::TopologyFingerprint>>,
    /// Typed results this run published, in publication order.
    pub(super) published: std::cell::RefCell<Vec<PublishedResult>>,
    pub(super) verbose: bool,
    pub(super) quiet: bool,
    /// .MEAS results collected while analyses run, for CI/CD reporting
    /// (`--report-file` / `--meas-file`) and the process exit status.
    pub(super) checks: std::cell::RefCell<crate::checks::RunChecks>,
    pub(super) measurements: std::cell::RefCell<Vec<MeasurementReport>>,
    measurement_budget: crate::report::ReportValueBudget,
    /// A check's occurrence is local to its name. Adding an unrelated
    /// scalar must not renumber the FFT or continuous checks that follow.
    measurement_occurrences: std::cell::RefCell<std::collections::HashMap<String, usize>>,
    /// Analysis tags (upper-case) whose .MEAS statements were evaluated,
    /// so leftover measurements can fail loudly instead of being skipped.
    pub(super) evaluated_meas: std::cell::RefCell<std::collections::HashSet<String>>,
    /// Result files this run successfully published, for the `--summary`
    /// manifest.
    pub(super) outputs: std::cell::RefCell<Vec<std::path::PathBuf>>,
    /// Completed authored transients a planned `.FOUR` card post-processes,
    /// in authored order. `.FOUR` cards run after every physical analysis —
    /// ngspice accepts a `.FOUR` card above the `.TRAN` it belongs to — so a
    /// deck with several transients must still be able to reach the one the
    /// plan bound each card to, not merely the one that ran last. A transient
    /// no planned card names is not retained at all.
    retained_transients: std::cell::RefCell<Vec<RetainedTransient>>,
    /// Periodic large-signal operating points this run has solved.
    ///
    /// `.PAC`, `.PNOISE` and `.ENVELOPE` linearize around an upstream `.PSS`
    /// or `.HB`. Core exposes that operating point alongside the upstream
    /// analysis's own result, so the deck route retains it instead of solving
    /// the large-signal problem a second time for every dependent card.
    periodic: std::cell::RefCell<PeriodicOperatingPoints>,
    /// The deck's Xyce `.SENS` study, read by its `.DC` card from the sweep
    /// that card ran, as Xyce reads it: the `.SENS` card takes it instead of
    /// sweeping the deck a second time.
    xyce_dc_sensitivity: std::cell::RefCell<Option<XyceDcSensitivity>>,
    /// Zero-based ordinal assigned to authored transient cards as they enter
    /// the physical-analysis dispatcher.
    next_transient_ordinal: std::cell::Cell<u32>,
    /// Zero-based ordinal assigned to source-authored Fourier cards.
    next_fourier_ordinal: std::cell::Cell<u32>,
    /// The transient state the result being published linearized around,
    /// while a card that names one (`ACTIMES=`/`CHECKPOINT=`) publishes it.
    transient_state: std::cell::RefCell<Option<super::frequency::StatePublication>>,
    /// The states the deck's first `.TRAN` run captured for the `ACTIMES=`
    /// cards that share it, by the time each card names, so those cards
    /// linearize around them instead of running the transient again.
    shared_transient_states: std::cell::RefCell<Vec<(f64, rspice_core::engine::TransientState)>>,
}

/// The canonical identity of one planned `.FOUR` operand and the authored
/// output spelling that operand names.
type PlannedFourierOperand<'plan> = (AnalysisInstanceId, &'plan str);

/// Periodic large-signal operating points one concrete deck run retained.
///
/// The harmonic-balance configuration is retained beside its operating point
/// because `.ENVELOPE` continues the exact carrier its upstream `.HB` solved,
/// and re-deriving that configuration from the card would let a deck-level
/// `.OPTIONS HBINT` change turn one carrier into two.
#[derive(Default)]
pub(super) struct PeriodicOperatingPoints {
    qpss: Vec<(AnalysisInstanceId, rspice_core::engine::QpssOperatingPoint)>,
    pss: Vec<(AnalysisInstanceId, rspice_core::engine::PssOperatingPoint)>,
    hb: Vec<(
        AnalysisInstanceId,
        rspice_core::engine::HbOperatingPoint,
        rspice_core::analysis::HbConfig,
    )>,
}

impl PeriodicOperatingPoints {
    pub(super) fn qpss(
        &self,
        id: AnalysisInstanceId,
    ) -> Option<&rspice_core::engine::QpssOperatingPoint> {
        self.qpss
            .iter()
            .find(|(candidate, _)| *candidate == id)
            .map(|(_, point)| point)
    }
    /// The retained shooting-`.PSS` state of one instance.
    pub(super) fn pss(
        &self,
        id: AnalysisInstanceId,
    ) -> Option<&rspice_core::engine::PssOperatingPoint> {
        self.pss
            .iter()
            .find(|(candidate, _)| *candidate == id)
            .map(|(_, point)| point)
    }

    /// The retained harmonic-balance state of one instance, with the exact
    /// configuration that produced it.
    pub(super) fn hb(
        &self,
        id: AnalysisInstanceId,
    ) -> Option<(
        &rspice_core::engine::HbOperatingPoint,
        &rspice_core::analysis::HbConfig,
    )> {
        self.hb
            .iter()
            .find(|(candidate, _, _)| *candidate == id)
            .map(|(_, point, config)| (point, config))
    }
}

pub(super) struct RetainedTransient {
    pub(super) analysis_id: String,
    /// The same identity, typed, so a post-process document can name its
    /// parent.
    pub(super) analysis: rspice_core::execution::AnalysisInstanceId,
    pub(super) result: rspice_core::engine::TransientResult,
    /// Typed post-process products the core evaluated on the exact accepted
    /// trajectory. Present only for a compressed run, whose retained waveform
    /// is decimated and therefore cannot reproduce them.
    pub(super) post_results: Option<rspice_core::engine::TransientPostResults>,
    /// What each `.FOUR` card reads of the run besides the rows around its
    /// window, when `result` holds only those rows.
    pub(super) fourier: Option<super::stored_transient::FourierRecords>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArtifactCoordinate {
    pub(super) id: String,
    pub(super) ordinal: usize,
    pub(super) tag: String,
    pub(super) assignment: String,
}

impl ArtifactCoordinate {
    pub(super) fn from_run_coordinate(coordinate: &RunCoordinate) -> Self {
        Self {
            id: coordinate.stable_id().to_string(),
            ordinal: coordinate.ordinal().saturating_add(1),
            tag: coordinate.stable_tag(),
            assignment: canonical_coordinate_description(coordinate),
        }
    }
}

impl<'a> RunContext<'a> {
    /// The limits a transient's outputs are read under. Its rows are in its results store, so
    /// only the disk bounds how many it keeps: the result-value cap is not among them.
    pub(super) fn transient_limits(&self) -> rspice_core::ResourceLimits {
        let mut limits = self.engine.config().resource_limits;
        limits.max_result_values = usize::MAX;
        limits
    }

    pub(super) fn qualify_control_outputs(&mut self) {
        // The next command may launch another analysis; every script result
        // therefore receives its stable identity even before that is known.
        self.multi_analysis = true;
        self.control_outputs = true;
        if !self.planned_transient_ids.is_empty() {
            self.next_transient_ordinal.set(1);
        }
    }

    /// Evaluate Fourier cards against the exact accepted post-products before
    /// handing the same trajectory back to the script's dataset store.
    pub(super) fn finish_control_transient(
        &self,
        outcome: basic::TransientOutcome,
    ) -> Result<rspice_core::engine::TransientResult, CliError> {
        let analysis = self.current_transient_instance()?;
        if !self.plans_fourier_for(analysis) {
            return Ok(outcome.result);
        }
        self.retained_transients
            .borrow_mut()
            .push(RetainedTransient {
                analysis,
                analysis_id: analysis.tag(),
                result: outcome.result,
                post_results: outcome.post_results,
                fourier: outcome.fourier,
            });
        for (index, card) in self
            .netlist
            .analyses
            .iter()
            .filter(|card| matches!(card, AnalysisCommand::Four { .. }))
            .enumerate()
        {
            fourier_document::run_fourier(self, index, card)?;
        }
        self.retained_transients
            .borrow_mut()
            .pop()
            .map(|retained| retained.result)
            .ok_or_else(|| CliError::InternalError {
                message: "control transient lost its retained trajectory".into(),
            })
    }

    pub(super) fn restart_logical_name(&self, name: &str) -> Result<String, CliError> {
        let namespace = self.checkpoint_namespace();
        let analysis = if namespace.restart_qualifies_analysis() {
            self.current_transient_analysis_id()?
        } else {
            String::new()
        };
        Ok(namespace.restart_name(name, &analysis))
    }

    pub(super) fn new(
        engine: &'a Engine,
        netlist: &'a Netlist,
        args: &'a RunArgs,
        config: &Config,
        verbose: bool,
        quiet: bool,
        run_label: Option<&str>,
        identity: RunIdentity<'_>,
    ) -> Result<Self, CliError> {
        let RunIdentity {
            coordinate,
            topology,
            name_topology: _,
            analyses: planned,
        } = identity;
        let format = match args.format {
            Some(format) => format,
            None => parse_format_name(&config.output.format)?,
        };
        let mut output = resolve_output_path(args.output.clone(), config)?;
        // Multi-run decks tag each run's output so later runs cannot
        // silently overwrite earlier ones: `out.csv` -> `out.hot.csv`.
        if let Some(label) = run_label {
            let tag = sanitize_run_tag(label);
            if let Some(path) = output.as_mut() {
                *path = tag_output_path(path, &tag);
            }
        }

        Ok(Self {
            engine,
            prepared_op: None,
            netlist,
            args,
            format,
            output,
            show_progress: args.progress || config.output.show_progress,
            compress: args.compress || config.simulation.compress_waveforms,
            compress_tol: args
                .compress_tol
                .unwrap_or(config.simulation.compression_tolerance),
            // `.FFT` is retained outside `Netlist::analyses`, but publishing
            // its typed result adds an independent artifact beside the
            // parent transient and therefore also requires tagged paths.
            multi_analysis: coordinate.is_some()
                || netlist.analyses.len() > 1
                || !netlist.fft_analyses.is_empty(),
            control_outputs: false,
            run_label: run_label.map(str::to_owned),
            coordinate: coordinate.map(ArtifactCoordinate::from_run_coordinate),
            output_tag_multiplicities: analysis_output_tag_multiplicities(netlist),
            planned_output_ids: std::cell::RefCell::new(planned.output_ids),
            planned_transient_ids: planned.transient_ids,
            planned_upstreams: planned.upstreams,
            planned_fft_ids: planned_fft_ids(&planned.post_processes, netlist)?,
            planned_post_processes: planned.post_processes,
            planned_namespace_error: std::cell::RefCell::new(None),
            run_coordinate: coordinate.cloned(),
            topology: std::cell::RefCell::new(topology),
            published: std::cell::RefCell::new(Vec::new()),
            verbose,
            quiet,
            checks: std::cell::RefCell::new(crate::checks::RunChecks::default()),
            measurements: std::cell::RefCell::new(Vec::new()),
            measurement_occurrences: Default::default(),
            measurement_budget: crate::report::ReportValueBudget::for_report(
                engine.config().resource_limits.max_result_values,
            )?,
            evaluated_meas: std::cell::RefCell::new(std::collections::HashSet::new()),
            outputs: std::cell::RefCell::new(Vec::new()),
            retained_transients: std::cell::RefCell::new(Vec::new()),
            periodic: std::cell::RefCell::default(),
            xyce_dc_sensitivity: std::cell::RefCell::default(),
            next_transient_ordinal: std::cell::Cell::new(0),
            next_fourier_ordinal: std::cell::Cell::new(0),
            transient_state: std::cell::RefCell::new(None),
            shared_transient_states: std::cell::RefCell::new(Vec::new()),
        })
    }

    /// Observe the planner's identities without consuming publication queues.
    /// A run without an output file still owes each analysis its own verdict.
    pub(super) fn plan_checks(&self, cards: &[&AnalysisCommand]) {
        let mut checks = self.checks.borrow_mut();
        checks.coordinate = self.coordinate.as_ref().map(|c| c.id.clone());
        let planned = self.planned_output_ids.borrow();
        let mut ordinals = std::collections::HashMap::<_, usize>::new();
        for card in cards {
            let tag = analysis_output_tag(card).unwrap_or("four");
            let ordinal = ordinals.entry(tag).or_default();
            let id = planned
                .get(tag)
                .and_then(|ids| ids.get(*ordinal))
                .map_or_else(|| format!("{tag}-{:03}", *ordinal + 1), |id| id.tag());
            checks.plan(id, tag);
            *ordinal += 1;
        }
        if cards.is_empty() {
            checks.plan("op-001".into(), "op");
        }
    }

    pub(super) fn finish_checks(&self, failure: Option<String>) {
        self.checks
            .borrow_mut()
            .finish(self.netlist, &self.measurements.borrow(), failure);
    }

    pub(super) fn waive_nonfinite(&self) -> bool {
        if self.args.allow_nonfinite {
            self.checks.borrow_mut().waive_nonfinite();
        }
        self.args.allow_nonfinite
    }

    /// Record evaluated .MEAS results: print them, as every SPICE batch run
    /// reports them, and keep them for report files and the exit status.
    pub(super) fn record_measurements(
        &self,
        analysis: &str,
        results: Vec<rspice_core::MeasureResult>,
    ) -> Result<(), CliError> {
        if results.is_empty() {
            return Ok(());
        }
        super::xyce_files::record_measures(self, &results);
        self.evaluated_meas
            .borrow_mut()
            .insert(analysis.to_ascii_uppercase());

        if !self.quiet {
            crate::console::line(format_args!(
                "  Measurement Results ({}, {}):",
                analysis,
                results.len()
            ))?;
            for mr in &results {
                match (mr.value, mr.passed) {
                    (Some(value), true) => crate::console::line(format_args!(
                        "    {} = {}",
                        mr.name,
                        crate::report::format_spice_exponent(value)
                    ))?,
                    // Evaluated, but failed an authored verification contract.
                    (Some(value), false) => crate::console::line(format_args!(
                        "    {} = {} FAILED ({})",
                        mr.name,
                        crate::report::format_spice_exponent(value),
                        mr.error
                            .as_deref()
                            .unwrap_or("verification contract failed")
                    ))?,
                    (None, _) => crate::console::line(format_args!(
                        "    {} = FAILED ({})",
                        mr.name,
                        mr.error.as_deref().unwrap_or("not evaluated")
                    ))?,
                }
            }
        }

        let units = self
            .netlist
            .measurements
            .iter()
            .filter(|m| m.analysis.eq_ignore_ascii_case(analysis))
            .map(|m| (m.name.as_str(), super::shared::measurement_unit(m)))
            .collect::<std::collections::HashMap<_, _>>();
        for mr in results {
            self.record_measurement(MeasurementReport {
                source: None,
                unit: units.get(mr.name.as_str()).copied().flatten(),
                name: mr.name,
                value: mr.value,
                raw_value: mr.raw_value,
                expected: mr.expected,
                tolerance: mr.tolerance,
                failure_limit: mr.failure_limit,
                failure_limit_exceeded: mr.failure_limit_exceeded,
                passed: mr.passed,
                error: mr.error,
                record_index: None,
                event_axis: mr.event_axis,
                trigger_axis: None,
                target_axis: None,
                aggregate_policy: None,
            })?;
        }
        Ok(())
    }

    pub(super) fn record_measurement(&self, mut row: MeasurementReport) -> Result<(), CliError> {
        let mut counts = self.measurement_occurrences.borrow_mut();
        let occurrence = if let Some(count) = counts.get_mut(&row.name) {
            *count += 1;
            *count - 1
        } else {
            counts.insert(row.name.clone(), 1);
            0
        };
        row.source = Some(self.checks.borrow().source("measurement", occurrence));
        self.measurement_budget
            .admit_measurements(std::slice::from_ref(&row))?;
        self.measurements.borrow_mut().push(row);
        Ok(())
    }

    /// Record the `.ASSERT` reports one analysis published, for the text
    /// report, the JSON summary and the exit status.
    pub(super) fn record_assertions(&self, reports: Vec<rspice_core::analysis::AssertionReport>) {
        let mut checks = self.checks.borrow_mut();
        for report in reports {
            let source = checks.source("assertion", checks.assertions.len());
            checks.assertions.push(crate::checks::RunAssertion {
                run: self.run_label.clone(),
                report,
                source,
            });
        }
    }

    /// Convert .MEAS statements whose analysis never evaluated them into
    /// explicit failures, so automation cannot mistake a skipped check for
    /// a passing one.
    pub(super) fn record_unevaluated_measurements(&self) -> Result<(), CliError> {
        let mut analyses: Vec<String> = self
            .netlist
            .measurements
            .iter()
            .map(|m| m.analysis.to_ascii_uppercase())
            .collect();
        analyses.sort();
        analyses.dedup();
        analyses.retain(|analysis| !self.evaluated_meas.borrow().contains(analysis));

        for analysis in analyses {
            // A control script's deck skips the preflight, so a kind no
            // analysis evaluates can still reach this point.
            let results = match crate::commands::preflight::measuring_analysis(&analysis) {
                Some(run) => rspice_core::analysis::unevaluated_measurements(
                    self.netlist,
                    &analysis,
                    &format!("{run} analysis did not run"),
                ),
                None => {
                    let mut results = rspice_core::analysis::unevaluated_measurements(
                        self.netlist,
                        &analysis,
                        "",
                    );
                    for result in &mut results {
                        result.error = Some(crate::commands::preflight::unread_analysis(
                            &result.name,
                            &analysis,
                        ));
                    }
                    results
                }
            };
            self.record_measurements(&analysis, results)?;
        }
        Ok(())
    }

    /// Output path for one analysis.
    ///
    /// When the deck runs several analyses, each gets its own file so later
    /// analyses cannot silently overwrite earlier results:
    /// `out.csv` becomes `out.op-001.csv`, `out.tran-001.csv`, ...
    ///
    /// The namespace component is always the canonical
    /// `AnalysisInstanceId::tag()` the planner minted for the authored card.
    /// A tag the deck did not author belongs to a command-line analysis mode
    /// (`--monte-carlo`, `--sparam`, ...), which is single by construction and
    /// therefore publishes under the bare tag.
    ///
    /// Publication records the path for the `--summary` manifest only after
    /// the artifact has been written successfully.
    pub(super) fn output_path_for(&self, tag: &str) -> Option<std::path::PathBuf> {
        self.resolve_output(tag).map(|output| output.path)
    }

    /// Resolve one analysis artifact: where it goes and which canonical
    /// analysis instance it publishes under.
    ///
    /// A deck-authored card takes the identity the planner minted for it. A
    /// command-line analysis mode has no authored card, so its identity is
    /// minted the same canonical way: it is single by construction, and the
    /// first instance of its family.
    pub(super) fn resolve_output(&self, tag: &str) -> Option<ResolvedOutput> {
        let path = self.output.clone()?;
        // Every state of one card publishes under the card's identity, which
        // the card took once, in a dataset of its own.
        if let Some(state) = self.transient_state.borrow().as_ref() {
            return Some(ResolvedOutput {
                path: self.namespaced_artifact_path(path, &state.dataset()),
                analysis: Some(state.analysis),
            });
        }
        let (qualified_tag, analysis) = self.take_planned_identity(tag)?;
        let resolved = self.namespaced_artifact_path(path, &qualified_tag);
        Some(ResolvedOutput {
            path: resolved,
            analysis,
        })
    }

    /// The path the next [`RunContext::resolve_output`] under `tag` resolves to, without taking
    /// the identity it publishes under.
    pub(super) fn next_output_path(&self, tag: &str) -> Option<PathBuf> {
        let path = self.output.clone()?;
        if let Some(state) = self.transient_state.borrow().as_ref() {
            return Some(self.namespaced_artifact_path(path, &state.dataset()));
        }
        let planned = self
            .planned_output_ids
            .borrow()
            .get(tag)
            .and_then(|queue| queue.front().map(|id| id.tag()));
        let qualified_tag = planned.unwrap_or_else(|| tag.to_string());
        Some(self.namespaced_artifact_path(path, &qualified_tag))
    }

    /// The canonical identity the next artifact under `tag` publishes with,
    /// and the namespace component its path takes.
    ///
    /// `None` means the planned queue disagrees with the deck, which is
    /// recorded as a deferred namespace error rather than resolved here.
    fn take_planned_identity(&self, tag: &str) -> Option<(String, Option<AnalysisInstanceId>)> {
        let planned_id = self
            .planned_output_ids
            .borrow_mut()
            .get_mut(tag)
            .and_then(std::collections::VecDeque::pop_front);
        match planned_id {
            Some(id) => Some((id.tag(), Some(id))),
            None => {
                if self.output_tag_multiplicities.contains_key(tag) {
                    self.planned_namespace_error.replace(Some(format!(
                        "planned analysis namespace queue has no remaining '{tag}' identity"
                    )));
                    return None;
                }
                let minted = output_tag_analysis_kind(tag)
                    .map(command_line_analysis_identity)
                    .transpose()
                    .unwrap_or_else(|error| {
                        self.planned_namespace_error.replace(Some(format!(
                            "cannot mint a canonical '{tag}' identity: {error}"
                        )));
                        None
                    });
                Some((tag.to_string(), minted))
            }
        }
    }

    fn namespaced_artifact_path(&self, path: PathBuf, qualified_tag: &str) -> PathBuf {
        if !self.multi_analysis {
            return path;
        }
        tag_output_path(&path, qualified_tag)
    }

    /// The canonical identity of the periodic large-signal card entering the
    /// dispatcher, with its artifact destination when the run resolved one.
    ///
    /// `.PSS`, `.HB`, `.PAC`, `.PNOISE` and `.ENVELOPE` need their identity
    /// before they publish, and on a run that resolved no output path at all:
    /// a carrier is retained under its identity so the dependent cards the
    /// plan bound to it can find it, and a dependent card looks its carrier up
    /// by that same identity. Every other family resolves its identity
    /// together with its destination, because it needs the identity only to
    /// publish. The destination is recorded in the `--summary` manifest by the
    /// caller when it publishes, so a card that fails names no artifact.
    pub(super) fn resolve_periodic_analysis(
        &self,
        tag: &str,
    ) -> Result<PeriodicArtifact, CliError> {
        let namespace_error = || {
            self.planned_namespace_error
                .borrow_mut()
                .take()
                .map_or_else(
                    || CliError::InternalError {
                        message: format!("'{tag}' has no canonical analysis identity"),
                    },
                    |message| CliError::InternalError { message },
                )
        };
        let (qualified_tag, analysis) = self
            .take_planned_identity(tag)
            .ok_or_else(namespace_error)?;
        let analysis = analysis.ok_or_else(namespace_error)?;
        let path = self
            .output
            .clone()
            .map(|path| self.namespaced_artifact_path(path, &qualified_tag));
        Ok(PeriodicArtifact { analysis, path })
    }

    /// The upstream periodic carrier the canonical plan bound `analysis` to.
    pub(super) fn planned_upstream(
        &self,
        analysis: AnalysisInstanceId,
        card: &'static str,
    ) -> Result<AnalysisInstanceId, CliError> {
        self.planned_upstreams
            .iter()
            .find(|(dependent, _)| *dependent == analysis)
            .map(|(_, upstream)| *upstream)
            .ok_or_else(|| {
                CliError::simulation_error_in(
                    format!(
                        "{card} linearizes around an upstream periodic analysis and the canonical plan bound {analysis} to none"
                    ),
                    card,
                )
            })
    }

    /// Borrow the periodic operating points this run has retained.
    pub(super) fn periodic(&self) -> std::cell::Ref<'_, PeriodicOperatingPoints> {
        self.periodic.borrow()
    }

    /// Keep the Xyce `.SENS` study the `.DC` card read from its sweep.
    pub(super) fn retain_xyce_dc_sensitivity(&self, study: XyceDcSensitivity) {
        *self.xyce_dc_sensitivity.borrow_mut() = Some(study);
    }

    /// The Xyce `.SENS` study the `.DC` card read, once.
    pub(super) fn take_xyce_dc_sensitivity(&self) -> Option<XyceDcSensitivity> {
        self.xyce_dc_sensitivity.borrow_mut().take()
    }

    pub(super) fn retain_qpss(
        &self,
        analysis: AnalysisInstanceId,
        point: rspice_core::engine::QpssOperatingPoint,
    ) {
        self.periodic.borrow_mut().qpss.push((analysis, point));
    }

    /// Retain one converged shooting-`.PSS` operating point under its identity.
    pub(super) fn retain_pss(
        &self,
        analysis: AnalysisInstanceId,
        operating_point: rspice_core::engine::PssOperatingPoint,
    ) {
        self.periodic
            .borrow_mut()
            .pss
            .push((analysis, operating_point));
    }

    /// Retain one converged harmonic-balance operating point, with the exact
    /// configuration that produced it, under its identity.
    pub(super) fn retain_hb(
        &self,
        analysis: AnalysisInstanceId,
        operating_point: rspice_core::engine::HbOperatingPoint,
        config: rspice_core::analysis::HbConfig,
    ) {
        self.periodic
            .borrow_mut()
            .hb
            .push((analysis, operating_point, config));
    }

    /// The canonical coordinate this concrete deck run belongs to.
    pub(super) const fn run_coordinate(&self) -> Option<&RunCoordinate> {
        self.run_coordinate.as_ref()
    }

    /// Structural fingerprint of this run's elaborated circuit.
    ///
    /// A run that arrives without one computes it once, on the first request,
    /// so a run that publishes no typed artifact never pays for a circuit
    /// build it does not use.
    pub(super) fn topology_fingerprint(
        &self,
    ) -> Result<Option<rspice_core::execution::TopologyFingerprint>, CliError> {
        if let Some(fingerprint) = *self.topology.borrow() {
            return Ok(Some(fingerprint));
        }
        let fingerprint = rspice_core::execution::topology_fingerprint_with_abort(
            self.engine,
            self.netlist,
            &crate::abort::ProcessAbort,
        )
        .map_err(|source| {
            if matches!(source, rspice_core::SimulationError::Aborted) {
                cancellation_cli_error(self.args.timeout)
            } else {
                CliError::CoreSimulationError {
                    source,
                    analysis: Some("Result topology fingerprint".to_string()),
                }
            }
        })?;
        self.topology.replace(Some(fingerprint));
        Ok(Some(fingerprint))
    }

    /// Record one successfully written artifact without a typed result schema.
    pub(super) fn record_output(&self, path: std::path::PathBuf) {
        self.outputs.borrow_mut().push(path);
    }

    /// Record one typed result this run published.
    pub(super) fn record_published(&self, mut published: PublishedResult) {
        if let Some(state) = self.transient_state.borrow().as_ref() {
            published.analysis_id = state.dataset();
        }
        self.record_output(published.artifact.clone());
        self.published.borrow_mut().push(published);
    }

    /// The canonical identity a card that names a transient state publishes
    /// every state's result under, taken from the plan once for the card.
    pub(super) fn take_state_card_identity(
        &self,
        tag: &'static str,
    ) -> Result<AnalysisInstanceId, CliError> {
        self.take_planned_identity(tag)
            .and_then(|(_, analysis)| analysis)
            .ok_or_else(|| CliError::InternalError {
                message: self
                    .planned_namespace_error
                    .borrow_mut()
                    .take()
                    .unwrap_or_else(|| format!("'{tag}' resolved no canonical analysis identity")),
            })
    }

    /// Hold the states the deck's first `.TRAN` run captured at `times`
    /// for the `ACTIMES=` cards that share it, in place of any an earlier
    /// run held.
    pub(super) fn hold_shared_transient_states(
        &self,
        times: &[f64],
        states: Vec<rspice_core::engine::TransientState>,
    ) {
        *self.shared_transient_states.borrow_mut() = times.iter().copied().zip(states).collect();
    }

    /// The states the deck's first `.TRAN` run captured at each of a card's
    /// `times`, when it captured every one; the card runs its own transient
    /// otherwise. Its times are in increasing order, as its own run takes
    /// them.
    pub(super) fn shared_transient_states(
        &self,
        times: &[f64],
    ) -> Option<Vec<rspice_core::engine::TransientState>> {
        if times.is_empty() || times.windows(2).any(|pair| pair[0] >= pair[1]) {
            return None;
        }
        let held = self.shared_transient_states.borrow();
        times
            .iter()
            .map(|time| {
                held.iter()
                    .find(|(held_time, _)| held_time.to_bits() == time.to_bits())
                    .map(|(_, state)| state.clone())
            })
            .collect()
    }

    /// The `.TRAN` analysis a small-signal state belongs to: the deck's
    /// first, whose trajectory `ACTIMES=` runs and `CHECKPOINT=` resumes.
    pub(super) fn state_transient_identity(&self) -> Result<AnalysisInstanceId, CliError> {
        self.planned_transient_ids
            .first()
            .copied()
            .ok_or_else(|| CliError::InternalError {
                message: "a small-signal card at a transient state ran without a planned .TRAN \
                          identity"
                    .to_string(),
            })
    }

    /// The checkpoint file a `CHECKPOINT=` name reads, in the namespace a
    /// restart file of the deck's first transient is read from.
    pub(super) fn state_checkpoint_name(&self, name: &str) -> String {
        let transient = self
            .planned_transient_ids
            .first()
            .map(|id| id.tag())
            .unwrap_or_default();
        self.checkpoint_namespace().restart_name(name, &transient)
    }

    /// Publish what `publish` publishes as the result around `state`.
    pub(super) fn publish_at_state(
        &self,
        state: super::frequency::StatePublication,
        publish: impl FnOnce() -> Result<(), CliError>,
    ) -> Result<(), CliError> {
        self.transient_state.replace(Some(state));
        let published = publish();
        self.transient_state.replace(None);
        published
    }

    /// The transient state the result being published linearized around.
    pub(super) fn transient_state(&self) -> Option<super::frequency::StatePublication> {
        *self.transient_state.borrow()
    }

    /// A testbench may end its own run. The remaining identities were never
    /// published, so they must not count as a missing exporter at finalization.
    pub(super) fn release_unrun_namespaces(&self) {
        let checks = self.checks.borrow();
        let skipped = checks
            .analyses
            .iter()
            .rev()
            .take_while(|analysis| analysis.skipped());
        let mut planned = self.planned_output_ids.borrow_mut();
        for analysis in skipped {
            if let Some(ids) = planned.get_mut(analysis.kind.as_str())
                && ids.back().is_some_and(|id| id.tag() == analysis.id)
            {
                ids.pop_back();
            }
        }
    }

    pub(super) fn ensure_planned_namespaces_consumed(&self) -> Result<(), CliError> {
        if let Some(message) = self.planned_namespace_error.borrow_mut().take() {
            return Err(CliError::InternalError { message });
        }
        if self.output.is_none() {
            return Ok(());
        }
        let unconsumed = self
            .planned_output_ids
            .borrow()
            .iter()
            .filter_map(|(tag, ids)| (!ids.is_empty()).then_some((*tag, ids.len())))
            .collect::<Vec<_>>();
        if unconsumed.is_empty() {
            Ok(())
        } else {
            Err(CliError::InternalError {
                message: format!(
                    "planned analysis namespace queue retained unconsumed identities: {unconsumed:?}"
                ),
            })
        }
    }

    /// Resolve the checkpoint namespace of the transient currently entering
    /// the dispatcher. The dispatcher advances `next_transient_ordinal`
    /// before calling the transient executor, so its value is the one-based
    /// external ordinal used here.
    pub(super) fn transient_checkpoint_path(
        &self,
        path: Option<&std::path::Path>,
    ) -> Option<std::path::PathBuf> {
        let path = path?;
        let analysis_id = match self.current_transient_analysis_id() {
            Ok(analysis_id) => analysis_id,
            Err(CliError::InternalError { message }) => {
                self.planned_namespace_error.replace(Some(message));
                return None;
            }
            Err(_) => return None,
        };
        Some(self.checkpoint_namespace().cli_path(path, &analysis_id))
    }

    fn checkpoint_namespace(&self) -> super::restart::CheckpointNamespace<'_> {
        super::restart::CheckpointNamespace::new(
            self.run_label.as_deref(),
            self.args.selected_corner.as_deref(),
            self.coordinate.is_some(),
            self.planned_transient_ids.len() > 1,
            self.control_outputs,
        )
    }

    pub(super) fn current_transient_analysis_id(&self) -> Result<String, CliError> {
        self.current_transient_instance().map(|id| id.tag())
    }

    /// Canonical identity of the transient currently entering the dispatcher.
    fn current_transient_instance(
        &self,
    ) -> Result<rspice_core::execution::AnalysisInstanceId, CliError> {
        let ordinal = self.next_transient_ordinal.get();
        let index = ordinal
            .checked_sub(1)
            .ok_or_else(|| CliError::InternalError {
                message: "transient execution entered without an assigned analysis ordinal"
                    .to_string(),
            })?;
        self.planned_transient_ids
            .get(index as usize)
            .copied()
            .ok_or_else(|| CliError::InternalError {
                message: format!(
                    "planned transient namespace has no identity for ordinal {ordinal}"
                ),
            })
    }

    /// One FFT artifact contains every source-authored directive for one
    /// parent transient. Repeated transients compose the parent identity into
    /// the artifact tag so no result can overwrite another.
    pub(super) fn fft_output_path_for(
        &self,
        parent_analysis_id: &str,
    ) -> Option<std::path::PathBuf> {
        let tag = if self.control_outputs
            || self
                .output_tag_multiplicities
                .get("tran")
                .is_some_and(|count| *count > 1)
        {
            format!("{parent_analysis_id}.fft")
        } else {
            "fft".to_string()
        };
        self.output_path_for(&tag)
    }

    /// Every planned `.FOUR` operand of one authored card.
    fn planned_fourier_card(&self, card_index: usize) -> impl Iterator<Item = &PlannedPostProcess> {
        self.planned_post_processes.iter().filter(move |post| {
            matches!(
                post.source(),
                PostProcessSource::FourierOperand { card_index: card, .. } if *card == card_index
            )
        })
    }

    /// The indices, among the deck's `.FOUR` cards, of those the plan binds to the transient
    /// running now, in source order.
    pub(super) fn fourier_cards_for_current_transient(&self) -> Result<Vec<usize>, CliError> {
        let transient = self.current_transient_instance()?;
        let mut cards = self
            .planned_post_processes
            .iter()
            .filter(|post| post.parent() == transient)
            .filter_map(|post| match post.source() {
                PostProcessSource::FourierOperand { card_index, .. } => Some(*card_index),
                _ => None,
            })
            .collect::<Vec<_>>();
        cards.sort_unstable();
        cards.dedup();
        Ok(cards)
    }

    /// Whether any planned `.FOUR` operand post-processes this transient.
    fn plans_fourier_for(&self, transient: AnalysisInstanceId) -> bool {
        self.planned_post_processes.iter().any(|post| {
            matches!(post.source(), PostProcessSource::FourierOperand { .. })
                && post.parent() == transient
        })
    }

    /// The transient one authored `.FOUR` card post-processes, and the planned
    /// identity and authored spelling of each of its operands.
    ///
    /// The core evaluates one Fourier spectrum per resolved operand and the
    /// shared result document names one spectrum, so an operand — not a card —
    /// is the analysis instance. The plan already assigned those identities
    /// and already bound the card to its transient, so the CLI reads both off
    /// it instead of counting operands and assuming the transient that ran
    /// last is the one the card meant.
    pub(super) fn planned_fourier_operands(
        &self,
        card_index: usize,
    ) -> Result<(AnalysisInstanceId, Vec<PlannedFourierOperand<'_>>), CliError> {
        let parent = self
            .planned_fourier_card(card_index)
            .next()
            .map(PlannedPostProcess::parent)
            .ok_or_else(|| CliError::InternalError {
                message: format!(
                    "the canonical plan names no operand for .FOUR card {}",
                    card_index.saturating_add(1)
                ),
            })?;
        let operands = self
            .planned_fourier_card(card_index)
            .map(|post| match post.source() {
                PostProcessSource::FourierOperand { output, .. } => {
                    Ok((post.id(), output.as_str()))
                }
                _ => Err(CliError::InternalError {
                    message: format!("{} is not a planned .FOUR operand", post.id()),
                }),
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok((parent, operands))
    }

    /// The completed transient result one `.FOUR` card post-processes.
    pub(super) fn retained_transient(
        &self,
        parent: AnalysisInstanceId,
    ) -> Result<std::cell::Ref<'_, RetainedTransient>, CliError> {
        std::cell::Ref::filter_map(self.retained_transients.borrow(), |retained| {
            retained
                .iter()
                .find(|candidate| candidate.analysis == parent)
        })
        .map_err(|_| {
            CliError::simulation_error_in(
                format!(
                    ".FOUR requires a completed authored .TRAN to post-process; the plan binds this card to {parent}, which this run did not complete"
                ),
                "Fourier",
            )
        })
    }

    /// Canonical identities of the deck's authored `.FFT` requests, in source
    /// order. One transient publishes a spectrum for each of them.
    pub(super) fn fft_analysis_ids(&self) -> &[String] {
        &self.planned_fft_ids
    }

    /// The same identities as typed instances, for a document that names its
    /// attached spectra as children.
    pub(super) fn fft_analysis_instances(&self) -> Vec<AnalysisInstanceId> {
        planned_fft_instances(&self.planned_post_processes).collect()
    }

    pub(super) fn run_analysis(&self, analysis: &AnalysisCommand) -> Result<(), CliError> {
        // A small-signal card that names a transient state runs around it,
        // once per state, instead of at the operating point.
        if let Some(index) = self
            .netlist
            .analyses
            .iter()
            .position(|card| std::ptr::eq(card, analysis))
            && let Some(state) = self.netlist.small_signal_state(index)
        {
            return frequency::run_at_transient_state(self, index, analysis, state);
        }
        match analysis {
            AnalysisCommand::Op => basic::run_dc_op(self)?,
            AnalysisCommand::Dc {
                source,
                start,
                stop,
                step,
                sweep2,
                further_sweeps,
                mode,
                restart,
            } => basic::run_dc_sweep(
                self,
                analysis,
                source,
                &rspice_core::netlist::DcSweepSpec {
                    start: *start,
                    stop: *stop,
                    step: *step,
                    mode: mode.clone(),
                    restart: *restart,
                },
                &rspice_core::netlist::DcSecondSweep::nested(sweep2.as_ref(), further_sweeps),
            )?,
            AnalysisCommand::Tran {
                step,
                stop,
                start,
                max_step,
                uic,
            } => {
                let ordinal = self.next_transient_ordinal.get();
                let next = ordinal
                    .checked_add(1)
                    .ok_or_else(|| CliError::InternalError {
                        message: "authored transient ordinal overflowed u32".to_string(),
                    })?;
                self.next_transient_ordinal.set(next);
                let state_times = frequency::shared_state_times(self, analysis);
                // A transient a `.FOUR` card reads keeps the rows around
                // the card's window; every other one streams from its store.
                let store = if self.plans_fourier_for(self.current_transient_instance()?) {
                    basic::TransientStore::Fourier
                } else {
                    basic::TransientStore::Streamed
                };
                let outcome = basic::run_transient(
                    self,
                    *stop,
                    *step,
                    start.unwrap_or(0.0),
                    *max_step,
                    *uic,
                    &state_times,
                    store,
                )?;
                let analysis = self.current_transient_instance()?;
                // Only a transient a planned `.FOUR` card names is kept:
                // holding every transient's waveform for a deck that
                // post-processes none of them would be an unbounded cost for
                // nothing.
                if self.plans_fourier_for(analysis) {
                    self.retained_transients
                        .borrow_mut()
                        .push(RetainedTransient {
                            analysis_id: analysis.tag(),
                            analysis,
                            result: outcome.result,
                            post_results: outcome.post_results,
                            fourier: outcome.fourier,
                        });
                }
            }
            AnalysisCommand::Ac {
                variation,
                points,
                start_freq,
                stop_freq,
            } => frequency::run_ac(self, *variation, *points, *start_freq, *stop_freq)?,
            AnalysisCommand::AcData { table_name } => frequency::run_ac_data(self, table_name)?,
            AnalysisCommand::Hb(card) => advanced::run_hb_from_command(self, card)?,
            AnalysisCommand::Qpss(card) => quasi_periodic::run_qpss(self, card)?,
            AnalysisCommand::Qpac(card) => quasi_periodic::run_qpac(self, card)?,
            AnalysisCommand::Qpxf(card) => quasi_periodic::run_qpxf(self, card)?,
            AnalysisCommand::Qpnoise(card) => quasi_periodic::run_qpnoise(self, card)?,
            AnalysisCommand::Qpsp(card) => quasi_periodic::run_qpsp(self, card)?,
            AnalysisCommand::Psp(card) => periodic::run_psp_card(self, card)?,
            AnalysisCommand::Sp { .. } => advanced::run_sparam_from_command(self, analysis)?,
            AnalysisCommand::Stb { .. } => frequency::run_stb(self, analysis)?,
            AnalysisCommand::Disto {
                variation,
                points,
                start_freq,
                stop_freq,
                f2_over_f1,
            } => frequency::run_disto(
                self,
                *variation,
                *points,
                *start_freq,
                *stop_freq,
                *f2_over_f1,
            )?,
            AnalysisCommand::Noise {
                output_node,
                reference_node,
                input_source,
                variation,
                points,
                start_freq,
                stop_freq,
            } => frequency::run_noise(
                self,
                output_node,
                reference_node.as_deref(),
                input_source,
                *variation,
                *points,
                *start_freq,
                *stop_freq,
            )?,
            AnalysisCommand::NoiseData {
                output_node,
                reference_node,
                input_source,
                table_name,
            } => frequency::run_noise_data(
                self,
                output_node,
                reference_node.as_deref(),
                input_source,
                table_name,
            )?,
            AnalysisCommand::Sensitivity { .. }
                if frequency::is_xyce_sensitivity(self, analysis) =>
            {
                frequency::run_xyce_sensitivity(self, analysis)?
            }
            AnalysisCommand::Sensitivity { .. } => {
                frequency::run_sensitivity_from_command(self, analysis)?
            }
            AnalysisCommand::Tf {
                output_node,
                reference_node,
                output_is_current,
                sweep: Some(sweep),
                ..
            } => frequency::run_swept_tf_from_command(
                self,
                output_node,
                reference_node.as_deref(),
                *output_is_current,
                sweep,
            )?,
            AnalysisCommand::Tf {
                output_node,
                reference_node,
                output_is_current,
                input_source,
                sweep: None,
            } => frequency::run_tf_from_command(
                self,
                output_node,
                reference_node.as_deref(),
                *output_is_current,
                input_source,
            )?,
            AnalysisCommand::PoleZero {
                input_pos,
                input_neg,
                output_pos,
                output_neg,
                transfer_type,
                analysis_type,
            } => frequency::run_pz_from_command(
                self,
                input_pos,
                input_neg,
                output_pos,
                output_neg,
                *transfer_type,
                *analysis_type,
            )?,
            // `.STEP` and `.TEMP` are run axes. `DeckPlan` turns both into
            // Cartesian coordinates and `MaterializedCoordinate` strips them from the
            // coordinate-local netlist, so neither can reach a dispatcher that
            // executes one concrete deck.
            AnalysisCommand::Step(_) | AnalysisCommand::Temp { .. } => {
                return Err(CliError::InternalError {
                    message: format!(
                        "{} reached the physical-analysis dispatcher; Cartesian planning was bypassed",
                        if matches!(analysis, AnalysisCommand::Step(_)) {
                            ".STEP"
                        } else {
                            ".TEMP"
                        }
                    ),
                });
            }
            AnalysisCommand::Four { .. } => {
                let ordinal = self.next_fourier_ordinal.get();
                let next = ordinal
                    .checked_add(1)
                    .ok_or_else(|| CliError::InternalError {
                        message: "authored Fourier ordinal overflowed u32".to_string(),
                    })?;
                self.next_fourier_ordinal.set(next);
                fourier_document::run_fourier(self, ordinal as usize, analysis)?;
            }
            AnalysisCommand::MonteCarlo(mc_cmd) => {
                advanced::run_monte_carlo_from_command(self, mc_cmd)?
            }
            AnalysisCommand::Pss(card) => periodic::run_pss_card(self, card)?,
            AnalysisCommand::Pac(card) => periodic::run_pac_card(self, card)?,
            AnalysisCommand::Pxf(card) => periodic::run_pxf_card(self, card)?,
            AnalysisCommand::Hbxf(card) => periodic::run_hbxf_card(self, card)?,
            AnalysisCommand::Pstb(card) => periodic::run_pstb_card(self, card)?,
            AnalysisCommand::Pnoise(card) => periodic::run_pnoise_card(self, card)?,
            AnalysisCommand::Envelope(card) => periodic::run_envelope_card(self, card)?,
            AnalysisCommand::DcMatch(card) => advanced::run_dc_match_from_command(self, card)?,
            AnalysisCommand::AcMatch(card) => advanced::run_ac_match_from_command(self, card)?,
        }
        super::bias_files::record_after(self, analysis)?;

        Ok(())
    }
}

/// The canonical plan identity of every authored analysis one concrete deck
/// run publishes under.
///
/// Both sources resolve to the same thing — the `AnalysisInstanceId` the
/// canonical planner minted for each authored card, in source order. A scalar
/// deck reads them straight off its `DeckPlan`; an axis coordinate reads them
/// off that coordinate's `MaterializedAnalysis` list, which additionally binds
/// each identity to the coordinate. The CLI never formats an analysis
/// namespace of its own, so a repeated `.AC` pair is `ac-001`/`ac-002` for
/// exactly one reason everywhere.
#[derive(Debug, Default)]
pub(super) struct PlannedAnalysisIdentities {
    /// Output tag to the queue of canonical analysis identities, consumed in
    /// authored order by the per-analysis exporters.
    output_ids: std::collections::HashMap<
        &'static str,
        std::collections::VecDeque<rspice_core::execution::AnalysisInstanceId>,
    >,
    /// Transient identities in authored order, indexed by zero-based
    /// transient ordinal for checkpoint and post-processing namespaces.
    transient_ids: Vec<rspice_core::execution::AnalysisInstanceId>,
    /// Every planned analysis the plan bound to an upstream periodic carrier,
    /// as `(dependent, carrier)`.
    upstreams: Vec<(AnalysisInstanceId, AnalysisInstanceId)>,
    /// Every planned `.FOUR` operand and `.FFT` card, each already named and
    /// bound to the transient it post-processes.
    ///
    /// These are not analyses the CLI dispatches; they are the identities the
    /// transient's post-processing artifacts publish under. Taking them from
    /// the plan is what keeps `four-002` meaning the same operand here, in the
    /// browser runner, and in the engine adapter.
    pub(super) post_processes: Vec<PlannedPostProcess>,
}

impl PlannedAnalysisIdentities {
    pub(super) fn from_pairs<'a>(
        pairs: impl IntoIterator<
            Item = (
                &'a AnalysisCommand,
                rspice_core::execution::AnalysisInstanceId,
            ),
        >,
        post_processes: &[PlannedPostProcess],
    ) -> Self {
        let mut identities = Self {
            post_processes: post_processes.to_vec(),
            ..Self::default()
        };
        for (analysis, id) in pairs {
            let Some(tag) = analysis_output_tag(analysis) else {
                continue;
            };
            if tag == "tran" {
                identities.transient_ids.push(id);
            }
            identities.output_ids.entry(tag).or_default().push_back(id);
        }
        identities
    }

    /// The carrier binding of every planned analysis that has one.
    fn planned_upstreams<'plan>(
        planned: impl IntoIterator<Item = &'plan rspice_core::execution::PlannedAnalysis>,
    ) -> Vec<(AnalysisInstanceId, AnalysisInstanceId)> {
        planned
            .into_iter()
            .filter_map(|analysis| {
                analysis
                    .request()
                    .upstream()
                    .map(|upstream| (analysis.id(), upstream))
            })
            .collect()
    }

    /// Identities for a deck with no run axis, read off its canonical plan.
    ///
    /// Run axes and `.FOUR` pair with `None` in the plan: an axis owns no
    /// analysis namespace, and a Fourier card publishes under its own
    /// post-process identity instead.
    pub(super) fn from_plan(plan: &DeckPlan, netlist: &Netlist) -> Self {
        Self {
            upstreams: Self::planned_upstreams(plan.analyses()),
            ..Self::from_pairs(
                plan.authored_analyses(netlist)
                    .filter_map(|(analysis, id)| id.map(|id| (analysis, id))),
                plan.post_process_analyses(),
            )
        }
    }

    /// Identities for one materialized axis coordinate.
    ///
    /// The coordinate binding is checked here rather than trusted: an output
    /// or checkpoint namespace that disagrees with the coordinate it claims to
    /// belong to would let one coordinate overwrite another's artifact.
    pub(super) fn from_materialized(
        plan: &DeckPlan,
        coordinate: &RunCoordinate,
        analyses: &[MaterializedAnalysis],
    ) -> Result<Self, CliError> {
        for analysis in analyses {
            let output = analysis.output_namespace();
            let checkpoint = analysis.checkpoint_namespace();
            if output.coordinate_id() != coordinate.stable_id()
                || checkpoint.coordinate_id() != coordinate.stable_id()
                || output.analysis_id() != analysis.id()
                || checkpoint.analysis_id() != analysis.id()
            {
                return Err(CliError::InternalError {
                    message: format!(
                        "materialized output/checkpoint namespace disagrees with coordinate {} and analysis {}",
                        coordinate.stable_id(),
                        analysis.id()
                    ),
                });
            }
        }
        // Post-processes are planned per deck, not per coordinate: a `.FOUR`
        // operand keeps one identity across the whole sweep, and the
        // coordinate that separates two artifacts is already in their paths.
        Ok(Self {
            upstreams: Self::planned_upstreams(analyses.iter().map(MaterializedAnalysis::planned)),
            ..Self::from_pairs(
                analyses.iter().filter_map(|analysis| {
                    analysis.command().map(|command| (command, analysis.id()))
                }),
                plan.post_process_analyses(),
            )
        })
    }
}

/// One resolved artifact destination and the canonical analysis instance it
/// publishes under.
///
/// `analysis` is `None` only for the aggregated axis sweep table, which is a
/// cross-coordinate aggregation rather than one analysis result.
pub(super) struct ResolvedOutput {
    pub(super) path: PathBuf,
    pub(super) analysis: Option<rspice_core::execution::AnalysisInstanceId>,
}

impl ResolvedOutput {
    /// The canonical identity this artifact publishes under.
    pub(super) fn analysis(
        &self,
        tag: &str,
    ) -> Result<rspice_core::execution::AnalysisInstanceId, CliError> {
        self.analysis.ok_or_else(|| CliError::InternalError {
            message: format!("'{tag}' resolved an artifact with no canonical analysis identity"),
        })
    }
}

/// What one periodic-family card publishes under.
///
/// The destination is optional because a run without `-o` still executes the
/// card: a carrier must be solved and retained for the dependent cards bound
/// to it whether or not anything is written.
pub(super) struct PeriodicArtifact {
    pub(super) analysis: AnalysisInstanceId,
    pub(super) path: Option<PathBuf>,
}

/// What one concrete deck run publishes under: its canonical analysis
/// identities and, for an axis-expanded run, its coordinate.
pub(super) struct RunIdentity<'a> {
    /// Coordinate of an axis-expanded run. A scalar deck's single trivial
    /// coordinate deliberately does not namespace artifact paths, so this
    /// stays `None` there.
    pub(super) coordinate: Option<&'a RunCoordinate>,
    /// Structural fingerprint already computed for this run. Without one, the
    /// run names the circuit its own analyses build, on demand.
    pub(super) topology: Option<rspice_core::execution::TopologyFingerprint>,
    /// Whether the caller needs the run's fingerprint back even when no
    /// artifact of the run itself publishes it.
    pub(super) name_topology: bool,
    pub(super) analyses: PlannedAnalysisIdentities,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RequestedModeOutcome {
    NotRequested,
    RanNeedsMeasurementFinalization,
}

impl RequestedModeOutcome {
    pub(super) fn ran(self) -> bool {
        !matches!(self, Self::NotRequested)
    }
}

pub(super) fn run_requested_mode(ctx: &RunContext<'_>) -> Result<RequestedModeOutcome, CliError> {
    if let Some(num_runs) = ctx.args.monte_carlo {
        let spread = ctx.args.mc_spread.unwrap_or(0.01);
        if !spread.is_finite() || spread < 0.0 {
            return Err(CliError::InvalidArgument {
                message: format!("--mc-spread must be a finite non-negative value, got {spread}"),
                suggestion: Some(
                    "Use 0 for deterministic samples, or e.g. --mc-spread 0.05 for 5% variation"
                        .to_string(),
                ),
            });
        }
        let distribution = match ctx.args.mc_distribution.as_deref() {
            Some("uniform") => rspice_core::analysis::Distribution::Uniform { tolerance: spread },
            Some("worst-case") => {
                rspice_core::analysis::Distribution::WorstCase { tolerance: spread }
            }
            _ => rspice_core::analysis::Distribution::Gaussian { sigma: spread },
        };
        let parameter_filter = if ctx.args.mc_params.is_empty() {
            None
        } else {
            Some(ctx.args.mc_params.as_slice())
        };
        advanced::run_monte_carlo(
            ctx,
            num_runs,
            0,
            ctx.args.seed.unwrap_or(1),
            distribution,
            parameter_filter,
            None,
        )?;
        return Ok(RequestedModeOutcome::RanNeedsMeasurementFinalization);
    }

    if let Some(freq) = ctx.args.pss_freq {
        advanced::run_pss(ctx, freq, ctx.args.pss_harmonics, ctx.args.pss_tstab)?;
        return Ok(RequestedModeOutcome::RanNeedsMeasurementFinalization);
    }

    if let Some(freq) = ctx.args.hb_freq {
        advanced::run_hb(ctx, freq, ctx.args.hb_harmonics)?;
        return Ok(RequestedModeOutcome::RanNeedsMeasurementFinalization);
    }

    if let (Some(input), Some(output)) =
        (ctx.args.pz_input.as_deref(), ctx.args.pz_output.as_deref())
    {
        let (input, output) = resolve_node_pair(ctx, input, output, "--pz-input/--pz-output")?;
        let input_is_current = matches!(ctx.args.pz_transfer, Some(PzTransferMode::Current));
        frequency::run_pz(ctx, input, output, input_is_current)?;
        return Ok(RequestedModeOutcome::RanNeedsMeasurementFinalization);
    }

    if let (Some(output_node), Some(param)) = (
        ctx.args.sens_output.as_deref(),
        ctx.args.sens_param.as_deref(),
    ) {
        frequency::run_sensitivity(ctx, output_node, param, ctx.args.sens_value)?;
        return Ok(RequestedModeOutcome::RanNeedsMeasurementFinalization);
    }

    if let Some(ports) = ctx.args.sparam.as_deref() {
        advanced::run_sparam(ctx, ports, ctx.args.sparam_z0.unwrap_or(50.0))?;
        return Ok(RequestedModeOutcome::RanNeedsMeasurementFinalization);
    }

    Ok(RequestedModeOutcome::NotRequested)
}

fn resolve_node_pair(
    ctx: &RunContext<'_>,
    first: &str,
    second: &str,
    flag: &str,
) -> Result<(usize, usize), CliError> {
    let resolver = shared::NodeResolver::from_netlist(ctx.engine, ctx.netlist, ctx.args.timeout)?;
    let resolve = |node| {
        resolver
            .resolve_node(node)
            .ok_or_else(|| CliError::InvalidArgument {
                message: format!("unknown node '{node}' for {flag}"),
                suggestion: Some("pass a node name from the netlist".to_string()),
            })
    };
    Ok((resolve(first)?, resolve(second)?))
}
