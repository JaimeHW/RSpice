//! Per-strip expression traces: editing them and evaluating them.
//!
//! An expression is evaluated again only when its text or something it reads
//! changes: its own analysis's samples, those of a run it names, the family
//! members, lanes, cursors and markers it reads, or how the comparison that
//! pinned `@baseline` moved it. One evaluated off the frame keeps
//! drawing the curve it last landed until the job for the new version lands,
//! under the identity of the version it was evaluated at. An expression that
//! fails to resolve is reported on its own row rather than being dropped, so
//! the strip never silently loses a trace the engineer asked for.

use super::*;
use crate::state::ComplexExpressionPolicy;
use crate::workbench::app_state::session::calculator::written_out;
use crate::workbench::documents::result_document::{ExpressionJob, ResultsParts};
use rspice_results::calculator::datasets::PinnedBaseline;
use rspice_results::result_presentation::ResultIdentity;
use rspice_results_ui::waves::cache::apply_waveform_visibility;
use rspice_results_ui::waves::expression_editor::Action;
use rspice_results_ui::waves::family_ink::{places, signal_shade};
use rspice_results_ui::waves::lanes::EventLaneLayout;
pub(super) use rspice_results_ui::waves::stack::{expr_color, expr_palette_slot, expression_label};

/// The baseline `@baseline` reads over the active run.
pub(super) fn pinned(state: ResultsReads<'_>) -> Option<PinnedBaseline> {
    let run = state.model.simulation.active_run()?;
    super::super::document_edit::compare::pinned_baseline(state, run.dataset_id)
}

/// The inline expression editor row under a strip header (when open for
/// this strip): mono input, Enter/Add commits, Esc closes, and a bounded
/// validation message that moves below the controls on compact surfaces.
pub(super) fn expr_editor_row(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    analysis_key: AnalysisPresentationKey,
    analysis_index: usize,
) {
    let scope_note = state
        .results
        .session
        .sample_selection
        .as_ref()
        .and_then(|selection| {
            let run = state.model.simulation.active_run()?;
            let analysis = run.analyses.get(analysis_index)?;
            (selection.dataset_id == run.dataset_id && selection.analysis_sequence == analysis.id)
                .then(|| {
                    if selection.source_indices.is_empty() {
                        "Scope: no samples selected"
                    } else if selection.family_render_plan().is_some() {
                        "Scope: each selected curve, evaluated independently"
                    } else {
                        "Scope: selected samples"
                    }
                })
        });
    // The unit the text reads in, shown where the reader may declare one.
    let inferred = state
        .results
        .session
        .expr_editor
        .as_ref()
        .filter(|editor| editor.analysis == analysis_key && !editor.text.trim().is_empty())
        .and_then(|editor| {
            let run = state.model.simulation.active_run()?;
            let analysis = run.analyses.get(analysis_index)?;
            let x_unit = state
                .results
                .models
                .last_built()?
                .iter()
                .find(|model| model.analysis_key == analysis_key)
                .map(|model| model.x_unit.clone())?;
            Some(expression_unit(editor.text.trim(), analysis, &x_unit))
        });
    let session = &mut state.results.session;
    let Some(editor) = session
        .expr_editor
        .as_mut()
        .filter(|editor| editor.analysis == analysis_key)
    else {
        return;
    };

    let action = rspice_results_ui::waves::expression_editor::show(
        ui,
        editor,
        &mut session.expr_editor_unit,
        inferred,
        scope_note,
    );

    match action {
        Action::None => {}
        Action::Cancel => state.results.session.expr_editor = None,
        Action::Commit => {
            let text = state
                .results
                .session
                .expr_editor
                .as_ref()
                .map(|e| e.text.trim().to_owned())
                .unwrap_or_default();
            if text.is_empty() {
                state.results.session.expr_editor = None;
                return;
            }
            let analysis = state.model.simulation.active_run();
            let analysis = analysis.and_then(|run| run.analyses.get(analysis_index));
            let text = written_out(&text, &state.results.kept_expressions, analysis);
            const POLICY: ComplexExpressionPolicy = ComplexExpressionPolicy::Rectangular;
            let place = (analysis_key, analysis_index);
            let reading = StripReading::of(state.results_reads(), place, None);
            // An expression over stored samples is only read here: the strip
            // evaluates it off the frame once it is added, and says there
            // why it could not be, as it says for any other.
            let series = if expression_reads_store(&state.model.simulation, analysis_index, &text) {
                calculator::parser::try_parse(&text)
                    .map(|_| None)
                    .map_err(|error| format!("parse error: {error}"))
            } else {
                reading
                    .evaluate(&state.model.simulation, &text, POLICY)
                    .map(Some)
            };
            match series {
                Ok(series) => {
                    if let Some(series) = series {
                        let version = reading.version(state, &text, POLICY);
                        keep_series(state, (analysis_key, text.clone()), version, Ok(series));
                    }
                    let declared = state.results.session.expr_editor_unit.trim().to_owned();
                    let units = &mut state.results.session.expression_units;
                    let unit_changed = if declared.is_empty() {
                        units.remove(&(analysis_key, text.clone())).is_some()
                    } else {
                        units.insert((analysis_key, text.clone()), declared.clone())
                            != Some(declared)
                    };
                    let added = state
                        .results
                        .add_expression_trace(&state.model.simulation, analysis_key, text)
                        .expect("the expression editor is bound to a retained analysis")
                        || unit_changed;
                    if added {
                        state.model.workspace.content.visualization_documents_dirty = true;
                    }
                    state.results.session.expr_editor = None;
                }
                Err(error) => {
                    if let Some(editor) = state.results.session.expr_editor.as_mut() {
                        editor.error = Some(error);
                        editor.want_focus = true;
                    }
                }
            }
        }
    }
}

