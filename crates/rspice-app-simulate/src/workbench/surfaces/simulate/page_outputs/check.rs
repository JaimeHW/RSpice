//! What the plan's outputs resolve to before a run, and where the run kept
//! each one.

use crate::state::SavedOutput;
use crate::state::workspace::SimulationPlanPayload;
use crate::workbench::app_state::Model;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use rspice_app_runs::simulation::SimulationController;
use rspice_simulation::output_contract::SavedOutputPreflightReport;

/// The plan payload the Outputs page reads, or why there is none: a plan
/// that cannot be resolved is not a plan that saves nothing.
pub(super) fn plan_payload(model: &Model) -> Result<&SimulationPlanPayload, String> {
    let plan_id = model.sim_setup.stable_analysis_plan()?.id();
    model.workspace.content.plan_data(plan_id).ok_or_else(|| {
        "the open test has no outputs record; save and reopen the project".to_owned()
    })
}

/// The plan's output check: what each output resolves to against the design,
/// and what each names that the design lacks.
///
/// Building one freezes the plan and walks the design's nets, so it is built
/// when the plan, the design, the model libraries or the save choices change,
/// and every frame between reads the one held.
pub struct OutputCheck {
    /// The plan payload the check was built from.
    pub payload: SimulationPlanPayload,
    /// One report per output, in the payload's order.
    pub reports: Vec<SavedOutputPreflightReport>,
    /// What each output names that the design lacks, in the payload's order:
    /// "No net outt in ota2s".
    pub unknown: Vec<Option<String>>,
}

/// What an [`OutputCheck`] was built from, in the cheapest exact form each
/// has: the plan by its revision, the design by its projection key and the
/// model libraries by their catalogue key. The payload is compared as well,
/// so a plan reopened at a revision it held before is not taken for it.
#[derive(PartialEq)]
struct OutputCheckKey {
    plan: Option<(
        crate::product::SimulationPlanId,
        crate::product::ObjectRevision,
    )>,
    design: crate::state::workspace::DesignProjectionKey,
    models: u64,
    save: crate::workbench::app_state::SimulationSavePolicy,
    /// The numbers the analyses' fields give, where one holds an expression.
    worked_out: Option<u64>,
}

impl OutputCheckKey {
    /// `None` where the design has no key, which builds the check every time.
    fn of(model: &Model) -> Option<Self> {
        Some(Self {
            plan: model.active_plan_revision(),
            design: model.plan_design_projection_key()?,
            models: model.model_library_manager.design_inspection_catalog_key(),
            save: model.sim_setup.save_policy,
            worked_out: model.settings_in_force().worked_out_stamp(),
        })
    }
}

thread_local! {
    /// The check last built, with what it was built from.
    static HELD_CHECK: std::cell::RefCell<Option<(OutputCheckKey, std::sync::Arc<OutputCheck>)>> =
        const { std::cell::RefCell::new(None) };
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
    let check = std::sync::Arc::new(OutputCheck {
        payload: payload.clone(),
        reports,
        unknown,
    });
    if let Some(key) = key {
        HELD_CHECK.set(Some((key, std::sync::Arc::clone(&check))));
    }
    Ok(check)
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

/// Where the active plan dataset stored this output, or why it did not.
///
/// The receipt is the authority, not the waveform list: a name that happens
/// to match is not evidence that this output produced it, and an output that
/// was deferred or refused says so in its own words.
pub fn materialized_traces(
    model: &Model,
    output: &SavedOutput,
) -> Result<(usize, Vec<usize>), String> {
    let run = super::super::output_evidence::selected_plan_dataset(model).ok_or_else(|| {
        if model.simulation.active_run().is_some() {
            "The selected run is not this test's, so it holds no trace for this output.".to_owned()
        } else {
            "No run has been kept, so this output has no trace.".to_owned()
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
                let indices = receipt
                    .status
                    .materialized_waveforms()
                    .map(|(name, _)| {
                        match &family_index {
                            Some(index) => index.get(name).copied(),
                            None => analysis
                                .waveforms
                                .iter()
                                .position(|waveform| waveform.name == name),
                        }
                        .ok_or_else(|| {
                            format!("The run no longer holds the trace {name} it wrote.")
                        })
                    })
                    .collect::<Result<Vec<_>, _>>();
                match indices {
                    Ok(indices) if !indices.is_empty() => return Ok((analysis_index, indices)),
                    Ok(_) => {
                        refusal.get_or_insert("The run wrote no trace for this output.".to_owned());
                    }
                    Err(error) => {
                        refusal.get_or_insert(error);
                    }
                }
            }
            crate::state::SavedOutputMaterializationStatus::Evaluated { value } => {
                refusal.get_or_insert(format!(
                    "This output reads one number, {}, so there is no trace to open.",
                    rspice_results::verification::format_value(
                        value.value(),
                        receipt.scalar_display_unit().unwrap_or("")
                    )
                ));
            }
            crate::state::SavedOutputMaterializationStatus::Deferred => {
                refusal.get_or_insert(
                    "The run kept this output's expression, not its samples: compute it from \
                     the run in Results first."
                        .to_owned(),
                );
            }
            crate::state::SavedOutputMaterializationStatus::Unavailable { reason } => {
                refusal.get_or_insert(format!("The run did not write this output: {reason}"));
            }
        }
    }
    Err(refusal.unwrap_or_else(|| "The run holds nothing for this output.".to_owned()))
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
