//! Whether a simulation may start, as a rule rather than a method.
//!
//! This is the single static eligibility answer used by governed workflows and
//! availability explanations. User-facing Run affordances remain actionable
//! so they can execute the complete preflight and show ordered remediation;
//! they never dispatch merely because this cheaper predicate passes.
//!
//! Taking those five explicitly makes the rule testable on its own and makes
//! the inputs auditable: a change to the plan, the configured root, the
//! schematic, the process corner, or the retained DRC result is the complete
//! list of what can change the answer.
//!
//! The preflight pass's own transient state lives here too: the report it
//! produced, the request that starts it, and where that report stands.

use crate::state::model_library::ModelLibraryManager;
use crate::state::{PreflightRemediation, PreflightReport, ProjectWorkspace, SchematicState};
use rspice_app_state::workbench::app_state::design_checks::DesignCheckStatus;
use rspice_app_state::workbench::app_state::model::{Model, SlotFacts};
use rspice_app_state::workbench::app_state::sim_setup::SimSetupState;
use rspice_design::drc::DrcResult;

/// The user-facing reason a new run cannot start, excluding the transient
/// "already running" state so a queued re-run can share the same rule.
///
/// `blocking_drc` is the retained editor DRC result *only when it still
/// describes the active schematic*; a stale result is not a blocker because it
/// no longer describes the current topology. `nominal` is the sections the
/// nominal point reads of the files the run set's rows name.
pub fn run_preflight_block_reason(
    sim_setup: &SimSetupState,
    workspace: &ProjectWorkspace,
    schematic: &SchematicState,
    model_library: &ModelLibraryManager,
    nominal: &rspice_vocabulary::product::ModelSections,
    blocking_drc: Option<&DrcResult>,
) -> Option<String> {
    let plan = match sim_setup.stable_analysis_plan() {
        Ok(plan) => plan,
        Err(error) => return Some(error),
    };
    let enabled = plan
        .instances()
        .iter()
        .filter(|instance| instance.enabled())
        .collect::<Vec<_>>();
    if enabled.is_empty() {
        return Some("No analysis in this test is switched on.".to_owned());
    }
    // The design the plan runs: a plan naming a cell or a configuration the
    // project no longer holds is refused here, before anything is prepared or
    // solved.
    if let Err(error) = workspace.plan_configuration_sets(sim_setup.design()) {
        return Some(error.to_string());
    }
    if let Some(refusal) = workspace.plan_root_refusal(sim_setup.design(), schematic) {
        return Some(refusal.run_sentence());
    }
    if let Some(issue) = plan.validation_issues().first() {
        return Some(crate::workbench::preflight::plan_issue_line(plan, issue));
    }
    if let Some((instance, refusal)) = enabled.iter().find_map(|instance| {
        sim_setup
            .analysis_draft_refusals(instance.draft())
            .into_iter()
            .next()
            .map(|refusal| (*instance, refusal))
    }) {
        return Some(crate::workbench::preflight::field_line(
            instance.display_name(),
            &refusal,
        ));
    }
    // A run seals the libraries its plan binds, and only those.
    let reference = model_library
        .seal_execution_sources_for_plan(&sim_setup.model_file_choices, nominal)
        .and_then(|sealed| sealed.reference_model_cards());
    if let Err(error) = reference {
        return Some(error);
    }
    // The retained editor DRC result describes only the active schematic.
    // Hierarchy-wide configured-root checks are owned by the execution
    // preflight/controller pipeline, so an unrelated editor tab must not
    // block (or clear) the configured design's run eligibility.
    let configured_root_is_active = workspace
        .plan_simulation_root(sim_setup.design())
        .key()
        .eq_ignore_ascii_case(&workspace.content.active_view.key());
    if configured_root_is_active && let Some(result) = blocking_drc {
        let summary = result.summary();
        return Some(format!(
            "Fix current DRC errors before simulation ({} critical, {} error{})",
            summary.critical,
            summary.errors,
            if summary.errors == 1 { "" } else { "s" }
        ));
    }
    None
}

