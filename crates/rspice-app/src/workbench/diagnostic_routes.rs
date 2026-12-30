//! Following a finding to the thing it is about.
//!
//! A row on the Problems page holds the session data, not the application
//! root, so it records the route it wants and this applies it on the frame
//! boundary. That split is deliberate: a page that could run commands would
//! be a page that could do anything, and the route is the whole of what a
//! finding is allowed to ask for.
//!
//! A destination is as close to the object as the finding can name. A
//! model-binding finding that names a model file opens the test's Models
//! page with that file in view; a netlist finding opens the deck with the
//! cursor on the line the parser named; a plan finding opens the Analyses
//! page on the analysis it is about; a finding the design checks are
//! answerable for opens the configured root with the worst of its findings
//! current. A finding that names no object — a plan that will not
//! validate, a model page with no library — opens the page where that object
//! is chosen, which is as far as its own words reach. Opening the workspace
//! and leaving the reader to find the object again is what these used to do,
//! and it is why a finding's prose used to end in an instruction to go
//! somewhere.

use egui::Context;

use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;
use crate::workbench::commands::vocabulary::ShellCommand;
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_design::workbench::state::stimulus_editor::NAME_FIELD;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::state::{CellViewRef, DrawnObject, PreflightRemediation};
use rspice_app_state::state::{SimulationPage, VerificationPage};
use rspice_app_state::workbench::app_state::diagnostic_store::{DiagnosticRoute, OverflowStep};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::requests::SoaCheckRef;
use rspice_app_workbench::workbench::localization::MessageId;
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::supply_labels::labels_named_like_supply;

/// Apply the route a consumer asked for, if one is outstanding.
///
/// Also the store's frame boundary for what nothing else can announce to it:
/// a run the simulation state retired — cleared with the result history, or
/// deleted — takes its outcome with it here, and a source editor that
/// revalidated under the current finding has it followed to its new identity.
pub(crate) fn apply_pending(ctx: &Context, app: &mut RSpiceApp) {
    app.state.model.withdraw_retired_run_diagnostics();
    app.state.reconcile_current_finding();
    let Some(route) = app.state.model.diagnostics.take_pending_route() else {
        return;
    };
    // The field being typed in lets go before another page comes to the
    // front.
    if app.state.workbench.open_field.let_go() {
        app.state.model.diagnostics.request_route(route);
        return;
    }
    match route {
        DiagnosticRoute::Anchor(anchor) => app.state.jump_to_log_anchor(anchor),
        DiagnosticRoute::NetlistDiagnostic(diagnostic_id) => {
            if let Err(error) =
                rspice_app_code::workbench::documents::netlist_document::open_diagnostic_location(
                    &mut app.state.model,
                    &mut app.state.code.netlist,
                    &mut app.state.code.netlist_open_documents,
                    &mut app.state.workbench,
                    diagnostic_id,
                )
            {
                app.state.prompt_warning(error);
            }
        }
        DiagnosticRoute::CodeDocument {
            bundle,
            logical_path,
            line,
            column,
        } => open_code_document(ctx, app, bundle, &logical_path, line, column),
        DiagnosticRoute::DeckPlace {
            deck,
            include,
            line,
            column,
        } => {
            let state = &mut app.state;
            if let Err(error) =
                rspice_app_code::workbench::documents::netlist_document::open_deck_place(
                    &mut state.model,
                    &mut state.code.netlist,
                    &mut state.code.netlist_open_documents,
                    &mut state.workbench,
                    deck,
                    (include.as_deref(), line, column),
                )
            {
                state.prompt_warning(error);
            }
        }
        DiagnosticRoute::Repair(remediation) => apply_remediation(app, remediation),
        DiagnosticRoute::RunLogLine { run_sequence, line } => {
            rspice_app_results::workbench::commands::result_navigation::show_run_line(
                &app.state.model,
                &mut app.state.workbench,
                run_sequence,
                line,
            );
        }
        DiagnosticRoute::SheetOverflow {
            cell_view,
            sheet,
            step,
        } => show_sheet_overflow(app, &cell_view, sheet, step),
        DiagnosticRoute::PartsNeedingModel {
            subject,
            cell_view,
            requirement,
            choose,
        } => {
            if select_parts_needing_model(app, &subject, &cell_view, requirement) && choose {
                rspice_app_design::workbench::design::DesignFeature::choose_model_for_selection(
                    &mut app.state.design,
                    &app.state.model,
                );
            }
        }
        DiagnosticRoute::AddModelFile => app.execute_command_key(
            rspice_app_workbench::workbench::framework::command_registry::ids::ADD_MODEL_FILE,
        ),
        DiagnosticRoute::MarkNoConnect {
            cell_view,
            component_id,
            pins,
        } => mark_pins_no_connect(app, &cell_view, component_id, &pins),
        DiagnosticRoute::ConnectToSupply { cell_view, name } => {
            connect_to_supply(app, &cell_view, &name);
        }
        DiagnosticRoute::UpdateSymbolPins { symbol } => update_symbol_pins(app, &symbol),
        DiagnosticRoute::Stimulus { stimulus, field } => open_stimulus_field(app, stimulus, field),
    }
}