/// What one evaluation of an expression read: the samples, and how it read
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExpressionVersion {
    samples: u64,
    reading: u64,
}

impl ExpressionVersion {
    /// The version as one number.
    fn number(self) -> u64 {
        rspice_results_ui::waves::stable_hash(&(self.samples, self.reading))
    }
}

/// A run an expression names with `@`: its name there, the numbers of its
/// samples, and how far along X it is moved when it is the baseline.
type NamedRunSamples = (String, Option<Vec<u64>>, Option<u64>);

/// What the expressions of one strip are evaluated with beside their samples:
/// the family members shown, the strip's lanes, its cursors and markers, and
/// the pinned baseline.
pub(super) struct StripReading {
    analysis_index: usize,
    selection: Option<SourceSampleSelection>,
    lanes: Option<EventLaneLayout>,
    /// `analog()` reads a bus in its radix's signedness and may name the
    /// reader's own buses, so a change to either evaluates again.
    bus_reading: u64,
    baseline: Option<PinnedBaseline>,
    places: Places,
}

impl StripReading {
    /// What the strip of the analysis `key` names, at `analysis_index` of the
    /// run shown, reads its expressions with; `model` is the strip as drawn,
    /// or as it was drawn last when there is none.
    pub(super) fn of(
        state: ResultsReads<'_>,
        (key, analysis_index): (AnalysisPresentationKey, usize),
        model: Option<&StripModel>,
    ) -> Self {
        let session = &state.results.session;
        let lanes = session.event_lanes.get(&key).cloned();
        Self {
            analysis_index,
            selection: session.sample_selection.clone(),
            bus_reading: lanes.as_ref().map_or(0, bus_reading_fingerprint),
            lanes,
            baseline: pinned(state),
            places: Places::of(state, (key, analysis_index), model),
        }
    }

    /// The version of `text` as it stands now. Everything an evaluation reads
    /// is in it and nothing else is, so an expression is evaluated again when
    /// one of those changed and at no other time.
    pub(super) fn version(
        &self,
        state: &mut ResultsParts<'_>,
        text: &str,
        complex_policy: ComplexExpressionPolicy,
    ) -> ExpressionVersion {
        ExpressionVersion {
            samples: rspice_results_ui::waves::stable_hash(&self.samples(state, text)),
            reading: rspice_results_ui::waves::stable_hash(&(
                self.selection(text).map(SourceSampleSelection::fingerprint),
                self.bus_reading,
                complex_policy.reads_magnitudes(),
                self.places.version_for(text),
            )),
        }
    }

    /// The samples picked that `text` reads. A lane is of its whole analysis,
    /// as a digital net's is.
    fn selection(&self, text: &str) -> Option<&SourceSampleSelection> {
        self.selection.as_ref().filter(|_| !draws_as_logic(text))
    }

    /// The numbers of the samples `text` reads: its own analysis's, and those
    /// of each other run it names with `@`, with how far along X the one read
    /// as the baseline is moved.
    fn samples(
        &self,
        state: &mut ResultsParts<'_>,
        text: &str,
    ) -> (Option<u64>, Vec<NamedRunSamples>) {
        use rspice_results::calculator::datasets::{BASELINE, named_runs};
        let simulation = &state.model.simulation;
        let Some(run) = simulation.active_run() else {
            return (None, Vec::new());
        };
        let contents = &mut state.results.run_contents;
        let own = contents.analysis(run, self.analysis_index);
        if !text.contains('@') {
            return (own, Vec::new());
        }
        let Ok(expr) = calculator::parser::try_parse(text) else {
            return (own, Vec::new());
        };
        let named = named_runs(&expr).into_iter().map(|(_, name)| {
            let pinned = self
                .baseline
                .filter(|_| name.eq_ignore_ascii_case(BASELINE));
            let read = simulation.retained.runs.iter().find(|run| {
                pinned.is_some_and(|pinned| pinned.dataset == run.dataset_id)
                    || name.eq_ignore_ascii_case(&format!("Run {}", run.id))
            });
            let held = read.map(|run| contents.run(run));
            (name, held, pinned.map(|pinned| pinned.shift.to_bits()))
        });
        (own, named.collect())
    }

    /// Evaluate `text` with this reading, here.
    fn evaluate(
        &self,
        simulation: &SimulationState,
        text: &str,
        complex_policy: ComplexExpressionPolicy,
    ) -> ExpressionSeriesResult {
        evaluate_expression_reading(
            simulation,
            (self.analysis_index, self.baseline),
            text,
            self.selection(text),
            complex_policy,
            self.lanes.as_ref(),
            &self.places,
        )
    }
}

pub(super) use rspice_results_ui::waves::pane::ResolvedExpr;

