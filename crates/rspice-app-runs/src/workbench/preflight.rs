//! Revision-bound simulation-preflight workflow.
//!
//! Validation is executed once and captured as an immutable report for the
//! exact project, topology and plan revision it inspected. The report is the
//! authority a run is queued against; nothing here draws it.
//!
//! The findings are records in the canonical diagnostic store, where they sit
//! beside every other condition that stands against the design, readable beside
//! the schematic, and where each one's own destination is what following the
//! row does. What this module owns is the pass itself: run the checks, prepare
//! the immutable snapshot, and queue only what that snapshot authorizes.
//!
//! The frame that takes the press only syncs the drawing and copies what the
//! pass reads. One worker then checks the design, collects what stops the
//! run, prepares the run from the copy, and has the engine build every deck
//! it dispatches, without solving; what it refuses there blocks the run. The
//! pass finishes when the frame loop finds its verdict, and an edit made
//! meanwhile leaves the verdict stale rather than racing it.

pub(super) mod engine_refusals;
pub(crate) mod first_run;
mod periodic_refusal;
mod test_stimuli;

#[cfg(any(test, feature = "test-support"))]
pub(crate) use engine_refusals::is_uncovered_bin_code;

use crate::diagnostics::{LogSeverity, LogSource};
use crate::simulation::controller::{
    DesignCheckRun, LocalCheckRun, LocalChecks, PreflightOutcome, PreflightVerdict,
};
use crate::simulation::execution::PreparationError;
use crate::simulation::{RunHost, SimulationController};
use crate::state::{
    OutputSelectionMode, PreflightAdvisory, PreflightIssue, PreflightRemediation, PreflightReport,
    PreparedPreflightContract,
};
use rspice_app_state::workbench::app_state::design_checks::{CheckScope, WorkedOutDesignCheck};
use rspice_app_state::workbench::app_state::design_names::DesignNames;
use rspice_app_state::workbench::app_state::model::{Model, SlotFacts};
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::drafts::{
    NO_NESTED_NAME, NO_NOISE_INPUT, NO_NOISE_OUTPUT, NO_SWEPT_NAME,
};
use rspice_simulation_contract::field_refusal::FieldRefusal;
use rspice_simulation_contract::spice_value::SpiceValueError;

use super::app_state::run_preflight::{HeldRun, PreflightCheck};

/// Drop what the last check authorised, as any edit to what a run reads
/// does: the check's verdict, and the run the controller prepared from it.
pub fn invalidate(
    preflight: &mut super::app_state::run_preflight::PreflightDialogState,
    controller: &mut SimulationController,
) {
    preflight.invalidate();
    controller.clear_prepared_run();
}

/// Drop what a finished check authorised where an edit, known only by the
/// traces it left, may have moved what the run reads: a frame that changed
/// the drawing or the test, or a generated netlist whose inputs moved.
///
/// A check under way goes on. The inputs it captured at the press are all a
/// run reads, and compared with the session's when it ends they say whether
/// it still stands; what moves none of them, such as a page that draws the
/// design again once the press has read it, does not stop it. A run it
/// authorised that stands by the same comparison is kept too.
pub fn settle_after_edit(state: &mut impl RunHost, controller: &mut SimulationController) {
    if state.runs().preflight.checking.is_none() && !controller.retained_run_is_current(state) {
        invalidate(&mut state.runs_mut().preflight, controller);
    }
}

/// Check Design: the design the open test runs, walked from the cell it
/// simulates, with every schematic of the project's own libraries that no
/// test reaches.
pub fn check_design(host: &mut impl RunHost) -> Result<rspice_design::drc::DrcResult, String> {
    let root = host.model().plan_root_reference();
    run_design_check(host, root, CheckScope::Design)
}

/// Check the whole design from the simulation root, under its configuration,
/// and say what it found, as the design feature's Check design does.
pub fn check_design_and_record(host: &mut impl RunHost) {
    let checked = check_design(host);
    let Some((line, found)) = record_design_check(host.model_mut(), "Design checks", checked)
    else {
        return;
    };
    match found {
        CheckFound::Nothing => host.prompt(line),
        CheckFound::Warnings => host.prompt_warning(line),
        CheckFound::Errors => {
            host.prompt_warning(line);
            host.show_problem_findings();
        }
    }
}

/// How bad the worst is that a design check found, which decides where its
/// line is said: findings in a notice, and errors with the Problems page
/// opened on them; a check that found none on the status line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckFound {
    /// No error and no warning.
    Nothing,
    /// Warnings and no error.
    Warnings,
    /// At least one error.
    Errors,
}

/// Record what `check` found as one Console line, or why it could not run.
/// Gives the line, for the gesture's answer to say too, and how bad the worst
/// it found is; nothing when it could not run, which is reported as a failure.
pub fn record_design_check(
    model: &mut Model,
    check: &str,
    checked: Result<rspice_design::drc::DrcResult, String>,
) -> Option<(String, CheckFound)> {
    let result = match checked {
        Ok(result) => result,
        Err(error) => {
            model.report_failure(format!("{check} could not run"), error);
            return None;
        }
    };
    let line = model.record_check_outcome(check, &result);
    let found = if !result.passed() {
        CheckFound::Errors
    } else if result.summary().warnings > 0 {
        CheckFound::Warnings
    } else {
        CheckFound::Nothing
    };
    Some((line, found))
}

/// Check `subject` as far as `scope` reaches with the slots' facts, stating
/// what syncing the open drawing into the workspace had to say.
pub fn run_design_check(
    host: &mut impl RunHost,
    subject: crate::state::CellViewRef,
    scope: CheckScope,
) -> Result<rspice_design::drc::DrcResult, String> {
    let facts = host.slot_facts();
    let (outcome, prompt) = host
        .model_mut()
        .run_synced_design_check(subject, scope, facts);
    if let Some(prompt) = prompt {
        host.prompt(prompt);
    }
    outcome
}

/// Run every local preflight check and the engine's build pass, retain the
/// exact report for the current project revision, and publish what it found.
///
/// The design rules are decided from Check Design's receipt for the
/// configured design, which is run first only where none describes the
/// design as it stands; its findings are the ones the page lists. The report
/// carries one blocker that stands for them when any counts as an error. The
/// open view is not checked: it is not what the run executes.
///
/// A blocked pass leaves the reader on the Problems page with the blockers
/// listed; a clean one leaves them where they were. Either way the outcome is a
/// Console line.
///
/// The press syncs the drawing and copies the session's model. One worker
/// then looks at the model files on disk, checks the design, collects what
/// stops the run, prepares the run and has the engine build its decks;
/// [`poll`] finishes the pass and publishes the design check it ran.
///
/// `queue` is Run's press: the same governed pass the explicit Preflight
/// command starts, queueing only the exact immutable snapshot it authorizes.
/// A retained current report is reusable; when it consumes the one-shot
/// permit, the controller still refuses the snapshot if anything it was
/// prepared from has moved. While the engine builds the decks, the run is
/// queued when [`poll`] finds that they authorize it, and not before.
pub fn start(state: &mut impl RunHost, controller: &mut SimulationController, queue: bool) {
    // A pass replaces the run a hold kept, and a Run press asks again.
    state.runs_mut().preflight.drop_held_run();
    if queue {
        // A run already authorized and waiting for the next frame starts (or
        // queues) now, so this press prepares a run of its own behind it.
        if state.model().simulation.execution.trigger_simulation {
            state.model_mut().simulation.execution.trigger_simulation = false;
            controller.start_simulation(state);
        }
        // A Run of a plan nobody has edited picks its analysis from the
        // drawing's sources, and says so. A choice that changes the plan is
        // a plan edit, which drops what an earlier check authorised, so the
        // run is asked for again and starts on the next frame, against the
        // plan as chosen.
        if let Some(result) = first_run::choose_first_analysis(state.model_mut()) {
            let (choice, changed) = match result {
                Ok(choice) => choice,
                Err(reason) => {
                    invalidate(&mut state.runs_mut().preflight, controller);
                    state
                        .model_mut()
                        .record(LogSeverity::Info, LogSource::Plan, reason.clone());
                    state.prompt_warning(reason);
                    return;
                }
            };
            if changed {
                invalidate(&mut state.runs_mut().preflight, controller);
                state
                    .model_mut()
                    .record(LogSeverity::Info, LogSource::Plan, choice.clone());
                state.prompt(choice);
                state.runs_mut().preflight.request_run_and_queue();
                return;
            }
            state.prompt(choice);
        }

        // A report retained while a check is building decks is the one that
        // check will replace, so it authorizes nothing.
        if state.runs().preflight.checking.is_none() && queue_retained_run(state) {
            return;
        }
    }

    if let Some(check) = &state.runs().preflight.checking {
        if checks_the_design_as_it_stands(state, controller, &check.report) {
            // The decks being built are the ones this press would build. A
            // Run press during a check alone asks for the run it authorizes.
            if let Some(check) = state.runs_mut().preflight.checking.as_mut() {
                check.queue |= queue;
            }
            return;
        }
        // The design has moved since that pass's press, so its verdict will
        // authorize nothing, and a press that joined it would be lost with
        // it. It stops, and this press checks the design as it stands.
        let moved = controller
            .preflight_moved_in(state)
            .unwrap_or(UNNAMED_CHANGE);
        state.runs_mut().preflight.checking = None;
        controller.cancel_preflight();
        state.model_mut().record(
            LogSeverity::Info,
            LogSource::Studio,
            format!("Check started again: {moved} changed while the check ran."),
        );
    }
    // A check a stopped pass finished describes the design this press
    // checks, unless it has moved since.
    publish_stopped_design_checks(state, controller);
    state.sync_active_schematic_to_workspace();
    // Everything else the pass does is the worker's, over a copy of the
    // session's model taken here: on a design of tens of thousands of parts,
    // checking it and collecting what stops the run cost far more than a
    // frame. Only a prepared run has decks to build, so what the engine
    // refuses is decided against exactly those decks, and it keeps the run
    // from being authorized until the build says otherwise.
    controller.start_checked_preflight(
        state,
        LocalCheckRun {
            check_design: check_configured_design,
            collect,
        },
    );
    let inputs_at_press = state
        .model()
        .dispatch_inputs_at_press(state.slot_facts())
        .ok();
    let pressed = inspected(state.model(), Vec::new(), Vec::new());
    state.runs_mut().preflight.checking = Some(Box::new(PreflightCheck {
        report: pressed,
        queue,
        inputs_at_press,
    }));
}