/// Open `stimulus` in the Stimulus Library with `field` ready to type, or
/// its name where the finding names no field. A stimulus the project no
/// longer holds opens nothing.
fn open_stimulus_field(
    app: &mut RSpiceApp,
    stimulus: rspice_app_state::state::stimulus_library::definition::StimulusId,
    field: Option<String>,
) {
    let state = &mut app.state;
    let Some(name) = state
        .model
        .workspace
        .content
        .stimulus_library
        .get(stimulus)
        .map(|held| held.name().to_owned())
    else {
        return;
    };
    state.commit_pending_stimulus_field();
    state.design.stimulus_browser.select(vec![stimulus]);
    state.design.selected_stimulus_definition = Some(name);
    state.workbench.activate(Workspace::Stimulus);
    let field = field.unwrap_or_else(|| NAME_FIELD.to_owned());
    // The name stands on the page and every other field in the panel, which
    // may be closed.
    if field != NAME_FIELD {
        state.workbench.bring_inspector_forward();
    }
    state.design.stimulus_editor.focus_field(field);
}

/// Open `symbol` and bring its pins in step with its cell's interface, as
/// Update pins does; its pins are then checked again, so the findings that
/// asked for it answer. The prompt says what changed, or why nothing did.
fn update_symbol_pins(app: &mut RSpiceApp, symbol: &CellViewRef) {
    let state = &mut app.state;
    state.open_workspace_view(symbol.clone());
    state.workbench.activate(Workspace::Design);
    if state.model.workspace.content.active_view != *symbol {
        return;
    }
    let facts = state.slot_facts();
    let updated = rspice_app_design::workbench::app::actions::workspace::symbol_document::update_active_symbol_pins_and_check(
        &mut state.design.symbol,
        &mut state.model,
        &mut state.workbench,
        facts,
    );
    let _ = state.workbench.report(updated);
}

/// Open `cell_view` on the sheet of the part `component_id` and mark `pins`
/// of it as meant to stay open, as one step of the history. The part is found
/// again here, in the drawing as it now is; the prompt says what was marked,
/// or why nothing was.
fn mark_pins_no_connect(
    app: &mut RSpiceApp,
    cell_view: &CellViewRef,
    component_id: u64,
    pins: &[String],
) {
    if !app.state.navigation().show_sheet(cell_view, None) {
        return;
    }
    let sheet = app
        .state
        .model
        .multi_sheet_catalog()
        .and_then(|catalog| catalog.sheet_for_object(component_id));
    if sheet.is_some() && !app.state.navigation().show_sheet(cell_view, sheet) {
        return;
    }
    let schematic = &mut app.state.model.schematic;
    let Some(component) = schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)
    else {
        app.state
            .prompt_warning("That part is no longer in the drawing.");
        return;
    };
    let part = if component.name.trim().is_empty() {
        component.kind_name().into_owned()
    } else {
        component.name.clone()
    };
    let named = match pins {
        [pin] => format!("pin {part}.{pin}"),
        pins => format!("{} pins of {part}", pins.len()),
    };
    let notice = if pins.iter().all(|pin| component.is_no_connect(pin)) {
        format!("Marked no-connect already: {named}.")
    } else if schematic.with_undo("mark pin no-connect", |schematic| {
        for pin in pins {
            schematic.set_pin_no_connect(component_id, pin, true);
        }
    }) {
        format!("Marked {named} no-connect.")
    } else {
        let refusal = format!("{} is read-only.", cell_view.display_path());
        app.state.prompt_warning(refusal);
        return;
    };
    app.state.prompt(notice);
}