/// The user-facing reason the Run command is blocked: an execution already
/// active, then [`simulation_run_preflight_block_reason`].
pub fn simulation_run_block_reason(model: &Model, facts: SlotFacts) -> Option<String> {
    if model.simulation.execution.has_active_execution() {
        return Some("A simulation execution is already active".to_string());
    }
    simulation_run_preflight_block_reason(model, facts)
}

/// The user-facing preflight reason a new run cannot start, excluding the
/// transient "already running" state so queued re-runs can share it.
pub fn simulation_run_preflight_block_reason(model: &Model, facts: SlotFacts) -> Option<String> {
    run_preflight_block_reason(
        &model.sim_setup,
        &model.workspace,
        &model.schematic,
        &model.model_library_manager,
        &model.nominal_sections(),
        current_blocking_drc_result(model, facts),
    )
}

/// The current error-level schematic DRC result that blocks generated runs.
/// Only an exact, current receipt for the active cell/view can block. The
/// legacy dialog projection is presentation state and is never execution
/// authority. A deck's run is checked as Run on the deck prepares it.
pub fn current_blocking_drc_result(model: &Model, facts: SlotFacts) -> Option<&DrcResult> {
    match model.active_design_check_status(facts) {
        DesignCheckStatus::Current(receipt) if receipt.result.has_errors() => Some(&receipt.result),
        DesignCheckStatus::NotRun
        | DesignCheckStatus::Current(_)
        | DesignCheckStatus::Stale(_)
        | DesignCheckStatus::Unavailable { .. } => None,
    }
}

/// Transient state for the simulation-preflight pass: the report it produced
/// and the request that starts it. Reports never survive a project or
/// application reload.
///
/// There is no visibility flag: the pass's findings are records in the
/// canonical diagnostic store, so what it leaves behind is evidence rather than
/// a window.
#[derive(Debug, Clone, Default)]
pub struct PreflightDialogState {
    pub report: Option<PreflightReport>,
    /// A caller asked for the governed preflight-and-queue pass. The frame
    /// loop consumes it on its next pass, so the request records intent
    /// without its origin naming the workflow.
    pub run_and_queue_requested: bool,
    /// A pass whose run is still being prepared and checked, off the UI
    /// thread. Boxed: the runs' state is built and cloned by value.
    pub checking: Option<Box<PreflightCheck>>,
    /// The reader stopped that pass. The frame loop cancels it before it
    /// looks for the pass's verdict, so a verdict that lands in between
    /// authorizes nothing.
    pub check_cancel_requested: bool,
    /// The converters the decks of [`Self::report`]'s run insert, as the
    /// engine built them. Kept beside the report and dropped with it.
    pub converters: Vec<CheckedConverters>,
    /// The report and converters of the last run the check let start: once
    /// the run spends its check, what its decks inserted is still read on
    /// Connect rules, while the design and the test stand as it ran them.
    pub ran: Option<RanConverters>,
    /// The run [`Self::report`] let start has spent it, and nothing has been
    /// edited since: what the check found still stands.
    spent_unedited: bool,
    /// The run [`Self::report`] authorizes, which Run asked for and which
    /// needs more memory than the machine has free: what it needs, against
    /// what is free. Nothing of it dispatches until the reader runs it
    /// anyway; Stop drops it, and so does anything that drops the report.
    pub held_for_memory: Option<rspice_simulation::execution::run_memory::MemoryWarning>,
    /// The run [`Self::report`] authorizes, which Run asked for and which
    /// may write more than its results drive has above the reserve: what it
    /// may write, against what the drive has. It waits, as a run held for
    /// memory does, for Run anyway or Stop.
    pub held_for_disk: Option<rspice_simulation::execution::run_disk::DiskWarning>,
    /// Whose run waits, while [`Self::held_for_memory`] or
    /// [`Self::held_for_disk`] holds one.
    pub held_run: HeldRun,
    /// The enabled test being checked, from 1, and how many a press asked
    /// for, while they are checked and prepared off the UI thread.
    pub checking_tests: Option<(usize, usize)>,
}

/// Whose run waits for Run anyway or Stop.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HeldRun {
    /// The open test's, which the retained report authorizes.
    #[default]
    Plan,
    /// The enabled tests', prepared as they stood at the press: an edit
    /// since then leaves them as they are.
    Tests,
}