/// The design check a pass runs first on its worker, over the copy of the
/// session's model its press took, once it has looked at the model files on
/// disk: Check Design over the configured design, unless a check of it still
/// describes the design as it stands. The check
/// is published into the copy, so the collection that follows decides the
/// design rules from its receipt, and is handed back for [`poll`] to publish
/// into the session, so the page lists what the pass decided from, even
/// when the pass is stopped after it. The open view is not checked: it is
/// not what the run executes.
pub(super) fn check_configured_design(model: &mut Model, facts: SlotFacts) -> DesignCheckRun {
    // The model files are judged as they are on disk at the press.
    model.look_at_model_files();
    let root = model.plan_root_reference();
    model
        .current_design_check(&root, CheckScope::Design, facts)
        .is_none()
        .then(|| -> Result<WorkedOutDesignCheck, String> {
            let checked = model.work_out_design_check(root, CheckScope::Design, facts)?;
            model.publish_worked_out_design_check(&checked, facts)?;
            Ok(checked)
        })
}

/// Publish into the session each design check a stopped pass had finished,
/// as a pass that ends publishes its own.
fn publish_stopped_design_checks(state: &mut impl RunHost, controller: &mut SimulationController) {
    for checked in controller.take_stopped_design_checks() {
        publish_design_check(state, Some(Ok(checked)));
    }
}

/// Publish into the session the design check a pass ran on its worker, and
/// say whether the design it checked is still the session's. A check that
/// could not run, or whose findings the session's store refused, is said on
/// the Console.
pub(super) fn publish_design_check(state: &mut impl RunHost, design_check: DesignCheckRun) -> bool {
    let failure = match design_check {
        None => return true,
        Some(Err(error)) => error,
        Some(Ok(checked)) => {
            let facts = state.slot_facts();
            match state
                .model_mut()
                .publish_worked_out_design_check(&checked, facts)
            {
                Ok(published) => return published,
                Err(error) => error,
            }
        }
    };
    state.model_mut().record(
        LogSeverity::Error,
        LogSource::Studio,
        format!("Design checks could not run: {failure}"),
    );
    true
}

/// Whether the pass in flight, whose report is `report`, still checks the
/// design as it stands: nothing has dropped the run it prepares, and nothing
/// it inspected at its press has moved. What [`poll`] asks of its verdict
/// before letting it authorize anything.
fn checks_the_design_as_it_stands(
    state: &impl RunHost,
    controller: &SimulationController,
    report: &PreflightReport,
) -> bool {
    let model = state.model();
    let (topology_root, topology_revision, topology_closure) = model.configured_topology_revision();
    controller.preflight_is_current(state)
        && report.is_current_for(
            model.workspace.content.project.revision().get(),
            &topology_root,
            topology_revision,
            &topology_closure,
            model.active_plan_revision(),
        )
}

/// The analyses a Run of the open test runs as `model` stands, by name, in
/// the plan's order: for a plan nobody has edited, the ones Run picks from
/// the design's sources, which the Generated netlist writes; else the plan's
/// own enabled analyses.
#[must_use]
pub fn analyses_run_runs(model: &Model) -> Vec<String> {
    match first_run::first_analysis_plan(model) {
        Some(Ok((plan, _))) => plan
            .instances()
            .iter()
            .filter(|instance| instance.enabled())
            .map(|instance| instance.display_name().to_owned())
            .collect(),
        _ => model
            .sim_setup
            .enabled_analysis_instances()
            .map(|instance| instance.display_name().to_owned())
            .collect(),
    }
}

/// The blockers a preparation failure stands as: one for each cause of a
/// netlist that could not be written or Verilog-A module that does not
/// compile, else one for the failure.
pub fn preparation_issues(state: &impl RunHost, error: &PreparationError) -> Vec<PreflightIssue> {
    issues_of(state.model(), error, &|limit| state.resource_refusal(limit))
}

/// [`preparation_issues`], for the open test of `model`, a limit the run
/// would go past in the words `limit_words` gives it.
fn issues_of(
    model: &Model,
    error: &PreparationError,
    limit_words: &dyn Fn(&rspice_core::ResourceLimitError) -> String,
) -> Vec<PreflightIssue> {
    match (error.generation_errors(), error.refused_modules()) {
        ([], []) => vec![preparation_issue(model, error, limit_words)],
        ([], modules) => modules.iter().map(refused_module_issue).collect(),
        (causes, _) => causes.iter().map(generation_issue).collect(),
    }
}

/// The blockers a run that was not prepared stands as: [`issues_of`] its
/// error, or each transistor no bin holds. Such a transistor refuses the test
/// as it is prepared, before the engine pass could state it on the drawn
/// device; the engine's decisions over the design deck name each one.
pub(super) fn unprepared_issues(
    model: &Model,
    error: &PreparationError,
    limit_words: &dyn Fn(&rspice_core::ResourceLimitError) -> String,
) -> Vec<PreflightIssue> {
    let uncovered =
        if error.stage() == rspice_simulation::preparation::PreparationStage::ModelBindings {
            engine_refusals::uncovered_design_bins(model)
        } else {
            Vec::new()
        };
    if uncovered.is_empty() {
        issues_of(model, error, limit_words)
    } else {
        uncovered
    }
}

/// The blocker a Verilog-A module the compiler refused stands as, whose
/// remedy is in the module's own source.
fn refused_module_issue(
    refused: &rspice_simulation::preparation::RefusedVerilogAModule,
) -> PreflightIssue {
    PreflightIssue {
        check: "Verilog-A".to_owned(),
        headline: Some(format!("{} does not compile", refused.module)),
        observed: refused.sentence().to_owned(),
        required: Some("Correct the module so it compiles".to_owned()),
        remediation: PreflightRemediation::VerilogAModule {
            bundle: refused.bundle,
            module: refused.module.clone(),
        },
    }
}

/// The blocker one cause of a netlist that could not be written stands as:
/// on the part or the directive note it was raised about, where the design
/// draws it, else on the netlist.
fn generation_issue(cause: &rspice_simulation::netlist_gen::GenerationError) -> PreflightIssue {
    use rspice_simulation::netlist_gen::{DirectiveNoteLine, DrawnPart, ErrorPlace};
    let drawn = match cause.place() {
        Some(ErrorPlace::Part(DrawnPart {
            cell_view: Some(cell_view),
            component,
            name,
        })) => Some((
            cell_view,
            crate::state::DrawnObject::UnwrittenPart {
                id: *component,
                name: name.clone(),
            },
        )),
        Some(ErrorPlace::Directive(DirectiveNoteLine {
            cell_view: Some(cell_view),
            note,
            line,
        })) => Some((
            cell_view,
            crate::state::DrawnObject::Note {
                id: *note,
                line: *line,
            },
        )),
        _ => None,
    };
    let stage = crate::simulation::execution::PreparationStage::Netlist;
    PreflightIssue {
        check: preparation_check_label(stage).to_owned(),
        headline: None,
        observed: cause.cause().to_owned(),
        required: preparation_requirement(stage).map(str::to_owned),
        remediation: match drawn {
            Some((cell_view, object)) => PreflightRemediation::Drawing {
                cell_view: cell_view.clone(),
                object,
            },
            None => preparation_remediation(stage, None),
        },
    }
}

/// The blocker a preparation failure of one cause stands as: a limit the run
/// would go past in the words `limit_words` gives it, never the engine's.
fn preparation_issue(
    model: &Model,
    error: &PreparationError,
    limit_words: &dyn Fn(&rspice_core::ResourceLimitError) -> String,
) -> PreflightIssue {
    use rspice_simulation::preparation::PreparationSubject;
    if let Some(value) = error.undefined_instance_value() {
        return engine_refusals::undefined_value_issue(model, value);
    }
    let mode = model.sim_setup.run_set.mode;
    let (check, required) = match error.subject() {
        // A finding that names no dimension is about the setup of the mode
        // Run uses.
        Some(PreparationSubject::RunSet { dimension_id: None })
            if mode == rspice_simulation_contract::run_set::RunMode::MonteCarlo =>
        {
            (
                mode.label(),
                Some("Change the Monte Carlo setup so it draws trials to run"),
            )
        }
        Some(PreparationSubject::RunSet { dimension_id: None })
            if mode == rspice_simulation_contract::run_set::RunMode::Optimization =>
        {
            (
                mode.label(),
                Some("Change the optimization setup so it has candidates to run"),
            )
        }
        Some(PreparationSubject::RunSet { .. }) => (ROWS_CHECK, Some(ROWS_REQUIRED)),
        Some(PreparationSubject::Outputs) => (
            "Outputs",
            Some("Name in each output a node or part the design holds"),
        ),
        None => (
            preparation_check_label(error.stage()),
            preparation_requirement(error.stage()),
        ),
    };
    PreflightIssue {
        check: check.to_owned(),
        headline: None,
        observed: match (error.catalogued_limit(), error.unrepeated_source()) {
            (Some(refusal), _) => limit_words(refusal),
            // A source that does not repeat over a periodic analysis's
            // period is said in the project's words, not the engine's.
            (None, Some(unrepeated)) => {
                periodic_refusal::unrepeated_source_sentence(model, unrepeated)
            }
            (None, None) => error.message().to_owned(),
        },
        required: required.map(str::to_owned),
        remediation: match (error.directive_note(), error.subject()) {
            // A card a SPICE directive note wrote is repaired on the note.
            (
                Some(rspice_simulation::netlist_gen::DirectiveNoteLine {
                    cell_view: Some(cell_view),
                    note,
                    line,
                }),
                _,
            ) => PreflightRemediation::Drawing {
                cell_view: cell_view.clone(),
                object: crate::state::DrawnObject::Note {
                    id: *note,
                    line: *line,
                },
            },
            (_, Some(PreparationSubject::RunSet { dimension_id })) => {
                PreflightRemediation::RunSet {
                    dimension: dimension_id.clone(),
                    mode,
                }
            }
            (_, Some(PreparationSubject::Outputs)) => {
                PreflightRemediation::SavedOutput { name: None }
            }
            _ => preparation_remediation(error.stage(), error.line()),
        },
    }
}

