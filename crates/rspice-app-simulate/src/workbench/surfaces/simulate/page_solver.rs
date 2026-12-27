//! Options: the test's engine options and where its runs start.
//!
//! One two-column form of every option the plan holds, a section a concern
//! (tolerances, convergence aids, time integration, the matrix, temperature
//! and compatibility), then the initial-condition and node-set grids side by
//! side under it. A field commits when it is let go of, by Enter or by moving
//! away, through the plan-configuration transaction, so each edit is one step
//! of Undo and the next run reads it; there is no second, deferred way to
//! apply one. Every field reaches the engine through one channel and only
//! one: the `.OPTIONS` block `SimulationOptions::to_spice_options` writes into
//! the prepared deck, and the `.IC` and `.NODESET` cards beside it, which the
//! engine then re-parses. A value that emitter does not write reaches
//! nothing, so a field added here is not wired until both the emitter and the
//! netlist parser name it.

use egui::Ui;

use crate::product::AnalysisInstanceId;
use crate::simulation::accuracy::AnalysisAccuracy;
use crate::simulation::dialog::SimulationOptions;
use crate::simulation::plan::{AnalysisNumericOverride, NumericOverrideOption, OptionsDialogState};
use crate::ui::tokens::Tokens;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::SetupParts;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, invalidate_preflight, record_plan_refusal};

mod form;
mod startup;

pub(crate) use form::commit_open_field;

/// What one of the page's grids last refused and still shows, with why.
pub(super) fn refused_field(page: &OptionsPage) -> Option<String> {
    startup::refused_field(&page.grids)
}

#[cfg(test)]
pub(crate) use form::{Field, apply_preset, commit_field, reset_field};
pub(super) use startup::{from_run_picker, from_run_unavailable, open_from_run};

/// What the page keeps between frames. Runtime-only: a half-typed or refused
/// value is never plan data.
#[derive(Debug, Clone, Default)]
pub struct OptionsPage {
    /// The field the plan last refused, with what was typed and why.
    pub(super) refused: Option<form::Refused>,
    /// The initial-condition grid's and the node-set grid's own state.
    grids: [startup::Grid; 2],
}

/// The page: the form in two columns of equal width, the grids under it in
/// the same two, one rule between the columns from the bar to the grids'
/// bottom edge, flush with their last row's rule.
pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let t = Tokens::get(ui.ctx());
    let top = ui.cursor().top();
    let left = ui.cursor().left();
    let split = (ui.available_width() / 2.0).round();
    halves(ui, split, |ui, right| form::column(ui, cx, right));
    let nets = cx.model.simulation_occurrence_nets();
    let nets = nets.as_deref().map(Vec::as_slice);
    let variables = startup::plan_variables(cx.model);
    let mut bottom = top;
    halves(ui, split, |ui, right| {
        let kind = if right {
            rspice_simulation_contract::options::StartupKind::NodeSet
        } else {
            rspice_simulation_contract::options::StartupKind::InitialCondition
        };
        bottom = bottom.max(startup::show(ui, cx, kind, nets, &variables));
    });
    ui.painter().vline(
        left + split,
        top..=bottom,
        egui::Stroke::new(1.0, t.color.border),
    );
}

