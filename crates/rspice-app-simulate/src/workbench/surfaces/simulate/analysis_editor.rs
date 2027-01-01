//! The selected analysis's editor: one panel body of section bands, the
//! kind's with the analysis's name at its end, then the form's own, Run at
//! and Netlist, and the netlist names the form offers.

use super::*;
use crate::simulation::plan::NumericOverrideOption;
use crate::ui::widgets::problem_line;
use crate::workbench::state::{DraftEdit, OpenDraft, OpenField, Workspace};
use rspice_app_workbench::workbench::state::schematic_pick::PickRequest;
use rspice_simulation_contract::analysis_run_at::AnalysisRunAt;
use rspice_simulation_contract::field_refusal::FieldRefusal;
use rspice_ui_kit::panels::{escape_pressed, panel_body, section_header};

#[derive(Clone)]
pub(super) struct SelectedAnalysis {
    pub(super) id: AnalysisInstanceId,
    pub(super) kind: AnalysisKind,
    /// What this instance is called, resolved through the plan's fallback.
    pub(super) name: String,
    pub(super) draft: AnalysisDraft,
    pub(super) dependencies: Vec<AnalysisDependency>,
    /// What each bound prerequisite is called, so a row names the analysis it
    /// is bound to rather than its instance id.
    pub(super) dependency_names: Vec<(AnalysisInstanceId, String)>,
    pub(super) prerequisite_roles: Vec<AnalysisKind>,
    pub(super) prerequisite_candidates: Vec<(AnalysisKind, Vec<DependencyCandidate>)>,
    pub(super) issues: Vec<AnalysisPlanIssue>,
    pub(super) contextual_dependency_error: Option<String>,
    pub(super) repair_label: Option<String>,
    pub(super) configure_pss_label: Option<String>,
    pub(super) enabled: bool,
}

#[derive(Clone)]
pub(super) struct EnvelopeSourceCatalog {
    pub(super) source_digest: ContentDigest,
    pub(super) names: Vec<String>,
    pub(super) netlist_source: Option<String>,
    pub(super) diagnostic: Option<String>,
}

impl EnvelopeSourceCatalog {
    pub(super) fn dependency_repair_context(&self) -> AnalysisDependencyRepairContext {
        if let Some(diagnostic) = &self.diagnostic {
            return AnalysisDependencyRepairContext::periodic_sources_unavailable(format!(
                "the netlist's periodic sources could not be listed: {diagnostic}"
            ));
        }
        let Some(source) = &self.netlist_source else {
            return AnalysisDependencyRepairContext::periodic_sources_unavailable(
                "the netlist is not available, so its periodic sources cannot be listed",
            );
        };
        AnalysisDependencyRepairContext::exact_periodic_sources(source.clone())
            .unwrap_or_else(AnalysisDependencyRepairContext::periodic_sources_unavailable)
    }

    pub(super) fn selection_error(&self, requested: &[String]) -> Option<String> {
        if requested.is_empty() {
            return None;
        }
        if let Some(diagnostic) = &self.diagnostic {
            return Some(format!(
                "The circuit modulation-source catalog is unavailable: {diagnostic}"
            ));
        }
        let missing = requested
            .iter()
            .filter(|requested| {
                !self
                    .names
                    .iter()
                    .any(|available| available.eq_ignore_ascii_case(requested))
            })
            .cloned()
            .collect::<Vec<_>>();
        (!missing.is_empty()).then(|| {
            format!(
                "Unknown or DC-only circuit modulation source{}: {}",
                if missing.len() == 1 { "" } else { "s" },
                missing.join(", ")
            )
        })
    }

    #[cfg(test)]
    pub(super) fn exact_periodic_selection_error(&self, requested: &[String]) -> Option<String> {
        if let Some(error) = self.selection_error(requested) {
            return Some(error.replace("modulation source", "periodic tone source"));
        }
        if let Some(diagnostic) = &self.diagnostic {
            return Some(format!(
                "The circuit periodic-source catalog is unavailable: {diagnostic}"
            ));
        }
        let omitted = self
            .names
            .iter()
            .filter(|available| {
                !requested
                    .iter()
                    .any(|requested| available.eq_ignore_ascii_case(requested))
            })
            .cloned()
            .collect::<Vec<_>>();
        (!omitted.is_empty()).then(|| {
            format!(
                "PSS Tones must include every elaborated periodic source; omitted: {}",
                omitted.join(", ")
            )
        })
    }
}

/// Shared rather than copied out each frame: the catalog holds the design's
/// whole deck.
fn envelope_source_catalog(ui: &Ui, model: &Model) -> std::sync::Arc<EnvelopeSourceCatalog> {
    let source_digest = envelope_source_catalog_input_digest(model);
    let cache_id = egui::Id::new("simulation-envelope-source-catalog");
    if let Some(cached) = ui
        .ctx()
        .data(|data| data.get_temp::<std::sync::Arc<EnvelopeSourceCatalog>>(cache_id))
        && cached.source_digest == source_digest
    {
        return cached;
    }

    let catalog = std::sync::Arc::new(build_envelope_source_catalog_with_digest(
        model,
        source_digest,
    ));
    ui.ctx()
        .data_mut(|data| data.insert_temp(cache_id, std::sync::Arc::clone(&catalog)));
    catalog
}

pub(super) fn build_envelope_source_catalog(model: &Model) -> EnvelopeSourceCatalog {
    build_envelope_source_catalog_with_digest(model, envelope_source_catalog_input_digest(model))
}

pub(super) fn envelope_source_catalog_input_digest(model: &Model) -> ContentDigest {
    crate::simulation::controller::prepared_run::design_inspection_input_digest(model)
}