/// The check a refusal about a corner or sweep stands under, and what it asks.
const ROWS_CHECK: &str = "Corners & sweeps";
const ROWS_REQUIRED: &str = "Give every corner and sweep values that make points to run";

/// The blocker for a value of the corners and sweeps that the engine cannot
/// build the design with, on the row that sets it where there is one.
fn row_value_issue(message: &str, dimension: Option<&str>) -> PreflightIssue {
    PreflightIssue {
        check: ROWS_CHECK.to_owned(),
        headline: None,
        observed: message.to_owned(),
        required: Some(ROWS_REQUIRED.to_owned()),
        remediation: PreflightRemediation::RunSet {
            dimension: dimension.map(str::to_owned),
            mode: rspice_simulation_contract::run_set::RunMode::SweepsAndCorners,
        },
    }
}

/// What the preparation said of the run and went on past: `message`, with the
/// page that changes it where it names one.
pub(crate) fn prepared_advisory(message: String) -> PreflightAdvisory {
    let remediation = rspice_simulation::monte_carlo::NOTHING_VARIES
        .contains(&message.as_str())
        .then_some(PreflightRemediation::RunSet {
            dimension: None,
            mode: rspice_simulation_contract::run_set::RunMode::MonteCarlo,
        });
    PreflightAdvisory {
        remediation,
        ..PreflightAdvisory::from(message)
    }
}

/// That the run solves `analyses` and keeps no waveform of them: the test
/// saves only its outputs, and none is read from these. It opens the
/// Outputs page, where either is changed.
fn unsaved_analyses(
    model: &Model,
    analyses: &[crate::product::AnalysisInstanceId],
) -> Option<PreflightAdvisory> {
    let plan = model.sim_setup.stable_analysis_plan().ok()?;
    let names = plan
        .instances()
        .iter()
        .enumerate()
        .filter(|(_, instance)| analyses.contains(&instance.id()))
        .filter_map(|(index, _)| plan.instance_list_label(index))
        .collect::<Vec<_>>();
    if names.is_empty() {
        return None;
    }
    let of_them = if names.len() == 1 { "its" } else { "their" };
    Some(PreflightAdvisory {
        message: format!(
            "No output is read from {}. Save is set to {}, so the run keeps none of {of_them} \
             waveforms.",
            test_stimuli::in_words(&names),
            OutputSelectionMode::ExplicitOnly.label()
        ),
        remediation: Some(PreflightRemediation::SavedOutput { name: None }),
        about: ("unsaved-analyses", plan.id().to_string()),
    })
}

/// What a prepared run's report authorizes, if the engine refuses nothing.
/// Its target says how many of its tasks may solve at once: the machine's
/// pool, no more than the reader's Simultaneous tasks.
fn contract_of(
    metadata: crate::simulation::execution::PreparedRunMetadata,
    simultaneous_tasks: Option<usize>,
) -> PreparedPreflightContract {
    let cores =
        crate::simulation::execution::ExecutionTargetCapabilities::current().max_parallel_tasks();
    let width = usize::try_from(cores)
        .unwrap_or(usize::MAX)
        .min(simultaneous_tasks.unwrap_or(usize::MAX));
    PreparedPreflightContract {
        snapshot_digest: metadata.snapshot_digest,
        source_digest: metadata.source_digest,
        receipt_digest: metadata.receipt_digest,
        receipt_label: metadata.receipt_label,
        analysis_ids: metadata.analysis_ids,
        task_count: metadata.task_count,
        saved_output_contract_count: metadata.saved_output_contract_count,
        pvt_point_count: metadata.pvt_point_count,
        target: crate::simulation::execution::pool_words(width),
        save_policy: metadata.save_policy,
        model_identity_count: metadata.model_identity_count,
        memory_warning: metadata.memory_warning,
    }
}

/// Finish the pass whose run the worker was preparing and checking, once it
/// has a verdict. Called once per frame; does nothing while the worker runs.
///
/// A stop the reader asked for since the last frame is applied first, so a
/// verdict that lands in between authorizes nothing.
///
/// A pass whose run is no longer wanted — an edit since the press dropped the
/// retained run, or another preparation replaced it — authorizes nothing. Its
/// findings are still published, against the inputs as they stood at the
/// press, so they read as stale rather than as current.
pub fn poll(state: &mut impl RunHost, controller: &mut SimulationController) {
    publish_stopped_design_checks(state, controller);
    if state.runs_mut().preflight.take_check_cancel_request() {
        cancel(state, controller);
        return;
    }
    let Some(check) = state.runs_mut().preflight.checking.as_ref() else {
        // A pass whose state was dropped — a replaced session — has nothing
        // left to finish.
        controller.cancel_preflight();
        return;
    };
    if controller.preflight_stage().is_none() {
        // The controller dropped the worker: the design was replaced under it.
        let queue = check.queue;
        state.runs_mut().preflight.checking = None;
        report_stopped(
            state.model_mut(),
            "the design was replaced while it was checked",
            queue,
        );
        return;
    }
    let Some(PreflightOutcome {
        local,
        verdict,
        current: retained,
        moved,
    }) = controller.poll_preflight(&*state)
    else {
        return;
    };
    let Some(PreflightCheck {
        report: pressed,
        queue,
        inputs_at_press,
    }) = state
        .runs_mut()
        .preflight
        .checking
        .take()
        .map(|check| *check)
    else {
        return;
    };
    // The report the worker's checks collected replaces the one the press
    // left, which holds only the revisions it inspected, and the design check
    // they ran joins the session's findings, unless the design has moved
    // since the press. Either way the pass decides nothing once what the run
    // reads has moved, whatever the verdict: an edit to the rules moves none
    // of the revisions the report names.
    let (mut report, design_stands) = match local {
        Some(LocalChecks {
            report,
            model_files,
            design_check,
        }) => {
            state.model_mut().hold_model_files_looked_at(model_files);
            (report, publish_design_check(state, design_check))
        }
        None => (pressed, true),
    };
    let design_stands = design_stands && moved.is_none();
    let mut converters = Vec::new();
    match verdict {
        PreflightVerdict::Blocked => {}
        PreflightVerdict::NotPrepared(error) => {
            state
                .model_mut()
                .keep_refused_veriloga(error.refused_modules());
            report
                .blockers
                .extend(unprepared_issues(state.model(), &error, &|limit| {
                    state.resource_refusal(limit)
                }));
        }
        PreflightVerdict::Checked {
            mut metadata,
            refusals,
            converters: built,
        } => {
            converters = engine_refusals::checked_converters(state.model(), &built);
            report.advisories.extend(
                std::mem::take(&mut metadata.advisories)
                    .into_iter()
                    .map(prepared_advisory),
            );
            report
                .advisories
                .extend(unsaved_analyses(state.model(), &metadata.unsaved_analyses));
            // A run that needs more memory than is free is a warning the
            // report states with its numbers.
            report.advisories.extend(
                metadata
                    .memory_warning
                    .map(|warning| PreflightAdvisory::from(warning.message())),
            );
            let refused = engine_refusals::engine_refusal_issues(state.model(), &refusals);
            if refused.is_empty() {
                let cap = state.model().preferences.simultaneous_tasks();
                report.prepared = Some(contract_of(*metadata, cap));
            } else {
                report.blockers.extend(refused);
            }
        }
        PreflightVerdict::NoVerdict => report.blockers.push(engine_refusals::no_verdict_issue()),
    }
    let (topology_root, topology_revision, topology_closure) =
        state.model().configured_topology_revision();
    // A rule deck or a waiver edited while the decks were built moves none
    // of those revisions, and the dispatch refuses the run over it. So a run
    // the pass would authorize is held to what its dispatch holds it to: the
    // inputs captured at the press, the design-check rules among them.
    let unedited = report.is_current_for(
        state.model().workspace.content.project.revision().get(),
        &topology_root,
        topology_revision,
        &topology_closure,
        state.model().active_plan_revision(),
    ) && (report.prepared.is_none() || controller.retained_run_is_current(state));
    if retained && unedited && design_stands {
        conclude(
            state,
            controller,
            report,
            converters,
            inputs_at_press,
            queue,
        );
    } else {
        if retained {
            // The run was retained as the one checked, but the design it was
            // prepared from has moved: it authorizes nothing now.
            controller.clear_prepared_run();
        }
        let moved = moved.unwrap_or(UNNAMED_CHANGE);
        conclude_stale(state.model_mut(), report, inputs_at_press, queue, moved);
    }
}

