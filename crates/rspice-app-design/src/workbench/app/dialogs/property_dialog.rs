//! Property dialog host.
//!
//! The floating schema-driven component editor backed by the
//! `PropertyEditorSchema`. Inline inspection lives in the workbench inspector
//! (`crate::workbench::docks::inspector`).

use crate::properties::{
    ComponentPropertyContext, PropertyEditorSchema, TabbedPropertyDialogState,
    render_tabbed_property_dialog,
};
use crate::state::Component;
use crate::workbench::app::actions::property_edit::{
    FieldReader, authoritative_component_property_sheet, component_property_sheet,
};
use crate::workbench::app::actions::workspace::sync_active_schematic;
use crate::workbench::app::dialogs::design_request::DesignRequest;
use crate::workbench::app::dialogs::selection::shared_properties::copied_into_project;
use crate::workbench::app::dialogs::stimulus_link::{
    StimulusLinkDialogState, StimulusLinkMode, open_stimulus_link, show_stimulus_definition,
};
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;
use rspice_app_workbench::workbench::app::parts_table::keep_library_folders_read;
use rspice_design::properties::component::property_value_to_string;
use rspice_design::properties::field_edit::{FieldEdit, NumberInput, part_with_fields};
use rspice_schematic_editor::component_properties::{
    ComponentEditorContext, ComponentPropertyDialogResult, SourceFollows, StimulusEditorContext,
};

/// What the schematic component editor draws over and changes: its draft,
/// the property sheets, the stimulus link it hands an instance to, the
/// definition it shows in the Stimulus Library, the model and the session.
pub struct PropertyDialog<'a> {
    pub dialog: &'a mut TabbedPropertyDialogState,
    pub registry: &'a mut PropertyEditorSchema,
    pub stimulus_link: &'a mut StimulusLinkDialogState,
    pub selected_stimulus_definition: &'a mut Option<String>,
    pub model: &'a mut Model,
    pub workbench: &'a mut WorkbenchSession,
}