/// Open `cell_view` and make its labels named `name` symbols of the supply of
/// that name, with one of them on the sheet in view. They are found again
/// here, in the drawing as it now is.
fn connect_to_supply(app: &mut RSpiceApp, cell_view: &CellViewRef, name: &str) {
    if !app.state.navigation().show_sheet(cell_view, None) {
        return;
    }
    let model = &app.state.model;
    let labels = labels_named_like_supply(model.schematic.document(), name);
    let sheets = model.open_sheet_membership();
    let hidden = labels.iter().all(|label| sheets.out_of_view(*label));
    let sheet = (model.multi_sheet_catalog())
        .zip(labels.first().filter(|_| hidden))
        .and_then(|(catalog, label)| catalog.sheet_for_object(*label));
    if sheet.is_some() && !app.state.navigation().show_sheet(cell_view, sheet) {
        return;
    }
    let refusal = supply_label_refusal(&app.state, cell_view, name);
    if let Some(refusal) = refusal {
        app.state.prompt_warning(refusal);
        return;
    }
    let model = &mut app.state.model;
    let sheets = model.open_sheet_membership();
    let notice = match model.schematic.connect_labels_to_supply(name, &sheets) {
        0 => {
            let refusal = format!("{} is read-only.", cell_view.display_path());
            app.state.prompt_warning(refusal);
            return;
        }
        1 => format!("Connected the {name} label to the {name} supply."),
        connected => format!("Connected {connected} {name} labels to the {name} supply."),
    };
    app.state.prompt(notice);
}

/// Open `cell_view`, bring forward the sheet of the first part of
/// `requirement`'s kind that has no model, and select every such part on it,
/// so one choice of model in the inspector goes to them all. The parts are
/// found again here, in the drawing as it now is; the prompt says what was
/// selected, how many more stand on other sheets or in the other views of
/// `subject`'s design, or that none is left. Returns whether any was
/// selected.
fn select_parts_needing_model(
    app: &mut RSpiceApp,
    subject: &CellViewRef,
    cell_view: &CellViewRef,
    requirement: rspice_design::schematic::component::ModelRequirement,
) -> bool {
    if !app.state.navigation().show_sheet(cell_view, None) {
        return false;
    }
    let sheet = app.state.model.first_part_needing_model_sheet(requirement);
    if sheet.is_some() && !app.state.navigation().show_sheet(cell_view, sheet) {
        return false;
    }
    let selected = app
        .state
        .model
        .select_parts_needing_model(subject, requirement);
    let notice = match &selected {
        Some(selected) => selected.sentence(),
        None => format!(
            "Every {} in {} has a model now.",
            requirement.singular(),
            cell_view.display_path()
        ),
    };
    app.state.prompt(notice);
    selected.is_some()
}

/// Bring `sheet` of `cell_view` forward and show what of it stands outside
/// its drawing area: the first object selected and framed, or the review of
/// them all. What stands outside is found again here, on the sheet as it now
/// is; a sheet that has since come clear is said to be.
fn show_sheet_overflow(
    app: &mut RSpiceApp,
    cell_view: &CellViewRef,
    sheet: Option<rspice_app_state::state::SheetId>,
    step: OverflowStep,
) {
    if !app.state.navigation().show_sheet(cell_view, sheet) {
        return;
    }
    match step {
        OverflowStep::ShowFirst => {
            if !app.state.model.show_first_drawing_sheet_overflow() {
                let name = sheet.map_or_else(
                    || "Sheet 1".to_owned(),
                    |sheet| app.state.model.sheet_name(sheet),
                );
                let notice = app
                    .state
                    .workbench
                    .messages()
                    .format(MessageId::ProblemRouteSheetClear, &[("sheet", &name)]);
                app.state.prompt(notice);
            }
        }
        OverflowStep::ReviewAll => {
            rspice_app_sheets::workbench::app::dialogs::drawing_sheet_overflow::open_drawing_sheet_overflow_review(
                &mut app.state.sheets.drawing_sheet_overflow_open,
                &app.state.model,
            );
        }
    }
}