/// Refresh the expression cache for a strip at the current data version and
/// hand back plottable series (visible expressions, successful evaluations).
pub(super) fn resolve_strip_exprs(
    state: &mut ResultsParts<'_>,
    model: &StripModel,
    tokens: &Tokens,
) -> Vec<ResolvedExpr> {
    let exprs: Vec<(usize, ExprTrace)> = state
        .results
        .session
        .analysis_exprs
        .get(&model.analysis_key)
        .map(|list| list.iter().cloned().enumerate().collect())
        .unwrap_or_default();
    if exprs.is_empty() {
        return Vec::new();
    }

    let place = (model.analysis_key, model.analysis_index);
    let reading = StripReading::of(state.results_reads(), place, Some(model));
    for (_, expr) in &exprs {
        let key = (model.analysis_key, expr.text.clone());
        refresh_expression(state, &key, &reading, expr.complex_policy, true);
    }
    landed_strip_exprs(state.results, model, exprs, tokens)
}

/// `exprs` of the strip as they last landed, those its reader shows, evaluated by nothing here.
fn landed_strip_exprs(
    results: &mut ResultsState,
    model: &StripModel,
    exprs: Vec<(usize, ExprTrace)>,
    tokens: &Tokens,
) -> Vec<ResolvedExpr> {
    let sample_selection = results.session.sample_selection.clone();
    let places = sample_selection
        .as_ref()
        .and_then(SourceSampleSelection::family_render_plan)
        .map_or(0, |plan| {
            places(plan.groups().iter().map(|group| group.style))
        });
    let mut resolved = Vec::new();
    for (slot, expr) in exprs {
        let key = (model.analysis_key, expr.text.clone());
        // A `digital()` conversion is a logic lane above the panes.
        if !expr.visible || draws_as_logic(&expr.text) {
            continue;
        }
        // Until a job lands this version, the curve is the one it last
        // landed, under that version's identity.
        let cached = results
            .analysis_expr_cache
            .get(&key)
            .and_then(|cached| Some((cached.version, cached.series.as_ref().ok()?.clone())));
        let Some((evaluated, outputs)) = cached else {
            continue;
        };
        let base_color = expr_color(tokens, expr_palette_slot(model, slot));
        let evaluation =
            ResultIdentity::new(model.analysis_key, evaluated).part(("expression", &expr.text));
        for output in outputs {
            let group = match output.source {
                ExpressionSource::Analysis | ExpressionSource::SelectedSamples => None,
                ExpressionSource::FamilyMember { ordinal } => {
                    let group = sample_selection
                        .as_ref()
                        .and_then(SourceSampleSelection::family_render_plan)
                        .and_then(|plan| plan.groups().get(ordinal))
                        .filter(|group| group.ordinal == ordinal);
                    // A member the reader has deselected is not drawn. This
                    // runs every frame, so it is not reported.
                    if group.is_none() {
                        continue;
                    }
                    group
                }
            };
            let base_label = expression_label(&expr, output.waveform.complex.is_some());
            let base_label = match &output.reading {
                Some(reading) => format!("{base_label} · {reading}"),
                None => base_label,
            };
            let x = output.waveform.data.x;
            let y = output.waveform.data.y;
            let family_style = group.map(|group| group.style);
            let cache_key = evaluation.part(group.map_or(0, |group| group.stable_key));
            // The evaluated version is part of the memo key: an expression
            // re-evaluated against a new family selection produces different
            // coordinates at the same data version, and a shape held over from
            // the previous selection would route the reduction by a sweep that
            // is no longer there.
            let shape = results
                .session
                .derived
                .shape_or(cache_key.value(), || SweepShape::of_values(&x));
            // Cached beside the shape, under the same identity: the pane's
            // automatic fit wants an expression's bounds on every frame, and
            // resolving a strip happens twice per frame, so scanning for them
            // here cost two full passes over the evaluated series each time.
            let y_extremes = results
                .session
                .derived
                .range_or(cache_key.value(), || super::super::finite_extremes(&y));
            resolved.push(ResolvedExpr {
                slot,
                x,
                shape,
                y_extremes,
                y,
                color: family_style.map_or(base_color, |style| {
                    if model.families_by_signal {
                        signal_shade(style, places, base_color, tokens.color.canvas_bg)
                    } else {
                        family_color(style, base_color, &tokens.color.traces)
                    }
                }),
                cache_key,
                label: group.map_or_else(
                    || base_label.clone(),
                    |group| format!("{base_label} · {}", group.label),
                ),
                family_style,
                presentation_key: group.map_or(0, |group| group.stable_key),
                reading: output.reading.clone(),
            });
        }
    }
    resolved
}

/// The calculated curves the strip draws, for a page of it, or why one of them cannot be had
/// yet. One that could not be evaluated draws nothing, on the strip as on its page.
pub(super) fn drawn_strip_exprs(
    results: &mut ResultsState,
    model: &StripModel,
    tokens: &Tokens,
) -> Result<Vec<ResolvedExpr>, String> {
    let exprs: Vec<(usize, ExprTrace)> = results
        .session
        .analysis_exprs
        .get(&model.analysis_key)
        .into_iter()
        .flat_map(|list| list.iter().cloned().enumerate())
        .filter(|(_, expr)| expr.visible)
        .collect();
    for (_, expr) in &exprs {
        let key = (model.analysis_key, expr.text.clone());
        let waits = results.analysis_expr_cache.get(&key).is_none_or(|cached| {
            cached.series.is_err() && results.expression_jobs.contains_key(&key)
        });
        if waits {
            return Err(format!("{} is still being calculated", expr.text));
        }
    }
    Ok(landed_strip_exprs(results, model, exprs, tokens))
}