impl PropertyDialog<'_> {
    /// Render the floating schematic component editor. A source made a local
    /// copy asks the shell to reopen the editor on the values it now holds.
    pub fn render_property_dialog(&mut self, ctx: &egui::Context) -> ComponentPropertyDialogResult {
        if self.dialog.open {
            self.dialog.session_error = component_property_session_error(self.dialog, self.model);
            refresh_source_contract_advisories(self.dialog, self.registry, self.model);
            refresh_nport_notes(self.dialog, self.model);
            follow_the_device(
                self.dialog,
                self.registry,
                self.model,
                self.workbench.number_locale,
            );
        }
        let quantity_policy = self.model.preferences.quantity_presentation_policy();
        let number_locale = self.workbench.number_locale;
        let significant_digits = usize::from(
            self.model
                .preferences
                .result_presentation_policy()
                .displayed_significant_digits()
                .get(),
        );
        self.dialog.draft.standard_series = self.model.workspace.content.standard_value_series;
        let editor_context = component_editor_context(self.dialog, self.registry, self.model);
        if self.dialog.choose_model.open {
            let placed = (self.dialog.component_baseline.as_ref())
                .and_then(|component| component.library_cell.as_ref())
                .and_then(|binding| binding.builtin_functional.as_ref());
            self.dialog.choose_model.of_functional_part(
                placed.and_then(|contract| crate::state::functional_part(&contract.stable_id)),
            );
            keep_library_folders_read(ctx, self.model, "workbench.choose_model");
        }
        let parts_index = self.model.parts_index();
        let result = render_tabbed_property_dialog(
            ctx,
            self.dialog,
            &editor_context,
            &self.model.workspace.content.stimulus_library,
            self.registry,
            &parts_index,
            &self.model.model_library_manager,
            quantity_policy,
            number_locale,
            significant_digits,
            // Opened on a read-only view, the editor shows the part's values
            // read-only. A draft made before the view became read-only stays
            // as it was typed, with the reason it cannot be applied.
            self.model.schematic_edit_read_only() && !self.dialog.draft.has_modifications(),
        );

        if std::mem::take(&mut self.dialog.add_model_file) {
            self.workbench
                .outbox
                .push(crate::workbench::framework::feature::Execute(
                    crate::workbench::framework::command_registry::ids::ADD_MODEL_FILE,
                ));
        }

        if let Some(key) = self.dialog.copy_in.take() {
            match copied_into_project(self.model, &key) {
                Ok((library, model, receipt)) => {
                    self.dialog.take_model(library, model);
                    self.workbench.prompt(receipt);
                }
                Err(refusal) => self.dialog.choose_model.refuse(refusal),
            }
        }

        // Handle dialog result - apply changes back to component
        if matches!(
            result,
            ComponentPropertyDialogResult::Applied | ComponentPropertyDialogResult::AppliedAndClose
        ) && let Some(comp_id) = self.dialog.component_id
        {
            let close_after_commit = result == ComponentPropertyDialogResult::AppliedAndClose;
            if let Some(error) = component_property_session_error(self.dialog, self.model) {
                self.dialog.open = true;
                self.dialog.session_error = Some(error);
                return ComponentPropertyDialogResult::None;
            }
            let edits = self.dialog.draft.take_prepared_commit();
            let Some(component) = self
                .model
                .schematic
                .document()
                .components
                .iter()
                .find(|c| c.id == comp_id)
            else {
                self.dialog.open = true;
                self.dialog.session_error = Some(
                    "The selected component no longer exists. Close and reopen Object properties."
                        .to_owned(),
                );
                return ComponentPropertyDialogResult::None;
            };
            // A follower is edited as it drives, so what is typed lands on the
            // values the form showed.
            let driven = self
                .model
                .workspace
                .content
                .stimulus_library
                .driven(component);
            let reader = FieldReader {
                registry: self.registry,
                locale: number_locale,
            };
            let edited_from = self.dialog.draft.edited_from(&driven);
            let mut candidate = match reader.edited(self.model, &edited_from, &edits) {
                Ok(candidate) => candidate,
                Err(refusal) => {
                    self.dialog.open = true;
                    let draft = &mut self.dialog.draft;
                    match reader.refused_field(self.model, &edited_from, &edits) {
                        Some((field, reason)) => draft.refuse_field(&field, reason),
                        None => {
                            draft.commit_error =
                                Some(format!("The component was not changed: {refusal}"));
                        }
                    }
                    return ComponentPropertyDialogResult::None;
                }
            };
            if let Err(error) = validate_component_identity(self.model, comp_id, &candidate) {
                self.dialog.open = true;
                self.dialog.draft.refuse_name(error);
                return ComponentPropertyDialogResult::None;
            }
            if candidate.kind == crate::state::ComponentType::Port
                && let Err(error) = self
                    .model
                    .schematic
                    .validate_edited_port_contract(comp_id, &candidate)
            {
                self.dialog.open = true;
                self.dialog.draft.commit_error =
                    Some(format!("The interface contract was not changed: {error}."));
                return ComponentPropertyDialogResult::None;
            }
            let expected = component.clone();
            // An edit that leaves a follower's drive as its stimulus has it
            // keeps it following; one that changes the drive or the Function
            // makes it a local copy holding the edit, in this same step.
            let stopped_following = self
                .model
                .workspace
                .content
                .stimulus_library
                .settle_edit(&mut candidate);
            let reference = candidate.spice_instance_name();
            if let Err(error) =
                self.model
                    .edit_component_transaction(&expected, candidate, "edit properties")
            {
                self.dialog.open = true;
                self.dialog.draft.commit_error =
                    Some(format!("The component was not changed: {error}"));
                return ComponentPropertyDialogResult::None;
            }
            if let Some(stimulus) = stopped_following {
                self.workbench.prompt(format!(
                    "{reference} no longer follows {stimulus}: it holds its own values now."
                ));
            }
            // The project takes the change now, not on the next frame: the
            // editor stays open on the source read below, which has to hold.
            sync_active_schematic(self.model, self.workbench);

            // The mockup primary closes after the exact transaction completes.
            if close_after_commit {
                self.dialog.close();
            } else if self.dialog.open {
                let component = self
                    .model
                    .schematic
                    .document()
                    .components
                    .iter()
                    .find(|component| component.id == comp_id)
                    .expect("committed component retains its identity");
                let component = self
                    .model
                    .workspace
                    .content
                    .stimulus_library
                    .driven(component);
                let values = crate::properties::property_bridge::collect_properties_from_component(
                    &component,
                    self.registry,
                );
                self.dialog.component_baseline = Some(component.clone().into_owned());
                self.dialog.component_name = Some(component.name.clone());
                self.dialog.source = Some(crate::workbench::app::schematic_editor_request_source(
                    &*self.model,
                ));
                let applied = edits.into_iter().map(|edit| edit.field);
                self.dialog.draft.mark_fields_applied(applied);
                self.dialog.draft.rebase_applied_values(
                    values,
                    component_property_sheet(self.registry, self.model, &component)
                        .expect("validated schema"),
                    quantity_policy,
                    number_locale,
                );
            }
        }

        match result {
            ComponentPropertyDialogResult::UseStimulus
            | ComponentPropertyDialogResult::SaveAsStimulus => {
                // The link transaction is about the instance on the sheet, not
                // about this editor's draft, so the editor closes first: two modal
                // surfaces over one component would let a reader apply one edit
                // through each and see only the second.
                let mode = if result == ComponentPropertyDialogResult::UseStimulus {
                    StimulusLinkMode::Use
                } else {
                    StimulusLinkMode::Save
                };
                if let Some(component_id) = self.dialog.component_id {
                    self.dialog.close();
                    if let Err(refusal) =
                        open_stimulus_link(self.stimulus_link, self.model, component_id, mode)
                    {
                        self.workbench.prompt_warning(refusal);
                    }
                }
            }
            ComponentPropertyDialogResult::OpenInLibrary => {
                let followed = editor_context
                    .editor
                    .stimulus
                    .as_ref()
                    .and_then(|stimulus| match &stimulus.follows {
                        SourceFollows::Stimulus(name) => Some(name.clone()),
                        SourceFollows::Nothing | SourceFollows::Missing => None,
                    });
                self.dialog.close();
                if let Some(name) = followed {
                    show_stimulus_definition(
                        self.selected_stimulus_definition,
                        self.workbench,
                        &name,
                    );
                }
            }
            ComponentPropertyDialogResult::MakeLocalCopy => {
                if let Some(component_id) = self.dialog.component_id {
                    match self.model.make_local_copy(component_id) {
                        Ok(line) => {
                            self.workbench.prompt(line);
                            // Reopened rather than patched in place: the draft
                            // the reader was typing into describes a follower,
                            // and the source now holds its own values.
                            self.dialog.close();
                            // The shell reopens it straight after this step draws.
                            self.workbench
                                .outbox
                                .push(DesignRequest::ReopenPropertyEditor(component_id));
                        }
                        Err(refusal) => {
                            self.dialog.draft.commit_error = Some(refusal);
                        }
                    }
                }
            }
            _ => {}
        }

        if !self.dialog.open {
            self.registry.clear_cell_instance_sheet();
        }

        result
    }
}