/// Open the editor that owns a source bundle, select the document a finding
/// is in, and put the caret on its line and column.
///
/// The owner is what decides the destination: a Verilog-A bundle belongs to a
/// cell view and is edited in the Design workspace showing that view. A
/// bundle the project holds outside every cell view has no editor. The view is
/// opened before the document is selected, because the selection is read
/// against the active owner — and the reveal is queued last, because the
/// editor consumes it on the frame it shows that document.
fn open_code_document(
    ctx: &Context,
    app: &mut RSpiceApp,
    bundle: rspice_app_state::state::ProjectSourceId,
    logical_path: &str,
    line: Option<usize>,
    column: Option<usize>,
) {
    use rspice_app_code::workbench::documents::source_editing;

    let messages = app.state.workbench.messages();
    let said = |id| messages.format(id, &[("file", logical_path)]);
    let reference = match code_document_owner(&app.state, bundle, Some(logical_path)) {
        Ok(reference) => reference,
        Err(reason) => {
            app.state.prompt_warning(said(reason));
            return;
        }
    };
    // A bundle can serve several modules. A jump within the active
    // source keeps its module and the compile that supplied the finding.
    if app
        .state
        .model
        .workspace
        .active_source_bundle()
        .is_none_or(|active| active.id() != bundle)
    {
        app.state.open_workspace_view(reference.clone());
    }
    app.execute_command_key(ShellCommand::OpenWorkspace(Workspace::Design).key());
    // Opening the owner can be refused — an inspector edit that will not
    // commit keeps the view it is editing — and the selection below is made
    // in whichever bundle is active, so it is made only once the bundle that
    // reported the finding is the one in front of the reader.
    let active = app
        .state
        .model
        .workspace
        .active_source_bundle()
        .map(rspice_app_state::state::ProjectSourceBundle::id);
    // Found only on the way, once the owner was asked to open.
    if active != Some(bundle) {
        app.state
            .report_failure("Source not opened", said(MessageId::ProblemRouteEditorHeld));
        return;
    }
    if source_editing::select_source_document(
        &app.state.model.workspace,
        &mut app.state.code.source_editing,
        logical_path,
    )
    .is_none()
    {
        app.state
            .prompt_warning(said(MessageId::ProblemRouteSourceReplaced));
        return;
    }
    if let Some(line) = line {
        source_editing::reveal_source_location(
            ctx,
            source_editing::source_editor_id(bundle, logical_path),
            line,
            column.unwrap_or(1),
        );
    }
}