/// Stop the pass whose run the worker is preparing or checking. Nothing it
/// found is published, and the run it was checking is not authorized.
fn cancel(state: &mut impl RunHost, controller: &mut SimulationController) {
    let Some(check) = state.runs_mut().preflight.checking.take() else {
        return;
    };
    controller.cancel_preflight();
    controller.clear_prepared_run();
    state.model_mut().record(
        LogSeverity::Warning,
        LogSource::Studio,
        stopped_line("you stopped it", check.queue),
    );
}

/// The Console line of a check that stopped before it decided, for `why`:
/// nothing ran, and a Run press is told so.
fn stopped_line(why: &str, queue: bool) -> String {
    if queue {
        format!("Check stopped: {why}. Nothing was run.")
    } else {
        format!("Check stopped: {why}.")
    }
}

/// What changed under a check when nothing it captured names it: an edit
/// that dropped the run itself.
const UNNAMED_CHANGE: &str = "the design";

/// A pass whose run is no longer the one retained: its findings are
/// published against the inputs it checked, and nothing is authorized or
/// queued. The report is not retained — whatever moved the run has already
/// said what the session's report is. `moved` names what changed.
fn conclude_stale(
    model: &mut Model,
    mut report: PreflightReport,
    inputs_at_press: Option<crate::product::ContentDigest>,
    queue: bool,
    moved: &str,
) {
    report.prepared = None;
    if let Some(inputs_at_press) = inputs_at_press {
        model.publish_dispatch_diagnostics_against(&report, inputs_at_press);
    }
    report_stopped(
        model,
        &format!("{moved} changed while the check ran"),
        queue,
    );
}

/// Say, in one notice, that the pass a press of Run or Check started
/// stopped for `why` before it finished: what was pressed did not happen,
/// and only a notice reaches a reader who has the Console closed.
fn report_stopped(model: &mut Model, why: &str, queue: bool) {
    let (title, ending) = if queue {
        ("Run did not start", " Nothing was run. Press Run again.")
    } else {
        ("Check did not finish", " Press Check again.")
    };
    let mut why = why.chars();
    let why = why.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(why).collect()
    });
    model.report_warning(title, format!("{why}.{ending}"));
}

/// Retain a finished pass's report, publish what it found, say what it
/// decided, and queue the run when the press asked for one and the report
/// authorizes it.
fn conclude(
    state: &mut impl RunHost,
    controller: &mut SimulationController,
    report: PreflightReport,
    converters: Vec<super::app_state::run_preflight::CheckedConverters>,
    inputs_at_press: Option<crate::product::ContentDigest>,
    queue: bool,
) {
    if report.prepared.is_none() {
        controller.clear_prepared_run();
    }
    let current_plan = state.model().active_plan_revision();
    let (topology_root, topology_revision, topology_closure) =
        state.model().configured_topology_revision();
    let blocked = !report.is_runnable_for(
        state.model().workspace.content.project.revision().get(),
        &topology_root,
        topology_revision,
        &topology_closure,
        current_plan,
    );
    // A check that passed says nothing: the run it allows says it started.
    // One that found problems says how many, and where they are listed.
    let message = blocked.then(|| {
        let problems = report.blockers.len();
        let counted = format!("{problems} problem{}", if problems == 1 { "" } else { "s" });
        if queue {
            format!("Check found {counted}. Nothing was run; see Problems.")
        } else {
            format!("Check found {counted}; see Problems.")
        }
    });

    // Retained before its findings are published: the findings stand only
    // while the report they came from does, and that is part of what their
    // digest is taken over.
    state.runs_mut().preflight.report = Some(report.clone());
    state.runs_mut().preflight.converters = converters;
    match inputs_at_press {
        Some(inputs_at_press) => state
            .model_mut()
            .publish_dispatch_diagnostics_against(&report, inputs_at_press),
        None => {
            let facts = state.slot_facts();
            state
                .model_mut()
                .publish_dispatch_diagnostics(&report, facts);
        }
    }
    // An event, at the severity of the pass rather than of its findings: the
    // findings are records on the Problems page, and this says what the
    // pass decided.
    if let Some(message) = message {
        state
            .model_mut()
            .record(LogSeverity::Warning, LogSource::Studio, message);
    }
    // What the run will drive otherwise than drawn is information in the
    // summary, with no mark and no count on Problems.
    if let Some(facts) = test_stimuli::stimulus_facts(state.model()) {
        state
            .model_mut()
            .record(LogSeverity::Info, LogSource::Plan, facts);
    }
    // The Problems page says only that an analysis is damaged; the developer
    // log keeps exactly how, keys included, which the Console never shows.
    if blocked {
        let damage = state
            .model()
            .sim_setup
            .stable_analysis_plan()
            .map(rspice_simulation_contract::plan_dependency::damage_details)
            .unwrap_or_default();
        for detail in damage {
            log::warn!("damaged analysis in the saved test: {detail}");
        }
    }

    if blocked {
        state.show_problem_findings();
    } else if queue {
        queue_retained_run(state);
    }
}

/// Queue a retained authorized report only while every revision it names is
/// still current. A run that needs more memory than the machine has free is
/// held instead, for the reader to run anyway or stop, and so is one that
/// may write more than its results drive has above the reserve.
pub fn queue_retained_run(state: &mut impl RunHost) -> bool {
    if !retained_run_is_runnable(&*state) {
        return false;
    }
    let needs = state
        .runs()
        .preflight
        .report
        .as_ref()
        .and_then(|report| report.prepared.as_ref()?.memory_warning);
    match needs {
        Some(warning) => hold_for_memory(state, warning),
        None => queue_unless_short_of_disk(state),
    }
    true
}

/// Run anyway: queue the run held for memory or for disk space, the run the
/// retained report authorizes, as Run queues it, or start the enabled tests
/// held. What is let past the memory warning is weighed against the disk
/// next, and may be held again for it. What was held, where it is still
/// authorized; the caller keeps the project's unsaved work as an autosave
/// before the run dispatches.
pub fn run_held_run_anyway(
    state: &mut impl RunHost,
    controller: &mut SimulationController,
) -> Option<HeldRun> {
    let for_memory = state.runs().preflight.held_for_memory.is_some();
    let held = state.runs_mut().preflight.take_held_run()?;
    match held {
        HeldRun::Tests => {
            super::enabled_tests::run_held_tests_anyway(state, controller, for_memory);
        }
        HeldRun::Plan if !retained_run_is_runnable(&*state) => return None,
        HeldRun::Plan if for_memory => queue_unless_short_of_disk(state),
        HeldRun::Plan => state.queue_run_set(),
    }
    Some(held)
}

/// The warning for a run of `model` that writes at most `bytes`, where that
/// is more than its results drive has above the reserve and no cap on what a
/// run keeps stops it before.
pub(super) fn disk_warning(
    model: &Model,
    bytes: u64,
) -> Option<rspice_simulation::execution::run_disk::DiskWarning> {
    let cap = model.run_retention().cap(cfg!(target_arch = "wasm32"));
    rspice_simulation::execution::run_disk::DiskWarning::of(
        bytes,
        rspice_simulation::execution::run_disk::results_drive(),
        model.preferences.disk_reserve_bytes(),
    )
    .filter(|warning| warning.waits_under(cap))
}

/// Queue the retained run, unless the most it may write is more than its
/// results drive has above the reserve: then hold it for Run anyway or Stop.
/// Never refused for it: a run that reaches the reserve pauses.
fn queue_unless_short_of_disk(state: &mut impl RunHost) {
    let model = state.model();
    let warning =
        SimulationController::run_size_bound(model).and_then(|bytes| disk_warning(model, bytes));
    match warning {
        Some(warning) => hold_for_disk(state, warning),
        None => state.queue_run_set(),
    }
}

/// Hold the run the retained report authorizes, which may write more than
/// its results drive has above the reserve (`warning`): nothing of it
/// dispatches until the reader runs it anyway or stops it.
fn hold_for_disk(
    state: &mut impl RunHost,
    warning: rspice_simulation::execution::run_disk::DiskWarning,
) {
    let plan = state
        .model()
        .sim_setup
        .active_plan_name()
        .as_str()
        .to_owned();
    state.model_mut().record(
        LogSeverity::Warning,
        LogSource::Run,
        format!("{plan}: {}", warning.message()),
    );
    let preflight = &mut state.runs_mut().preflight;
    preflight.held_for_disk = Some(warning);
    preflight.held_run = HeldRun::Plan;
    state.show_held_run();
}

/// Hold the run the retained report authorizes, which needs more memory
/// than the machine has free (`warning`): nothing of it dispatches until the
/// reader runs it anyway or stops it. The reader is brought to where the
/// band above the plan asks; the log keeps what it said.
fn hold_for_memory(
    state: &mut impl RunHost,
    warning: rspice_simulation::execution::run_memory::MemoryWarning,
) {
    let plan = state
        .model()
        .sim_setup
        .active_plan_name()
        .as_str()
        .to_owned();
    state.model_mut().record(
        LogSeverity::Warning,
        LogSource::Run,
        format!("{plan}: {}", warning.message()),
    );
    let preflight = &mut state.runs_mut().preflight;
    preflight.held_for_memory = Some(warning);
    preflight.held_run = HeldRun::Plan;
    state.show_held_run();
}