/// Whether evaluating `text` over analysis `analysis_index` of the active run
/// reads samples a results store keeps: that analysis', or another run's it
/// names with `@`. Such an expression is evaluated off the frame.
pub(super) fn expression_reads_store(
    simulation: &SimulationState,
    analysis_index: usize,
    text: &str,
) -> bool {
    let stored = |analysis: &AnalysisResult| {
        analysis
            .waveforms
            .iter()
            .any(|waveform| waveform.x.is_stored() || waveform.y.is_stored())
    };
    let Some(run) = simulation.active_run() else {
        return false;
    };
    if run.analyses.get(analysis_index).is_some_and(stored) {
        return true;
    }
    calculator::parser::try_parse(text)
        .is_ok_and(|expr| !rspice_results::calculator::datasets::named_runs(&expr).is_empty())
        && simulation
            .retained
            .runs
            .iter()
            .any(|run| run.analyses.iter().any(stored))
}

/// Bring the cached series of `key` to what `reading` reads now. A failed
/// evaluation goes to the log when `report` says so.
///
/// One that reads only samples held in memory is evaluated here, on the
/// frame. One that reads a store is evaluated on a Results job, one job at a
/// time per expression. A job goes on while a run it reads grows, and what
/// it evaluated is drawn until the job started after it lands. Once
/// something else it reads has changed it is cancelled, and never drawn. The
/// series last landed stays cached, and drawn, until the next one lands.
fn refresh_expression(
    state: &mut ResultsParts<'_>,
    key: &(AnalysisPresentationKey, String),
    reading: &StripReading,
    complex_policy: ComplexExpressionPolicy,
    report: bool,
) {
    let text = &key.1;
    let version = reading.version(state, text, complex_policy);
    land_expression_job(state, key, version, report);
    let fresh = state
        .results
        .analysis_expr_cache
        .get(key)
        .is_some_and(|cached| cached.version == version.number());
    if !fresh && expression_reads_store(&state.model.simulation, reading.analysis_index, text) {
        if !state.results.expression_jobs.contains_key(key) {
            let work = ExpressionWork::gather(
                &state.model.simulation,
                (reading.analysis_index, reading.baseline),
                text,
                (reading.selection(text), complex_policy),
                reading.lanes.as_ref(),
                &reading.places,
            );
            if state.results.evaluates_in_place {
                let stop = std::sync::atomic::AtomicBool::new(false);
                let series = work.and_then(|work| work.evaluate(&stop));
                keep_series(state, key.clone(), version, series);
            } else {
                start_expression_job(state, key.clone(), version, report, work);
            }
        }
    } else if !fresh {
        let series = reading.evaluate(&state.model.simulation, text, complex_policy);
        if let Err(error) = &series {
            report_failure(state, report, text, error);
        }
        keep_series(state, key.clone(), version, series);
    }
    // A job still out lands on a later frame, so one is due.
    if state.results.expression_jobs.contains_key(key) {
        state.results.expression_frame_due = true;
    }
}

/// Keep what evaluating `key` at `version` gave. A `digital()` expression is
/// a lane of the strips, which take it in as they are next built, so another
/// frame is due.
fn keep_series(
    state: &mut ResultsParts<'_>,
    key: (AnalysisPresentationKey, String),
    version: ExpressionVersion,
    series: ExpressionSeriesResult,
) {
    state.results.expression_frame_due |= draws_as_logic(&key.1);
    let version = version.number();
    let series = ExprSeries { version, series };
    state.results.analysis_expr_cache.insert(key, series);
}

fn report_failure(state: &mut ResultsParts<'_>, report: bool, text: &str, error: &str) {
    if report {
        state.record(
            crate::diagnostics::LogSeverity::Warning,
            crate::diagnostics::LogSource::Studio,
            format!("Could not evaluate {text}: {error}"),
        );
    }
}

/// Start the job that evaluates `key` at `version`, or cache why it could
/// not start.
fn start_expression_job(
    state: &mut ResultsParts<'_>,
    key: (AnalysisPresentationKey, String),
    version: ExpressionVersion,
    report: bool,
    work: Result<super::expression_evaluation::ExpressionWork, String>,
) {
    match work {
        Ok(work) => {
            let job = crate::workbench::results_job::ResultsJob::start(
                "results-expression",
                move |job| Ok(work.evaluate(job.cancel_flag())),
            );
            state
                .results
                .expression_jobs
                .insert(key, ExpressionJob { version, job });
        }
        Err(error) => {
            report_failure(state, report, &key.1, &error);
            keep_series(state, key, version, Err(error));
        }
    }
}