fn build_envelope_source_catalog_with_digest(
    model: &Model,
    source_digest: ContentDigest,
) -> EnvelopeSourceCatalog {
    let catalog = (|| -> Result<(Vec<String>, String), String> {
        let source =
            crate::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
                model,
            )
            .map_err(|error| error.to_string())?;
        let netlist = rspice_core::Netlist::parse(&source).map_err(|error| error.to_string())?;
        let names = rspice_core::Engine::new(rspice_core::SimulationConfig::default())
            .transient_source_names(&netlist)
            .map_err(|error| error.to_string())?;
        Ok((names, source))
    })();
    let (names, netlist_source, diagnostic) = match catalog {
        Ok((names, source)) => (names, Some(source), None),
        Err(error) => (Vec::new(), None, Some(error)),
    };
    EnvelopeSourceCatalog {
        source_digest,
        names,
        netlist_source,
        diagnostic,
    }
}

/// What the transfer-function form's "Infer from deck" action would fill, or
/// why the design offers it nothing.
///
/// Measured from the same design deck the run would execute. A design that
/// cannot be elaborated at all is a refusal like any other: the form paints
/// the reason where the offer would have been.
#[derive(Clone)]
struct TfInferenceCatalog {
    source_digest: ContentDigest,
    inference: Result<TfRunConfig, String>,
}

/// Reading a design costs a netlist build and a parse, so this is keyed by the
/// same cheap digest the noise and periodic-source catalogs use and rebuilt
/// only when the design behind it changes.
fn tf_inference_catalog(ui: &Ui, model: &Model) -> TfInferenceCatalog {
    let source_digest = envelope_source_catalog_input_digest(model);
    let cache_id = egui::Id::new("simulation-tf-inference-catalog");
    if let Some(cached) = ui
        .ctx()
        .data(|data| data.get_temp::<TfInferenceCatalog>(cache_id))
        && cached.source_digest == source_digest
    {
        return cached;
    }

    let inference = (|| -> Result<TfRunConfig, String> {
        let source =
            crate::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
                model,
            )
            .map_err(|error| error.to_string())?;
        let netlist = rspice_core::Netlist::parse(&source).map_err(|error| error.to_string())?;
        infer_tf_run_config(&netlist)
    })();
    let catalog = TfInferenceCatalog {
        source_digest,
        inference,
    };
    ui.ctx()
        .data_mut(|data| data.insert_temp(cache_id, catalog.clone()));
    catalog
}

/// The selected analysis as the plan states it, kept between frames with
/// what it was worked out from: its findings, what it uses, and a trial of
/// the repair it offers on a copy of the plan are worked out again when the
/// plan, the selection or the design behind them changes, not on every frame.
#[derive(Clone)]
struct KeptSelection {
    plan: crate::product::SimulationPlanId,
    revision: crate::product::ObjectRevision,
    sources: ContentDigest,
    selected: std::sync::Arc<SelectedAnalysis>,
}

fn kept_selection(
    ui: &Ui,
    model: &Model,
    state: &SimulateState,
    sources: &EnvelopeSourceCatalog,
) -> Result<Option<std::sync::Arc<SelectedAnalysis>>, String> {
    let Some(id) = state.active_analysis_instance else {
        return Ok(None);
    };
    let plan = model.sim_setup.stable_analysis_plan()?;
    let slot = egui::Id::new("simulation-selected-analysis");
    if let Some(kept) = ui
        .ctx()
        .data(|data| data.get_temp::<KeptSelection>(slot))
        .filter(|kept| {
            kept.selected.id == id
                && kept.plan == plan.id()
                && kept.revision == plan.revision()
                && kept.sources == sources.source_digest
        })
    {
        return Ok(Some(kept.selected));
    }
    let Some(selected) = selected_analysis(model, state, sources)? else {
        return Ok(None);
    };
    let selected = std::sync::Arc::new(selected);
    let kept = KeptSelection {
        plan: plan.id(),
        revision: plan.revision(),
        sources: sources.source_digest,
        selected: std::sync::Arc::clone(&selected),
    };
    ui.ctx().data_mut(|data| data.insert_temp(slot, kept));
    Ok(Some(selected))
}

