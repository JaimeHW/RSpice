//! Checking the design from the workbench.
//!
//! The model checks the design as it is configured. Where the drawing's
//! annotation could not be restored, the model syncs the open drawing into
//! the workspace first, so the check reads what the reader sees, and the
//! sync's prompt is stated here.

use rspice_design::drc::DrcResult;
use rspice_design::schematic::label_side::{LabelGround, LayoutConflict, layout_conflicts};
use rspice_design::schematic::net_label::NetLabel;
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;

use crate::diagnostics::LogAnchor;
use crate::state::{CellViewRef, ViewType};
use crate::workbench::app_state::design_checks::{CheckScope, model_design_view};
use crate::workbench::app_state::diagnostic_store::{
    DiagnosticInputs, DiagnosticLevel, DiagnosticRecord, DiagnosticRoute, DiagnosticSubject,
    FindingKey, mint_canonical,
};
use crate::workbench::app_state::{Model, SlotFacts};
use crate::workbench::state::WorkbenchSession;

/// Check Cellview, and say what it found.
///
/// The findings themselves live in the check receipt, which is what the
/// Problems page, the canvas badges and the docbar pill all read. This writes
/// one Console line, because a check having run is a session event; it does
/// not copy the findings into the Console as well. Copying them produced two
/// rows per finding on the Problems page — one from the receipt and one from
/// the log — and a count that said twice the truth.
pub(crate) fn check_cellview(model: &mut Model, wb: &mut WorkbenchSession, facts: SlotFacts) {
    let checked = check_active_cellview(model, wb, facts);
    let layout = checked
        .as_ref()
        .ok()
        .map(|result| (result.has_errors(), check_layout(model, facts)));
    report(model, wb, "Cellview checks", checked);
    match layout {
        Some((false, Ok(n))) if n > 0 => wb.prompt_warning(format!(
            "Layout warnings on this sheet · {n} · See Problems"
        )),
        Some((_, Err(reason))) => wb.prompt_warning(format!("Could not check layout · {reason}")),
        _ => {}
    }
    // A schematic's check reaches the symbol drawn by hand beside it, which
    // a port change can leave behind.
    super::symbol_document::check_drawn_symbol_beside_schematic(model, facts);
}

/// Check the drawing as it stands or with the cleanup preview's labels.
pub(crate) fn layout_findings(
    model: &Model,
    context: &SchematicSymbolContext,
    labels: &[NetLabel],
) -> Vec<LayoutConflict> {
    let view = model_design_view(model);
    let visible = view.visibility_test();
    layout_conflicts(
        LabelGround {
            net_labels: labels,
            ..LabelGround::of(view.document, &|id| !visible(id))
        },
        |part| context.resolved_symbol(part),
        |part| {
            use rspice_design::symbol::generated::{GENERATED_SYMBOL_VIEW, is_generated_symbol};
            part.library_cell
                .as_ref()
                .and_then(|binding| {
                    model
                        .library_manager
                        .get_library(&binding.library)?
                        .get_cell(&binding.cell)
                })
                .and_then(|cell| cell.get_view(GENERATED_SYMBOL_VIEW))
                .is_some_and(is_generated_symbol)
        },
    )
}

/// Publish on Check cellview only. These warnings are navigable and go stale
/// with the drawing, without changing the electrical result of a check.
fn check_layout(model: &mut Model, facts: SlotFacts) -> Result<usize, String> {
    let subject = model.workspace.content.active_schematic_reference();
    let sheet = model.active_sheet_id();
    let inputs = DiagnosticInputs::LayoutCheck {
        subject: subject.clone(),
        sheet,
    };
    let context = model.frame_symbol_context();
    let findings = layout_findings(model, &context, &model.schematic.document().net_labels);
    let count = findings.len();
    if count == 0 {
        model.withdraw_diagnostics(&inputs);
        return Ok(0);
    }
    let project = &model.workspace.content.project;
    let keys = findings
        .iter()
        .map(|finding| {
            FindingKey::new(
                "rspice.design.layout",
                finding.code,
                subject.key(),
                finding.id.to_string(),
            )
        })
        .collect::<Vec<_>>();
    let canonical = mint_canonical(&keys, project.revision().get(), "drawing-layout");
    let records = findings
        .into_iter()
        .zip(keys)
        .zip(canonical)
        .map(|((finding, key), identity)| {
            let anchor = LogAnchor::Schematic {
                cell_view: subject.clone(),
                x: finding.at.x,
                y: finding.at.y,
                component: None,
                wire: None,
                sheet,
            };
            DiagnosticRecord::new(
                identity,
                DiagnosticLevel::Warning,
                DiagnosticSubject::new(project.id(), finding.name).in_cell_view(subject.clone()),
                finding.message,
            )
            .keyed(key)
            .with_details(finding.fix)
            .with_route(Some(DiagnosticRoute::Anchor(anchor)))
        })
        .collect();
    model.publish_diagnostics(inputs, records, facts)?;
    Ok(count)
}

/// Check Design: the configured design, walked from the simulation root,
/// with every schematic of the project's own libraries it never reaches;
/// and say what it found.
pub(crate) fn check_design(model: &mut Model, wb: &mut WorkbenchSession, facts: SlotFacts) {
    let root = model.workspace.content.simulation_root_reference();
    let checked = run_design_check(model, wb, root, CheckScope::Design, facts);
    report(model, wb, "Design checks", checked);
}

/// The open cellview's own findings.
///
/// The hierarchy below is walked only for what no single cellview can
/// answer — whether the design reaches ground and whether a cycle runs
/// through it — so it answers in the time the one drawing takes.
pub fn check_active_cellview(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    facts: SlotFacts,
) -> Result<DrcResult, String> {
    if !matches!(
        model.workspace.content.active_view_type(),
        Some(ViewType::Schematic | ViewType::Testbench)
    ) {
        return Err("only a schematic or a testbench has design rules to check".to_owned());
    }
    let subject = model.workspace.content.active_schematic_reference();
    run_design_check(model, wb, subject, CheckScope::Cellview, facts)
}

/// Check `subject` as far as `scope` reaches with the slots' facts, stating
/// what syncing the open drawing into the workspace had to say.
fn run_design_check(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    subject: CellViewRef,
    scope: CheckScope,
    facts: SlotFacts,
) -> Result<DrcResult, String> {
    let (outcome, prompt) = model.run_synced_design_check(subject, scope, facts);
    if let Some(prompt) = prompt {
        wb.prompt(prompt);
    }
    outcome
}

/// Record what `check` found and say it: on the status line when it found
/// nothing, as a run states its outcome there, and in a notice when it found
/// something. One that found errors also takes the reader to them, the way a
/// preflight that blocks a run does. A check that found nothing, or only what
/// the live pass already marked, would otherwise change nothing on screen.
pub fn report(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    check: &str,
    checked: Result<DrcResult, String>,
) {
    use rspice_app_runs::workbench::preflight::{CheckFound, record_design_check};
    let Some((line, found)) = record_design_check(model, check, checked) else {
        return;
    };
    match found {
        CheckFound::Nothing => wb.prompt(line),
        CheckFound::Warnings => wb.prompt_warning(line),
        CheckFound::Errors => {
            wb.prompt_warning(line);
            wb.show_problem_findings();
        }
    }
}