/// Open the destination a dispatch finding named for itself.
pub(crate) fn apply_remediation(app: &mut RSpiceApp, remediation: PreflightRemediation) {
    match remediation {
        // What the design checks found about the design the test runs, where
        // it is drawn: the cell it simulates opens, the Problems page lists its
        // findings, and the worst of them is the current one. Nothing is
        // re-run, so the evidence the reader was following stays in front of
        // them.
        PreflightRemediation::DesignChecks | PreflightRemediation::DesignRuleErrors => {
            let root = app.state.model.plan_root_reference();
            app.state.open_workspace_view(root.clone());
            app.execute_command_key(ShellCommand::OpenWorkspace(Workspace::Design).key());
            if let Some(worst) = app.state.model.worst_design_rule_finding(&root) {
                app.state.model.diagnostics.set_current_finding(Some(worst));
            }
            app.execute_command_key(ShellCommand::OpenProblems.key());
        }
        // The module's source, with its errors listed below it.
        PreflightRemediation::VerilogAModule { bundle, .. } => {
            let owner = app
                .state
                .model
                .workspace
                .content
                .project_sources
                .get_bundle(bundle)
                .map(|bundle| bundle.owner().clone());
            if let Some(rspice_app_state::state::ProjectSourceOwner::CellView { reference }) = owner
            {
                app.state.open_workspace_view(reference);
                app.execute_command_key(ShellCommand::OpenWorkspace(Workspace::Design).key());
            }
            app.execute_command_key(ShellCommand::OpenProblems.key());
        }
        // The analysis the finding is about, selected before the page opens
        // so its first frame shows it. One the plan no longer holds is said
        // rather than skipped: the page would otherwise settle on its first
        // analysis, which the finding is not about. A finding about the plan
        // as a whole leaves the selection where it was.
        PreflightRemediation::SimulationPlan { analysis } => open_analysis(app, analysis, None),
        // A finding about one field opens its analysis the same way, and the
        // form puts that field in view with the keyboard in it.
        PreflightRemediation::AnalysisField { analysis, field } => {
            open_analysis(app, Some(analysis), Some(field));
        }
        PreflightRemediation::ConnectRules => {
            app.execute_command_key(SimulateCommand::Page(SimulationPage::ConnectRules).key());
        }
        PreflightRemediation::SoaLimits => {
            app.execute_command_key(SimulateCommand::Verify(VerificationPage::Checks).key());
        }
        PreflightRemediation::TestStimuli => {
            app.execute_command_key(SimulateCommand::Page(SimulationPage::Excitations).key());
        }
        // A choice whose source is gone has one way out, and the press takes
        // it: the choice is dropped as a step of the test's own Undo, the
        // reader is told so, and the page the choices are made on opens.
        PreflightRemediation::DropTestStimulus { source } => {
            let cleared = app.state.model.clear_test_choice(&source);
            let _ = app
                .state
                .workbench
                .report(cleared.map(|done| format!("{done} Undo brings the choice back.")));
            app.execute_command_key(SimulateCommand::Page(SimulationPage::Excitations).key());
        }
        PreflightRemediation::NetlistSource { line } => {
            use rspice_app_code::workbench::documents::netlist_document;

            // The generated deck is the document the workspace holds for this
            // design, so that is what opens; a project with none is told so
            // rather than being dropped on whichever source happened to be
            // active. Routing itself goes through the same resolution the
            // Problems rows use, so a netlist finding lands the same way
            // wherever it was reported from.
            if app
                .state
                .model
                .netlist_artifacts
                .generated_document
                .is_some()
            {
                netlist_document::open_generated_primary_in(
                    &mut app.state.model,
                    &mut app.state.code.netlist,
                );
            } else {
                let notice = app
                    .state
                    .workbench
                    .messages()
                    .text(MessageId::ProblemRouteNoGeneratedNetlist);
                app.state.prompt_warning(notice);
            }
            // The parser numbers the deck from 1 and the buffer indexes it
            // from 0, so a line that survived from the failure is converted
            // rather than passed through. A finding with no line opens the
            // deck and leaves the cursor alone.
            let cursor = line.and_then(|line| line.checked_sub(1));
            if let Err(error) = netlist_document::open_source_location(
                &mut app.state.model,
                &mut app.state.code.netlist,
                &mut app.state.code.netlist_open_documents,
                &mut app.state.workbench,
                None,
                cursor.map(|line| (line, None)),
            ) {
                app.state.prompt_warning(error);
            }
        }
        PreflightRemediation::RuleSetup => app.execute_command_key(DesignCommand::RuleSetup.key()),
        // The specification's row, or none for a finding about the plan's
        // acceptance: with nothing selected the view's inspector shows it.
        PreflightRemediation::Specification { measurement } => {
            if measurement.is_none() {
                app.state.simulate.selected_specification = None;
            }
            open_specification(app, measurement);
        }
        // The output's row, selected before the page opens so its first
        // frame shows it; a finding about the outputs as a whole leaves the
        // selection where it was.
        PreflightRemediation::SavedOutput { name } => {
            if name.is_some() {
                app.state.simulate.selected_saved_output = name;
            }
            app.execute_command_key(SimulateCommand::Page(SimulationPage::Outputs).key());
        }
        // The dimension's row, the same way.
        // A finding about the run set as a whole, on the page of the mode
        // the check ran in.
        PreflightRemediation::RunSet { dimension, mode } => {
            let page = if dimension.is_some() {
                app.state.simulate.selected_run_set_dimension = dimension;
                SimulationPage::RunSet
            } else {
                SimulationPage::of_run_mode(mode)
            };
            app.execute_command_key(SimulateCommand::Page(page).key());
        }
        // The test's model libraries, the named one's row selected before
        // the page opens so its first frame shows it.
        PreflightRemediation::PlanModels { library } => {
            if let Some(library) = library {
                app.state.simulate.models.show_library(library);
            }
            app.execute_command_key(SimulateCommand::Page(SimulationPage::Models).key());
        }
        // The object an engine refusal named, or the part the netlist
        // generator cannot write, in the view that draws it. The view opens
        // first so the object is looked up in its own drawing, and
        // one that drawing no longer holds is said rather than selected.
        PreflightRemediation::Drawing {
            cell_view,
            object: DrawnObject::Note { id, line },
        } => show_directive_note(app, cell_view, id, line),
        PreflightRemediation::Drawing { cell_view, object } => {
            let Some(location) = drawn_location(&object) else {
                return;
            };
            app.state.open_workspace_view(cell_view.clone());
            match rspice_app_state::workbench::app_state::design_checks::model_location_anchor(
                &app.state.model,
                &cell_view,
                &location,
            ) {
                Some(anchor) => app.state.jump_to_log_anchor(anchor),
                None => {
                    let refusal = app.state.workbench.messages().format(
                        MessageId::ProblemRouteNoLongerDrawn,
                        &[
                            ("view", &cell_view.display_path()),
                            ("object", object.name()),
                        ],
                    );
                    app.state.prompt_warning(refusal);
                }
            }
        }
    }
}