/// Whether the retained report authorizes a run while every revision it
/// names is still current.
fn retained_run_is_runnable(state: &impl RunHost) -> bool {
    // Asked first, because the design's revisions are not cheap on a large
    // design and a press after an edit finds no report to weigh them against.
    let Some(report) = state.runs().preflight.report.as_ref() else {
        return false;
    };
    let model = state.model();
    let (topology_root, topology_revision, topology_closure) = model.configured_topology_revision();
    report.is_runnable_for(
        model.workspace.content.project.revision().get(),
        &topology_root,
        topology_revision,
        &topology_closure,
        model.active_plan_revision(),
    )
}

/// The report a pass over `state` collects, the configured design checked
/// first as the pass checks it.
#[cfg(any(test, feature = "test-support"))]
pub fn collect_report(state: &(impl RunHost + Clone)) -> PreflightReport {
    let mut state = state.clone();
    let root = state.model().plan_root_reference();
    let _ = state.ensure_design_check(root);
    state.model_mut().look_at_model_files();
    collect(state.model(), state.slot_facts()).expect("only a run's worker is told to stop")
}

/// The one blocker that stands for the configured root's design-rule errors.
///
/// One, not one per finding: the findings themselves are published by the
/// design-rule producer, under the identities the Check command gives them,
/// and listing them again as blockers is what made the page state each one
/// twice. This says the run cannot start because of them, and its route
/// leads to them.
fn design_rule_blocker(
    root: &crate::state::CellViewRef,
    result: &rspice_design::drc::DrcResult,
) -> Option<PreflightIssue> {
    let summary = result.summary();
    let errors = summary.critical + summary.errors;
    (errors > 0).then(|| PreflightIssue {
        check: "Design checks".to_owned(),
        headline: None,
        observed: format!(
            "{errors} design-rule error{} in {}",
            if errors == 1 { "" } else { "s" },
            root.display_path()
        ),
        required: Some("Correct every error Check design reports".to_owned()),
        remediation: PreflightRemediation::DesignRuleErrors,
    })
}

/// Whether `binding` is of a cell its library no longer holds and `result`
/// lists that as an error at the part that places it. The design-rule blocker
/// then stops the run for it, and a blocker of its own would state it twice.
fn lists_missing_cell(
    model: &Model,
    result: &rspice_design::drc::DrcResult,
    binding: &rspice_design::hierarchy::ResolvedHierarchyBinding,
) -> bool {
    use rspice_design::hierarchy::{find_cell, find_library};

    let placed = binding.placed.as_ref().unwrap_or(&binding.reference);
    let held = find_library(model.library_manager.catalog(), &placed.library)
        .and_then(|library| find_cell(library, &placed.cell))
        .is_some();
    if held {
        return false;
    }
    let Some(instance) = binding
        .occurrences
        .first()
        .and_then(|path| path.segments().last().cloned())
    else {
        return false;
    };
    result.errors().iter().any(|violation| {
        violation.violation_type == rspice_design::drc::DrcViolationType::UnknownComponent
            && matches!(
                &violation.location,
                rspice_design::drc::DrcLocation::Component { name, .. }
                    if name.eq_ignore_ascii_case(&instance)
            )
    })
}

/// `None` once the collection has been told to stop (see
/// [`rspice_design::interrupt`]). It asks between its sections, so a Stop
/// ends it at the next one.
fn unless_stopped() -> Option<()> {
    (!rspice_design::interrupt::interrupted()).then_some(())
}

/// What stops the run and what is said beside it, collected from `model`.
/// `None` once the run's worker has been told to stop.
pub(super) fn collect(model: &Model, facts: SlotFacts) -> Option<PreflightReport> {
    let mut blockers = Vec::new();
    let mut advisories = Vec::new();
    let root_reference = model.plan_root_reference();
    let inspection = model.plan_inspect_design_projection();
    unless_stopped()?;
    let execution_projection = inspection
        .clone()
        .and_then(|projection| projection.into_execution());

    // The design the plan names comes first: a configuration the project no
    // longer holds is the plan's to repair, on its Analyses page, and the
    // projection that fails for it says nothing more.
    let plan_configuration = model
        .workspace
        .plan_configuration_sets(model.sim_setup.design())
        .err();
    if let Some(error) = &plan_configuration {
        blockers.push(PreflightIssue {
            check: "Design".to_owned(),
            headline: None,
            observed: error.to_string(),
            required: Some(
                "Pick a configuration the project holds, or the one used for runs".to_owned(),
            ),
            remediation: PreflightRemediation::SimulationPlan { analysis: None },
        });
    }

    // A cell the project no longer holds is the test's to choose again.
    let gone = model
        .plan_root_refusal()
        .filter(|refusal| matches!(refusal, crate::state::PlanRootRefusal::Gone { .. }));
    match &execution_projection {
        Err(_) if plan_configuration.is_some() => {}
        Err(_) if let Some(gone) = &gone => blockers.push(PreflightIssue {
            check: "Design".to_owned(),
            headline: None,
            observed: gone.run_sentence(),
            required: None,
            remediation: PreflightRemediation::SimulationPlan { analysis: None },
        }),
        // Each cell that does not resolve is a blocker of its own below.
        Err(rspice_design::projection::ConfigurationExecutionPlanError::Unresolved(_)) => {}
        Err(error) => blockers.push(PreflightIssue {
            check: "Design".to_owned(),
            // The chip points at the finding, which Problems states whole.
            headline: Some("The design has an error".to_owned()),
            observed: error.to_string(),
            required: (!matches!(
                error,
                rspice_design::projection::ConfigurationExecutionPlanError::DesignManagement(_)
            ))
            .then(|| "Point the test at a design whose cells all resolve".to_owned()),
            remediation: PreflightRemediation::DesignChecks,
        }),
        Ok(projection)
            if projection
                .root_schematic()
                .is_some_and(|root| root.document().components.is_empty()) =>
        {
            blockers.push(PreflightIssue {
                check: "Design".to_owned(),
                headline: None,
                observed: format!(
                    "The design '{}' the test runs holds no parts.",
                    root_reference.display_path()
                ),
                required: Some("Draw the circuit in the design the test runs".to_owned()),
                remediation: PreflightRemediation::DesignChecks,
            });
        }
        Ok(_) => {}
    }

    let hierarchy_bindings = inspection.as_ref().map_or(&[][..], |projection| {
        projection.hierarchy_resolution().bindings.as_slice()
    });
    // Check Design's own receipt for the design the test runs: the
    // configuration and the waivers the page states its findings under.
    let design_check = execution_projection
        .is_ok()
        .then(|| model.current_design_check(&root_reference, CheckScope::Design, facts))
        .flatten();
    for binding in hierarchy_bindings
        .iter()
        .filter(|binding| !binding.status.is_resolved())
        .filter(|binding| {
            !design_check.is_some_and(|result| lists_missing_cell(model, result, binding))
        })
    {
        blockers.push(PreflightIssue {
            check: "Hierarchy".to_owned(),
            headline: Some("The design has an error".to_owned()),
            observed: binding.why_unresolved(),
            required: Some("Bind every placed cell to a view that can run".to_owned()),
            remediation: PreflightRemediation::DesignChecks,
        });
    }
    for binding in hierarchy_bindings
        .iter()
        .filter(|binding| binding.used_review_fallback)
    {
        advisories.push(PreflightAdvisory::about(
            "configuration-fallback",
            binding.reference.key(),
            format!(
                "Configuration fallback reviewed for {} at {}",
                binding.reference.display_path(),
                binding.occurrences.summary()
            ),
        ));
    }
    // A warning is a resolved binding the configuration honours differently
    // than it reads. It blocks nothing — the run will proceed — but starting
    // one without saying so leaves the author reading a policy the executed
    // hierarchy does not follow.
    for binding in hierarchy_bindings {
        for warning in &binding.warnings {
            advisories.push(PreflightAdvisory::about(
                "configuration-warning",
                format!("{}:{warning}", binding.reference.key()),
                format!(
                    "Configuration warning for {}: {warning}",
                    binding.reference.display_path()
                ),
            ));
        }
    }

    unless_stopped()?;
    if execution_projection.is_ok() {
        if let Some(result) = design_check {
            blockers.extend(design_rule_blocker(&root_reference, result));
        } else {
            blockers.push(PreflightIssue {
                check: "Design checks".to_owned(),
                headline: None,
                observed: "The design checks did not finish on this design.".to_owned(),
                required: Some("Run Check design on the design the test runs".to_owned()),
                remediation: PreflightRemediation::DesignChecks,
            });
        }
    }

    // Each analysis is checked at the numbers its fields give.
    let settings = model.settings_in_force();
    match settings.stable_analysis_plan() {
        Err(error) => blockers.push(PreflightIssue {
            check: "Analyses".to_owned(),
            headline: None,
            observed: error,
            required: Some("Open a test whose analyses load, or make a new one".to_owned()),
            remediation: PreflightRemediation::SimulationPlan { analysis: None },
        }),
        Ok(plan) => {
            unless_stopped()?;
            let design_names = model.design_names();
            unless_stopped()?;
            let variables: Vec<String> = model
                .variables_of_test(plan.id())
                .iter()
                .map(|variable| variable.name.clone())
                .collect();
            for issue in plan.validation_issues() {
                let (headline, required) = plan_issue_change(plan, &issue);
                // A finding a field of the analysis's form fixes, as what it
                // uses, opens the page on that field.
                let analysis = issue_analysis(&issue);
                let remediation = match analysis.and_then(|id| {
                    rspice_simulation_contract::plan_dependency::issue_field(plan, &issue, id)
                        .map(|field| (id, field))
                }) {
                    Some((analysis, field)) => PreflightRemediation::AnalysisField {
                        analysis,
                        field: field.to_owned(),
                    },
                    None => PreflightRemediation::SimulationPlan { analysis },
                };
                blockers.push(PreflightIssue {
                    check: "Analyses".to_owned(),
                    headline,
                    observed: rspice_simulation_contract::plan_dependency::issue_sentence(
                        plan, &issue,
                    ),
                    required: Some(required),
                    remediation,
                });
            }
            for instance in plan
                .instances()
                .iter()
                .filter(|instance| instance.enabled())
            {
                // Every field the analysis refuses is a finding of its own,
                // and one about a field opens the page on that field.
                for refusal in settings.refusals(instance.id()) {
                    let (headline, required) = field_finding(instance.display_name(), &refusal);
                    let remediation = match refusal.field {
                        Some(field) => PreflightRemediation::AnalysisField {
                            analysis: instance.id(),
                            field: field.to_owned(),
                        },
                        None => PreflightRemediation::SimulationPlan {
                            analysis: Some(instance.id()),
                        },
                    };
                    // A value that does not read is named by its analysis
                    // and its field, as the headline names it: "Transient
                    // stop time: enter a value." Any other refusal says the
                    // analysis's row sentence, which opens with a capital
                    // since no field stands above it.
                    let title = rspice_simulation_contract::plan_dependency::analysis_title(
                        plan,
                        instance.id(),
                    );
                    let observed = match &refusal.unread {
                        Some(unread) => format!("{title} {}: {}", unread.name, unread.error),
                        None => format!("{title}: {}", capitalised(&refusal.reason)),
                    };
                    blockers.push(PreflightIssue {
                        check: "Analyses".to_owned(),
                        headline,
                        observed,
                        required: Some(required),
                        remediation,
                    });
                }
                // A name the analysis gives to a net, a part, a source or a
                // probe the design does not hold fails the run; it is refused
                // here, by field, in the words the field itself shows.
                let placed_ports = if matches!(instance.draft(), AnalysisDraft::SParameter(_)) {
                    rspice_design::rf_ports::rf_ports(model.testbench()).len()
                } else {
                    0
                };
                for stale in
                    stale_design_names(&design_names, instance.draft(), placed_ports, &variables)
                {
                    blockers.push(PreflightIssue {
                        check: "Analyses".to_owned(),
                        headline: Some(stale.reason.clone()),
                        observed: format!(
                            "{}, {}: {}.",
                            rspice_simulation_contract::plan_dependency::analysis_title(
                                plan,
                                instance.id()
                            ),
                            stale.label,
                            stale.reason
                        ),
                        required: Some(format!(
                            "Change {} to name {} in {}, or pick one on the schematic",
                            stale.label,
                            stale.thing,
                            design_names.design()
                        )),
                        remediation: PreflightRemediation::AnalysisField {
                            analysis: instance.id(),
                            field: stale.label.to_owned(),
                        },
                    });
                }
            }
        }
    }

    unless_stopped()?;
    blockers.extend(limits_of_no_device(model));

    unless_stopped()?;
    // A choice that cannot be in force stops the run. One in force is not a
    // finding: the check's summary says it.
    blockers.extend(test_stimuli::stimulus_findings(model));

    unless_stopped()?;
    let files_stop_the_run = model_file_findings(model, &mut blockers, &mut advisories);
    unless_stopped()?;

    // A model file that stops the run has said why on its own row, and the
    // sources it leaves unsealed would only say it again.
    if !files_stop_the_run && let Err(error) = model.run_reference_model_cards() {
        // The sentence names the file; the finding opens the test's Models
        // page, where each file's section is chosen.
        blockers.push(PreflightIssue {
            check: "Models".to_owned(),
            headline: None,
            observed: error,
            required: Some(
                "Choose a section for each model file on the test's Models page".to_owned(),
            ),
            remediation: PreflightRemediation::PlanModels { library: None },
        });
    }

    unless_stopped()?;
    advisories.extend(unknown_output_signals(model));
    unless_stopped()?;
    let (unmeasured, acceptance) = specification_findings(model);
    blockers.extend(unmeasured);
    advisories.extend(acceptance);
    unless_stopped()?;

    Some(inspected(model, blockers, advisories))
}