fn validate_component_identity(
    model: &Model,
    component_id: u64,
    candidate: &Component,
) -> Result<(), String> {
    if !candidate.kind.spice_prefix().is_empty() {
        candidate
            .validate_reference_designator(candidate.name.trim())
            .map_err(|error| format!("The instance reference was not changed: {error}"))?;
        if model
            .schematic
            .document()
            .components
            .iter()
            .any(|component| {
                component.id != component_id
                    && component.name.eq_ignore_ascii_case(candidate.name.trim())
            })
        {
            return Err(format!(
                "The instance reference was not changed: '{}' is already used on this sheet.",
                candidate.name.trim()
            ));
        }
    }
    Ok(())
}

/// Show the values of the device the draft of a functional part names, once
/// it names another. The values the part had were set for what it was, so
/// what the draft holds of them goes, as it does when the edit is applied.
fn follow_the_device(
    dialog: &mut TabbedPropertyDialogState,
    registry: &mut PropertyEditorSchema,
    model: &Model,
    locale: rspice_vocabulary::quantity::UiNumberLocale,
) {
    let Some(baseline) = dialog.component_baseline.as_ref().filter(|component| {
        (component.library_cell.as_ref()).is_some_and(|binding| binding.is_builtin_functional())
    }) else {
        return;
    };
    const NAMES: [&str; 2] = ["model", "model_library"];
    let named = NAMES.map(|name| {
        (dialog.draft.get_value(name)).map_or_else(String::new, property_value_to_string)
    });
    let shown = dialog.device_shown.replace(named.clone());
    if shown.is_none() || shown.as_ref() == Some(&named) {
        return;
    }
    let edits = [0, 1].map(|index| FieldEdit::new(NAMES[index], named[index].as_str()));
    let reader = FieldReader { registry, locale };
    let Ok(device) = reader.edited(model, baseline, &edits) else {
        return;
    };
    let Ok(Some(sheet)) = authoritative_component_property_sheet(registry, model, &device) else {
        return;
    };
    let values =
        rspice_design::properties::component::collect_properties_with_sheet(&device, Some(&sheet));
    dialog.draft.show_model(
        values,
        &sheet,
        model.preferences.quantity_presentation_policy(),
        locale,
    );
    if let Err(error) = registry.install_cell_instance_sheet(sheet) {
        dialog.draft.commit_error = Some(error);
    }
}