/// Where `object` stands in its drawing, as the design checks locate it:
/// a net by its wire or a part on it, else by its name. A note is found by
/// its own identity, so it has none.
fn drawn_location(object: &DrawnObject) -> Option<rspice_design::drc::DrcLocation> {
    use rspice_design::drc::DrcLocation;

    Some(match object {
        DrawnObject::Net { wire: Some(id), .. } => DrcLocation::Wire { id: *id },
        DrawnObject::Component { id, name }
        | DrawnObject::UnwrittenPart { id, name }
        | DrawnObject::Net {
            component: Some(id),
            name,
            ..
        } => DrcLocation::Component {
            id: *id,
            name: name.clone(),
        },
        // Located by the name the drawing is searched for.
        DrawnObject::Net { name, .. } => DrcLocation::Node {
            net_name: name.clone(),
            terminals: Vec::new(),
        },
        DrawnObject::Note { .. } => return None,
    })
}

/// The Analyses page, on `analysis` when one is named and the plan still
/// holds it, with `field` of its form to be put in view and given the
/// keyboard when one is named.
fn open_analysis(
    app: &mut RSpiceApp,
    analysis: Option<rspice_app_state::product::AnalysisInstanceId>,
    field: Option<String>,
) {
    if let Some(analysis) = analysis {
        let held = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .is_ok_and(|plan| plan.instance(analysis).is_some());
        if held {
            app.state.simulate.active_analysis_instance = Some(analysis);
            app.state.simulate.focus_field = field.map(|field| (analysis, field));
        } else {
            let refusal = app
                .state
                .workbench
                .messages()
                .text(MessageId::ProblemRouteAnalysisGone);
            app.state.prompt_warning(refusal);
        }
    }
    app.execute_command_key(SimulateCommand::Page(SimulationPage::Analyses).key());
}

/// Show the SPICE directive note `id` of `cell_view` selected and centred,
/// and say which of its lines the finding is on.
fn show_directive_note(app: &mut RSpiceApp, cell_view: CellViewRef, id: u64, line: usize) {
    if app.state.select_directive_note(cell_view, id) {
        let notice = app.state.workbench.messages().format(
            MessageId::ProblemRouteDirectiveLine,
            &[("line", &line.to_string())],
        );
        app.state.prompt(notice);
    }
}

/// Open Verify's Specifications view with the specification measured as
/// `measurement` selected, or as the reader left it when there is none.
pub(crate) fn open_specification(app: &mut RSpiceApp, measurement: Option<String>) {
    open_in_verify(app, VerificationPage::Specifications, measurement, None);
}

/// Open Verify on `page` with the specification measured as `measurement`
/// selected, or the SOA check `check` names, or as the reader left it when
/// there is neither. Every route that leaves for one specification or check
/// comes through here: the status bar's run segment, a preflight finding and
/// a result's requirement line.
///
/// A result spells a measurement as its producer did, so it is matched to
/// the sheet's row without regard to case; a measurement or a check the run
/// holds no row for is said rather than selected.
pub(crate) fn open_in_verify(
    app: &mut RSpiceApp,
    page: VerificationPage,
    measurement: Option<String>,
    check: Option<SoaCheckRef>,
) {
    if let Some(check) = check
        && let Err(problem) = rspice_app_simulate::workbench::surfaces::verify::select_soa_check(
            &app.state.model,
            &mut app.state.simulate,
            &check,
        )
    {
        app.state.prompt_warning(problem);
    }
    if let Some(measurement) = measurement {
        let row = app
            .state
            .model
            .simulation
            .verification_sheet()
            .map(|sheet| {
                sheet
                    .rows
                    .iter()
                    .find(|row| row.measurement.eq_ignore_ascii_case(&measurement))
                    .map(|row| row.measurement.clone())
            });
        match row {
            Some(None) => {
                let refusal = app.state.workbench.messages().format(
                    MessageId::ProblemRouteNoSpecification,
                    &[("measurement", &measurement)],
                );
                app.state.prompt_warning(refusal);
            }
            Some(Some(row)) => app.state.simulate.selected_specification = Some(row),
            None => app.state.simulate.selected_specification = Some(measurement),
        }
    }
    app.execute_command_key(SimulateCommand::Verify(page).key());
}

