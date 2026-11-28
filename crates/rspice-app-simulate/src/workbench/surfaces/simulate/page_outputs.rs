//! Outputs & expressions.
//!
//! The expressions this plan saves, and the semantic status each one resolves
//! to against the elaborated design. Status is the point of the page: an
//! expression that names a node the design does not have is worth catching
//! here rather than after a dispatched run.

use egui::Ui;
use rspice_simulation_contract::saved_output::SavedOutputDisplayIntent;

use crate::state::command_catalog::CommandKey;
use crate::state::workspace::SimulationPlanPayload;
use crate::state::{
    CaptureGroup, CaptureGroupMembership, ComplexExpressionPolicy, SavedOutput,
    SavedOutputCompatibility, UNGROUPED_NAME,
};
use crate::ui::widgets::{Button, mono_input, select, select_with_details};
use crate::workbench::app::{PlanRemovalConsequence, PlanRemovalTarget, PlanRemovalTone};
use crate::workbench::app_state::Model;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use rspice_app_runs::simulation::SimulationController;
use rspice_simulation::capture_ledger;
use rspice_simulation::output_contract::SavedOutputPreflightReport;
use rspice_simulation::output_contract::SavedOutputSemanticStatus;
use rspice_simulation_contract::run_set::format_bytes;

use super::page_kit::{
    CARD_PAD_X, RowPress, Tone, card, card_body, card_head_row, card_note, card_row,
    card_with_head, cell_ui, column_rects, field_pair, filter_field, filter_row, ledger_head,
    ledger_row, row_matches, rule_row, switch_cell,
};
use super::workflows::{commit_plan_change, unique_copy_name};

const REGISTRY_COLUMNS: [f32; 9] = [0.14, 0.09, 0.23, 0.11, 0.12, 0.06, 0.06, 0.08, 0.11];
/// The registry column holding each output's Plot switch.
const PLOT_COLUMN: usize = 5;
/// The registry column holding each output's Save switch.
const SAVE_COLUMN: usize = 6;

/// What one registry row states beyond the output's own fields.
///
/// Membership, reach and size are derived per row from three different owners,
/// and the filter is asked of the derived text as well as of the output — so
/// they are carried together rather than as a tuple nobody can read.
struct OutputRegistryRow {
    status: String,
    status_tone: Tone,
    /// Whether the filter this pass carries admits the row.
    shown: bool,
    group: String,
    consumers: String,
    size: String,
    size_tone: Tone,
}

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    // Before anything is priced or drawn. A plan that cannot be resolved owns
    // no outputs to forecast, and the registry that would list them has to say
    // so in its own words rather than paint the empty table an authored plan
    // with nothing saved in it paints.
    let check = match output_check(cx.model, cx.handles.run_controller) {
        Ok(check) => check,
        Err(reason) => {
            unresolved_plan(ui, &reason);
            return;
        }
    };
    registry(ui, cx, &check);
    card_row(
        ui,
        cx,
        |ui, cx| selected_record(ui, cx, &check.payload),
        |ui, _| storage_read(ui, &check),
    );
}

/// The plan payload the Outputs, Save and Specifications pages read, or why
/// there is none.
///
/// A `Result` rather than a defaulted payload. Both failures — a plan that has
/// not been migrated to stable analysis-instance identity, and a resolvable
/// plan the workspace holds no payload record for — used to fall back to
/// `SimulationPlanPayload::default()`, which paints exactly what a plan whose
/// author has saved nothing paints. The two states have opposite fixes: one is
/// "author an output", the other is "this plan is broken", and a page that
/// spells them the same way states a fact about a plan when in truth nothing
/// here is known about it at all.
fn plan_payload(model: &Model) -> Result<&SimulationPlanPayload, String> {
    let plan_id = model.sim_setup.stable_analysis_plan()?.id();
    model
        .workspace
        .content
        .plan_data(plan_id)
        .ok_or_else(|| format!("simulation plan {plan_id} has no payload record in this workspace"))
}

/// The plan's output check: what each authored output resolves to, the set a
/// run captures with what each of those resolves to, what the plan's queue
/// costs, and the ledger that totals it. Every count and total the Outputs and
/// Save pages state is read from one of these.
///
/// Building one freezes the plan, seals the model sources (reading and hashing
/// every external model file) and builds the task list, so it is built when
/// the plan, the design, the model libraries or the save policy change and
/// every frame between reads the one held.
pub struct OutputCheck {
    /// The plan payload the check was built from.
    pub payload: SimulationPlanPayload,
    /// One report per authored output, in the payload's order.
    pub reports: Vec<SavedOutputPreflightReport>,
    /// What each authored output names that the design lacks, in the
    /// payload's order: "No net outt in ota2s".
    pub unknown: Vec<Option<String>>,
    /// The outputs a run captures, with their reports and the groups that own
    /// them, or why they cannot be resolved.
    pub captured: Result<
        (
            Vec<SavedOutput>,
            Vec<SavedOutputPreflightReport>,
            CaptureGroupMembership,
        ),
        String,
    >,
    /// What the plan's queue costs the ledger, with the reason it is a
    /// ceiling when the queue could not be resolved.
    pub workload: (capture_ledger::CaptureWorkload, Option<String>),
    /// The captured outputs priced against their groups.
    pub ledger: capture_ledger::CaptureLedger,
}

/// What an [`OutputCheck`] was built from, in the cheapest exact form each
/// has: the plan by the revision every committed output, group, analysis, run
/// set and save-policy edit advances, the design by its projection key and the
/// model libraries by their catalogue key. The payload is compared as well, so
/// a plan reopened at a revision it held before is not taken for it.
#[derive(PartialEq)]
struct OutputCheckKey {
    plan: Option<(
        crate::product::SimulationPlanId,
        crate::product::ObjectRevision,
    )>,
    design: crate::state::workspace::DesignProjectionKey,
    models: u64,
    save: crate::workbench::app_state::SimulationSavePolicy,
}

impl OutputCheckKey {
    /// `None` where the design has no key, which builds the check every time.
    fn of(model: &Model) -> Option<Self> {
        Some(Self {
            plan: model.active_plan_revision(),
            design: model.workspace.design_projection_key(
                &model.library_manager,
                &model.workspace.content.active_view,
                &model.schematic,
            )?,
            models: model.model_library_manager.design_inspection_catalog_key(),
            save: model.sim_setup.save_policy,
        })
    }
}