/// Lay `add` out twice side by side from the cursor, left of `split` and
/// right of it, and move the cursor under the taller.
fn halves(ui: &mut Ui, split: f32, mut add: impl FnMut(&mut Ui, bool)) {
    let origin = ui.cursor().min;
    let width = ui.available_width();
    let mut bottom = origin.y;
    for right in [false, true] {
        let (from, to) = if right {
            (origin.x + split, origin.x + width)
        } else {
            (origin.x, origin.x + split)
        };
        let rect =
            egui::Rect::from_min_max(egui::pos2(from, origin.y), egui::pos2(to, f32::INFINITY));
        let mut half = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(right)
                .max_rect(rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        half.spacing_mut().item_spacing.y = 0.0;
        add(&mut half, right);
        bottom = bottom.max(half.min_rect().bottom());
    }
    ui.advance_cursor_after_rect(egui::Rect::from_min_max(
        origin,
        egui::pos2(origin.x + width, bottom),
    ));
}

/// What Reset to defaults leaves the plan holding: every field of the form
/// at what an untouched plan holds. The initial conditions, node sets and
/// connect rules are the design's, not defaults, and stay.
fn defaults_for(current: &SimulationOptions) -> SimulationOptions {
    SimulationOptions {
        source_simulator: current.source_simulator,
        connect_rules: current.connect_rules.clone(),
        connect_rule_block: current.connect_rule_block.clone(),
        initial_conditions: current.initial_conditions.clone(),
        nodesets: current.nodesets.clone(),
        ..SimulationOptions::default()
    }
}

/// Whether Reset to defaults has anything to put back: it is off while every
/// field already holds its default.
pub(super) fn resets_anything(model: &Model) -> bool {
    let current = &model.sim_setup.options;
    serde_json::to_vec(current).ok() != serde_json::to_vec(&defaults_for(current)).ok()
}

/// Reset to defaults, the page's own action: every field of the form back to
/// its default, as one step of Undo.
pub(super) fn reset_to_defaults(cx: &mut Cx<'_, SimulateFeature>) {
    let options = defaults_for(&cx.model.sim_setup.options);
    cx.state.options.refused = None;
    match commit_options_transaction(cx, &options) {
        Ok(_) => {
            cx.model.sim_setup.session.options_draft =
                OptionsDialogState::from_options(&cx.model.sim_setup.options);
        }
        Err(error) => record_plan_refusal(cx, format!("The options were not reset. {error}")),
    }
}

/// What the draft would do if applied.
enum PendingChange {
    /// The draft resolves to exactly the effective options.
    None,
    /// The draft does not parse or does not validate.
    Invalid(Vec<String>),
    /// The draft is a valid, different option set. Boxed: the options are
    /// ten times the size of either other answer.
    Ready(Box<SimulationOptions>),
}

fn pending_change(model: &Model) -> PendingChange {
    let options = match model.sim_setup.session.options_draft.to_options() {
        Ok(options) => options,
        Err(errors) => return PendingChange::Invalid(errors),
    };
    if let Err(errors) = options.validate() {
        return PendingChange::Invalid(errors.into_iter().map(|e| e.to_string()).collect());
    }
    let current = serde_json::to_vec(&model.sim_setup.options).ok();
    let requested = serde_json::to_vec(&options).ok();
    if current.is_some() && current == requested {
        PendingChange::None
    } else {
        PendingChange::Ready(Box::new(options))
    }
}

/// Apply through the plan-configuration transaction, so the change produces a
/// configuration receipt and invalidates preflight.
///
/// A refusal here is not a draft error — the draft parsed and validated, and
/// the transaction declined it — so it is announced on the plan's lifecycle
/// channel, which is where this page reports a value the plan refused.
fn apply_options(cx: &mut Cx<'_, SimulateFeature>, options: &SimulationOptions) {
    match commit_options_transaction(cx, options) {
        Ok(_) => {
            cx.model.sim_setup.session.options_draft = OptionsDialogState::from_options(options);
        }
        Err(error) => {
            record_plan_refusal(cx, format!("The solver options were not changed. {error}"));
        }
    }
}

/// Make `options` the plan's effective solver policy, atomically.
///
/// The comparison is over the serialized form rather than field by field: a
/// field added to [`SimulationOptions`] and forgotten here would make an edit
/// to it look like a no-op, and a no-op must not manufacture a plan revision.
/// Nothing is written until the plan accepts the configuration change, so a
/// refused commit leaves the effective options and the plan revision alone.
pub(super) fn commit_options_transaction(
    cx: &mut Cx<'_, SimulateFeature>,
    options: &SimulationOptions,
) -> Result<bool, String> {
    options.validate().map_err(|errors| {
        errors
            .into_iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join(" · ")
    })?;
    let current_bytes = serde_json::to_vec(&cx.model.sim_setup.options)
        .map_err(|error| format!("Could not compare the current solver options: {error}"))?;
    let requested_bytes = serde_json::to_vec(options)
        .map_err(|error| format!("Could not compare the requested solver options: {error}"))?;
    if current_bytes == requested_bytes {
        return Ok(false);
    }
    let mut candidate = cx.model.sim_setup.clone();
    candidate.commit_options(options);
    candidate.session.options_draft = OptionsDialogState::from_options(options);
    let receipt = candidate
        .commit_active_plan_configuration_change("Updated simulation solver options.")
        .map_err(|error| error.to_string())?;
    let before = cx.model.setup_snapshot(SetupParts::OPTIONS);
    cx.model.sim_setup = candidate;
    // One step of the setup's history, named for the page that took it.
    cx.model
        .record_setup_change(cx.state.simulation_page.label(), before);
    invalidate_preflight(cx);
    cx.model.record_plan_receipt(receipt.status_line());
    Ok(true)
}

// ------------------------------------------------------------- step ceilings

/// The origin cell of a value an analysis owns rather than the plan.
const OVERRIDE_ORIGIN: &str = "analysis override";
/// The origin of a value the plan's own ceiling took back from an override.
const PLAN_TIGHTER_THAN_OVERRIDE_ORIGIN: &str = "test preset \u{b7} tighter than the override";
/// The origin of a step ceiling nobody authored.
const STEP_TIME_ORIGIN: &str = "transient step time \u{b7} no ceiling authored";
/// The same, where the plan's ceiling is the tighter of the two.
const PLAN_TIGHTER_THAN_STEP_ORIGIN: &str = "test preset \u{b7} tighter than the step time";

/// What a step ceiling resolves to once both bounds are applied.
///
/// A step ceiling is the one option an analysis cannot replace. The plan's
/// ceiling and the analysis's own reach the engine as two separate fields —
/// `MAXTIMESTEP` and `TIMEINT DELMAX` — and the transient clamps its step
/// against both by `min` (`rspice-core/src/engine/transient.rs:1995-2011`), so
/// the run steps at whichever is tighter. Reporting the authored value as
/// effective would state a bound the run does not honour whenever an analysis
/// asks for a looser one than the plan already allows.
///
/// Visible to the Advanced options section, which reports the same option for
/// one analysis, so the two surfaces agree about the ceiling the same run steps
/// at.
pub(super) fn resolved_step_ceiling(
    authored: &str,
    plan_ceiling: Option<f64>,
) -> (String, &'static str) {
    match step_ceiling(authored, plan_ceiling) {
        Some((value, true)) => (value, PLAN_TIGHTER_THAN_OVERRIDE_ORIGIN),
        Some((value, false)) => (value, OVERRIDE_ORIGIN),
        None => (authored.to_owned(), OVERRIDE_ORIGIN),
    }
}

/// What a transient that authors no ceiling actually steps at.
///
/// `auto` does not mean "the plan's ceiling". The `.tran` line carries no
/// max-step at all for it. The ceiling is an argument of the engine call the
/// bridge makes, and `simulation/engine_bridge/transient.rs:114-119` resolves
/// that argument as `config.max_timestep.unwrap_or(config.step_time)` — so the
/// analysis's own output step time arrives as the ceiling, and the engine then
/// mins *that* with the plan's `MAXTIMESTEP` exactly as it mins an authored
/// one. The run steps at `min(step time, plan ceiling)`, and at the step time
/// alone when the plan states no ceiling.
///
/// `None` where the step time does not parse: such a plan has no ceiling to
/// state, and its run is refused before it acquires one.
pub(super) fn inherited_step_ceiling(
    step_time: &str,
    plan_ceiling: Option<f64>,
) -> Option<(String, &'static str)> {
    step_ceiling(step_time, plan_ceiling).map(|(value, from_plan)| {
        if from_plan {
            (value, PLAN_TIGHTER_THAN_STEP_ORIGIN)
        } else {
            (value, STEP_TIME_ORIGIN)
        }
    })
}

/// The `min` both ceilings are composed by, and which side won.
///
/// One owner for the arithmetic; the two callers above differ only in what they
/// call each side. `None` where the candidate does not parse at all.
fn step_ceiling(candidate: &str, plan_ceiling: Option<f64>) -> Option<(String, bool)> {
    let value = crate::simulation::dialog::parse_si_value(candidate).ok()?;
    match plan_ceiling {
        Some(ceiling) if ceiling.is_finite() && ceiling > 0.0 && value > ceiling => {
            Some((format_value(ceiling), true))
        }
        _ => Some((candidate.trim().to_owned(), false)),
    }
}

/// What the plan resolves one option to, for the preset column.
///
/// This is the policy an analysis departs *from*, so it must be the value the
/// plan's own block actually resolves to — not the field that happens to share
/// the option's name.
pub(super) fn plan_preset_value(
    option: NumericOverrideOption,
    options: &SimulationOptions,
) -> String {
    use NumericOverrideOption as O;
    match option {
        O::Reltol => format_value(options.reltol),
        O::Abstol => format_value(options.iabstol),
        O::Vntol => format_value(options.vntol),
        O::ResidualReltol => format_value(options.residual_reltol),
        O::Gmin => format_value(options.gmin),
        // No shunt is placed unless the plan states one.
        O::Rshunt => options
            .rshunt
            .map_or_else(|| "none".to_owned(), format_value),
        O::Itl1 => options.itl1.to_string(),
        O::Itl4 => options.itl4.to_string(),
        O::GminStepping => flag_preset(options.gmin_stepping),
        O::SourceStepping => flag_preset(options.source_stepping),
        O::PseudoTransient => flag_preset(options.pseudo_transient),
        O::ArcLength => flag_preset(options.arc_length),
        O::Damping => options.damping.display_name().to_owned(),
        O::Chgtol => format_value(options.chgtol),
        O::Trtol => format_value(options.applied_trtol()),
        O::IntegrationMethod => options.method.spice_name().to_owned(),
        // The plan may state no LTE bound at all, in which case the engine's
        // own dialect default stands and the plan has no number to show.
        O::LteReltol => optional_preset(options.transient_lte_reltol),
        O::LteAbstol => optional_preset(options.transient_lte_abstol),
        O::MinTimestep => format_value(options.min_timestep),
        // A plan without a ceiling leaves each transient its own step time.
        O::MaximumTimestep => options
            .max_timestep
            .map_or_else(|| "step time".to_owned(), format_value),
        O::Pivrel => format_value(options.pivrel),
        O::Pivtol => format_value(options.pivtol),
        O::Solver => options.solver.display_name().to_owned(),
        O::Bypass => flag_preset(options.bypass_enabled),
        O::BypassReltol => format_value(options.bypass_reltol),
        O::BypassAbstol => format_value(options.bypass_abstol),
        // The packages the engine reads straight off the deck. The plan states
        // no policy for any of them — there is no `SimulationOptions` field to
        // read, because an output schedule and a harmonic-balance initial
        // state belong to one analysis and not to the whole deck — so the
        // engine's own default stands until an analysis states otherwise, and
        // that is what the hint slot says.
        O::TransientNewtonReltol
        | O::TransientNewtonAbstol
        | O::TransientNewtonUpdateBound
        | O::TransientNewtonResidualBound
        | O::TransientNewtonBudget
        | O::TransientDeviceConvergence
        | O::TransientNoxSolver
        | O::StrobeInterval
        | O::OutputTimePoints
        | O::RetainEverySignal
        | O::HbInitialState => super::advanced_options::ENGINE_ORIGIN.to_owned(),
    }
}

fn flag_preset(enabled: bool) -> String {
    if enabled { "on" } else { "off" }.to_owned()
}

/// A bound the plan does not state leaves the engine's own default in force,
/// which is a fact about the plan and is said rather than guessed at.
fn optional_preset(value: Option<f64>) -> String {
    value.map_or_else(|| "engine default".to_owned(), format_value)
}

/// The Newton budget a tier assigns, and the tier that assigned it.
///
/// Read by the Advanced options section, whose ITL1 row is refused for a
/// tiered analysis and therefore has to state the owner's value rather than
/// the plan's.
pub(super) fn tier_iteration_budget(accuracy: AnalysisAccuracy) -> String {
    format!(
        "{} \u{00b7} {}",
        accuracy.solver_policy().iteration_budget,
        accuracy.display_name()
    )
}

fn format_value(value: f64) -> String {
    crate::simulation::dialog::format_si_value(value)
}

// ---------------------------------------------------------- authored overrides

/// The one writer of an authored numeric record.
///
/// It lives on this page rather than beside the Advanced options section that
/// calls it because this page owns the plan-configuration transaction every
/// numerical change on it goes through, and an override is a numerical change
/// like any other: a second writer beside the section could invent a different
/// applicability rule, or skip the transaction and leave a run resolving to a
/// bound no receipt records.
pub(super) fn write_numeric_record(
    cx: &mut Cx<'_, SimulateFeature>,
    instance: AnalysisInstanceId,
    option: NumericOverrideOption,
    authored: &str,
) -> Result<(), String> {
    match prepared_numeric_record(cx.model, instance, option, authored) {
        Ok(record) => super::lifecycle::commit_numeric_override(cx, instance, Some(record)),
        Err(error) => {
            // A value the record itself refuses never reaches the plan
            // transaction, so nothing downstream would announce it. Stated
            // through the funnel every refused plan command uses: one Console
            // warning, and one status-line prompt when the refusal is new. The
            // field states it itself, beside the text it keeps.
            super::lifecycle::record_failure(cx, &error);
            Err(error)
        }
    }
}

/// The record one authored value would produce, or why it is refused.
///
/// Split out so the writer above can announce a refusal exactly once: the plan
/// transaction reports its own, and this reports the ones that never reach it.
fn prepared_numeric_record(
    model: &Model,
    instance: AnalysisInstanceId,
    option: NumericOverrideOption,
    authored: &str,
) -> Result<AnalysisNumericOverride, String> {
    let plan = model.sim_setup.stable_analysis_plan()?;
    let target = plan
        .instance(instance)
        .ok_or_else(|| "The selected analysis is no longer in the test.".to_owned())?;
    let kind = target.kind();
    let ownership = plan.solver_ownership(instance);
    let mut record = target.numeric_override().cloned().unwrap_or_default();
    record.set_for_instance(kind, ownership, option, authored)?;
    Ok(record)
}

// ------------------------------------------------------------------- committing

/// Whether a text edit has been let go of, rather than typed into.
///
/// Committing per character would produce a configuration receipt for each one
/// and invalidate preflight mid-word.
pub(super) fn released(response: &egui::Response) -> bool {
    response.lost_focus() || (response.changed() && !response.has_focus())
}

/// Apply the draft if it is valid and different; otherwise record why it is
/// not applied and leave the effective options alone.
pub(super) fn commit_draft(cx: &mut Cx<'_, SimulateFeature>) {
    match pending_change(cx.model) {
        PendingChange::None => {}
        PendingChange::Invalid(errors) => {
            // Releasing a field is an event, and the reason it was not applied
            // has to travel with it.
            record_plan_refusal(
                cx,
                format!("Solver options were not applied · {}", errors.join(" · ")),
            );
        }
        PendingChange::Ready(options) => apply_options(cx, &options),
    }
}

#[cfg(test)]
mod transaction_tests {
    use super::*;
    use crate::workbench::simulate::test_host::SimulateTestHost;

    #[test]
    fn solver_options_commit_advances_the_plan_and_invalidates_preflight() {
        let mut harness = SimulateTestHost::harness();
        let (plan_id, source_revision) = harness
            .model
            .sim_setup
            .stable_analysis_plan()
            .map(|plan| (plan.id(), plan.revision()))
            .expect("default plan");
        let topology_root = harness
            .model
            .workspace
            .content
            .simulation_root_reference()
            .key();
        let topology_revision = harness.model.schematic.topology_version();
        let topology_closure = vec![(topology_root.to_ascii_lowercase(), topology_revision)];
        harness.runs.preflight.report = Some(crate::state::PreflightReport {
            project_revision: harness.model.workspace.content.project.revision().get(),
            topology_root,
            topology_revision,
            topology_closure,
            simulation_plan_id: Some(plan_id),
            simulation_plan_revision: Some(source_revision),
            blockers: Vec::new(),
            advisories: Vec::new(),
            prepared: None,
        });
        let mut options = harness.model.sim_setup.options.clone();
        options.reltol *= 2.0;

        assert!(
            commit_options_transaction(&mut harness.cx(), &options)
                .expect("validated options commit atomically")
        );

        assert_eq!(
            harness
                .model
                .sim_setup
                .stable_analysis_plan()
                .expect("plan remains available")
                .revision(),
            source_revision.next().expect("revision advances")
        );
        assert_eq!(harness.model.sim_setup.options.reltol, options.reltol);
        assert!(harness.runs.preflight.report.is_none());
    }

    #[test]
    fn unchanged_solver_options_do_not_fabricate_a_plan_revision() {
        let mut harness = SimulateTestHost::harness();
        let revision = harness
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("default plan")
            .revision();
        let options = harness.model.sim_setup.options.clone();

        assert!(!commit_options_transaction(&mut harness.cx(), &options).expect("no-op succeeds"));
        assert_eq!(
            harness
                .model
                .sim_setup
                .stable_analysis_plan()
                .expect("plan remains available")
                .revision(),
            revision
        );
    }
}