/// Why following `route` would be refused now, or `None` when it would
/// land: what the route names, read as following it reads it, without
/// opening anything. The Problems page asks before it draws a row, so a
/// finding whose target has gone, or cannot be changed here, is drawn as no
/// jump and says why. What can be found only on the way, such as an
/// inspector edit that will not let its view go, is still said when the
/// route is followed.
pub(crate) fn route_refusal(state: &AppState, route: &DiagnosticRoute) -> Option<String> {
    use rspice_app_code::workbench::documents::netlist_document;

    let messages = state.workbench.messages();
    match route {
        DiagnosticRoute::NetlistDiagnostic(diagnostic_id) => {
            netlist_document::diagnostic_location_refusal(
                &state.code.netlist,
                *diagnostic_id,
                messages,
            )
        }
        DiagnosticRoute::DeckPlace { deck, include, .. } => netlist_document::deck_place_refusal(
            &state.model,
            &state.code.netlist,
            *deck,
            include.as_deref(),
            messages,
        ),
        DiagnosticRoute::CodeDocument {
            bundle,
            logical_path,
            ..
        } => code_document_owner(state, *bundle, Some(logical_path))
            .err()
            .map(|reason| messages.format(reason, &[("file", logical_path)])),
        DiagnosticRoute::Repair(remediation) => remediation_refusal(state, remediation),
        DiagnosticRoute::MarkNoConnect {
            cell_view,
            component_id,
            ..
        } => mark_no_connect_refusal(state, cell_view, *component_id),
        DiagnosticRoute::ConnectToSupply { cell_view, name } => {
            supply_label_refusal(state, cell_view, name)
        }
        DiagnosticRoute::Stimulus { stimulus, .. } => state
            .model
            .workspace
            .content
            .stimulus_library
            .get(*stimulus)
            .is_none()
            .then(|| "The stimulus this finding is about is no longer in the project.".to_owned()),
        DiagnosticRoute::Anchor(_)
        | DiagnosticRoute::RunLogLine { .. }
        | DiagnosticRoute::SheetOverflow { .. }
        | DiagnosticRoute::PartsNeedingModel { .. }
        | DiagnosticRoute::UpdateSymbolPins { .. } => None,
        DiagnosticRoute::AddModelFile => {
            state.model.safe_mode.project_read_only().then(|| {
                "Model files cannot be added while the project is open read-only.".to_owned()
            })
        }
    }
}

/// Why the quick fix the netlist finding `finding` offered cannot be
/// applied now, or `None` when it can.
pub(crate) fn quick_fix_refusal(state: &AppState, finding: uuid::Uuid) -> Option<String> {
    rspice_app_code::workbench::documents::netlist_document::language::quick_fix_refusal(
        &state.model,
        &state.code.netlist,
        finding,
        state.workbench.messages(),
    )
}

/// Resolve the document before switching workspaces. A retained compile
/// log can outlive one header while its source bundle still exists.
/// A module-level finding identifies only a bundle, not a file.
fn code_document_owner<'a>(
    state: &'a AppState,
    bundle: rspice_app_state::state::ProjectSourceId,
    logical_path: Option<&str>,
) -> Result<&'a CellViewRef, MessageId> {
    use rspice_app_state::state::ProjectSourceOwner;

    let source = state
        .model
        .workspace
        .content
        .project_sources
        .get_bundle(bundle)
        .ok_or(MessageId::ProblemRouteSourceGone)?;
    let ProjectSourceOwner::CellView { reference } = source.owner() else {
        return Err(MessageId::ProblemRouteNoEditor);
    };
    if logical_path.is_some_and(|path| !source.contains_file(path)) {
        return Err(MessageId::ProblemRouteSourceReplaced);
    }
    Ok(reference)
}