pub(super) fn analysis_editor(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    scroll_content_origin_y: f32,
    resolved_participation: &participation::PlanParticipation,
) {
    cx.state.form_committed = false;
    // A field left open on another analysis lets go before this one draws:
    // the selection moved off it. Text there that does not read takes the
    // selection back to it, as it would refuse Run.
    if let Some(held) = cx
        .state
        .open_draft
        .as_ref()
        .map(|open| open.edit.instance())
        && Some(held) != cx.state.active_analysis_instance
    {
        match drafts::commit_open_drafts(cx) {
            Ok(()) => cx.state.form_committed = true,
            Err(_) => cx.state.active_analysis_instance = Some(held),
        }
    }
    // Several analyses selected in the list are edited together: the fields
    // they share, written to every one of them.
    let chosen = super::analysis_list::selected_analyses(cx.state);
    if chosen.len() > 1 {
        cx.state.simulation_surface_editor_anchor_y = None;
        shared_fields::shared_editor(ui, cx, &chosen, resolved_participation);
        return;
    }
    let dependency_sources = envelope_source_catalog(ui, cx.model);
    let selected = match kept_selection(ui, cx.model, cx.state, &dependency_sources) {
        Ok(Some(selected)) => selected,
        Ok(None) => {
            cx.state.simulation_surface_editor_anchor_y = None;
            flat_notice(ui, |ui| {
                page_kit::note_line(ui, "Add an analysis to start.", page_kit::Tone::Dim);
            });
            return;
        }
        Err(error) => {
            cx.state.simulation_surface_editor_anchor_y = None;
            record_failure(cx, &error);
            flat_notice(ui, |ui| {
                page_kit::note_line(
                    ui,
                    "The test's analyses cannot be shown.",
                    page_kit::Tone::Error,
                );
                page_kit::note_line(
                    ui,
                    &super::page_variables::sentence(&error),
                    page_kit::Tone::Dim,
                );
            });
            return;
        }
    };

    // The form shows what its open field holds, typed and not committed yet;
    // otherwise what the plan holds.
    let held = cx
        .state
        .open_draft
        .as_mut()
        .filter(|open| open.edit.instance() == selected.id);
    let held_option = held.as_deref().and_then(|open| match &open.edit {
        DraftEdit::AnalysisOption { option, text, .. } => Some((*option, text.clone())),
        DraftEdit::Analysis { .. } => None,
    });
    let mut draft = match held.as_deref().map(|open| &open.edit) {
        Some(DraftEdit::Analysis { draft, .. }) => (**draft).clone(),
        _ => selected.draft.clone(),
    };
    drafts::begin_form(
        ui,
        held,
        cx.model.preferences.quantity_presentation_policy(),
        cx.wb.number_locale,
    );
    // The names picked on the schematic for this analysis's fields. A pick
    // the reader came back from without a click is given up: its field is in
    // view again, and a later click on the drawing must not land in it.
    let pick_owner = pick_owner(selected.id);
    if cx.wb.workspace == Workspace::Simulate
        && cx
            .wb
            .schematic_pick
            .armed()
            .is_some_and(|pick| pick.owner == pick_owner)
    {
        cx.wb.schematic_pick.cancel();
    }
    let picked = name_field::take_picked_names(cx.wb, &pick_owner)
        .into_iter()
        .map(|answer| (answer.field, answer.name))
        .collect();
    name_field::begin_form(ui, None, picked);
    let mut action = None;
    let mut name_commit = None;
    let refused_name = cx
        .state
        .refused_name
        .as_ref()
        .filter(|(analysis, _, _)| *analysis == selected.id)
        .map(|(_, text, _)| text.clone());
    let envelope_sources = matches!(draft, AnalysisDraft::Envelope(_) | AnalysisDraft::Pss(_))
        .then_some(&*dependency_sources);
    // Each refusal about one field is stated under that field, the plan's
    // findings about what the analysis builds on under Uses; the open
    // field's own is keyed to it already. One no field of this form can fix
    // stands at the top, and so does a field's that no row drew last frame,
    // so no refusal goes unstated.
    let unstated_slot = egui::Id::new("analysis-editor-unstated-refusals").with(selected.id);
    let unstated = ui
        .data(|data| data.get_temp::<Vec<String>>(unstated_slot))
        .unwrap_or_default();
    let mut keyed: Vec<(String, String)> = Vec::new();
    let mut top_refusal = None;
    let mut refused_fields = Vec::new();
    for refusal in plan_refusals(cx.model, &selected)
        .into_iter()
        .chain(analysis_refusals(cx.model, &draft, envelope_sources))
    {
        refused_fields.extend(refusal.field);
        match refusal.field {
            Some(field) if !unstated.iter().any(|label| label == field) => {
                if !keyed.iter().any(|(label, _)| label == field) {
                    keyed.push((field.to_owned(), refusal.reason));
                }
            }
            _ => {
                top_refusal.get_or_insert(refusal.reason);
            }
        }
    }
    // A name the plan refused stays in the Name field, with why under it.
    if let Some((_, _, reason)) = cx
        .state
        .refused_name
        .as_ref()
        .filter(|(analysis, _, _)| *analysis == selected.id)
    {
        keyed.push(("Name".to_owned(), reason.clone()));
    }
    if let Some((label, reason)) = cx
        .state
        .open_draft
        .as_ref()
        .filter(|open| open.edit.instance() == selected.id)
        .and_then(|open| Some((open.field.label.clone(), open.refusal.clone()?)))
        && !keyed.iter().any(|(field, _)| *field == label)
    {
        keyed.push((label, reason));
    }
    let focus = cx
        .state
        .focus_field
        .take_if(|(analysis, _)| *analysis == selected.id)
        .map(|(_, field)| field);
    drafts::refuse_fields(ui, keyed.clone(), focus);
    // Distinct fields, borrowed separately, so the projection can be written
    // into the state while the controller that reads it stays shared. The
    // Netlist band states what the plan holds, as the analysis's row does:
    // what a field holds reaches it when the field lets go.
    let plan_statement = plan_statement_for(cx.model, cx.handles.run_controller, &selected.draft);
    let mut participation_action = None;
    let mut option_fields = analysis_form::options::OptionFields::default();
    let mut checkpoint_action = None;
    let mut port_refusal = None;

    let blocked = top_refusal;
    let stated = blocked
        .iter()
        .map(String::as_str)
        .chain(keyed.iter().map(|(_, reason)| reason.as_str()))
        .collect::<Vec<_>>();
    let t = Tokens::get(ui.ctx());
    let editor_response = egui::Frame::new().fill(t.color.bg_app).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        panel_body(ui, |ui| {
            editor_band(ui, &selected);
            if let Some(reason) = &blocked {
                problem_line(ui, Problem::Failure, reason);
            }
            name_commit = name_row(ui, &selected, refused_name.as_deref());
            if let Some(asked) = analysis_form::prerequisite_rows(ui, &selected) {
                action = Some(asked);
            }
            if let Some(label) = selected.configure_pss_label.as_deref()
                && configure_pss_button(ui, label)
            {
                action = Some(AnalysisAction::PrepareAutonomousPss);
            }
            let form_top = analysis_form_body(
                ui,
                cx.model,
                cx.wb,
                &mut draft,
                envelope_sources,
                selected.id,
                held_option
                    .as_ref()
                    .map(|(option, text)| (*option, text.as_str())),
                &mut option_fields,
                &mut cx.state.open_option_sections,
                &mut checkpoint_action,
                &mut port_refusal,
            );
            if let Some(asked) = run_at_block(
                ui,
                resolved_participation,
                &cx.model.sim_setup.run_set,
                selected.id,
            ) {
                participation_action = Some(asked);
            }
            // The S-parameter form says beside its ports why it has none.
            let stated = stated
                .iter()
                .copied()
                .chain(port_refusal.as_deref())
                .collect::<Vec<_>>();
            netlist_block(ui, &plan_statement, &stated);
            form_top
        })
    });
    let open_field = drafts::end_form(ui);
    let drawn = drafts::end_refusals(ui);
    let unstated_now = keyed
        .iter()
        .map(|(label, _)| label)
        .filter(|label| !drawn.contains(*label))
        .chain(
            unstated
                .iter()
                .filter(|label| refused_fields.contains(&label.as_str())),
        )
        .cloned()
        .collect::<Vec<_>>();
    if unstated_now != unstated {
        ui.data_mut(|data| data.insert_temp(unstated_slot, unstated_now));
        ui.ctx().request_repaint();
    }
    if let Some(ask) = name_field::end_form(ui) {
        name_field::pick_on_schematic(
            cx.model,
            cx.wb,
            PickRequest {
                kind: ask.kind,
                owner: pick_owner,
                field: ask.field,
                label: ask.label,
                repeat: ask.repeat,
                return_to: Workspace::Simulate,
            },
        );
    }
    if let Some(action) = checkpoint_action {
        transient_checkpoint_exchange::apply(cx, action);
    }
    // The operating-point form's From run… fills the node sets, the user
    // node voltages its initial guess starts from.
    if let Some(anchor) =
        ui.data_mut(|data| data.remove_temp::<egui::Pos2>(analysis_form::op_from_run_id()))
    {
        super::page_solver::open_from_run(
            cx,
            rspice_simulation_contract::options::StartupKind::NodeSet,
            anchor,
        );
    }
    super::page_solver::from_run_picker(
        ui,
        cx,
        rspice_simulation_contract::options::StartupKind::NodeSet,
    );
    let form_anchor_y = editor_response.inner;
    let form_anchor_content_y = content_space_anchor(form_anchor_y, scroll_content_origin_y);

    if let Some((anchor_id, anchor_y)) = cx.state.simulation_surface_editor_anchor_y.take()
        && anchor_id == selected.id
    {
        cx.state.simulation_surface_pending_scroll_delta_y +=
            editor_anchor_scroll_delta(anchor_y, form_anchor_content_y);
    }
    // Retain the selected form's content-space anchor every frame. Any edit,
    // dependency bind, enable toggle, insertion, removal, or repair that changes
    // content above it is then compensated on the next frame without maintaining
    // a fragile action whitelist.
    cx.state.simulation_surface_editor_anchor_y = Some((selected.id, form_anchor_content_y));

    // Escape puts back what the test holds in the field being typed in and in
    // one refused and left, and lets go of both. A list open under the field
    // has the key first.
    let given_up = escape_pressed(ui)
        && !rspice_ui_kit::widgets::menu_was_open(ui.ctx())
        && cx
            .state
            .open_draft
            .take_if(|open| open.edit.instance() == selected.id)
            .is_some();
    if given_up {
        ui.ctx().request_repaint();
    } else if settle_fields(
        ui,
        cx,
        selected.id,
        &selected.draft,
        draft,
        open_field,
        option_fields.open,
    ) {
        cx.state.form_committed = true;
        ui.ctx().request_repaint();
    }
    // A switch or a chooser among the options commits at once.
    if !option_fields.edits.is_empty() {
        advanced_options::commit(cx, selected.id, &option_fields.edits);
        cx.state.form_committed = true;
        ui.ctx().request_repaint();
    }
    if let Some(text) = name_commit {
        match commit_analysis_name(cx, selected.id, &text) {
            Ok(()) => cx.state.refused_name = None,
            Err(error) => {
                record_failure(cx, &error);
                cx.state.refused_name =
                    Some((selected.id, text, super::lifecycle::failure_line(&error)));
            }
        }
    }
    if let Some(run_at) = participation_action {
        let outcome = participation::set_run_at(cx, selected.id, run_at);
        participation::keep_run_at_outcome(ui.ctx(), &[selected.id], outcome);
        ui.ctx().request_repaint();
        return;
    }
    if let Some(action) = action {
        apply_analysis_action(cx, selected.id, action);
        ui.ctx().request_repaint();
    }
}