/// The report of a pass over `model` that found `blockers` and `advisories`,
/// stamped with the revisions of the design and the plan it inspected.
fn inspected(
    model: &Model,
    blockers: Vec<PreflightIssue>,
    advisories: Vec<PreflightAdvisory>,
) -> PreflightReport {
    let simulation_plan = model.active_plan_revision();
    let (topology_root, topology_revision, topology_closure) = model.configured_topology_revision();
    PreflightReport {
        project_revision: model.workspace.content.project.revision().get(),
        topology_root,
        topology_revision,
        topology_closure,
        simulation_plan_id: simulation_plan.map(|(id, _)| id),
        simulation_plan_revision: simulation_plan.map(|(_, revision)| revision),
        blockers,
        advisories,
        prepared: None,
    }
}

/// Each model file the test lists that a run cannot read as the test asks,
/// in the words its row on the Models page says, opening that row: its
/// status, in the words every place that lists the file says it in, or the
/// section it picks that the file does not declare. A ticked file stops the
/// run; an unticked one is left out of it, so it is only said. A linked file
/// that changed on disk is read as it is now, and the run log says so, so it
/// is not a finding. Returns whether any stops the run.
fn model_file_findings(
    model: &Model,
    blockers: &mut Vec<PreflightIssue>,
    advisories: &mut Vec<PreflightAdvisory>,
) -> bool {
    use rspice_app_state::workbench::app_state::model::ModelFileMark;

    let mut stops = false;
    let choices = &model.sim_setup.model_file_choices;
    for library in model.model_library_manager.lookup_order() {
        let status = model
            .model_file_status(&library.name)
            .filter(|status| status.mark() == ModelFileMark::Error);
        let section = model.plan_model_section_missing(&library.name, choices);
        let (words, required) = match (&status, section) {
            (Some(status), _) => (
                format!("{} ({})", status.label(), status.detail()),
                "Choose the file with the Locate\u{2026} button on the test's Models page, or untick \
                 its row",
            ),
            (None, Some(section)) => (
                format!("Section {section} is not in this file"),
                "Choose a section the file declares on the test's Models page",
            ),
            (None, None) => continue,
        };
        let file = model.plan_model_file(&library.name);
        let remediation = PreflightRemediation::PlanModels {
            library: Some(library.name.clone()),
        };
        if !rspice_app_state::state::model_library::reads_model_file(choices, &library.name) {
            advisories.push(PreflightAdvisory {
                message: format!(
                    "{file}: {}. Its row is unticked, so the run leaves it out.",
                    words
                ),
                remediation: Some(remediation),
                about: ("model file", library.name.to_ascii_lowercase()),
            });
            continue;
        }
        stops = true;
        blockers.push(PreflightIssue {
            check: "Models".to_owned(),
            headline: None,
            observed: format!("{file}: {words}"),
            required: Some(required.to_owned()),
            remediation,
        });
    }
    redefined_cards(model, blockers) || stops
}

/// One blocker for each two sections of a model file read together that
/// define one card, each with its own text: two chosen on the Models card,
/// or two one point of the run set reads. A run would hold two definitions
/// of the card's name, which Spectre refuses as a redefined model. Each pair
/// is said once, by its first card and how many more there are, never once a
/// card.
fn redefined_cards(model: &Model, blockers: &mut Vec<PreflightIssue>) -> bool {
    let clashes = model.section_clashes();
    for clash in clashes.iter() {
        // The file named alone, as the Models card names it.
        let path = model.plan_model_file(&clash.library);
        let file = path.rsplit(['/', '\\']).next().unwrap_or(&path);
        blockers.push(PreflightIssue {
            check: "Models".to_owned(),
            headline: None,
            observed: clash.sentence(file),
            required: Some("Read sections of a model file that define each card once".to_owned()),
            remediation: match &clash.run_set_row {
                Some(row) => PreflightRemediation::RunSet {
                    dimension: Some(row.clone()),
                    mode: model.sim_setup.run_set.mode,
                },
                None => PreflightRemediation::PlanModels {
                    library: Some(clash.library.clone()),
                },
            },
        });
    }
    !clashes.is_empty()
}

/// Each saved output that names a node or part the design does not hold,
/// opening its row. The run goes on and writes what that output can find, so
/// it is said rather than refused.
fn unknown_output_signals(model: &Model) -> Vec<PreflightAdvisory> {
    let Ok(plan) = model.sim_setup.stable_analysis_plan() else {
        return Vec::new();
    };
    let Some(payload) = model.workspace.content.plan_data(plan.id()) else {
        return Vec::new();
    };
    let Ok(occurrences) = model.simulation_occurrence_nets() else {
        return Vec::new();
    };
    let design = model.plan_root_reference().cell;
    payload
        .saved_outputs
        .iter()
        .filter_map(|output| {
            let reason = rspice_simulation::output_contract::selection::unknown_signal(
                output,
                &occurrences,
                &design,
            )?;
            Some(PreflightAdvisory {
                message: format!("Output {}: {reason}", output.name),
                remediation: Some(PreflightRemediation::SavedOutput {
                    name: Some(output.name.clone()),
                }),
                about: ("unknown-output-signal", output.id.to_string()),
            })
        })
        .collect()
}