/// Settle the job evaluating `key`, which is read at `version` now. One that
/// reads it another way is cancelled, and dropped once it has ended. One over
/// samples that have changed since lands as the curve to draw until they are
/// evaluated in turn; when it failed, the curve drawn stays.
fn land_expression_job(
    state: &mut ResultsParts<'_>,
    key: &(AnalysisPresentationKey, String),
    version: ExpressionVersion,
    report: bool,
) {
    use crate::workbench::results_job::JobOutcome;
    let Some(running) = state.results.expression_jobs.get(key) else {
        return;
    };
    if !running.job.is_finished() {
        if running.version.reading != version.reading {
            running.job.cancel();
        }
        return;
    }
    let Some(ended) = state.results.expression_jobs.remove(key) else {
        return;
    };
    if ended.version.reading != version.reading {
        return;
    }
    let series = match ended.job.take_outcome() {
        Some(JobOutcome::Done(series)) => series,
        Some(JobOutcome::Failed(reason)) => Err(reason),
        Some(JobOutcome::Cancelled) | None => return,
    };
    if let Err(error) = &series {
        if ended.version != version {
            return;
        }
        report_failure(state, report, &key.1, error);
    }
    keep_series(state, key.clone(), ended.version, series);
}

/// Evaluate `text` as the abscissa a pane is drawn against: once per family
/// member the strip shows, on the active run, in the unit the reader
/// declared for it or the one unit algebra states.
pub(super) fn resolve_abscissa_expression(
    state: &mut ResultsParts<'_>,
    model: &StripModel,
    text: &str,
) -> Result<rspice_results_ui::waves::xy::ResolvedAbscissa, String> {
    use rspice_results_ui::waves::xy::{AbscissaSeries, MemberKey, ResolvedAbscissa};
    let session = &state.results.session;
    // Read as the strip reads the same text when it also plots it, so the
    // two share one evaluation.
    let complex_policy = session
        .analysis_exprs
        .get(&model.analysis_key)
        .and_then(|exprs| exprs.iter().find(|expr| expr.text == text))
        .map_or(ComplexExpressionPolicy::Rectangular, |expr| {
            expr.complex_policy
        });
    let sample_selection = session.sample_selection.clone();
    let place = (model.analysis_key, model.analysis_index);
    let reading = StripReading::of(state.results_reads(), place, Some(model));
    let key = (model.analysis_key, text.to_owned());
    refresh_expression(state, &key, &reading, complex_policy, false);
    // Until a job lands this version, the pane is drawn against the series
    // it last landed, under that version's identity.
    let (evaluated, outputs) = match state.results.analysis_expr_cache.get(&key) {
        Some(cached) => (cached.version, cached.series.clone()?),
        None if state.results.expression_jobs.contains_key(&key) => {
            return Err(format!("{text} is being evaluated"));
        }
        None => return Err(format!("{text} was not evaluated")),
    };
    let run = state
        .model
        .simulation
        .active_run()
        .ok_or("the analysis no longer exists")?;
    let unit = state
        .results
        .session
        .expression_units
        .get(&key)
        .cloned()
        .or_else(|| {
            run.analyses
                .get(model.analysis_index)
                .and_then(|analysis| expression_unit(text, analysis, &model.x_unit).ok())
        })
        .unwrap_or_default();
    let evaluation = ResultIdentity::new(model.analysis_key, evaluated).part(("expression", text));
    let mut series = Vec::new();
    for output in outputs {
        if output.waveform.complex.is_some() {
            return Err(format!(
                "{text} is complex; draw against its real part, imaginary part or magnitude"
            ));
        }
        let group = match output.source {
            ExpressionSource::Analysis | ExpressionSource::SelectedSamples => None,
            ExpressionSource::FamilyMember { ordinal } => {
                let Some(group) = sample_selection
                    .as_ref()
                    .and_then(SourceSampleSelection::family_render_plan)
                    .and_then(|plan| plan.groups().get(ordinal))
                    .filter(|group| group.ordinal == ordinal)
                else {
                    continue;
                };
                Some(group)
            }
        };
        let presentation_key = group.map_or(0, |group| group.stable_key);
        series.push(AbscissaSeries {
            member: MemberKey {
                run_id: run.id,
                overlay: false,
                presentation_key,
            },
            grid: output.waveform.data.x,
            values: output.waveform.data.y,
            cache_key: evaluation.part(presentation_key),
        });
    }
    Ok(ResolvedAbscissa { unit, series })
}

/// Add `text` to the strip's expressions, as a trace's or lane's menu asks
/// for a conversion. One already there is not added twice.
pub(in crate::workbench::documents::result_document) fn add_strip_expression(
    state: &mut ResultsParts<'_>,
    analysis: AnalysisPresentationKey,
    text: String,
) {
    match state
        .results
        .add_expression_trace(&state.model.simulation, analysis, text)
    {
        Ok(true) => state.model.workspace.content.visualization_documents_dirty = true,
        Ok(false) => {}
        Err(error) => {
            state.record(
                crate::diagnostics::LogSeverity::Warning,
                crate::diagnostics::LogSource::Studio,
                error,
            );
        }
    }
}

pub(super) use rspice_results_ui::waves::logic::convert::draws_as_logic;

/// What of a strip's lane layout `analog()` reads: each bus's radix and the
/// reader's buses.
pub(super) fn bus_reading_fingerprint(lanes: &EventLaneLayout) -> u64 {
    let radixes: Vec<(&String, bool)> = lanes
        .buses
        .iter()
        .map(|(label, view)| {
            (
                label,
                view.radix == rspice_results_ui::waves::logic::BusRadix::Signed,
            )
        })
        .collect();
    let users: Vec<(&String, &Vec<String>)> = lanes
        .user_buses
        .iter()
        .map(|bus| (&bus.name, &bus.members))
        .collect();
    rspice_results_ui::waves::stable_hash(&(radixes, users))
}