/// Apply the commit rule to what the form holds once it has drawn: keep it
/// while one of its text fields has the keyboard, commit it when that field
/// lets go, and commit a switch's or a chooser's change at once. Text that
/// does not read stays in its field with the reason, uncommitted. Whether
/// the plan changed.
fn settle_fields(
    ui: &Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    instance: AnalysisInstanceId,
    committed: &AnalysisDraft,
    working: AnalysisDraft,
    open_field: Option<OpenField>,
    open_option: Option<(NumericOverrideOption, String)>,
) -> bool {
    // The WAV files' table keeps what it refused; Run reads it from here.
    if matches!(committed, AnalysisDraft::Transient(_)) {
        cx.state.refused_wave_file =
            analysis_form::refused_wave_file(ui.ctx()).map(|reason| (instance, reason));
    }
    let held = if cx
        .state
        .open_draft
        .as_ref()
        .is_some_and(|open| open.edit.instance() == instance)
    {
        cx.state.open_draft.take()
    } else {
        None
    };
    let mut changed = false;
    // The field open before this frame lets go when the keyboard went
    // elsewhere: to nothing, or to another field.
    let let_go = held.as_ref().filter(|held| {
        open_field
            .as_ref()
            .is_none_or(|open| open.id != held.field.id)
    });
    let mut refusal = None;
    if let Some(held) = let_go {
        // Refused before, and not changed since: nothing is new.
        let still_refused = held.refusal.is_some()
            && match &held.edit {
                DraftEdit::Analysis { draft, .. } => drafts::same_draft(draft, &working),
                DraftEdit::AnalysisOption { .. } => true,
            };
        let outcome = if still_refused {
            Err(held.refusal.clone().unwrap_or_default())
        } else {
            match &held.edit {
                DraftEdit::Analysis { .. } if drafts::same_draft(&working, committed) => Ok(()),
                DraftEdit::Analysis { .. } => {
                    let problem = drafts::unread_field(ui, held.field.id).or_else(|| {
                        drafts::new_problem(cx.model, &working, committed, &held.field.label)
                    });
                    match problem {
                        None => {
                            commit_draft(cx, instance, working.clone(), Some(&held.field.label));
                            Ok(())
                        }
                        Some(problem) => Err(drafts::field_reason(&held.field.label, &problem)),
                    }
                }
                DraftEdit::AnalysisOption { option, text, .. } => {
                    drafts::commit_option(cx, instance, *option, text)
                        .map_err(|problem| drafts::field_reason(&held.field.label, &problem))
                }
            }
        };
        match outcome {
            Ok(()) => changed = true,
            Err(reason) => refusal = Some((reason, !still_refused)),
        }
    }
    if let (Some((reason, new)), Some(held)) = (refusal, held.as_ref()) {
        // Set aside, uncommitted and outlined, in its field. Enter there
        // keeps the keyboard in it. A move to another of the analysis's own
        // fields or a press elsewhere leaves it, so what is typed next lands
        // where it is typed; the form holds one typed option at a time, so a
        // move between an option and another field comes back to it.
        let crosses_option = open_field.is_some()
            && (open_option.is_some() || matches!(held.edit, DraftEdit::AnalysisOption { .. }));
        let entered = ui.input(|input| input.key_pressed(egui::Key::Enter));
        let edit = match &held.edit {
            DraftEdit::Analysis { .. } => DraftEdit::Analysis {
                instance,
                draft: Box::new(working),
            },
            other @ DraftEdit::AnalysisOption { .. } => other.clone(),
        };
        cx.state.open_draft = Some(OpenDraft {
            field: held.field.clone(),
            edit,
            refusal: Some(reason),
            unread: None,
            refocus: entered || crosses_option,
        });
        if new || entered || crosses_option {
            ui.ctx().request_repaint();
        }
        return false;
    }
    if let Some(field) = open_field {
        // A field has the keyboard: what is typed stays here until it lets
        // go. A refusal stays on it until its text changes.
        let kept = |edit: &DraftEdit| {
            held.as_ref()
                .filter(|held| held.field.id == field.id)
                .filter(|held| match (&held.edit, edit) {
                    (
                        DraftEdit::Analysis { draft: had, .. },
                        DraftEdit::Analysis { draft: has, .. },
                    ) => drafts::same_draft(had, has),
                    (
                        DraftEdit::AnalysisOption { text: had, .. },
                        DraftEdit::AnalysisOption { text: has, .. },
                    ) => had == has,
                    _ => false,
                })
                .and_then(|held| held.refusal.clone())
        };
        let edit = match open_option {
            Some((option, text)) => DraftEdit::AnalysisOption {
                instance,
                option,
                text,
            },
            None => DraftEdit::Analysis {
                instance,
                draft: Box::new(working),
            },
        };
        let refusal = kept(&edit);
        let unread = drafts::unread_text(ui, field.id);
        cx.state.open_draft = Some(OpenDraft {
            field,
            edit,
            refusal,
            unread,
            refocus: false,
        });
        return changed;
    }
    // Nothing had the keyboard: a switch, a chooser or a press changed the
    // form, and that commits at once.
    if held.is_none() && !drafts::same_draft(&working, committed) {
        commit_draft(cx, instance, working, None);
        changed = true;
    }
    changed
}