/// The converters a started run's decks inserted, with the report its
/// check gave, which says whether the design still stands as it ran.
#[derive(Debug, Clone)]
pub struct RanConverters {
    pub report: PreflightReport,
    pub converters: Vec<CheckedConverters>,
}

/// The converters a set of the checked run's decks insert.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedConverters {
    /// The tasks whose decks insert them, as the run labels each.
    pub tasks: Vec<String>,
    pub converters: Vec<CheckedConverter>,
}

/// One converter a checked deck inserts, as the engine reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedConverter {
    /// `ConverterInsertion::report_row`, verbatim: the same cells
    /// `rspice check --converters` prints.
    pub cells: [String; 7],
    /// Where the connect statement that chose it is written, `file:line`.
    pub location: Option<String>,
    /// Its supply and every parameter, each with where its value came from.
    pub values: Vec<String>,
    /// The drawn net it converts, or the deck when no drawing holds it.
    pub net: PreflightRemediation,
}

/// What the frame that took a press holds of its pass until the worker's
/// verdict lands: the checks, the preparation and the engine's build of the
/// decks are all the worker's.
#[derive(Debug, Clone)]
pub struct PreflightCheck {
    /// The revisions the press inspected, as a report that has found nothing
    /// yet. The report the worker's checks collect replaces it; a verdict
    /// that lands without one is stated against it.
    pub(in crate::workbench) report: PreflightReport,
    /// Whether the run is queued once the report authorizes it: a Run press
    /// rather than a check alone.
    pub(in crate::workbench) queue: bool,
    /// The dispatch inputs as they stood at the press, which the findings
    /// are decided against. `None` when they could not be read then.
    pub(in crate::workbench) inputs_at_press: Option<crate::product::ContentDigest>,
}

impl PreflightDialogState {
    /// Drop every artifact backed by a no-longer-current execution contract.
    /// The controller's one-shot permit is invalidated by the owning
    /// `RSpiceApp` at the same mutation boundary.
    ///
    /// A pending run request deliberately survives: the workflow it asks for
    /// re-runs preflight and digest-compares the live contract before it
    /// queues anything, so dropping the request here would lose a deliberate
    /// operator action to a design edit that the workflow already refuses.
    pub fn invalidate(&mut self) {
        self.report = None;
        self.converters.clear();
        self.spent_unedited = false;
        self.drop_held_run();
    }

    /// Whether what the last check found stands: its report is retained, or
    /// the run it let start spent it and nothing has been edited since.
    #[must_use]
    pub const fn findings_stand(&self) -> bool {
        self.report.is_some() || self.spent_unedited
    }

    /// Drop the open test's run waiting for Run anyway or Stop.
    pub(in crate::workbench) fn drop_held_run(&mut self) {
        if self.held_run == HeldRun::Plan {
            self.take_held_run();
        }
    }

    /// Drop the enabled tests waiting for Run anyway or Stop.
    pub(crate) fn drop_held_tests(&mut self) {
        if self.held_run == HeldRun::Tests {
            self.take_held_run();
        }
    }

    /// Hold no run any more. Whose waited, when one did.
    pub fn take_held_run(&mut self) -> Option<HeldRun> {
        let held = self.holds_run().then_some(self.held_run);
        self.held_for_memory = None;
        self.held_for_disk = None;
        self.held_run = HeldRun::Plan;
        held
    }

    /// Spend the check on the run it let start: the report goes, as
    /// [`Self::invalidate`] drops it, and the converters the run's decks
    /// insert stay, as [`Self::ran`], with the report that checked them.
    pub fn spend(&mut self) {
        let stand = self.findings_stand();
        if let Some(report) = self.report.take() {
            self.ran = Some(RanConverters {
                report,
                converters: std::mem::take(&mut self.converters),
            });
        }
        self.invalidate();
        self.spent_unedited = stand;
    }

    /// Whether the run Run asked for waits for Run anyway or Stop: held for
    /// memory, or for disk space.
    #[must_use]
    pub const fn holds_run(&self) -> bool {
        self.held_for_memory.is_some() || self.held_for_disk.is_some()
    }