thread_local! {
    /// The check last built, with what it was built from.
    static HELD_CHECK: std::cell::RefCell<Option<(OutputCheckKey, std::sync::Arc<OutputCheck>)>> =
        const { std::cell::RefCell::new(None) };
    /// The output last checked for the Add output dialog, with its report.
    static HELD_DRAFT: std::cell::RefCell<
        Option<(OutputCheckKey, SavedOutput, SavedOutputPreflightReport)>,
    > = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static CHECKS_BUILT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The plan's output check, built when what it reads changed since the last
/// one and read otherwise. `Err` is why the plan has no outputs to check.
pub fn output_check(
    model: &Model,
    controller: &SimulationController,
) -> Result<std::sync::Arc<OutputCheck>, String> {
    let payload = plan_payload(model)?;
    let key = OutputCheckKey::of(model);
    if let Some(key) = &key {
        let held = HELD_CHECK.with_borrow(|slot| {
            slot.as_ref()
                .filter(|(at, check)| at == key && check.payload == *payload)
                .map(|(_, check)| std::sync::Arc::clone(check))
        });
        if let Some(held) = held {
            return Ok(held);
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    CHECKS_BUILT.with(|built| built.set(built.get().saturating_add(1)));
    let reports = controller.saved_outputs_preflight(model, &payload.saved_outputs);
    let occurrences = model.simulation_occurrence_nets().ok();
    let design = model.plan_root_reference().cell;
    let unknown = payload
        .saved_outputs
        .iter()
        .map(|output| {
            occurrences.as_deref().and_then(|occurrences| {
                rspice_simulation::output_contract::selection::unknown_signal(
                    output,
                    occurrences,
                    &design,
                )
            })
        })
        .collect();
    let captured = controller
        .effective_saved_outputs_preflight(model, &payload.saved_outputs, &payload.capture_groups)
        .map_err(|error| error.to_string());
    let workload = super::page_save::capture_workload(model);
    let unresolved = CaptureGroupMembership::default();
    let (outputs, output_reports, membership) = match &captured {
        Ok((outputs, reports, membership)) => (outputs.as_slice(), reports.as_slice(), membership),
        Err(_) => (&[][..], &[][..], &unresolved),
    };
    let ledger = capture_ledger::CaptureLedger::resolve(
        &payload.capture_groups,
        outputs,
        output_reports,
        membership,
        model.sim_setup.save_policy.output_selection_mode,
        &workload.0,
    );
    let check = std::sync::Arc::new(OutputCheck {
        payload: payload.clone(),
        reports,
        unknown,
        captured,
        workload,
        ledger,
    });
    if let Some(key) = key {
        HELD_CHECK.set(Some((key, std::sync::Arc::clone(&check))));
    }
    Ok(check)
}

/// One output the plan does not hold yet, checked against it: the Add output
/// dialog asks twice a frame, and is answered from the last check while
/// neither the output nor what it is checked against changed.
pub(super) fn checked_draft(
    model: &Model,
    controller: &SimulationController,
    output: &SavedOutput,
) -> SavedOutputPreflightReport {
    let key = OutputCheckKey::of(model);
    if let Some(key) = &key {
        let held = HELD_DRAFT.with_borrow(|slot| {
            slot.as_ref()
                .filter(|(at, checked, _)| at == key && checked == output)
                .map(|(_, _, report)| report.clone())
        });
        if let Some(held) = held {
            return held;
        }
    }
    let report = controller.saved_output_preflight(model, output);
    if let Some(key) = key {
        HELD_DRAFT.set(Some((key, output.clone(), report.clone())));
    }
    report
}

/// Output checks built on this thread since this was last asked.
#[cfg(any(test, feature = "test-support"))]
pub fn take_output_checks_built() -> u64 {
    CHECKS_BUILT.with(|built| built.replace(0))
}

/// Drop the held output check, so the next reader builds one.
#[cfg(any(test, feature = "test-support"))]
pub fn forget_output_check() {
    HELD_CHECK.set(None);
}

/// What the page says instead of a registry when the plan will not resolve.
fn unresolved_plan(ui: &mut Ui, reason: &str) {
    card(
        ui,
        "Saved outputs",
        Some(("plan unavailable", Tone::Error)),
        |ui| {
            card_body(ui, |ui| {
                rule_row(ui, "Plan", reason);
            });
            card_note(
                ui,
                "An output belongs to an analysis plan, and this workspace's plan cannot be \
                 resolved — so this is not a plan that saves nothing, it is a plan nothing can be \
                 saved to. Nothing here states what a run would capture or what it would cost. Add \
                 an analysis first; the plan it creates is what a saved output belongs to.",
            );
        },
    );
}

/// What each authored output will cost the run, by the output's own identity.
///
/// `Some(None)` is an output whose size cannot be bounded before the solve; a
/// missing key is an output the projection does not carry at all.
///
/// This is the Save page's ledger answering, not a second forecast: the outputs
/// are the *group-projected* ones a run executes, priced by
/// [`capture_ledger::priced_output_bytes`] over the same participation-aware
/// workload the ledger and the preparation gate charge. The registry used to
/// multiply the authored record's own estimate by the declared point count,
/// which ignored both the group's overrides and every analysis's participation
/// — so the page that lists the outputs and the page that totals them stated
/// different numbers for the same plan, and the comment here claimed otherwise.
///
/// Keyed by identity rather than by position because the effective set is not
/// the authored one: schematic probes are appended to it, and Save all adds
/// the nets a run plots.
pub fn projected_output_bytes_for(
    check: &OutputCheck,
) -> std::collections::HashMap<crate::product::SavedOutputId, Option<u64>> {
    check
        .captured
        .as_ref()
        .map(|(effective, reports, _)| {
            effective
                .iter()
                .zip(reports)
                .map(|(output, report)| {
                    (
                        output.id,
                        capture_ledger::priced_output_bytes(report, &check.workload.0),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What `output` wrote in the newest run that kept results: each sample it
/// materialized an x and a y value.
fn written_bytes(model: &Model, output: crate::product::SavedOutputId) -> Option<u64> {
    let retained = &model.simulation.retained;
    let run = retained
        .runs
        .get(retained.newest_retained_result_run_index()?)?;
    let samples = run
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.saved_output_receipts)
        .filter(|receipt| receipt.output_id == output)
        .filter_map(|receipt| match &receipt.status {
            crate::state::SavedOutputMaterializationStatus::Materialized {
                sample_count, ..
            } => Some(*sample_count),
            _ => None,
        })
        .reduce(u64::saturating_add)?;
    Some(samples.saturating_mul(2 * std::mem::size_of::<f64>() as u64))
}

fn registry(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, check: &OutputCheck) {
    let payload = &check.payload;
    let outputs = &payload.saved_outputs;
    let reports = &check.reports;
    let query = cx.state.saved_output_filter.clone();
    // Which group holds each output, and what it will cost. Both were readable
    // only after selecting a row, so the registry could not be scanned for the
    // one output that dominates the forecast or for the one that landed in the
    // wrong group. Membership comes from the resolver the Save page's ledger
    // uses.
    let membership = CaptureGroupMembership::resolve(&payload.capture_groups, outputs);
    let projected = projected_output_bytes_for(check);
    let group_name = |index: usize| -> String {
        let owner = membership.owner(index);
        payload
            .capture_groups
            .iter()
            .find(|group| group.id == owner)
            .map_or_else(|| UNGROUPED_NAME.to_owned(), |group| group.name.clone())
    };
    let size_cell = |index: usize, output: &SavedOutput| -> (String, Tone) {
        // A streamed output's size is the solve's: what it wrote once a run
        // has written it, and before that only that it streams.
        if reports
            .get(index)
            .is_some_and(|report| !report.streamed_analysis_ids().is_empty())
        {
            return written_bytes(cx.model, output.id).map_or_else(
                || ("streamed".to_owned(), Tone::Dim),
                |bytes| (format_bytes(bytes), Tone::Neutral),
            );
        }
        match projected.get(&output.id) {
            Some(Some(bytes)) => (format_bytes(*bytes), Tone::Neutral),
            // An output whose size only the run decides, an expression for
            // one, runs all the same: what it wrote once a run has written it.
            Some(None) => written_bytes(cx.model, output.id).map_or_else(
                || ("after run".to_owned(), Tone::Dim),
                |bytes| (format_bytes(bytes), Tone::Neutral),
            ),
            None => ("—".to_owned(), Tone::Neutral),
        }
    };
    let rows: Vec<OutputRegistryRow> = outputs
        .iter()
        .enumerate()
        .map(|(index, output)| {
            // A name the design lacks is said on its row, ahead of what the
            // analyses make of the output: the run goes on and finds nothing
            // under it.
            let (status, status_tone) = check.unknown.get(index).cloned().flatten().map_or_else(
                || status_cell(reports.get(index)),
                |reason| (reason, Tone::Warn),
            );
            let group = group_name(index);
            let (size, size_tone) = size_cell(index, output);
            // Which enabled analyses would write this output, from the
            // derivation the Add-output dialog previews it with.
            let consumers =
                super::workflows::saved_output_consumers_of(cx.model, &output.compatible_analyses);
            let shown = row_matches(
                &query,
                &[
                    output.name.as_str(),
                    output.kind().label(),
                    output.source_expression.as_str(),
                    group.as_str(),
                    consumers.as_str(),
                    output.status_label(),
                    status.as_str(),
                ],
            );
            OutputRegistryRow {
                status,
                status_tone,
                shown,
                group,
                consumers,
                size,
                size_tone,
            }
        })
        .collect();
    let shown = rows.iter().filter(|row| row.shown).count();
    let (mut status, tone) = output_registry_summary(
        reports.iter().map(|report| report.semantic_status()),
        outputs.len(),
    );
    // The count of what the filter left standing belongs beside the registry's
    // own count, not instead of it: the plan still holds every output, and a
    // head that reported only the visible ones would understate what a run
    // will capture.
    if shown != outputs.len() {
        status.push_str(&format!(" · showing {shown} of {}", outputs.len()));
    }
    let selected = cx.state.selected_saved_output.clone();
    let selected_output = selected
        .as_deref()
        .and_then(|name| outputs.iter().find(|output| output.name == name))
        .map(|output| (output.id, output.name.clone()));
    let mut pick = None;
    let mut plot = None;
    let mut saved = None;
    let mut remove = false;
    let mut duplicate = false;
    card_with_head(
        ui,
        |ui| {
            card_head_row(ui, "Saved outputs", Some((status.as_str(), tone)), |ui| {
                remove = Button::new("Remove")
                    .enabled(selected_output.is_some())
                    .show(ui)
                    .clicked();
                duplicate = Button::new("Duplicate")
                    .enabled(selected_output.is_some())
                    .show(ui)
                    .clicked();
            });
        },
        |ui| {
            // Withheld over an empty registry: a search box with nothing to
            // match is a control that reaches nothing.
            if !outputs.is_empty() {
                filter_row(ui, |ui| {
                    filter_field(
                        ui,
                        "simulation-plan.output-registry.filter",
                        "Filter name, expression or status…",
                        &mut cx.state.saved_output_filter,
                    );
                });
            }
            ledger_head(
                ui,
                &REGISTRY_COLUMNS,
                &[
                    "Name",
                    "Kind",
                    "Expression",
                    "Capture group",
                    "Consumers",
                    "Plot",
                    "Save",
                    "Est. size",
                    "Status",
                ],
            );
            // An empty registry and a filter that matched nothing are
            // different facts with different fixes, so they cannot share a
            // row: one says what the run stores when nothing is authored, the
            // other says the reader is looking through a narrowed view of
            // outputs that are still there.
            // Each of these is a sentence, and a name column is a name's
            // width: laid out as a row of cells they were elided to a
            // fragment, and the wider the registry grew the shorter the
            // fragment. An empty state has one thing to say, so it says it
            // across the row it replaces.
            if outputs.is_empty() {
                // What an empty registry means is the selection mode's answer,
                // not this row's: under Save all the run keeps every node.
                empty_registry_row(
                    ui,
                    &empty_registry_text(
                        cx.model.sim_setup.save_policy.output_selection_mode,
                        enabled_schematic_probe_outputs(cx.model),
                    ),
                    Tone::Neutral,
                );
            } else if shown == 0 {
                empty_registry_row(ui, "No matches", Tone::Neutral);
            }
            for (output, row) in outputs.iter().zip(&rows) {
                if !row.shown {
                    continue;
                }
                let response = ledger_row(
                    ui,
                    &REGISTRY_COLUMNS,
                    &[
                        (output.name.as_str(), Tone::Text),
                        (output.kind().label(), Tone::Neutral),
                        (output.source_expression.as_str(), Tone::Neutral),
                        (row.group.as_str(), Tone::Neutral),
                        (row.consumers.as_str(), Tone::Neutral),
                        ("", Tone::Neutral),
                        ("", Tone::Neutral),
                        (row.size.as_str(), row.size_tone),
                        (row.status.as_str(), row.status_tone),
                    ],
                    selected.as_deref() == Some(output.name.as_str()),
                    RowPress::Taken,
                );
                if response.clicked() {
                    pick = Some(output.name.clone());
                }
                // Drawn over the row, so the switch takes its own click and the row keeps the
                // rest.
                if let Some(cell) = column_rects(response.rect, &REGISTRY_COLUMNS).get(PLOT_COLUMN)
                {
                    let mut cell = cell_ui(ui, cell.shrink2(egui::vec2(CARD_PAD_X * 0.8, 0.0)));
                    let mut on = output.display_intent == SavedOutputDisplayIntent::Plot;
                    if switch_cell(&mut cell, &format!("Plot {}", output.name), &mut on)
                        .on_hover_text(if on {
                            "Plotted when a run ends, and drawn while it runs"
                        } else {
                            "Kept for the data browser, not plotted"
                        })
                        .changed()
                    {
                        plot = Some((output.id, output.name.clone(), on));
                    }
                }
                if let Some(cell) = column_rects(response.rect, &REGISTRY_COLUMNS).get(SAVE_COLUMN)
                {
                    let mut cell = cell_ui(ui, cell.shrink2(egui::vec2(CARD_PAD_X * 0.8, 0.0)));
                    let mut on = output.save;
                    if switch_cell(&mut cell, &format!("Save {}", output.name), &mut on)
                        .on_hover_text(if on {
                            "Stored at every point the analysis keeps"
                        } else {
                            "Kept as a recipe and evaluated on demand from the run's data"
                        })
                        .changed()
                    {
                        saved = Some((output.id, output.name.clone(), on));
                    }
                }
            }
            card_note(
                ui,
                "The filter is a view of this registry and nothing more: it hides rows, never \
             outputs, and a run captures every one the plan holds.",
            );
        },
    );
    let plan_id = cx
        .model
        .sim_setup
        .stable_analysis_plan()
        .map(|plan| plan.id())
        .ok();
    // A removal the reader confirmed in the destructive review is applied here,
    // by the page that staged it: this is the registry the row is in, so the
    // one route that can commit it is the one route that can show the reader it
    // happened. Taken before the button is read so a confirmed answer is never
    // left standing behind a click in the same frame.
    //
    // The table above was already drawn from the payload this is about to
    // change, so the frame is asked to run again: the confirming click landed
    // in the modal, and nothing else is coming to repaint the row it removed.
    let mut removal = plan_id
        .and_then(|plan_id| cx.state.plan_removal_review.take_confirmed_output(plan_id))
        .inspect(|_| ui.ctx().request_repaint())
        .and_then(|id| {
            outputs
                .iter()
                .find(|output| output.id == id)
                .map(|output| (id, output.name.clone()))
        });
    if let Some((output_id, name)) = selected_output
        && let Some(plan_id) = plan_id
    {
        if duplicate {
            let copy = unique_copy_name(&name, |candidate| {
                outputs
                    .iter()
                    .any(|output| output.name.eq_ignore_ascii_case(candidate))
            });
            let detail = format!("Duplicated saved output {name} as {copy}.");
            let committed = copy.clone();
            if commit_plan_change(cx, plan_id, &detail, move |workspace, plan_id| {
                workspace
                    .content
                    .duplicate_saved_output(plan_id, output_id, copy)
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            }) {
                // Selecting the copy is what makes duplicating useful: every
                // capture decision is already carried over, so the record
                // editor opens on the one field the copy exists to change.
                cx.state.saved_output_name_draft = None;
                cx.state.saved_output_expression_draft = None;
                cx.state.selected_saved_output = Some(committed);
            }
        } else if remove {
            // An output a group holds or a specification reads is not removed
            // on one click: the group's forecast and the requirement's source
            // both change with it, and neither is visible from this row.
            match removal_consequences(payload, &membership, output_id) {
                Some(consequences) => cx.state.plan_removal_review.open(
                    PlanRemovalTarget::Output {
                        plan: plan_id,
                        id: output_id,
                    },
                    name,
                    consequences,
                ),
                None => removal = Some((output_id, name)),
            }
        }
    }
    if let Some((output_id, name)) = removal
        && let Some(plan_id) = plan_id
    {
        let detail = format!("Removed saved output {name}.");
        // A refused removal leaves the record in the registry, so the
        // selection has to survive with it — clearing regardless would
        // close the editor on a row that is still there.
        if commit_plan_change(cx, plan_id, &detail, move |workspace, plan_id| {
            workspace
                .content
                .remove_saved_output(plan_id, output_id)
                .map(|_| ())
                .map_err(|error| error.to_string())
        }) && cx.state.selected_saved_output.as_deref() == Some(name.as_str())
        {
            cx.state.selected_saved_output = None;
        }
    }
    if let Some((output_id, name, on)) = saved {
        let detail = if on {
            format!("Saved output {name} is stored at every point.")
        } else {
            format!("Saved output {name} is evaluated on demand.")
        };
        replace_output(cx, output_id, &detail, move |output| output.save = on);
    }
    if let Some((output_id, name, on)) = plot {
        let (intent, detail) = if on {
            (
                SavedOutputDisplayIntent::Plot,
                format!("Saved output {name} is plotted."),
            )
        } else {
            (
                SavedOutputDisplayIntent::DataBrowserOnly,
                format!("Saved output {name} is kept for the data browser, not plotted."),
            )
        };
        replace_output(cx, output_id, &detail, move |output| {
            output.display_intent = intent;
        });
    }
    if let Some(name) = pick {
        // A draft belongs to the row it was typed into. Selecting another row
        // must not carry a half-typed name or expression onto it.
        if cx.state.selected_saved_output.as_deref() != Some(name.as_str()) {
            cx.state.saved_output_name_draft = None;
            cx.state.saved_output_expression_draft = None;
        }
        cx.state.selected_saved_output = Some(name);
    }
}

/// What removing this output orphans, or `None` when nothing reads it.
///
/// Two readers, both of them real and neither of them visible from the row's
/// own cells. A capture group holds the output — by naming it or by a rule
/// matching it — and removal changes what that group forecasts and stores; a
/// specification measures it, and removal takes the source the requirement is
/// judged from. An output no group holds and no requirement names is a record
/// nothing else in the plan is built on, and removing it is not a decision
/// worth a modal.
///
/// Membership is [`CaptureGroupMembership`], resolved over the authored
/// registry — the same resolver the row's "Capture group" cell and the Save
/// page's ledger state, so the review cannot claim a different owner than the
/// registry it was opened from.
fn removal_consequences(
    payload: &SimulationPlanPayload,
    membership: &CaptureGroupMembership,
    id: crate::product::SavedOutputId,
) -> Option<Vec<PlanRemovalConsequence>> {
    let index = payload
        .saved_outputs
        .iter()
        .position(|output| output.id == id)?;
    let output = &payload.saved_outputs[index];
    let owner = membership.owner(index);
    let group = payload
        .capture_groups
        .iter()
        .find(|group| group.id == owner && owner != CaptureGroup::ungrouped_id());
    let specs = payload
        .specs
        .iter()
        .filter(|spec| spec_reads_output(spec, output))
        .map(|spec| spec.measurement.clone())
        .collect::<Vec<_>>();
    if group.is_none() && specs.is_empty() {
        return None;
    }
    let mut consequences = Vec::new();
    if let Some(group) = group {
        // Named or matched is the difference between a group that loses a
        // member and a group whose rule simply stops matching one output, and
        // the reader repairs those two differently.
        let held = if group.members.contains(&output.id) {
            format!("{} · named", group.name)
        } else {
            format!("{} · matched by rule", group.name)
        };
        consequences.push(
            PlanRemovalConsequence::stated("Capture group holding it", held)
                .explained(PlanRemovalTone::Warn, "The group loses this output."),
        );
    } else {
        consequences.push(PlanRemovalConsequence::stated(
            "Capture group holding it",
            UNGROUPED_NAME,
        ));
    }
    consequences.push(if specs.is_empty() {
        PlanRemovalConsequence::stated("Specifications reading it", "none")
    } else {
        PlanRemovalConsequence::stated("Specifications reading it", specs.join(", ")).explained(
            PlanRemovalTone::Warn,
            "These specifications will report no result.",
        )
    });
    consequences.push(
        PlanRemovalConsequence::stated("Kind", output.kind().label())
            .explained(PlanRemovalTone::Aside, "Results already captured are kept."),
    );
    Some(consequences)
}

/// Whether one specification is measured from this output.
///
/// Three ways a `.MEAS` names an output and all of them are authored by hand:
/// the measurement carries the output's own name, the statement body names it,
/// or the statement body is written over the raw expression the output saves.
/// Matching the body by identifier token rather than by substring is what keeps
/// an output named `v` from being claimed by every expression containing the
/// letter.
fn spec_reads_output(spec: &crate::state::SpecEntry, output: &SavedOutput) -> bool {
    let name = output.name.trim();
    if name.is_empty() {
        return false;
    }
    if spec.measurement.trim().eq_ignore_ascii_case(name) {
        return true;
    }
    if spec
        .expression
        .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .any(|token| token.eq_ignore_ascii_case(name))
    {
        return true;
    }
    let expression = output.source_expression.trim();
    !expression.is_empty()
        && spec
            .expression
            .to_ascii_lowercase()
            .contains(&expression.to_ascii_lowercase())
}

/// Summarize the exact semantic states represented by the registry rows.
///
/// A runtime-bound output is intentionally neither invalid nor resolved: its
/// source evidence cannot exist until execution. Keeping that third state in
/// the heading prevents a warning row from being contradicted by an "all
/// resolve" success badge. A missing report is a controller contract failure
/// and is counted as unresolved instead of disappearing from the total.
fn output_registry_summary<'a>(
    statuses: impl IntoIterator<Item = &'a SavedOutputSemanticStatus>,
    expected: usize,
) -> (String, Tone) {
    if expected == 0 {
        return ("0 saved · nothing configured".to_owned(), Tone::Neutral);
    }

    let mut valid = 0usize;
    let mut runtime_bound = 0usize;
    let mut invalid = 0usize;
    let mut seen = 0usize;
    for status in statuses {
        seen = seen.saturating_add(1);
        match status {
            SavedOutputSemanticStatus::Valid { .. } => valid = valid.saturating_add(1),
            SavedOutputSemanticStatus::RuntimeBound { .. } => {
                runtime_bound = runtime_bound.saturating_add(1);
            }
            SavedOutputSemanticStatus::Invalid { .. } => invalid = invalid.saturating_add(1),
        }
    }
    invalid = invalid.saturating_add(expected.saturating_sub(seen));

    if invalid > 0 {
        (
            format!("{invalid} of {expected} do not resolve"),
            Tone::Error,
        )
    } else if runtime_bound > 0 {
        (
            format!("{expected} saved · {valid} resolve · {runtime_bound} bind at run time"),
            Tone::Neutral,
        )
    } else {
        (format!("{expected} saved"), Tone::Neutral)
    }
}

/// What an empty registry means, which is the selection mode's answer.
pub(super) fn empty_registry_text(
    mode: crate::state::OutputSelectionMode,
    schematic_probes: usize,
) -> String {
    format!(
        "No saved outputs \u{b7} {}",
        empty_registry_outcome(mode, schematic_probes)
    )
}

/// What a run stores when this plan's output registry holds nothing.
///
/// Save all keeps every node voltage and source current whatever the
/// registry holds. Selected only keeps what the sheet's enabled probes mint
/// (`rspice_simulation::output_contract::selection::enabled_probe_output_count`),
/// and with no probe either the dataset is left whole, because
/// `attach_saved_output_contracts` returns the queue untouched when the set is
/// empty.
pub fn empty_registry_outcome(
    mode: crate::state::OutputSelectionMode,
    schematic_probes: usize,
) -> String {
    let probes = format!(
        "{schematic_probes} schematic probe{}",
        if schematic_probes == 1 { "" } else { "s" }
    );
    match (mode, schematic_probes) {
        (crate::state::OutputSelectionMode::SaveAll, 0) => {
            "every node voltage and source current saved".to_owned()
        }
        (crate::state::OutputSelectionMode::SaveAll, _) => {
            format!("every node voltage and source current saved, and {probes}")
        }
        (crate::state::OutputSelectionMode::ExplicitOnly, 0) => "full dataset retained".to_owned(),
        (crate::state::OutputSelectionMode::ExplicitOnly, _) => format!("{probes} saved"),
    }
}

/// The outputs the simulation root's enabled probes would have a run save.
///
/// The root the run would execute, not the sheet on screen: the two are the
/// same sheet most of the time, and where they are not it is the run this
/// registry is about.
fn enabled_schematic_probe_outputs(model: &Model) -> usize {
    model
        .workspace
        .simulation_root_schematic(&model.workspace.content.active_view, &model.schematic)
        .map_or(0, |schematic| {
            rspice_simulation::output_contract::selection::enabled_probe_output_count(
                &schematic.document().probes,
            )
        })
}

/// One statement across the width of the registry, in place of its rows.
///
/// An empty registry and a filter that matched nothing are different facts
/// with different fixes, so they never share a row: one says what the run
/// stores when nothing is authored, the other says the reader is looking
/// through a narrowed view of outputs that are all still there.
fn empty_registry_row(ui: &mut Ui, statement: &str, tone: Tone) {
    ledger_row(ui, &[1.0], &[(statement, tone)], false, RowPress::Ignored);
}

fn status_cell(
    report: Option<&rspice_simulation::output_contract::SavedOutputPreflightReport>,
) -> (String, Tone) {
    match report
        .map(rspice_simulation::output_contract::SavedOutputPreflightReport::semantic_status)
    {
        // Resolving is the normal state, and says nothing.
        Some(SavedOutputSemanticStatus::Valid { .. }) => (String::new(), Tone::Neutral),
        Some(SavedOutputSemanticStatus::RuntimeBound { .. }) => {
            ("bound at run time".to_owned(), Tone::Neutral)
        }
        Some(SavedOutputSemanticStatus::Invalid { reason }) => (reason.clone(), Tone::Error),
        None => ("not checked".to_owned(), Tone::Neutral),
    }
}

/// The selected output's complete capture contract, editable in place.
///
/// These four fields decide what a run keeps and at what cost, and the Save &
/// streaming page reports totals over exactly them. Presenting them read-only
/// would leave an engineer able to see a capture budget they had no way to
/// change short of deleting the output and authoring it again.
fn selected_record(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, payload: &SimulationPlanPayload) {
    let selected = cx
        .state
        .selected_saved_output
        .as_ref()
        .and_then(|name| {
            payload
                .saved_outputs
                .iter()
                .find(|output| &output.name == name)
        })
        .cloned();
    let Some(output) = selected else {
        card(
            ui,
            "Selected output",
            Some(("none selected", Tone::Neutral)),
            |ui| {
                card_note(
                    ui,
                    "Select a row above to see the complete contract: which analyses it applies \
                     to, whether it plots and whether every point is saved.",
                );
            },
        );
        return;
    };
    let title = format!("Selected output · {}", output.name);
    let analyses = AnalysesSelect::of(cx.model, &output.compatible_analyses);
    // Which group this output ends up in, and whether it got there by being
    // named or by matching a rule. The two read differently on purpose: an
    // engineer needs to know whether moving a rule would move this output.
    let capture_owner = crate::state::CaptureGroupMembership::resolve(
        &payload.capture_groups,
        &payload.saved_outputs,
    );
    let owner_name = payload
        .saved_outputs
        .iter()
        .position(|candidate| candidate.id == output.id)
        .map(|index| capture_owner.owner(index))
        .and_then(|id| payload.capture_groups.iter().find(|group| group.id == id))
        .map_or_else(
            || crate::state::UNGROUPED_NAME.to_owned(),
            |group| group.name.clone(),
        );
    let named_by = payload
        .capture_groups
        .iter()
        .find(|group| group.members.contains(&output.id));
    let capture_current = named_by.map_or_else(
        || format!("By rule · {owner_name}"),
        |group| group.name.clone(),
    );
    let mut capture_choices = vec![CAPTURE_BY_RULE.to_owned()];
    capture_choices.extend(
        payload
            .capture_groups
            .iter()
            .map(|group| group.name.clone()),
    );

    let mut name = cx
        .state
        .saved_output_name_draft
        .clone()
        .unwrap_or_else(|| output.name.clone());
    let mut expression = cx
        .state
        .saved_output_expression_draft
        .clone()
        .unwrap_or_else(|| output.source_expression.clone());

    // One `Cell` rather than four mutable captures: `field_pair` holds two
    // controls at once, and two closures cannot borrow the same slot mutably.
    let edit: std::cell::Cell<Option<OutputEdit>> = std::cell::Cell::new(None);
    // Membership is not a field of the output — it belongs to the group that
    // claims it — so it cannot ride on `OutputEdit`. `Some(None)` is the
    // request to stop naming this output and let the rules decide again.
    let membership: std::cell::Cell<Option<Option<crate::product::CaptureGroupId>>> =
        std::cell::Cell::new(None);
    let released = std::cell::Cell::new(false);
    let handoff: std::cell::Cell<Option<EditorHandoff>> = std::cell::Cell::new(None);
    let view_trace = std::cell::Cell::new(false);
    let dataset = super::output_evidence::selected_plan_dataset(cx.model).is_some();
    let dataset_rule = if cx.model.simulation.active_run().is_some() {
        "The active dataset was not produced by this simulation plan, so its measurements and units cannot be used here."
    } else {
        EditorHandoff::DATASET_RULE
    };
    // Resolved once, before the card draws: the control's label promises a
    // retained trace, so what it costs to know whether one exists is paid
    // here rather than after a click that would have to apologise.
    let trace = materialized_traces(cx.model, &output);
    card(
        ui,
        &title,
        Some((output.kind().label(), Tone::Neutral)),
        |ui| {
            card_body(ui, |ui| {
                // A mistyped node name is the most common thing wrong with a
                // saved output, and re-authoring the whole contract to fix one
                // character is not an edit path.
                field_pair(
                    ui,
                    ("Name", &mut |ui: &mut Ui, width: f32| {
                        released.set(
                            released.get() | mono_input(ui, "Name", &mut name, width).lost_focus(),
                        );
                    }),
                    Some(("Expression", &mut |ui: &mut Ui, width: f32| {
                        released.set(
                            released.get()
                                | mono_input(ui, "Expression", &mut expression, width).lost_focus(),
                        );
                    })),
                );
                field_pair(
                    ui,
                    ("Applies to", &mut |ui: &mut Ui, width: f32| {
                        if let Some(scope) = select_with_details(
                            ui,
                            "simulation.outputs.scope",
                            "Applies to",
                            &analyses.current,
                            &analyses.labels,
                            &analyses.details,
                            width,
                        )
                        .picked
                        .and_then(|index| analyses.picked(index))
                        {
                            edit.set(Some(OutputEdit::Scope(scope)));
                        }
                    }),
                    Some(("Save", &mut |ui: &mut Ui, _width: f32| {
                        let mut save = output.save;
                        if switch_cell(ui, &format!("Save {}", output.name), &mut save)
                            .on_hover_text(if save {
                                "Stored at every point the analysis keeps"
                            } else {
                                "Kept as a recipe and evaluated on demand from the run's data"
                            })
                            .changed()
                        {
                            edit.set(Some(OutputEdit::Save(save)));
                        }
                    })),
                );
                field_pair(
                    ui,
                    ("Plot", &mut |ui: &mut Ui, _width: f32| {
                        let mut plot = output.display_intent == SavedOutputDisplayIntent::Plot;
                        if switch_cell(ui, &format!("Plot {}", output.name), &mut plot)
                            .on_hover_text(if plot {
                                "Plotted when a run ends, and drawn while it runs"
                            } else {
                                "Kept for the data browser, not plotted"
                            })
                            .changed()
                        {
                            edit.set(Some(OutputEdit::Plot(plot)));
                        }
                    }),
                    Some(("Capture group", &mut |ui: &mut Ui, width: f32| {
                        if let Some(index) = select(
                            ui,
                            "simulation.outputs.capture-group",
                            "Capture group",
                            &capture_current,
                            &capture_choices,
                            width,
                        ) {
                            membership.set(Some(
                                index
                                    .checked_sub(1)
                                    .and_then(|position| payload.capture_groups.get(position))
                                    .map(|group| group.id),
                            ));
                        }
                    })),
                );
                if output.kind() == crate::state::SavedOutputKind::RawVoltageOrCurrent {
                    card_note(
                        ui,
                        "Use V(node), V(node+, node-), I(device), or a retained terminal current such as @M1[ig] or @Q1[ic]. HB currents include displacement current and use peak-amplitude phasors. Positive terminal current enters the device.",
                    );
                }
                if output.kind() == crate::state::SavedOutputKind::DerivedExpression {
                    card_note(
                        ui,
                        "Quote a curve's full name to select a typed result such as a QPXF transfer or group-delay segment. Use mag(...), phase(...) or real(...) for projections. QPAC V(...) and I(...) probes use the analysis's selected output tuple.",
                    );
                    field_pair(
                        ui,
                        ("Signal arithmetic", &mut |ui: &mut Ui, width: f32| {
                            if let Some(index) = select(
                                ui,
                                "simulation.outputs.complex-policy",
                                "Signal arithmetic",
                                output.complex_policy.label(),
                                &ComplexExpressionPolicy::ALL
                                    .map(|policy| policy.label().to_owned()),
                                width,
                            ) {
                                edit.set(Some(OutputEdit::ComplexPolicy(
                                    ComplexExpressionPolicy::ALL[index],
                                )));
                            }
                        }),
                        None,
                    );
                    if output.complex_policy.reads_magnitudes() {
                        card_note(
                            ui,
                            "This expression uses the magnitudes of complex source signals. Select rectangular arithmetic to include phase in future evaluations. Existing retained results stay unchanged.",
                        );
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                    for action in EditorHandoff::ALL {
                        let enabled = dataset || !action.needs_dataset();
                        let response = Button::new(action.label()).enabled(enabled).show(ui);
                        if !enabled {
                            response.on_hover_text(dataset_rule);
                        } else if response.on_hover_text(action.hint()).clicked() {
                            handoff.set(Some(action));
                        }
                    }
                    // Not an `EditorHandoff`: those three are existing
                    // commands, and this one resolves a waveform inside a
                    // specific retained analysis, which no command names.
                    let label = if trace.as_ref().is_ok_and(|(_, indices)| indices.len() > 1) {
                        "View traces"
                    } else {
                        "View trace"
                    };
                    let response = Button::new(label).enabled(trace.is_ok()).show(ui);
                    match &trace {
                        Ok(_) => {
                            if response
                                .on_hover_text(
                                    "Open every retained trace this output materialized in Results",
                                )
                                .clicked()
                            {
                                view_trace.set(true);
                            }
                        }
                        Err(reason) => {
                            response.on_hover_text(reason);
                        }
                    }
                });
            });
            card_note(
                ui,
                "Changing a capture policy is a plan-configuration change: it moves the plan \
                 revision, so a preflight taken against the previous policy no longer authorizes \
                 a dispatch. The calculator composes an expression against this plan; measurement \
                 authoring and unit diagnostics read a retained dataset, so they stay disabled \
                 until a run has been kept.",
            );
        },
    );
    // Naming an output into a group is not an edit to the output — the group
    // holds the list — so it does not go through `replace_output`. It goes
    // through the same plan transaction, which is what makes it produce a
    // receipt and re-resolve membership like every other registry edit.
    if let Some(request) = membership.take() {
        let held = named_by.map(|group| group.id);
        let target = request.or(held);
        if held != request
            && let Some(target) = target
            && let Ok(plan_id) = cx
                .model
                .sim_setup
                .stable_analysis_plan()
                .map(|plan| plan.id())
        {
            let output_id = output.id;
            let named = request.is_some();
            let detail = match request
                .and_then(|id| payload.capture_groups.iter().find(|group| group.id == id))
            {
                Some(group) => format!(
                    "Named saved output {} into capture group {}.",
                    output.name, group.name
                ),
                None => format!(
                    "Released saved output {} to capture-group rules.",
                    output.name
                ),
            };
            commit_plan_change(cx, plan_id, &detail, move |workspace, plan_id| {
                workspace
                    .content
                    .set_capture_group_member(plan_id, target, output_id, named)
                    .map_err(|error| error.to_string())
            });
        }
    } else if let Some(edit) = edit.take() {
        let detail = edit.detail(&output.name, cx.model);
        replace_output(cx, output.id, &detail, |target| edit.apply(target));
    } else if released.get() {
        let renamed = name.trim() != output.name;
        let rewritten = expression.trim() != output.source_expression;
        // Name and expression are one transaction here, so they share one
        // outcome. Text nobody changed is settled by definition; text that was
        // changed is settled only once the plan has adopted it.
        let settled = if renamed || rewritten {
            let detail = if renamed {
                format!("Renamed saved output {} to {}.", output.name, name.trim())
            } else {
                format!(
                    "Rewrote saved output {} as {}.",
                    output.name,
                    expression.trim()
                )
            };
            let committed = replace_output(cx, output.id, &detail, |target| {
                target.name = name.trim().to_owned();
                target.source_expression = expression.trim().to_owned();
            });
            // The registry selects by name, so a rename has to carry the
            // selection with it or the record would deselect itself.
            if committed && renamed {
                cx.state.selected_saved_output = Some(name.trim().to_owned());
            }
            committed
        } else {
            true
        };
        if settled {
            cx.state.saved_output_name_draft = None;
            cx.state.saved_output_expression_draft = None;
        } else {
            // A refused edit keeps both fields exactly as they were typed. The
            // refusal is reported on the lifecycle channel; clearing the drafts
            // as well snapped the card back to the stored record, so the reader
            // was told an expression was rejected and simultaneously shown the
            // one it replaced, with no way back to what they had written.
            cx.state.saved_output_name_draft = Some(name);
            cx.state.saved_output_expression_draft = Some(expression);
        }
    } else {
        if name != output.name {
            cx.state.saved_output_name_draft = Some(name);
        }
        if expression != output.source_expression {
            cx.state.saved_output_expression_draft = Some(expression);
        }
    }
    // Dispatched after the record's own edits so that clicking a hand-off,
    // which takes focus off the field being typed into, commits that edit
    // rather than discarding it.
    if let Some(action) = handoff.take() {
        action.dispatch(cx);
    } else if view_trace.get()
        && let Ok((analysis_index, waveform_indices)) = trace
    {
        open_materialized_traces(cx, analysis_index, &waveform_indices);
    }
}

/// Where the active plan dataset stored this output, or why it did not.
///
/// The receipt is the authority, not the waveform list: a name that happens
/// to match is not evidence that this contract produced it, and a contract
/// that was deferred, suppressed or refused says so in its own words.
pub fn materialized_traces(
    model: &Model,
    output: &SavedOutput,
) -> Result<(usize, Vec<usize>), String> {
    let run = super::output_evidence::selected_plan_dataset(model).ok_or_else(|| {
        if model.simulation.active_run().is_some() {
            "The active dataset was not produced by this plan, so it holds no trace for this \
             output."
                .to_owned()
        } else {
            "No run has been retained, so this output has no stored trace.".to_owned()
        }
    })?;
    let mut refusal = None;
    for (analysis_index, analysis) in run.analyses.iter().enumerate() {
        let Some(receipt) = analysis
            .saved_output_receipts
            .iter()
            .find(|receipt| receipt.output_id == output.id)
        else {
            continue;
        };
        match &receipt.status {
            crate::state::SavedOutputMaterializationStatus::Materialized { .. }
            | crate::state::SavedOutputMaterializationStatus::MaterializedDcFamily { .. } => {
                let family_index = matches!(
                    receipt.status,
                    crate::state::SavedOutputMaterializationStatus::MaterializedDcFamily { .. }
                )
                .then(|| {
                    analysis
                        .waveforms
                        .iter()
                        .enumerate()
                        .map(|(index, waveform)| (waveform.name.as_str(), index))
                        .collect::<std::collections::HashMap<_, _>>()
                });
                let indices = receipt.status.materialized_waveforms().map(|(name, _)| {
                    match &family_index {
                        Some(index) => index.get(name).copied(),
                        None => analysis.waveforms.iter().position(|waveform| waveform.name == name),
                    }
                        .ok_or_else(|| format!("The receipt names waveform {name}, which the retained analysis no longer holds."))
                }).collect::<Result<Vec<_>, _>>();
                match indices {
                    Ok(indices) if !indices.is_empty() => return Ok((analysis_index, indices)),
                    Ok(_) => {
                        refusal.get_or_insert(
                            "The saved-output receipt contains no materialized traces.".to_owned(),
                        );
                    }
                    Err(error) => {
                        refusal.get_or_insert(error);
                    }
                }
            }
            crate::state::SavedOutputMaterializationStatus::Evaluated { value } => {
                refusal.get_or_insert(format!(
                    "This output reads one number, {}, so there is no trace to open.",
                    rspice_results::verification::format_value(value.value(), "")
                ));
            }
            crate::state::SavedOutputMaterializationStatus::Deferred => {
                refusal.get_or_insert(
                    "This output is deferred in the retained dataset: it is evaluated on demand \
                     rather than stored, so there is no trace to open. Materialize it from the \
                     dataset manifest first."
                        .to_owned(),
                );
            }
            crate::state::SavedOutputMaterializationStatus::Unavailable { reason } => {
                refusal.get_or_insert(format!("This output was not materialized: {reason}"));
            }
        }
    }
    Err(refusal.unwrap_or_else(|| {
        "The retained dataset holds no receipt for this output, so it was never stored.".to_owned()
    }))
}

/// Reveal every member of one stored output without altering retained data.
pub fn open_materialized_traces(
    cx: &mut Cx<'_, SimulateFeature>,
    analysis_index: usize,
    waveform_indices: &[usize],
) {
    use crate::workbench::framework::requests::ShowWaveforms;
    use rspice_results::result_presentation::{
        AnalysisPresentationKey, SourceWaveformPresentationKey,
    };
    use rspice_results_ui::selection::SelectedResultTrace;
    let Some(run) = cx.model.simulation.active_run() else {
        return;
    };
    let Some(analysis) = run.analyses.get(analysis_index) else {
        return;
    };
    let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
    let Some(visibility) = waveform_indices
        .iter()
        .map(|index| {
            analysis.waveforms.get(*index).map(|waveform| {
                (
                    SourceWaveformPresentationKey::new(key, &waveform.name),
                    waveform.visible,
                )
            })
        })
        .collect::<Option<Vec<_>>>()
    else {
        return;
    };
    if visibility.is_empty() {
        return;
    }
    let selected = if waveform_indices.len() == 1 {
        SelectedResultTrace::from_run_indices(run, analysis_index, waveform_indices[0])
    } else {
        None
    };
    if !cx.model.simulation.select_analysis(analysis_index) {
        return;
    }
    // Raised first and taken once the viewer's command has run, so the
    // waveforms are revealed and selected in the viewer it opened. The
    // command only chooses the waveform viewer and activates Results, and
    // reads none of the visibility, the selection or the cursors, so they
    // end as if they had been written before it.
    cx.wb.outbox.push(ShowWaveforms {
        visibility,
        selected,
    });
    cx.execute(ids::RESULT_WAVEFORMS);
}

/// The surfaces the expression editor hands off to.
///
/// Each is an existing workbench command. The card dispatches rather than
/// growing its own copy, so the calculator, the scalar-measurement author and
/// the diagnostics window keep one owner apiece.
#[derive(Clone, Copy)]
pub enum EditorHandoff {
    Calculator,
    ScalarMeasurement,
    UnitDiagnostics,
}

impl EditorHandoff {
    pub const ALL: [Self; 3] = [
        Self::Calculator,
        Self::ScalarMeasurement,
        Self::UnitDiagnostics,
    ];

    /// Why the two dataset-backed hand-offs are disabled.
    ///
    /// Stated on the control and again in the card's closing note, because a
    /// reason only a hover reveals is a reason the reader has to guess exists.
    pub(super) const DATASET_RULE: &'static str =
        "No run has been retained, so there is nothing to measure or diagnose against.";

    pub const fn label(self) -> &'static str {
        match self {
            Self::Calculator => "Open calculator…",
            // Named for what the command opens. It is an author for one
            // finite scalar measurement over the active analysis, not a
            // catalog of templates, so "insert from library" would name a
            // surface that does not exist.
            Self::ScalarMeasurement => "New scalar measurement…",
            Self::UnitDiagnostics => "Unit diagnostics…",
        }
    }

    const fn hint(self) -> &'static str {
        match self {
            Self::Calculator => "Compose and evaluate an expression without saving it to the plan.",
            Self::ScalarMeasurement => {
                "Evaluate a scalar expression over the active result and keep its value in the \
                 result document. It opens in Results."
            }
            Self::UnitDiagnostics => {
                "Report the inferred unit and dimensional check for the expressions the active \
                 dataset holds."
            }
        }
    }

    /// Whether the hand-off resolves against a retained dataset.
    ///
    /// This restates the dataset clause of the two commands' availability
    /// rules rather than asking whether the commands are enabled, and
    /// deliberately.
    /// Their rules also require the reader to already be on a result surface,
    /// which from here is never true and which the dispatch below answers by
    /// navigating there instead. Asking the command directly would disable
    /// both hand-offs permanently and name the route as the reason.
    pub const fn needs_dataset(self) -> bool {
        matches!(self, Self::ScalarMeasurement | Self::UnitDiagnostics)
    }

    const fn command(self) -> CommandKey {
        match self {
            Self::Calculator => ids::CALCULATOR,
            Self::ScalarMeasurement => ids::MEASUREMENT_LIBRARY,
            Self::UnitDiagnostics => ids::EXPRESSION_DIAGNOSTICS,
        }
    }

    pub fn dispatch(self, cx: &mut Cx<'_, SimulateFeature>) {
        // Add measurement draws over the result viewer. Activating Results
        // first is what makes the hand-off land somewhere the reader can see,
        // rather than opening a form behind this page. The calculator and the
        // diagnostics window are modeless tools the frame paints over
        // whatever workspace is open, so they need no route change.
        if matches!(self, Self::ScalarMeasurement) {
            cx.wb.activate(crate::workbench::state::Workspace::Results);
        }
        cx.execute(self.command());
    }
}

/// The option that means "no group names this output; the rules decide".
const CAPTURE_BY_RULE: &str = "By rule";

/// One accepted change to a saved output's capture contract.
///
/// Kept as data rather than a closure so the four controls can write to a
/// single slot, and so the receipt wording lives next to the change it
/// describes.
enum OutputEdit {
    ComplexPolicy(ComplexExpressionPolicy),
    Scope(SavedOutputCompatibility),
    Save(bool),
    Plot(bool),
}

impl OutputEdit {
    fn apply(self, target: &mut SavedOutput) {
        match self {
            Self::ComplexPolicy(policy) => target.complex_policy = policy,
            Self::Scope(scope) => target.compatible_analyses = scope,
            Self::Save(save) => target.save = save,
            Self::Plot(plot) => {
                target.display_intent = if plot {
                    SavedOutputDisplayIntent::Plot
                } else {
                    SavedOutputDisplayIntent::DataBrowserOnly
                };
            }
        }
    }

    fn detail(&self, name: &str, model: &Model) -> String {
        match self {
            Self::ComplexPolicy(policy) => {
                format!("Set saved output {name} to {}.", policy.label())
            }
            Self::Scope(scope) => format!(
                "Scoped saved output {name} to {}.",
                AnalysesSelect::of(model, scope).current
            ),
            Self::Save(true) => format!("Saved output {name} is stored at every point."),
            Self::Save(false) => format!("Saved output {name} is evaluated on demand."),
            Self::Plot(true) => format!("Saved output {name} is plotted."),
            Self::Plot(false) => {
                format!("Saved output {name} is kept for the data browser, not plotted.")
            }
        }
    }
}

/// An output's Analyses select, in the Add output dialog and on its card:
/// every analysis that can give it a value, then each of the plan's analyses,
/// which a pick adds to the chosen set or takes out of it. One select authors
/// "all" or a set of any number, so no fixed set needs a choice of its own.
///
/// Each analysis is offered under the name it is shown by everywhere else —
/// `SimulationPlan::instance_list_label`, which adds an execution position only
/// to the instances naming deliberately leaves sharing one label.
pub(crate) struct AnalysesSelect {
    /// What the well reads: every compatible analysis, or the chosen ones.
    pub current: String,
    pub labels: Vec<String>,
    /// "chosen" beside each analysis in the set; nothing beside the rest.
    pub details: Vec<String>,
    picks: Vec<Option<crate::product::AnalysisInstanceId>>,
    scope: SavedOutputCompatibility,
}

impl AnalysesSelect {
    pub(crate) fn of(model: &Model, scope: &SavedOutputCompatibility) -> Self {
        let all = SavedOutputCompatibility::AllCompatibleAnalyses;
        let mut labels = vec![all.label().to_owned()];
        let mut details = vec![String::new()];
        let mut picks = vec![None];
        let mut names = std::collections::HashMap::new();
        if let Ok(plan) = model.sim_setup.stable_analysis_plan() {
            for (index, instance) in plan.instances().iter().enumerate() {
                let label = plan
                    .instance_list_label(index)
                    .unwrap_or_else(|| instance.display_name().to_owned());
                names.insert(instance.id(), label.clone());
                details.push(if scope.chooses(instance.id()) {
                    "chosen".to_owned()
                } else {
                    String::new()
                });
                labels.push(label);
                picks.push(Some(instance.id()));
            }
        }
        let current = match scope {
            SavedOutputCompatibility::AllCompatibleAnalyses => all.label().to_owned(),
            SavedOutputCompatibility::Chosen { analyses } => analyses
                .iter()
                .map(|id| {
                    names
                        .get(id)
                        .cloned()
                        .unwrap_or_else(|| "an analysis no longer in the plan".to_owned())
                })
                .collect::<Vec<_>>()
                .join(", "),
        };
        Self {
            current,
            labels,
            details,
            picks,
            scope: scope.clone(),
        }
    }

    /// The analyses after option `index` is picked: every compatible one, or
    /// the set with that analysis added or taken out. Taking out the last one
    /// leaves every compatible analysis rather than none.
    pub(crate) fn picked(&self, index: usize) -> Option<SavedOutputCompatibility> {
        let Some(id) = *self.picks.get(index)? else {
            return Some(SavedOutputCompatibility::AllCompatibleAnalyses);
        };
        let mut analyses = match &self.scope {
            SavedOutputCompatibility::AllCompatibleAnalyses => Vec::new(),
            SavedOutputCompatibility::Chosen { analyses } => analyses.clone(),
        };
        if let Some(position) = analyses.iter().position(|chosen| *chosen == id) {
            analyses.remove(position);
        } else {
            analyses.push(id);
        }
        Some(if analyses.is_empty() {
            SavedOutputCompatibility::AllCompatibleAnalyses
        } else {
            SavedOutputCompatibility::Chosen { analyses }
        })
    }
}

/// Replace one saved output as a single plan-configuration transaction.
///
/// Reports whether the change was adopted, so a caller that has to follow the
/// record — a rename moving the registry selection — only does so when the
/// plan actually took the edit.
fn replace_output(
    cx: &mut Cx<'_, SimulateFeature>,
    output_id: crate::product::SavedOutputId,
    detail: &str,
    apply: impl FnOnce(&mut SavedOutput),
) -> bool {
    let Ok(plan_id) = cx
        .model
        .sim_setup
        .stable_analysis_plan()
        .map(|plan| plan.id())
    else {
        return false;
    };
    let Some(mut replacement) = cx
        .model
        .workspace
        .content
        .plan_data(plan_id)
        .and_then(|payload| {
            payload
                .saved_outputs
                .iter()
                .find(|output| output.id == output_id)
                .cloned()
        })
    else {
        return false;
    };
    apply(&mut replacement);
    commit_plan_change(cx, plan_id, detail, move |workspace, plan_id| {
        workspace
            .content
            .replace_saved_output(plan_id, output_id, replacement)
            .map(|_| ())
            .map_err(|error| error.to_string())
    })
}

/// What a run will retain.
///
/// A projection of [`capture_ledger::CaptureLedger::total_bytes`], which is
/// where the arithmetic lives: this card used to fold the authored records'
/// estimates and multiply by the declared point count, which priced a
/// nominal-only analysis at every corner and ignored the group overrides a run
/// actually executes under — so the number here, the Save page's ledger and the
/// preparation gate were three opinions that happened to be within a factor of
/// each other.
///
/// Outputs whose size is indeterminate are still listed rather than folded in
/// as zero: a total that silently omitted them would understate the budget by
/// exactly the outputs the plan knows least about.
fn storage_read(ui: &mut Ui, check: &OutputCheck) {
    let ledger = &check.ledger;
    let (exact_bytes, indeterminate, tasks) = match &check.captured {
        Ok((_, reports, _)) => {
            let tasks = reports
                .iter()
                .map(SavedOutputPreflightReport::compatible_analysis_count)
                .sum::<usize>();
            let named = ledger
                .indeterminate()
                .iter()
                .map(|output| output.name.clone())
                .collect::<Vec<_>>();
            (ledger.total_bytes(), named, tasks)
        }
        // A plan whose effective set cannot be resolved has no forecast, and
        // this card says so rather than pricing the authored records instead.
        Err(_) => (0, Vec::new(), 0),
    };
    card(
        ui,
        "What a run will retain",
        Some(("derived from the plan", Tone::Neutral)),
        |ui| {
            card_body(ui, |ui| {
                rule_row(
                    ui,
                    "Prepared retention forecast",
                    &format_bytes(exact_bytes),
                );
                rule_row(ui, "Captured by a run", &capture_count(ledger));
                rule_row(
                    ui,
                    "Compatible tasks",
                    &format!("{tasks} · summed over every enabled analysis"),
                );
                rule_row(
                    ui,
                    "Not yet bounded",
                    &if indeterminate.is_empty() {
                        "none".to_owned()
                    } else {
                        indeterminate.join(" · ")
                    },
                );
            });
            card_note(
                ui,
                "The total includes authored outputs, shared deferred source-state ceilings, and \
                 the global Run Set point count. Shared source state is counted once per prepared \
                 analysis, not once per deferred expression. An output whose size cannot be \
                 bounded before the solve is listed rather than counted as zero.",
            );
        },
    );
}

/// How many outputs a run captures and how many of them stream, as Outputs
/// and Save both state it: "18 outputs · 17 streamed".
pub(super) fn capture_count(ledger: &capture_ledger::CaptureLedger) -> String {
    let captured = ledger.output_count();
    format!(
        "{captured} output{} \u{b7} {} streamed",
        if captured == 1 { "" } else { "s" },
        ledger.streamed_count()
    )
}

#[cfg(test)]
mod tests {
    use super::{AnalysesSelect, Tone, output_registry_summary};
    use crate::simulation::plan::AnalysisKind;
    use crate::state::SavedOutputCompatibility;
    use crate::workbench::simulate::test_host::SimulateTestHost;
    use rspice_simulation::output_contract::SavedOutputSemanticStatus;

    /// The scope picker offers each analysis under the name the rest of the
    /// product shows it by, and positions only what naming leaves ambiguous.
    ///
    /// The picker used to read `Only #2 · TRAN`, which names neither the
    /// analysis an engineer titled nor anything they typed. It now reads the
    /// display name, through the plan's own
    /// `SimulationPlan::instance_list_label`, so this page cannot disagree with
    /// the plan, the receipts or the jobs manager about what one analysis is
    /// called.
    #[test]
    fn the_scope_picker_offers_analyses_by_the_name_they_are_shown_by() {
        let mut state = SimulateTestHost::default();
        let (first, second, named) = {
            let plan = state
                .model
                .sim_setup
                .stable_analysis_plan_mut()
                .expect("the test instance carries a stable plan");
            let (first, _) = plan
                .insert(AnalysisKind::Transient)
                .expect("a transient inserts");
            let (second, _) = plan
                .insert(AnalysisKind::Transient)
                .expect("a second transient inserts");
            let (named, _) = plan.insert(AnalysisKind::Ac).expect("an AC inserts");
            plan.set_instance_name(named, "Loop gain")
                .expect("the name is free");
            (first, second, named)
        };

        let all = SavedOutputCompatibility::AllCompatibleAnalyses;
        let picker = AnalysesSelect::of(&state.model, &all);
        let label_of = |wanted| {
            let index = picker
                .picks
                .iter()
                .position(|pick| *pick == Some(wanted))
                .expect("every instance in the plan earns an option");
            picker.labels[index].clone()
        };

        assert_eq!(label_of(named), "Loop gain");
        assert_ne!(
            label_of(first),
            label_of(second),
            "two unnamed transients still have to be distinguishable"
        );
        for label in [label_of(first), label_of(second)] {
            assert!(
                label.starts_with('#') && label.ends_with(AnalysisKind::Transient.label()),
                "an ambiguous instance keeps its plan position: {label}"
            );
        }
    }

    /// Analyses are every compatible one or a chosen set of any number, and
    /// the one select authors both: a pick adds an analysis to the set or
    /// takes it out, and the well names what the set holds.
    #[test]
    fn the_analyses_picker_builds_a_set_of_any_number() {
        let mut state = SimulateTestHost::default();
        let (tran, ac, stb) = {
            let plan = state
                .model
                .sim_setup
                .stable_analysis_plan_mut()
                .expect("the test instance carries a stable plan");
            let mut add = |kind, name| {
                let (id, _) = plan.insert(kind).expect("the analysis inserts");
                plan.set_instance_name(id, name).expect("the name is free");
                id
            };
            (
                add(AnalysisKind::Transient, "tran1"),
                add(AnalysisKind::Ac, "ac1"),
                add(AnalysisKind::Stb, "stb1"),
            )
        };
        let pick = |scope: &SavedOutputCompatibility, name: &str| {
            let picker = AnalysesSelect::of(&state.model, scope);
            let index = picker
                .labels
                .iter()
                .position(|label| label == name)
                .expect("the analysis is offered");
            picker.picked(index).expect("the option exists")
        };
        let all = SavedOutputCompatibility::AllCompatibleAnalyses;

        let one = pick(&all, "ac1");
        assert_eq!(one, SavedOutputCompatibility::only(ac));
        let two = pick(&one, "stb1");
        assert_eq!(
            two,
            SavedOutputCompatibility::Chosen {
                analyses: vec![ac, stb]
            }
        );
        let picker = AnalysesSelect::of(&state.model, &two);
        assert_eq!(picker.current, "ac1, stb1");
        let chosen = |name: &str| {
            let index = picker
                .labels
                .iter()
                .position(|label| label == name)
                .unwrap();
            picker.details[index].clone()
        };
        assert_eq!(
            [chosen("tran1"), chosen("ac1"), chosen("stb1")],
            ["", "chosen", "chosen"]
        );
        assert!(!two.chooses(tran));

        assert_eq!(pick(&two, "ac1"), SavedOutputCompatibility::only(stb));
        assert_eq!(
            pick(&SavedOutputCompatibility::only(stb), "stb1"),
            all,
            "taking out the last analysis leaves every compatible one, not none"
        );
        assert_eq!(pick(&two, all.label()), all);
    }

    #[test]
    fn registry_summary_never_calls_runtime_bound_outputs_resolved() {
        let statuses = [
            SavedOutputSemanticStatus::Valid {
                detail: "elaborated node".to_owned(),
            },
            SavedOutputSemanticStatus::RuntimeBound {
                reason: "derived result exists only after execution".to_owned(),
            },
        ];

        assert_eq!(
            output_registry_summary(statuses.iter(), statuses.len()),
            (
                "2 saved · 1 resolve · 1 bind at run time".to_owned(),
                Tone::Neutral,
            ),
        );
    }

    #[test]
    fn registry_summary_fails_closed_when_a_report_is_missing() {
        let status = SavedOutputSemanticStatus::Valid {
            detail: "elaborated node".to_owned(),
        };

        assert_eq!(
            output_registry_summary(std::iter::once(&status), 2),
            ("1 of 2 do not resolve".to_owned(), Tone::Error),
        );
    }

    #[test]
    fn empty_output_registry_is_neutral() {
        assert_eq!(
            output_registry_summary(std::iter::empty(), 0),
            ("0 saved · nothing configured".to_owned(), Tone::Neutral),
        );
    }

    /// The empty row states what the mode will actually save, in every mode:
    /// Save all keeps every node whatever is authored, and an enabled probe
    /// is saved in either mode.
    #[test]
    fn an_empty_registry_states_what_its_selection_mode_will_save() {
        use crate::state::OutputSelectionMode;

        assert_eq!(
            super::empty_registry_outcome(OutputSelectionMode::SaveAll, 0),
            "every node voltage and source current saved"
        );
        assert_eq!(
            super::empty_registry_outcome(OutputSelectionMode::ExplicitOnly, 0),
            "full dataset retained"
        );
        assert_eq!(
            super::empty_registry_outcome(OutputSelectionMode::SaveAll, 1),
            "every node voltage and source current saved, and 1 schematic probe"
        );
        assert_eq!(
            super::empty_registry_outcome(OutputSelectionMode::ExplicitOnly, 1),
            "1 schematic probe saved"
        );
        assert_eq!(
            super::empty_registry_outcome(OutputSelectionMode::ExplicitOnly, 3),
            "3 schematic probes saved"
        );
        for mode in OutputSelectionMode::ALL {
            let row = super::empty_registry_text(mode, 2);
            assert!(
                row.starts_with("No saved outputs")
                    && row.ends_with(&super::empty_registry_outcome(mode, 2)),
                "the row states the outcome rather than a second account of it: {row}"
            );
        }
    }
}