pub(super) fn editor_anchor_scroll_delta(anchor_y: f32, current_y: f32) -> f32 {
    current_y - anchor_y
}

pub(super) fn content_space_anchor(screen_y: f32, scroll_content_origin_y: f32) -> f32 {
    screen_y - scroll_content_origin_y
}

/// The editor's first band: the kind, and at its end what this analysis is
/// called, with the kind's availability when it is not a production one.
/// The editor's band: the analysis's name, and at its trailing edge, muted,
/// its kind where the name does not already say it, and how far along the
/// kind is where it is not finished.
fn editor_band(ui: &mut Ui, selected: &SelectedAnalysis) {
    let kind = selected.kind.label();
    let availability = availability_label(selected.kind);
    let words = [
        (selected.name != kind).then_some(kind),
        (availability != "Production").then_some(availability),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" \u{00b7} ");
    rspice_ui_kit::panels::section_header_words(
        ui,
        &selected.name,
        (!words.is_empty()).then_some(words.as_str()),
    );
}

/// What the plan refuses about the selected analysis: each finding about
/// what it builds on at the field that rebinds it, and a finding no field of
/// its form fixes (one about an analysis it uses, or the circuit's objection
/// to the steady state it uses) about the analysis as a whole.
fn plan_refusals(model: &Model, selected: &SelectedAnalysis) -> Vec<FieldRefusal> {
    let plan = model.sim_setup.stable_analysis_plan().ok();
    match plan {
        Some(plan) if !selected.issues.is_empty() => selected
            .issues
            .iter()
            .map(|issue| FieldRefusal {
                field: rspice_simulation_contract::plan_dependency::issue_field(
                    plan,
                    issue,
                    selected.id,
                ),
                reason: format_plan_issue(plan, issue),
                unread: None,
            })
            .collect(),
        _ => selected
            .contextual_dependency_error
            .clone()
            .map(FieldRefusal::whole)
            .into_iter()
            .collect(),
    }
}

/// The Name row: the analysis's name, typed in place. What is typed is held
/// while the field has the keyboard and committed when it lets go, or given
/// up with Escape; an empty name gives the analysis back its kind's.
fn name_row(ui: &mut Ui, selected: &SelectedAnalysis, refused: Option<&str>) -> Option<String> {
    let key = egui::Id::new("analysis-editor-name").with(selected.id);
    let mut text = ui
        .data_mut(|data| data.get_temp::<String>(key))
        .or_else(|| refused.map(str::to_owned))
        .unwrap_or_else(|| selected.name.clone());
    // An explicit identity, so the refusal line above it cannot move it. A
    // name is words, so it is set in the proportional face; values below it
    // stay in the mono one.
    let response = ui
        .scope_builder(
            egui::UiBuilder::new().id(egui::Id::new("analysis-editor-name-row")),
            |ui| {
                analysis_form::field_cell(ui, "Name", None, |ui| {
                    let response = ui.add_sized(
                        egui::vec2(
                            analysis_form::name_width(ui),
                            rspice_ui_kit::widgets::control_height(ui),
                        ),
                        egui::TextEdit::singleline(&mut text)
                            .font(theme::field_sans())
                            .vertical_align(egui::Align::Center)
                            .margin(egui::Margin::symmetric(tokens::FIELD_TEXT_INSET as i8, 0)),
                    );
                    crate::ui::widgets::name_control(ui, &response, "Name");
                    response
                })
            },
        )
        .inner
        .on_hover_text("Empty gives the analysis its kind's name");
    if response.has_focus() {
        ui.data_mut(|data| data.insert_temp(key, text));
        return None;
    }
    ui.data_mut(|data| data.remove::<String>(key));
    response.lost_focus().then(|| match escape_pressed(ui) {
        true => selected.name.clone(),
        false => text,
    })
}