/// Why the destination a dispatch finding named for itself cannot be
/// reached now: the analysis, library, note, object or specification it
/// names has gone, the deck it names was never generated, or the choice it
/// would drop cannot be dropped.
fn remediation_refusal(state: &AppState, remediation: &PreflightRemediation) -> Option<String> {
    let model = &state.model;
    let messages = state.workbench.messages();
    match remediation {
        PreflightRemediation::SimulationPlan {
            analysis: Some(analysis),
        }
        | PreflightRemediation::AnalysisField { analysis, .. } => (!model
            .sim_setup
            .stable_analysis_plan()
            .is_ok_and(|plan| plan.instance(*analysis).is_some()))
        .then(|| messages.text(MessageId::ProblemRouteAnalysisGone)),
        PreflightRemediation::DropTestStimulus { source } => {
            model.clear_test_choice_refusal(source)
        }
        PreflightRemediation::VerilogAModule { bundle, module } => {
            code_document_owner(state, *bundle, None)
                .err()
                .map(|reason| messages.format(reason, &[("file", module)]))
        }
        PreflightRemediation::PlanModels {
            library: Some(library),
        } => (!model
            .model_library_manager
            .catalog()
            .contains_library(library))
        .then(|| format!("Model library \u{201c}{library}\u{201d} is no longer in this project.")),
        PreflightRemediation::NetlistSource { .. } => model
            .netlist_artifacts
            .generated_document
            .is_none()
            .then(|| messages.text(MessageId::ProblemRouteNoGeneratedNetlist)),
        PreflightRemediation::Drawing {
            cell_view,
            object: DrawnObject::Note { id, .. },
        } => {
            let held = model
                .workspace
                .schematic_of_root(
                    cell_view,
                    &model.workspace.content.active_view,
                    &model.schematic,
                )
                .is_some_and(|drawing| {
                    drawing
                        .design
                        .document()
                        .design_notes
                        .iter()
                        .any(|note| note.id == *id)
                });
            (!held).then(|| {
                messages.format(
                    MessageId::ProblemRouteNoDirectiveNote,
                    &[("view", &cell_view.display_path())],
                )
            })
        }
        PreflightRemediation::Drawing { cell_view, object } => {
            let location = drawn_location(object)?;
            rspice_app_state::workbench::app_state::design_checks::model_location_anchor(
                model, cell_view, &location,
            )
            .is_none()
            .then(|| {
                messages.format(
                    MessageId::ProblemRouteNoLongerDrawn,
                    &[
                        ("view", &cell_view.display_path()),
                        ("object", object.name()),
                    ],
                )
            })
        }
        PreflightRemediation::Specification {
            measurement: Some(measurement),
        } => model
            .simulation
            .verification_sheet()
            .is_some_and(|sheet| {
                !sheet
                    .rows
                    .iter()
                    .any(|row| row.measurement.eq_ignore_ascii_case(measurement))
            })
            .then(|| {
                messages.format(
                    MessageId::ProblemRouteNoSpecification,
                    &[("measurement", measurement)],
                )
            }),
        _ => None,
    }
}

/// Why pin no-connect cannot be marked on the part `component_id` of
/// `cell_view`: the part is no longer in its drawing, or the drawing cannot
/// be changed here.
fn mark_no_connect_refusal(
    state: &AppState,
    cell_view: &CellViewRef,
    component_id: u64,
) -> Option<String> {
    let gone = "That part is no longer in the drawing.";
    drawing_edit_refusal(state, cell_view, gone, |drawing| {
        (drawing.components.iter()).any(|component| component.id == component_id)
    })
}

/// Why the labels named `name` in `cell_view` cannot be connected to the
/// supply of that name: one of the two is no longer in the drawing, or the
/// drawing cannot be changed here.
fn supply_label_refusal(state: &AppState, cell_view: &CellViewRef, name: &str) -> Option<String> {
    let gone = format!("The {name} label or the {name} supply is no longer in the drawing.");
    drawing_edit_refusal(state, cell_view, &gone, |drawing| {
        !labels_named_like_supply(drawing, name).is_empty()
    })
}

/// Why what a finding names in `cell_view` cannot be edited: `gone` where it
/// is not `drawn` any more, or that the drawing is read-only.
fn drawing_edit_refusal(
    state: &AppState,
    cell_view: &CellViewRef,
    gone: &str,
    drawn: impl Fn(&SchematicDocument) -> bool,
) -> Option<String> {
    let model = &state.model;
    let drawing = model.workspace.schematic_of_root(
        cell_view,
        &model.workspace.content.active_view,
        &model.schematic,
    );
    if !drawing.is_some_and(|drawing| drawn(drawing.design.document())) {
        return Some(gone.to_owned());
    }
    model.live_session_refusal(cell_view).or_else(|| {
        model
            .drawing_read_only(cell_view)
            .then(|| format!("{} is read-only.", cell_view.display_path()))
    })
}

#[cfg(test)]
pub(crate) mod tests;