/// Say under an S-parameter block's file what it holds, or mark it where it
/// cannot be used, and under the model's tolerance what the last run fitted.
/// The file is read when its name changes, never on a frame.
fn refresh_nport_notes(dialog: &mut TabbedPropertyDialogState, model: &Model) {
    use rspice_design::schematic::nport_catalog::setting;
    use rspice_schematic_editor::component_properties::FieldNote;
    let Some(component) = dialog.component_baseline.as_ref().filter(|component| {
        component
            .library_cell
            .as_ref()
            .is_some_and(|binding| binding.is_builtin_nport())
    }) else {
        return;
    };
    let stored = dialog
        .draft
        .get_value(setting::FILE)
        .map(|value| value.display_string().trim().to_owned())
        .unwrap_or_default();
    if dialog
        .touchstone_read
        .as_ref()
        .is_none_or(|read| *read != stored)
    {
        let note = (!stored.is_empty()).then(|| match model.touchstone_facts(&stored) {
            Ok(facts) => FieldNote {
                text: facts.line,
                marks: false,
            },
            Err(text) => FieldNote { text, marks: true },
        });
        match note {
            Some(note) => {
                dialog
                    .draft
                    .field_notes
                    .insert(setting::FILE.to_owned(), note);
            }
            None => {
                dialog.draft.field_notes.remove(setting::FILE);
            }
        }
        dialog.touchstone_read = Some(stored);
    }
    if let Some((poles, difference, frequency)) = model.last_nport_fit(component) {
        dialog.draft.field_notes.insert(
            setting::FIT_TOLERANCE.to_owned(),
            FieldNote {
                text: rspice_core::notice::nport_fitted_message(poles, difference, frequency),
                marks: false,
            },
        );
    }
}

/// Recompute the open editor's advisories against the current draft.
///
/// This runs every frame the dialog is open rather than on commit, because an
/// advisory exists to be read while the field is being typed into — by the time
/// a commit is attempted the decision it describes has already been made.
///
/// The per-frame work is bounded by one component: the editor's own draft values
/// and that instance's parameter string, re-parsed against its property sheet.
/// It reaches no other component and no net, and it runs only while a modal
/// editor is open — which is why it is not keyed on a revision.
fn refresh_source_contract_advisories(
    dialog: &mut TabbedPropertyDialogState,
    registry: &PropertyEditorSchema,
    model: &Model,
) {
    let advisories = dialog
        .component_id
        .and_then(|component_id| {
            model
                .schematic
                .document()
                .components
                .iter()
                .find(|component| component.id == component_id)
        })
        .and_then(|component| {
            // Judged as the function the draft holds.
            let mut component = component.clone();
            component.kind = dialog.draft.component_type.unwrap_or(component.kind);
            let sheet = registry.get(component.kind)?;
            Some(
                crate::properties::property_bridge::component_source_contract(
                    &component,
                    &dialog.draft.values,
                    sheet,
                )
                .into_iter()
                .filter(|finding| finding.strength == crate::state::ContractStrength::Advisory)
                .collect::<Vec<_>>(),
            )
        })
        .unwrap_or_default();
    dialog.source_advisories = advisories;
}

fn component_editor_context(
    dialog: &TabbedPropertyDialogState,
    registry: &PropertyEditorSchema,
    model: &Model,
) -> ComponentPropertyContext {
    let Some(component_id) = dialog.component_id else {
        return ComponentPropertyContext::default();
    };
    let Some(component) = model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)
    else {
        return ComponentPropertyContext::default();
    };

    // The master an instance stands for, and nothing for a primitive: the
    // engine is not a library, and `R / Resistor` beside `R1` said the word
    // the subtitle under it already says.
    let master = component
        .library_cell
        .as_ref()
        .filter(|binding| !binding.is_builtin_nport());
    let library_cell = master
        .map(|binding| {
            format!(
                "{}/{}/{}",
                binding.library,
                binding.master_name(),
                binding.view
            )
        })
        .unwrap_or_default();

    let mut editor = ComponentEditorContext {
        // One word for what this part is: the device for a primitive, the
        // cell and the view it is opened through for an instance.
        subtitle: master
            .map(|binding| format!("{} ({})", binding.master_name(), binding.view))
            .unwrap_or_else(|| match component.library_cell {
                Some(_) => "S-parameter block".to_owned(),
                None => component.kind_name().into_owned(),
            }),
        library_cell,
        stimulus: None,
    };
    editor.stimulus = component_stimulus_context(model, component);
    ComponentPropertyContext {
        editor,
        model_is_subcircuit: draft_model_is_subcircuit(dialog, registry, model, component),
    }
}