/// Why the plan's output `output` has a value in none of the analyses that
/// will run: the plan no longer holds it, or no enabled analysis it applies
/// to holds the axis its expression measures.
fn unread_output(
    plan: &crate::simulation::plan::SimulationPlan,
    payload: &crate::state::SimulationPlanPayload,
    output: crate::product::SavedOutputId,
) -> Option<String> {
    let Some(output) = payload
        .saved_outputs
        .iter()
        .find(|saved| saved.id == output)
    else {
        return Some("the output it limits is no longer in the test".to_owned());
    };
    let chosen = matches!(
        output.compatible_analyses,
        crate::state::SavedOutputCompatibility::Chosen { .. }
    );
    output.expression_domain().unread_by(
        &output.name,
        plan.instances()
            .iter()
            .filter(|instance| {
                instance.enabled() && (!chosen || output.compatible_analyses.chooses(instance.id()))
            })
            .map(|instance| instance.kind().canonical_kind().result_analysis_type()),
    )
}

/// What the active plan's specifications ask of the run set that it does not
/// hold, each opening Verify's Specifications view on the row it is about.
///
/// A specification whose authored measurement no enabled analysis takes, or
/// whose output no enabled analysis gives a value ("bw needs an AC
/// analysis"), is a blocker: preparation would stop the run with the same
/// sentence, after building everything before it, and a finding whose remedy
/// is the run set or the specification belongs where the specification is.
/// One that reads a measurement from an analysis the run set leaves
/// disabled, one whose limit is in a unit its output does not read in, and a
/// Monte Carlo yield gate with no Monte Carlo analysis to judge, are
/// advisories: the run is sound, and the sheet will say what it could not
/// judge.
fn specification_findings(model: &Model) -> (Vec<PreflightIssue>, Vec<PreflightAdvisory>) {
    use crate::state::MonteCarloSpecificationGate;
    use rspice_simulation::netlist_preparation::measurements::append_to_generated_source;

    let mut blockers = Vec::new();
    let mut advisories = Vec::new();
    // A plan that will not load is the plan check's finding, reported above.
    let Ok(plan) = model.sim_setup.stable_analysis_plan() else {
        return (blockers, advisories);
    };
    let Some(payload) = model.workspace.content.plan_data(plan.id()) else {
        return (blockers, advisories);
    };
    let enabled: std::collections::HashMap<_, _> = plan
        .instances()
        .iter()
        .filter(|instance| instance.enabled())
        .map(|instance| (instance.id(), instance.draft()))
        .collect();
    for definition in &payload.specification_definitions {
        let row = || PreflightRemediation::Specification {
            measurement: Some(definition.measurement.clone()),
        };
        if let Some(output) = definition.output {
            if let Some(observed) = unread_output(plan, payload, output) {
                blockers.push(PreflightIssue {
                    check: "Specification measurement".to_owned(),
                    headline: None,
                    observed,
                    required: Some(
                        "An enabled analysis that gives each limited output a value".to_owned(),
                    ),
                    remediation: row(),
                });
            } else if let Some(why) = unit_unlike_its_outputs(payload, output, definition) {
                advisories.push(PreflightAdvisory {
                    message: format!("The run cannot judge {}. {why}", definition.measurement),
                    remediation: Some(row()),
                    about: ("specification-unit", definition.measurement.clone()),
                });
            }
        } else if definition.define_measurement {
            // The engine's own test of an authored card against the analyses
            // that will run, on a deck that holds nothing else.
            if let Err(error) =
                append_to_generated_source(".end\n", std::slice::from_ref(definition), &enabled)
            {
                blockers.push(PreflightIssue {
                    check: "Specifications".to_owned(),
                    headline: None,
                    observed: error.message().to_owned(),
                    required: Some(
                        "Switch on an analysis that takes each specification's measurement"
                            .to_owned(),
                    ),
                    remediation: row(),
                });
            }
        } else if let Some(producer) = definition.producing_analysis
            && !enabled.contains_key(&producer)
        {
            let analysis = plan
                .instance(producer)
                .map_or("an analysis the test no longer holds", |instance| {
                    instance.display_name()
                });
            advisories.push(PreflightAdvisory {
                message: format!(
                    "'{}' is measured by {analysis}, which this run does not run; it will \
                     be reported not measured",
                    definition.measurement
                ),
                remediation: Some(row()),
                about: ("unmeasured-specification", definition.measurement.clone()),
            });
        }
    }
    // Only a Monte Carlo run draws the trials the gate is judged over.
    let mode = model.sim_setup.run_set.mode;
    if let MonteCarloSpecificationGate::YieldAtLeast { percent } =
        payload.specification_policy.monte_carlo
        && mode != rspice_simulation_contract::run_set::RunMode::MonteCarlo
    {
        advisories.push(PreflightAdvisory {
            message: format!(
                "The test accepts a Monte Carlo yield of at least {percent}%, but Run uses {}, \
                 which draws no trials to judge it",
                mode.label()
            ),
            // With no row selected, the view's inspector is the plan's
            // acceptance, where the gate is set.
            remediation: Some(PreflightRemediation::Specification { measurement: None }),
            about: ("monte-carlo-yield-gate", plan.id().to_string()),
        });
    }
    (blockers, advisories)
}

/// Why `definition` cannot be judged by the plan's output `output`, where the
/// unit its expression reads in is known without a run.
fn unit_unlike_its_outputs(
    payload: &crate::state::SimulationPlanPayload,
    output: crate::product::SavedOutputId,
    definition: &crate::state::SpecificationDefinition,
) -> Option<String> {
    let output = payload
        .saved_outputs
        .iter()
        .find(|saved| saved.id == output)?;
    let unit = Some(output.value_unit()).filter(|unit| !unit.is_empty())?;
    let measured = rspice_core::analysis::MeasurementUnit::known(&unit).ok()?;
    rspice_results::specification_verdict::unit_mismatch(&measured, &definition.projected_entry())
}

fn preparation_check_label(stage: crate::simulation::execution::PreparationStage) -> &'static str {
    use crate::simulation::execution::PreparationStage;
    match stage {
        PreparationStage::DesignChecks => "Design checks",
        PreparationStage::SourceChecks => "Sources",
        PreparationStage::AnalysisPlan => "Analyses",
        PreparationStage::ModelBindings => "Models",
        PreparationStage::Netlist => "Netlist",
        PreparationStage::Authorization => "Run",
    }
}

/// What a failure of `stage` asks for that its message does not say. A
/// failure to write the netlist or to read the analyses names what is wrong,
/// and only asking for that to be corrected would tell the reader nothing.
fn preparation_requirement(
    stage: crate::simulation::execution::PreparationStage,
) -> Option<&'static str> {
    use crate::simulation::execution::PreparationStage;
    match stage {
        PreparationStage::DesignChecks => Some("Correct what Check design reports"),
        PreparationStage::SourceChecks => {
            Some("Provide a file that can be read, or correct the line that includes it")
        }
        PreparationStage::ModelBindings => Some("Bind each library to a model file that is found"),
        PreparationStage::AnalysisPlan | PreparationStage::Netlist => None,
        PreparationStage::Authorization => Some("Press Run again"),
    }
}

/// Where a preparation failure is repaired, and — for the netlist stage —
/// exactly where in the deck.
///
/// `line` comes from the failure itself rather than from its wording. A
/// stage that reports no line yields a destination with none, so the row
/// that offers it can tell a located finding from an unlocated one instead
/// of promising a jump it cannot make.
pub fn preparation_remediation(
    stage: crate::simulation::execution::PreparationStage,
    line: Option<usize>,
) -> PreflightRemediation {
    use crate::simulation::execution::PreparationStage;
    match stage {
        // A preparation failure names a stage, not an analysis, so the page
        // opens without moving the selection.
        PreparationStage::AnalysisPlan | PreparationStage::Authorization => {
            PreflightRemediation::SimulationPlan { analysis: None }
        }
        // A model-binding failure is repaired where the test binds its
        // libraries, not by re-running the source checks that reported it.
        PreparationStage::ModelBindings => PreflightRemediation::PlanModels { library: None },
        // A netlist-stage failure is a defect in the deck the run would
        // execute, so it opens the deck. The design checks have already passed
        // by then (that is how the stage got as far as generating a netlist),
        // so running them again would show nothing new.
        PreparationStage::Netlist => PreflightRemediation::NetlistSource { line },
        PreparationStage::DesignChecks | PreparationStage::SourceChecks => {
            PreflightRemediation::DesignChecks
        }
    }
}

/// What an analysis's first field problem reads as in the run chip, and the
/// change it asks for, from the analysis's name and the field's error:
/// "Transient stop time does not read" / "Write a number with a unit, like
/// 5m"; "Stability has no probe" / "Choose the loop's probe to run". An error
/// of a shape not read here keeps its own sentence in the chip.
/// One field of an analysis naming something the design does not hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StaleDesignName {
    /// The field, as its form labels it.
    pub label: &'static str,
    /// What is missing from where: "No net vref in ota2s".
    pub reason: String,
    /// What the field names, with its article: "a net".
    pub thing: &'static str,
}