/// The control that opens the autonomous PSS a dependent can use, under its
/// Uses row.
fn configure_pss_button(ui: &mut Ui, label: &str) -> bool {
    ui.add_space(tokens::FORM_ROW_GAP);
    Button::new(label)
        .icon(Icon::Add)
        .show(ui)
        .on_hover_text(
            "Open the autonomous PSS this analysis can use, adding one, switched off, when the test has none.",
        )
        .clicked()
}

/// The Run at band and its Points row, where the run set has points to
/// choose among.
fn run_at_block(
    ui: &mut Ui,
    resolved: &participation::PlanParticipation,
    run_set: &rspice_simulation_contract::run_set::RunSetState,
    id: AnalysisInstanceId,
) -> Option<AnalysisRunAt> {
    if !resolved.has_axes || resolved.for_instance(id).is_none() {
        return None;
    }
    section_header(ui, "Run at", None);
    participation::participation_row(ui, resolved, run_set, id)
}

/// The Netlist band: the line this analysis adds to the deck, in the deck's
/// notation, or why it adds none. While the form states a refusal above, at
/// the top or under a field, that refusal is why no line can be written, in
/// the form's words rather than the deck's: the band is not drawn at all, so
/// no heading stands over nothing, and it returns with the line once the
/// form is whole.
fn netlist_block(ui: &mut Ui, statement: &Result<String, String>, stated: &[&str]) {
    let refusal = statement
        .as_ref()
        .err()
        .filter(|_| stated.is_empty())
        .map(|error| netlist_refusal(netlist_reason(error)));
    if statement.is_err() && refusal.is_none() {
        return;
    }
    section_header(ui, "Netlist", None);
    ui.add_space(tokens::FORM_ROW_GAP);
    match statement {
        Ok(statement) => {
            let t = Tokens::get(ui.ctx());
            ui.add(
                egui::Label::new(
                    egui::RichText::new(engineering_statement(statement))
                        .font(theme::mono(tokens::FS_0, FontWeight::Regular))
                        .color(t.color.text),
                )
                .wrap(),
            );
        }
        Err(_) => {
            if let Some(refusal) = &refusal {
                problem_line(ui, Problem::Warning, refusal);
            }
        }
    }
}

/// What the deck writer says is missing, without the settings wrapper it
/// puts on it: "This analysis has no probe" from "invalid STB settings:
/// This analysis has no probe".
fn netlist_reason(error: &str) -> &str {
    error
        .split_once(" settings: ")
        .filter(|(wrapper, _)| wrapper.starts_with("invalid "))
        .map_or(error, |(_, reason)| reason)
        .trim()
        .trim_end_matches('.')
}

/// Why the Netlist band has no line, as one sentence: "The netlist line
/// cannot be written yet: this analysis has no probe."
fn netlist_refusal(reason: &str) -> String {
    let mut characters = reason.chars();
    let reason: String = match (characters.next(), characters.next()) {
        (Some(first), Some(second)) if first.is_uppercase() && !second.is_uppercase() => {
            first.to_lowercase().chain(reason.chars().skip(1)).collect()
        }
        _ => reason.to_owned(),
    };
    format!("The netlist line cannot be written yet: {reason}.")
}

/// What a kind's form reads beyond its own fields: what the design and the
/// test offer its fields, gathered for the one form about to draw.
struct FormContext {
    op_context: analysis_form::OpContextAvailability,
    design_names: std::sync::Arc<crate::workbench::app_state::design_names::DesignNames>,
    design_variables: Vec<String>,
    placed_rf_ports: Vec<crate::simulation::placed_sources::PlacedRfPort>,
    tf_inference: Option<TfInferenceCatalog>,
    facts: analysis_form::TestFacts,
}