/// What unit algebra reads about one analysis: the unit each signal it names
/// reads in, as the strip labels that signal, and the coordinate the strip
/// runs over.
struct AnalysisUnits<'a> {
    analysis: &'a AnalysisResult,
    x_unit: &'a str,
    /// Whether a name that is none of the analysis' waveforms states no
    /// unit, rather than the analysis' default one.
    retained_only: bool,
}

impl rspice_results::calculator::evaluator::UnitContext for AnalysisUnits<'_> {
    fn signal_unit(&self, signal: &str, _dataset: Option<&str>) -> Option<String> {
        let waveform =
            rspice_results::calculator::retained::find_waveform(&self.analysis.waveforms, signal);
        if self.retained_only && waveform.is_none() {
            return None;
        }
        if let Some(unit) = waveform.and_then(|wave| self.analysis.display_unit(wave)) {
            return (!unit.is_empty()).then(|| unit.into_owned());
        }
        rspice_results::calculator::retained::operand_unit(signal, waveform)
    }

    fn x_unit(&self) -> String {
        self.x_unit.to_owned()
    }
}

/// The unit an expression reads in by unit algebra, as its pane names it
/// (empty for a plain number), or why none can be stated.
pub(crate) fn expression_unit(
    text: &str,
    analysis: &AnalysisResult,
    x_unit: &str,
) -> Result<String, String> {
    let expr =
        calculator::parser::try_parse(text).map_err(|error| format!("parse error: {error}"))?;
    rspice_results::calculator::evaluator::infer_unit(
        &expr,
        &AnalysisUnits {
            analysis,
            x_unit,
            retained_only: false,
        },
    )
    .map(|unit| unit.label())
}

/// The unit a measurement's value reads in by unit algebra, from the
/// analysis' waveforms alone: a name that is none of them (a family member's
/// own measurement, say) states no unit, so the value reads as a number
/// rather than in the analysis' default unit. `None` when no unit can be
/// stated.
pub(crate) fn measurement_unit(
    text: &str,
    analysis: &AnalysisResult,
    x_unit: &str,
) -> Option<String> {
    let expr = calculator::parser::try_parse(text).ok()?;
    rspice_results::calculator::evaluator::infer_unit(
        &expr,
        &AnalysisUnits {
            analysis,
            x_unit,
            retained_only: true,
        },
    )
    .ok()
    .map(|unit| unit.label())
}

/// Send each strip's expressions to the pane of their unit: the unit the
/// reader declared, else the one unit algebra states. One whose unit cannot
/// be stated gets an unlabeled pane of its own, and a difference from
/// another run a pane of its own below the pane of its unit. A hidden one is routed too,
/// so the pane of its unit can offer it again. An expression that failed to
/// evaluate draws nothing, so it opens no pane, and a `digital()` conversion
/// is a logic lane, not a value on any pane.
pub(super) fn route_expressions(
    models: &mut [StripModel],
    simulation: &SimulationState,
    exprs: &std::collections::HashMap<AnalysisPresentationKey, Vec<ExprTrace>>,
    declared: &std::collections::HashMap<(AnalysisPresentationKey, String), String>,
    failed: impl Fn(AnalysisPresentationKey, &str) -> bool,
) {
    let Some(run) = simulation.active_run() else {
        return;
    };
    for model in models {
        let (Some(exprs), Some(analysis)) = (
            exprs.get(&model.analysis_key),
            run.analyses.get(model.analysis_index),
        ) else {
            continue;
        };
        model.expression_panes = exprs
            .iter()
            .enumerate()
            .filter(|(_, expr)| {
                !draws_as_logic(&expr.text) && !failed(model.analysis_key, &expr.text)
            })
            .map(|(slot, expr)| {
                let declared = declared.get(&(model.analysis_key, expr.text.clone()));
                match declared.map_or_else(
                    || expression_unit(&expr.text, analysis, &model.x_unit),
                    |unit| Ok(unit.clone()),
                ) {
                    Ok(unit) => rspice_results_ui::waves::ExpressionPane {
                        slot,
                        apart: calculator::parser::try_parse(&expr.text)
                            .is_ok_and(|parsed| {
                                rspice_results::calculator::datasets::is_run_difference(&parsed)
                            })
                            .then(|| format!("{unit} \u{2014} {}", expr.text)),
                        unit,
                        unknown: None,
                        visible: expr.visible,
                        text: expr.text.clone(),
                    },
                    Err(reason) => rspice_results_ui::waves::ExpressionPane {
                        visible: expr.visible,
                        ..rspice_results_ui::waves::ExpressionPane::unlabeled(
                            slot, &expr.text, reason,
                        )
                    },
                }
            })
            .collect();
    }
}

/// Take `text` off the strip's expressions, as its lane's menu asks: its
/// declared unit, its evaluation and any job evaluating it go with it.
pub(super) fn remove_strip_expression(
    state: &mut ResultsParts<'_>,
    model: &StripModel,
    text: &str,
) {
    let analysis = model.analysis_key;
    let session = &mut state.results.session;
    let Some(list) = session.analysis_exprs.get_mut(&analysis) else {
        return;
    };
    let before = list.len();
    list.retain(|expr| expr.text != text);
    if list.len() == before {
        return;
    }
    if list.is_empty() {
        session.analysis_exprs.remove(&analysis);
    }
    let key = (analysis, text.to_owned());
    session.expression_units.remove(&key);
    session.sync_expression_projection(analysis, model.analysis_index);
    if let Some(evaluating) = state.results.expression_jobs.remove(&key) {
        evaluating.job.cancel();
    }
    state.results.analysis_expr_cache.remove(&key);
    state.model.workspace.content.visualization_documents_dirty = true;
}