/// The devices the test's safe operating area limits name and its design does
/// not hold, each once. A transient checks the limits, and fails on such a
/// name. What a part made from a model file holds inside it is not listed
/// with the design's parts, and neither is a part written in a SPICE
/// directive, so a name of either kind is left to the run.
fn limits_of_no_device(model: &Model) -> Vec<PreflightIssue> {
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    use rspice_simulation_contract::design_names::DesignNameKind;

    let (Some(limits), Ok(plan)) = (
        model
            .sim_setup
            .soa_checks
            .as_ref()
            .filter(|limits| limits.is_on()),
        model.sim_setup.stable_analysis_plan(),
    ) else {
        return Vec::new();
    };
    let checked = plan.instances().iter().any(|instance| {
        instance.enabled() && matches!(instance.draft(), AnalysisDraft::Transient(_))
    });
    if !checked {
        return Vec::new();
    }
    let names = model.design_names();
    let mut missing = std::collections::BTreeMap::new();
    for device in limits.devices_checked() {
        let device = device.replace(':', ".");
        let Some(reason) = names.stale(DesignNameKind::Instance, false, &device, &[]) else {
            continue;
        };
        let known = match device.rsplit_once('.') {
            Some((scope, _)) => names
                .offered(DesignNameKind::Instance)
                .iter()
                .filter_map(|part| part.rsplit_once('.'))
                .any(|(holder, _)| holder.eq_ignore_ascii_case(scope)),
            None => !model.written_in_a_directive(&device),
        };
        if known {
            missing.entry(device.to_ascii_lowercase()).or_insert(reason);
        }
    }
    missing
        .into_values()
        .map(|reason| PreflightIssue {
            check: "Safe operating area limits".to_owned(),
            headline: Some(reason.clone()),
            observed: format!("{reason}, which a safe operating area limit names."),
            required: Some(format!(
                "Name a device of {} in the limit, or take the name out",
                names.design()
            )),
            remediation: PreflightRemediation::SoaLimits,
        })
        .collect()
}

/// Every field of `draft` that its mode reads in a design with `placed_ports`
/// RF ports, and that names something `names` does not hold.
pub(crate) fn stale_design_names(
    names: &DesignNames,
    draft: &AnalysisDraft,
    placed_ports: usize,
    variables: &[String],
) -> Vec<StaleDesignName> {
    use rspice_simulation_contract::design_names::DesignNameKind;
    draft
        .read_design_names(placed_ports)
        .into_iter()
        .filter_map(|field| {
            let reason = names.stale(field.kind, field.list, &field.value, variables)?;
            let thing = match field.kind {
                DesignNameKind::Net => "a net",
                DesignNameKind::Signal => "a net or part",
                DesignNameKind::Source => "a source",
                DesignNameKind::Instance => "a part",
                DesignNameKind::Resistor => "a resistor",
                DesignNameKind::Probe => "a loop probe",
                DesignNameKind::Swept => "a source or design variable",
            };
            Some(StaleDesignName {
                label: field.label,
                reason,
                thing,
            })
        })
        .collect()
}

/// A plan finding as the one sentence a refusal states on its own: the
/// analysis, what it lacks and the change, as "Periodic AC needs a periodic
/// steady state; add one above it."
pub(crate) fn plan_issue_line(
    plan: &crate::simulation::plan::SimulationPlan,
    issue: &crate::simulation::plan::AnalysisPlanIssue,
) -> String {
    match plan_issue_change(plan, issue) {
        (Some(headline), change) => format!("{headline}; {}.", in_a_sentence(&change)),
        (None, _) => rspice_simulation_contract::plan_dependency::issue_sentence(plan, issue),
    }
}

/// A setting an analysis refuses, as one sentence: "Floquet stability has
/// no probe; choose the loop's probe to run."
pub(crate) fn field_line(name: &str, refusal: &FieldRefusal) -> String {
    match field_finding(name, refusal) {
        (Some(headline), change) => format!("{headline}; {}.", in_a_sentence(&change)),
        (None, _) => format!(
            "{name} cannot run yet: {}.",
            in_a_sentence(refusal.reason.trim().trim_end_matches('.'))
        ),
    }
}

/// `text` opening with a capital letter, as a sentence that stands on its
/// own does.
fn capitalised(text: &str) -> String {
    let mut characters = text.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

/// `text` as it reads after a semicolon or a colon: "Add one above it" as
/// "add one above it", and "PSS tones" as it is.
fn in_a_sentence(text: &str) -> String {
    let mut characters = text.chars();
    match (characters.next(), characters.next()) {
        (Some(first), Some(second)) if first.is_uppercase() && !second.is_uppercase() => {
            first.to_lowercase().chain(text.chars().skip(1)).collect()
        }
        _ => text.to_owned(),
    }
}

fn field_finding(name: &str, refusal: &FieldRefusal) -> (Option<String>, String) {
    // A value that does not read is headed by its analysis and its field,
    // by the kind of refusal, and says how a value is written.
    if let Some(unread) = &refusal.unread {
        let field = unread.name;
        let headline = match unread.error {
            SpiceValueError::Empty => format!("{name} {field} is empty"),
            SpiceValueError::NotANumber(_)
            | SpiceValueError::UnknownUnit { .. }
            | SpiceValueError::TooLarge => format!("{name} {field} does not read"),
        };
        let change = if field.contains("frequency") {
            "Write a number with a unit, like 10k"
        } else if field.contains("time") || field == "max step" {
            "Write a number with a unit, like 5m"
        } else {
            "Write a number, like 1.5"
        };
        return (Some(headline), change.to_owned());
    }
    let error = refusal.reason.trim().trim_end_matches('.');
    let missing = match error {
        "This analysis has no probe" => Some(("has no probe", "Choose the loop's probe to run")),
        NO_SWEPT_NAME => Some((error, "Choose what to sweep")),
        NO_NESTED_NAME => Some((error, "Choose what the second sweep steps")),
        NO_NOISE_OUTPUT => Some(("has no output node", "Choose the node the noise is read at")),
        NO_NOISE_INPUT => Some((
            "has no input source",
            "Choose the source the noise is referred to",
        )),
        _ => None,
    };
    if let Some((lacks, change)) = missing {
        return (Some(format!("{name} {lacks}")), change.to_owned());
    }
    let Some((field, _)) = error.split_once(": ") else {
        return (
            None,
            "Give every field a value the analysis accepts".to_owned(),
        );
    };
    let field = field.strip_prefix("Bad ").unwrap_or(field).to_lowercase();
    if field.split_whitespace().count() > 3 {
        return (
            None,
            "Give every field a value the analysis accepts".to_owned(),
        );
    }
    (None, format!("Give the {field} a value it accepts"))
}

/// What a plan finding reads as in the run chip, and the change it asks
/// for: "Periodic AC needs a periodic steady state" / "Add one above it".
/// The rest keep their own sentence in the chip.
fn plan_issue_change(
    plan: &crate::simulation::plan::SimulationPlan,
    issue: &crate::simulation::plan::AnalysisPlanIssue,
) -> (Option<String>, String) {
    use crate::simulation::plan::AnalysisPlanIssue;
    use rspice_simulation_contract::plan_dependency::prerequisite_need;
    let name = |id| {
        plan.instance(id)
            .map_or("An analysis", |instance| instance.display_name())
    };
    let needs = |dependent, need: &str| {
        (
            Some(format!("{} needs {need}", name(dependent))),
            "Add one above it".to_owned(),
        )
    };
    match issue {
        AnalysisPlanIssue::MissingPrerequisite {
            dependent,
            prerequisite,
        } => needs(*dependent, prerequisite_need(*prerequisite)),
        // What it used was deleted: it needs one again.
        AnalysisPlanIssue::DanglingDependency { dependent, target } => needs(
            *dependent,
            plan.instance(*dependent)
                .and_then(|instance| {
                    instance
                        .dependencies()
                        .iter()
                        .find(|dependency| dependency.target() == *target)
                })
                .map_or("another analysis", |dependency| {
                    prerequisite_need(dependency.prerequisite())
                }),
        ),
        AnalysisPlanIssue::DisabledDependency { dependent, target } => (
            Some(format!(
                "{} reads {}, which is off",
                name(*dependent),
                name(*target)
            )),
            format!("Switch {} on", name(*target)),
        ),
        _ => (
            None,
            "Switch on what each analysis reads, above it".to_owned(),
        ),
    }
}

/// The analysis a plan finding is about, where it is about one the page can
/// show.
///
/// The same reading of each finding the Analyses page uses to decide which
/// analysis a finding is shown against. A cycle is shown on each of its
/// members, so it opens on the first. A finding about the plan as a whole, a
/// tombstone or a run receipt names no analysis the page lists.
fn issue_analysis(
    issue: &crate::simulation::plan::AnalysisPlanIssue,
) -> Option<crate::product::AnalysisInstanceId> {
    use crate::simulation::plan::AnalysisPlanIssue;
    match issue {
        AnalysisPlanIssue::DuplicateInstanceId { id }
        | AnalysisPlanIssue::ReusedTombstonedId { id }
        | AnalysisPlanIssue::KindDraftMismatch { id, .. }
        | AnalysisPlanIssue::InvalidInstanceRevision { id }
        | AnalysisPlanIssue::InvalidInstanceName { id }
        | AnalysisPlanIssue::DuplicateInstanceName { id, .. }
        | AnalysisPlanIssue::InvalidLifecycle { id, .. } => Some(*id),
        AnalysisPlanIssue::MissingPrerequisite { dependent, .. }
        | AnalysisPlanIssue::UnexpectedDependencyRole { dependent, .. }
        | AnalysisPlanIssue::DuplicateDependencyRole { dependent, .. }
        | AnalysisPlanIssue::SelfDependency { dependent }
        | AnalysisPlanIssue::DanglingDependency { dependent, .. }
        | AnalysisPlanIssue::WrongDependencyKind { dependent, .. }
        | AnalysisPlanIssue::DisabledDependency { dependent, .. }
        | AnalysisPlanIssue::DependencyNotEarlier { dependent, .. }
        | AnalysisPlanIssue::NearerCarrier { dependent, .. }
        | AnalysisPlanIssue::IncompatibleDependencyConfiguration { dependent, .. } => {
            Some(*dependent)
        }
        AnalysisPlanIssue::DependencyCycle { members } => members.first().copied(),
        AnalysisPlanIssue::NoEnabledInstances
        | AnalysisPlanIssue::DuplicateTombstoneId { .. }
        | AnalysisPlanIssue::InvalidTombstoneRevision { .. } => None,
    }
}