impl FormContext {
    fn of(ui: &Ui, model: &Model, draft: &AnalysisDraft, selected: AnalysisInstanceId) -> Self {
        let project_revision = model.workspace.content.project.revision();
        let previous_state = model
            .simulation
            .retained
            .has_retained_op_state(project_revision, false);
        let compatible_previous_state = model
            .simulation
            .retained
            .has_retained_op_state(project_revision, true);
        let soa_violations = model
            .simulation
            .active_soa_violation_context(project_revision)
            .is_some();
        let op_context = analysis_form::OpContextAvailability {
            previous_state,
            compatible_previous_state,
            soa_violations,
            node_sets: model.sim_setup.options.nodesets.len(),
            from_run: super::page_solver::from_run_unavailable(model),
        };
        // Every field that names a net, a part, a source or a loop probe offers
        // the design's names of its kind and checks what it holds against them.
        // They are listed once per design.
        let design_names = model.design_names();
        // A DC sweep, an AC and a noise analysis also step the test's design
        // variables.
        let design_variables = if matches!(
            draft,
            AnalysisDraft::DcSweep(_) | AnalysisDraft::Ac(_) | AnalysisDraft::Noise(_)
        ) {
            model
                .test_variables()
                .iter()
                .map(|variable| variable.name.clone())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        // Only the S-parameter forms read the design's RF ports, and the
        // derivation walks the design's nets. Every other analysis leaves it
        // unmeasured.
        let placed_rf_ports =
            matches!(draft, AnalysisDraft::SParameter(_) | AnalysisDraft::Qpsp(_))
                .then(|| {
                    crate::simulation::placed_sources::placed_rf_ports(model.testbench(), None)
                })
                .unwrap_or_default();
        // Only the transfer-function form offers to fill itself from the deck, and
        // reading one costs a netlist build. Every other analysis leaves it
        // unmeasured.
        let tf_inference = matches!(draft, AnalysisDraft::TransferFunction(_))
            .then(|| tf_inference_catalog(ui, model));
        Self {
            op_context,
            design_names,
            design_variables,
            placed_rf_ports,
            tf_inference,
            facts: test_facts(model, draft, selected),
        }
    }

    /// Draw the kind's form for `draft` in `ui`.
    fn form(
        &self,
        ui: &mut Ui,
        model: &Model,
        wb: &WorkbenchSession,
        draft: &mut AnalysisDraft,
        envelope_sources: Option<&EnvelopeSourceCatalog>,
    ) {
        analysis_form::form(
            ui,
            draft,
            model.preferences.quantity_presentation_policy(),
            wb.number_locale,
            envelope_sources.map_or(&[], |catalog| catalog.names.as_slice()),
            &self.placed_rf_ports,
            analysis_form::FormNames {
                names: &self.design_names,
                variables: &self.design_variables,
            },
            self.tf_inference.as_ref().map(|catalog| &catalog.inference),
            self.op_context,
            &self.facts,
        );
    }
}

fn analysis_form_body(
    ui: &mut Ui,
    model: &Model,
    wb: &WorkbenchSession,
    draft: &mut AnalysisDraft,
    envelope_sources: Option<&EnvelopeSourceCatalog>,
    // The analysis's advanced options are fields of this form, and an edit to
    // one is not part of the draft: it lands on the instance's own override
    // record, through the plan transaction, after this frame has closed.
    selected: AnalysisInstanceId,
    held_option: Option<(NumericOverrideOption, &str)>,
    option_fields: &mut analysis_form::options::OptionFields,
    open_option_sections: &mut std::collections::BTreeSet<&'static str>,
    checkpoint_action: &mut Option<transient_checkpoint_exchange::Action>,
    port_refusal: &mut Option<String>,
) -> f32 {
    let context = FormContext::of(ui, model, draft, selected);
    let top = ui.cursor().top();
    // Each kind's form gets its own widget identities. A field's identity is
    // otherwise where it sits in the form, so the Nth control of one kind's
    // form and the Nth of another's were one egui widget: they shared its
    // retained state, and AccessKit published two different controls under
    // one node. The identity is explicit rather than pushed: a pushed one
    // still counts the widgets above it, so a line appearing there (the
    // refusal under the band) would move every field's identity and take
    // the keyboard from the one being typed in.
    ui.scope_builder(
        egui::UiBuilder::new().id(egui::Id::new(("analysis-form", draft.kind()))),
        |ui| {
            context.form(ui, model, wb, draft, envelope_sources);
            if let AnalysisDraft::SParameter(setup) = draft {
                *port_refusal = crate::simulation::dialog::sp::port_roster_error(
                    setup,
                    &context.placed_rf_ports,
                );
            }
            // Under the analysis's own parameters, because that is what
            // they are: a bound this analysis states, in the same grid and
            // with the same label over the same well.
            // The files an operating point starts from and saves to, named
            // from the design's folder.
            if let AnalysisDraft::OperatingPoint(setup) = draft {
                analysis_form::op_bias_files(ui, setup, model.design_file());
            }
            if let AnalysisDraft::Transient(setup) = draft {
                *checkpoint_action = analysis_form::transient_checkpoint_sources(
                    ui,
                    setup,
                    &model.simulation,
                    selected,
                );
                analysis_form::transient_noise(
                    ui,
                    setup,
                    model.preferences.quantity_presentation_policy(),
                    wb.number_locale,
                );
                // The files it writes land in the design's folder.
                analysis_form::transient_wave_files(
                    ui,
                    &mut setup.wave_files,
                    model.design_file(),
                    analysis_form::FormNames {
                        names: &context.design_names,
                        variables: &context.design_variables,
                    },
                );
            }
            *option_fields = analysis_form::options::fields(
                ui,
                model,
                draft,
                selected,
                held_option,
                open_option_sections,
            );
        },
    );
    top
}

/// The analysis `id`'s own fields, opened in place under its row on Design's
/// Setup page: the rows its page form draws (a transient's window only),
/// under the page's commit rule, so a field commits on Enter or when the
/// keyboard leaves it, one step of Undo, and Run first commits it. Escape
/// puts the open field back as the test holds it. Then the button to the
/// rest of its fields on the Analyses page. The fields' wells start
/// `value_left` in from the rows' left edge, on the table's column rule.
pub(crate) fn inline_form(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    id: AnalysisInstanceId,
    value_left: f32,
) {
    cx.state.form_committed = false;
    // A field left open on another analysis lets go before this one draws;
    // text there that does not read opens its analysis again.
    if let Some(held) = cx
        .state
        .open_draft
        .as_ref()
        .map(|open| open.edit.instance())
        && held != id
    {
        match drafts::commit_open_drafts(cx) {
            Ok(()) => cx.state.form_committed = true,
            Err(_) => {
                cx.state.setup_panel.open_analysis = Some(held);
                return;
            }
        }
    }
    let Some(committed) = drafts::committed_draft(cx.model, id) else {
        return;
    };
    let kind = committed.kind();
    if escape_pressed(ui)
        && cx
            .state
            .open_draft
            .as_ref()
            .is_some_and(|open| open.edit.instance() == id)
    {
        // egui lets the field go on Escape: what it held is dropped, not
        // committed, and the field shows the test's value again.
        cx.state.open_draft = None;
    }
    let held = cx
        .state
        .open_draft
        .as_mut()
        .filter(|open| open.edit.instance() == id);
    let mut draft = match held.as_deref().map(|open| &open.edit) {
        Some(DraftEdit::Analysis { draft, .. }) => (**draft).clone(),
        _ => committed.clone(),
    };
    drafts::begin_form(
        ui,
        held,
        cx.model.preferences.quantity_presentation_policy(),
        cx.wb.number_locale,
    );
    let pick_owner = pick_owner(id);
    let picked = name_field::take_picked_names(cx.wb, &pick_owner)
        .into_iter()
        .map(|answer| (answer.field, answer.name))
        .collect();
    name_field::begin_form(ui, None, picked);
    let envelope_sources = matches!(draft, AnalysisDraft::Envelope(_) | AnalysisDraft::Pss(_))
        .then(|| envelope_source_catalog(ui, cx.model));
    let context = FormContext::of(ui, cx.model, &draft, id);
    let mut all_options = false;
    ui.scope_builder(
        egui::UiBuilder::new().id(egui::Id::new(("setup-analysis-form", kind))),
        |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            // The wells stand on the tables' column rule and reach the
            // dock's edge, as the tables' second columns do.
            analysis_form::filling_wells(ui, value_left, |ui| match &mut draft {
                AnalysisDraft::Transient(setup) => analysis_form::transient_window(
                    ui,
                    setup,
                    cx.model.preferences.quantity_presentation_policy(),
                    cx.wb.number_locale,
                ),
                draft => context.form(ui, cx.model, cx.wb, draft, envelope_sources.as_deref()),
            });
            ui.add_space(tokens::FORM_ROW_GAP);
            all_options = Button::new(&all_options_label(kind))
                .compact()
                .show(ui)
                .clicked();
            ui.add_space(tokens::FORM_ROW_GAP);
        },
    );
    let open_field = drafts::end_form(ui);
    if let Some(ask) = name_field::end_form(ui) {
        name_field::pick_on_schematic(
            cx.model,
            cx.wb,
            PickRequest {
                kind: ask.kind,
                owner: pick_owner,
                field: ask.field,
                label: ask.label,
                repeat: ask.repeat,
                return_to: Workspace::Design,
            },
        );
    }
    if settle_fields(ui, cx, id, &committed, draft, open_field, None) {
        cx.state.form_committed = true;
        ui.ctx().request_repaint();
    }
    if all_options && drafts::commit_open_drafts(cx).is_ok() {
        crate::workbench::simulate::SimulateFeature::select_analysis_instance(cx, Some(id));
        cx.execute(ids::SIMULATION_ANALYSES);
    }
}