/// Whether a source waveform is drawn: as the open saved pane says when it
/// holds the waveform, otherwise as the quick view does.
pub fn waveform_plotted(
    model: &rspice_app_state::workbench::app_state::model::Model,
    results: &crate::workbench::documents::result_document::ResultsState,
    key: &SourceWaveformPresentationKey,
    name: &str,
    dataset_default: bool,
) -> bool {
    if let Some(context) = results
        .session
        .persistent_pane_context
        .filter(|context| context.analysis == key.analysis())
        && let Some(document) = model
            .workspace
            .content
            .visualization_document(context.document_id)
    {
        let mut traces = document
            .traces()
            .iter()
            .filter(|trace| trace.pane_id == context.pane_id && trace.signal() == name)
            .peekable();
        if traces.peek().is_some() {
            return traces.all(|trace| trace.visible);
        }
    }
    results.session.waveform_visibility(key, dataset_default)
}

/// Flip a source waveform's quick-view visibility without mutating result data.
pub fn toggle_visibility(
    state: &mut crate::workbench::documents::result_document::ResultsParts<'_>,
    analysis_index: usize,
    waveform_index: usize,
) {
    let Some(run) = state.model.simulation.active_run() else {
        return;
    };
    let Some(analysis) = run.analyses.get(analysis_index) else {
        return;
    };
    let Some(waveform) = analysis.waveforms.get(waveform_index) else {
        return;
    };
    let dataset_default = waveform.visible;
    let name = waveform.name.clone();
    let key = SourceWaveformPresentationKey::new(
        AnalysisPresentationKey::new(run.dataset_id, analysis),
        name.clone(),
    );
    toggle_source_visibility(state, key, name, dataset_default);
}

/// Flip the quick-view visibility of the source `name` that `key` names,
/// whose visibility before the reader touched it is `dataset_default`. The name
/// need not be a column of the analysis: an event net the run keeps only as
/// history is plotted under its column's name all the same.
pub(crate) fn toggle_source_visibility(
    state: &mut crate::workbench::documents::result_document::ResultsParts<'_>,
    key: SourceWaveformPresentationKey,
    name: String,
    dataset_default: bool,
) {
    if let Some(context) = state
        .results
        .session
        .persistent_pane_context
        .filter(|context| context.analysis == key.analysis())
    {
        let retained = state
            .model
            .workspace
            .content
            .visualization_document(context.document_id)
            .map(|document| {
                let traces = document
                    .traces()
                    .iter()
                    .filter(|trace| trace.pane_id == context.pane_id && trace.signal() == name)
                    .map(|trace| (trace.id, trace.visible))
                    .collect::<Vec<_>>();
                (document.revision(), traces)
            });
        // A pane draws only the signals it lists, so a tick of a signal it
        // does not list puts the signal on it. A net the run keeps only as
        // history is no column to list, and is plotted as its lanes say.
        let column = key.resolve(&state.model.simulation.retained.runs).is_some();
        if let Some((revision, traces)) = &retained
            && traces.is_empty()
            && column
        {
            let edit = crate::results::visualization_document::DocumentEdit::SetSignalsPlotted {
                pane_id: context.pane_id,
                signals: vec![name.clone()],
                plotted: true,
            };
            if let Err(error) = crate::workbench::documents::result_document::view_edits::apply(
                state,
                context.document_id,
                *revision,
                vec![edit],
            ) {
                state.report_failure_with_cause(
                    format!("{name} not plotted"),
                    format!(
                        "Results could not plot {name} in the active pane, so it is as it was."
                    ),
                    &error.to_string(),
                );
                return;
            }
            state.results.session.note_recent_signal(key);
            return;
        }
        if let Some((revision, traces)) = retained
            && !traces.is_empty()
        {
            let now_visible = traces.iter().any(|(_, visible)| !visible);
            let edits = traces
                .into_iter()
                .filter_map(|(trace_id, visible)| {
                    (visible != now_visible).then_some(
                        crate::results::visualization_document::DocumentEdit::SetTraceVisibility {
                            trace_id,
                            visible: now_visible,
                        },
                    )
                })
                .collect::<Vec<_>>();
            if !edits.is_empty()
                && let Err(error) = crate::workbench::documents::result_document::view_edits::apply(
                    state,
                    context.document_id,
                    revision,
                    edits,
                )
            {
                state.report_failure_with_cause(
                    "Trace not shown or hidden",
                    "Results could not keep this change to the traces, so they are as they were.",
                    &error.to_string(),
                );
                return;
            }
            if now_visible {
                state.results.session.note_recent_signal(key);
            }
            return;
        }
    }
    let now_visible = state
        .results
        .toggle_waveform_visibility(key.clone(), dataset_default);
    // Revealing a trace is a deliberate act; feed the browser's Recent scope.
    if now_visible {
        state.results.session.note_recent_signal(key);
    }
}