/// Whether the model the draft holds for `component` is a process kit's
/// subcircuit, so the form follows a model as it is chosen.
fn draft_model_is_subcircuit(
    dialog: &TabbedPropertyDialogState,
    registry: &PropertyEditorSchema,
    model: &Model,
    component: &crate::state::Component,
) -> bool {
    let chosen = ["model", "model_library"]
        .into_iter()
        .filter_map(|name| {
            let value = dialog.draft.get_value(name)?;
            Some(FieldEdit::new(name, property_value_to_string(value)))
        })
        .collect::<Vec<_>>();
    let sheet = registry.get(component.kind);
    part_with_fields(component, sheet, &chosen, NumberInput::default())
        .is_ok_and(|candidate| model.is_kit_transistor(&candidate))
}

/// Where this instance stands with the project's stimulus library.
///
/// Read from the library on every frame, exactly as the model binding and the
/// terminals are: the library is project state, and an editor holding its own
/// copy of a lifecycle word is how a chip comes to disagree with the page that
/// computed it.
fn component_stimulus_context(
    model: &Model,
    component: &Component,
) -> Option<StimulusEditorContext> {
    if !crate::simulation::stimulus_realize::is_independent_source(component.kind) {
        return None;
    }
    let library = &model.workspace.content.stimulus_library;
    let follows = match library.drive_of(component) {
        crate::state::stimulus_library::follow::Drive::Local => SourceFollows::Nothing,
        crate::state::stimulus_library::follow::Drive::Follows(stimulus) => {
            SourceFollows::Stimulus(stimulus.name().to_owned())
        }
        crate::state::stimulus_library::follow::Drive::Missing(_) => SourceFollows::Missing,
    };
    // The dialog closes before a verb's refusal could show, so each verb is
    // greyed with it instead.
    Some(StimulusEditorContext {
        follows,
        library_is_empty: library.is_empty(),
        use_refusal: super::stimulus_link::stimulus_use_refusal(model, &[component.id]),
        save_refusal: super::stimulus_link::stimulus_save_refusal(model, component.id),
        local_copy_refusal: model.source_edit_refusal().map(str::to_owned),
    })
}

pub fn component_property_session_error(
    dialog: &TabbedPropertyDialogState,
    model: &Model,
) -> Option<String> {
    if model.schematic_edit_read_only() {
        return Some(model.refused_for_somebody_else().unwrap_or_else(|| {
            "The active schematic is read-only; no properties can be applied.".to_owned()
        }));
    }
    let Some(source) = dialog.source.as_ref() else {
        return Some(
            "The property editor document context is unavailable. Close and reopen Object properties."
                .to_owned(),
        );
    };
    if source.design_epoch != model.design_execution_epoch {
        return Some(
            "The design document changed while properties were open. Close and reopen the current object."
                .to_owned(),
        );
    }
    if source.document_epoch != model.active_schematic_epoch {
        return Some(
            "The active schematic buffer changed while properties were open. Close and reopen the current object."
                .to_owned(),
        );
    }
    if dialog.view_path != model.workspace.content.active_view.display_path() {
        return Some(
            "The active cell/view changed while properties were open. Close and reopen the current object."
                .to_owned(),
        );
    }
    let Some(baseline) = dialog.component_baseline.as_ref() else {
        return Some(
            "The selected component baseline is unavailable. Close and reopen Object properties."
                .to_owned(),
        );
    };
    let Some(current) = model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == baseline.id)
    else {
        return Some(
            "The selected component no longer exists. Close and reopen Object properties."
                .to_owned(),
        );
    };
    // The editor holds a follower as it drives, so a stimulus edited while it
    // is open changes what it shows as much as an edit of the source does.
    if *model.workspace.content.stimulus_library.driven(current) != *baseline {
        return Some("The selected component changed while properties were open. Close and reopen the current object.".to_owned());
    }
    if source != &crate::workbench::app::schematic_editor_request_source(model) {
        return Some(
            "The schematic source or editing scope changed while properties were open. Close and reopen the current object."
                .to_owned(),
        );
    }
    crate::state::params_string::validate_parameter_text(&current.params)
        .err()
        .map(|error| format!("Parameters text needs correction: {error} Close Object properties and correct it in the inspector."))
}