    /// Ask the frame loop to run the governed preflight-and-queue pass.
    pub fn request_run_and_queue(&mut self) {
        self.run_and_queue_requested = true;
    }

    /// Consume a pending request. Returns whether one was outstanding.
    pub fn take_run_and_queue_request(&mut self) -> bool {
        std::mem::take(&mut self.run_and_queue_requested)
    }

    /// Ask the frame loop to stop the pass whose run is being prepared or
    /// checked. Nothing when no pass is.
    pub fn request_check_cancel(&mut self) {
        self.check_cancel_requested = self.checking.is_some();
    }

    /// Consume a pending stop. Returns whether one was outstanding.
    pub(in crate::workbench) fn take_check_cancel_request(&mut self) -> bool {
        std::mem::take(&mut self.check_cancel_requested)
    }

    /// Whether a press asked for a run that the pass in flight will queue
    /// once it authorizes one.
    pub fn run_awaits_check(&self) -> bool {
        self.checking.as_ref().is_some_and(|check| check.queue)
    }

    /// Where the retained report stands against the live design.
    ///
    /// The verdict is derived from [`PreflightReport::is_current_for`] and
    /// nothing else, so every surface that states preflight currency states
    /// the same thing. It lives beside the report rather than in one surface
    /// because the report is not the Analyses page's private fact: a reader
    /// editing outputs, models, or solver options is changing exactly the
    /// inputs that expire it.
    pub fn currency(
        &self,
        project_revision: u64,
        topology_root: &str,
        topology_revision: u64,
        topology_closure: &[(String, u64)],
        simulation_plan: Option<(
            crate::product::SimulationPlanId,
            crate::product::ObjectRevision,
        )>,
    ) -> PreflightCurrency {
        let Some(report) = self.report.as_ref() else {
            return PreflightCurrency::Absent;
        };
        if !report.is_current_for(
            project_revision,
            topology_root,
            topology_revision,
            topology_closure,
            simulation_plan,
        ) {
            return PreflightCurrency::Expired;
        }
        match report.prepared.as_ref() {
            Some(prepared) if report.blockers.is_empty() => PreflightCurrency::Authorized {
                tasks: prepared.task_count,
            },
            _ => PreflightCurrency::Blocked {
                blockers: report.blockers.len(),
            },
        }
    }
}

/// Where a session's retained preflight report stands against the live design.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreflightCurrency {
    /// No preflight has been run in this session.
    Absent,
    /// A report exists, but the design or the active plan moved underneath it.
    Expired,
    /// A current report that still lists blocking findings.
    Blocked { blockers: usize },
    /// A current report that authorizes dispatch.
    Authorized { tasks: usize },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalidating_preflight_drops_every_revision_bound_presentation_artifact() {
        let mut preflight = PreflightDialogState {
            report: Some(PreflightReport {
                project_revision: 4,
                topology_root: "user/top/schematic".to_owned(),
                topology_revision: 9,
                topology_closure: vec![("user/top/schematic".to_owned(), 9)],
                simulation_plan_id: Some(crate::product::SimulationPlanId::new()),
                simulation_plan_revision: Some(crate::product::ObjectRevision::INITIAL),
                blockers: Vec::new(),
                advisories: Vec::new(),
                prepared: None,
            }),
            ..Default::default()
        };

        assert!(preflight.findings_stand());
        preflight.invalidate();

        assert!(preflight.report.is_none());
        assert!(!preflight.findings_stand());
    }

    /// A run spends the check that let it start and edits nothing: what the
    /// check found stands until an edit.
    #[test]
    fn what_a_check_found_stands_once_its_run_has_spent_it() {
        let report = PreflightReport::retained_for_test(4);
        let mut preflight = PreflightDialogState {
            report: Some(report),
            ..Default::default()
        };
        preflight.spend();
        assert!(preflight.report.is_none());
        assert!(preflight.findings_stand());
        preflight.invalidate();
        assert!(!preflight.findings_stand());

        // No check, no findings to stand.
        preflight.spend();
        assert!(!preflight.findings_stand());
    }
}