/// Serialize the active Waves cursor readout for the platform clipboard.
/// This is the Edit → Copy consumer for the Units copied-value policy.
pub(crate) fn copy_cursor_text(
    parts: &mut crate::workbench::documents::result_document::ResultsParts<'_>,
) -> Option<String> {
    let x = parts.results.session.cursors.a?;
    parts
        .results
        .synchronize_wave_caches(&parts.model.simulation);
    let presentation = parts.results_reads().presentation_policy();
    let quantity_policy = parts.model.preferences.quantity_presentation_policy();
    let interpolation = cursor_interpolation(presentation.cursor_interpolation());
    let sample_selection = parts.results.session.sample_selection.clone();
    let hidden_family_traces = parts.results.session.hidden_family_traces.clone();
    let waveform_visibility = parts.results.session.waveform_visibility.clone();
    let waveform_colors = parts.results.session.waveform_colors.clone();
    let phase_continuous = parts.results.session.presented_phase_continuous();
    let ac = parts.results.session.ac_display;
    let mut models = super::build_shown_models(
        &parts.model.simulation,
        &mut parts.results.session.derived,
        &Tokens::default(),
        rspice_results_ui::waves::ProjectionOptions {
            phase_continuous,
            complex_display: presentation.complex_number_display(),
            ac,
            selection: sample_selection.as_ref(),
            hidden_family_traces: &hidden_family_traces,
            waveform_visibility: &waveform_visibility,
            signals: None,
        },
    );
    apply_waveform_visibility(
        &mut models,
        parts.model.simulation.active_run().map(AsRef::as_ref),
        &waveform_visibility,
        &waveform_colors,
        &hidden_family_traces,
        &Tokens::default().color.traces,
    );
    // Same order as the cached path: the extent is a memo of the traces the
    // strip draws, and the overrides above decide which those are.
    super::extent::resolve_x_ranges(&mut models, &mut parts.results.session.derived);
    let model = parts
        .results
        .session
        .cursor_strip
        .and_then(|index| models.iter().find(|model| model.analysis_index == index))?;

    let mut text = String::new();
    append_copied_cursor(&mut text, "A", x, model, interpolation, quantity_policy);
    if let Some(b) = parts.results.session.cursors.b {
        text.push('\n');
        append_copied_cursor(&mut text, "B", b, model, interpolation, quantity_policy);
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::RetainedTrace;

    #[test]
    fn complex_quick_trace_upgrade_refreshes_cached_values_without_rewriting_evidence() {
        let mut state = ResultsTestHost::default();
        state.model.simulation.start_run().add_analysis(
            crate::state::AnalysisResult::new(1, crate::state::AnalysisType::Ac, "AC")
                .with_waveforms(vec![
                    RetainedTrace::new("|V(a)|", vec![1.0, 2.0], vec![1.0; 2], "#fff")
                        .with_complex_components("V(a)", vec![1.0; 2], vec![0.0; 2]),
                    RetainedTrace::new("|V(b)|", vec![1.0, 2.0], vec![1.0; 2], "#fff")
                        .with_complex_components("V(b)", vec![-1.0; 2], vec![0.0; 2]),
                ]),
        );
        state.model.simulation.complete_run();
        state.results.results.session.viewer = super::super::super::ResultViewer::Bode;
        let digest = state
            .model
            .simulation
            .active_run()
            .unwrap()
            .dataset_content_digest();
        let policy = state.results_reads().presentation_policy();
        let models = cached_models(
            &state.model.simulation,
            &mut state.results.results,
            policy.complex_number_display(),
            &Tokens::default(),
        );
        let model = &models[0];
        let magnitudes: ExprTrace =
            serde_json::from_str(r#"{"text":"V(a)-V(b)","visible":true}"#).unwrap();
        assert!(magnitudes.complex_policy.reads_magnitudes());
        assert!(
            serde_json::to_value(&magnitudes)
                .unwrap()
                .get("complex_policy")
                .is_none()
        );
        state
            .results
            .results
            .session
            .analysis_exprs
            .insert(model.analysis_key, vec![magnitudes]);
        state
            .results
            .results
            .session
            .sync_expression_projection(model.analysis_key, 0);
        let old = resolve_strip_exprs(&mut state.results_parts(), model, &Tokens::default());
        assert_eq!(old[0].y.read_whole().unwrap().as_ref(), &[0.0; 2]);
        assert!(old[0].label.starts_with("mag("));
        assert!(
            state
                .results
                .results
                .add_expression_trace(
                    &state.model.simulation,
                    model.analysis_key,
                    "V(a)-V(b)".to_owned()
                )
                .unwrap()
        );
        let current = resolve_strip_exprs(&mut state.results_parts(), model, &Tokens::default());
        assert_eq!(current[0].y.read_whole().unwrap().as_ref(), &[2.0; 2]);
        assert_eq!(current[0].label, "mag(V(a)-V(b))");
        assert_ne!(old[0].cache_key, current[0].cache_key);
        assert_eq!(
            state
                .model
                .simulation
                .active_run()
                .unwrap()
                .dataset_content_digest(),
            digest
        );
        assert!(
            !state
                .results
                .results
                .add_expression_trace(
                    &state.model.simulation,
                    model.analysis_key,
                    "V(a)-V(b)".to_owned()
                )
                .unwrap()
        );
    }
}