/// "All transient options…": the button from an analysis's fields in place
/// to the rest of them on the Analyses page, its kind in the sentence's case.
fn all_options_label(kind: AnalysisKind) -> String {
    let label = kind.label();
    let (first, rest) = label.split_once(' ').unwrap_or((label, ""));
    let first = if first.chars().skip(1).any(char::is_uppercase) {
        first.to_owned()
    } else {
        first.to_lowercase()
    };
    let words = if rest.is_empty() {
        first
    } else {
        format!("{first} {rest}")
    };
    format!("All {words} options\u{2026}")
}

/// What `draft`'s form reads from its test: for a transient, which of the
/// accuracy preset's tolerance bounds the analysis states itself and the
/// Options page's preset; for a small-signal analysis, the test's
/// transients.
fn test_facts(
    model: &Model,
    draft: &AnalysisDraft,
    selected: AnalysisInstanceId,
) -> analysis_form::TestFacts {
    let mut facts = analysis_form::TestFacts::default();
    if matches!(draft, AnalysisDraft::Transient(_)) {
        let record = model
            .sim_setup
            .stable_analysis_plan()
            .ok()
            .and_then(|plan| plan.instance(selected))
            .and_then(|instance| instance.numeric_override());
        facts.accuracy = analysis_form::AccuracyFacts {
            stated: [
                NumericOverrideOption::LteReltol,
                NumericOverrideOption::Trtol,
            ]
            .into_iter()
            .filter(|option| record.is_some_and(|record| record.value(*option).is_some()))
            .map(|option| {
                let label = option.label();
                label.split(" \u{b7} ").next().unwrap_or(label)
            })
            .collect(),
            options_preset: model.sim_setup.options.preset_label(),
        };
    }
    if matches!(draft, AnalysisDraft::SParameter(setup) if setup.touchstone_export) {
        facts.touchstone_folder =
            rspice_simulation::preparation::touchstone::first_run_folder(model.design_file())
                .transpose();
    }
    if draft.small_signal_at().is_some() {
        facts.transients = model
            .sim_setup
            .stable_analysis_plan()
            .ok()
            .into_iter()
            .flat_map(|plan| plan.instances())
            .filter_map(|instance| {
                let AnalysisDraft::Transient(setup) = instance.draft() else {
                    return None;
                };
                Some(analysis_form::TransientChoice {
                    id: instance.id(),
                    name: instance.display_name().to_owned(),
                    stop: crate::simulation::dialog::parse_si_value(&setup.stop).ok(),
                    enabled: instance.enabled(),
                })
            })
            .collect();
    }
    facts
}

/// Who a pick on the schematic for one of `analysis`'s fields answers.
fn pick_owner(analysis: AnalysisInstanceId) -> String {
    format!("analysis/{analysis}")
}

/// Every refusal of `draft`, each keyed to its form's field where one field
/// holds what is wrong; then what the circuit's sources refuse, at the row
/// that names the sources while the circuit lists them, and about the
/// settings together while it cannot.
pub(super) fn analysis_refusals(
    model: &Model,
    draft: &AnalysisDraft,
    envelope_sources: Option<&EnvelopeSourceCatalog>,
) -> Vec<FieldRefusal> {
    let refusals = model.sim_setup.analysis_draft_refusals(draft);
    if !refusals.is_empty() {
        return refusals;
    }
    let at_sources = |field: &'static str, listed: bool, reason: String| {
        if listed {
            FieldRefusal::at(field, reason)
        } else {
            FieldRefusal::whole(reason)
        }
    };
    match (draft, envelope_sources) {
        (AnalysisDraft::Envelope(setup), Some(catalog)) => setup
            .to_config()
            .ok()
            .and_then(|config| catalog.selection_error(&config.modulation_sources))
            .map(|reason| at_sources("Modulation sources", catalog.diagnostic.is_none(), reason)),
        (AnalysisDraft::Pss(setup), Some(catalog)) => catalog
            .dependency_repair_context()
            .validate_pss_sources(setup)
            .err()
            .map(|reason| {
                let listed = catalog.diagnostic.is_none() && catalog.netlist_source.is_some();
                at_sources("Tones", listed, reason)
            }),
        _ => None,
    }
    .into_iter()
    .collect()
}
