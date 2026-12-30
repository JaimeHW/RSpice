//! The workspace's dialogs: removing a model file, starting a new model,
//! and saving the model being edited before another takes its place.
//! Adding model files is the Add model files sheet's.

use std::collections::BTreeMap;

use egui::{Context, RichText, Ui};

use crate::diagnostics::{LogSeverity, LogSource};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Dialog, DialogChoice, DialogHintTone, DialogSize};
use crate::workbench::design_system::{property_row_choice, property_row_input};
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;

use super::Switch;
use super::catalog::{Catalog, Kept, PartRow, SourceKey};

/// What the New model dialog keeps while it is up.
#[derive(Debug, Clone)]
pub struct NewModel {
    pub name: String,
    pub spice_type: String,
}

impl Default for NewModel {
    fn default() -> Self {
        Self {
            name: String::new(),
            spice_type: "D".to_owned(),
        }
    }
}

/// The device types a new model can be, by their card type.
const NEW_TYPES: [(&str, &str); 10] = [
    ("D", "Diode"),
    ("NPN", "NPN bipolar transistor"),
    ("PNP", "PNP bipolar transistor"),
    ("NMOS", "N-channel MOSFET"),
    ("PMOS", "P-channel MOSFET"),
    ("VDMOS", "Power MOSFET"),
    ("NJF", "N-channel JFET"),
    ("PJF", "P-channel JFET"),
    ("SW", "Voltage-controlled switch"),
    ("R", "Resistor"),
];

pub(super) fn show_dialogs(ctx: &Context, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    remove_file(ctx, cx, catalog);
    new_model(ctx, cx, catalog);
    copy_or_open(ctx, cx, catalog);
    save_first(ctx, cx, catalog);
}

/// The project already has a model of its own by the name of the part a copy
/// was asked of, and a run reads that one first: open it, or make another
/// copy, which needs a name of its own.
fn copy_or_open(ctx: &Context, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    let Some(copying) = cx.state.workspace.copying.clone() else {
        return;
    };
    let manager = &cx.model.model_library_manager;
    let found = catalog
        .part(&copying)
        .and_then(|part| Some((part, super::editor::own_part(catalog, manager, part)?)));
    let Some((part, own)) = found else {
        cx.state.workspace.copying = None;
        return;
    };
    let name = &own.name;
    let consequence = format!(
        "The project already has a model of its own named {name}, and a run reads that one. \
         Another copy needs another name in its text before you can save it."
    );
    let choice = Dialog::new(format!("Open the project's own {name}?"), "Open it")
        .description(consequence.clone())
        .size(DialogSize::Confirmation)
        .secondary("Make another copy")
        .secondary_leading()
        .ghost("Cancel")
        .show(ctx, |ui| words(ui, &consequence));
    let workspace = &mut cx.state.workspace;
    match choice {
        DialogChoice::None => return,
        DialogChoice::Primary => {
            super::editor::open_part(workspace, catalog, manager, own, false);
        }
        DialogChoice::Secondary => {
            super::editor::open_part(workspace, catalog, manager, part, true);
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => {}
    }
    workspace.copying = None;
}

/// One model is edited at a time: before another takes its place, or
/// before one written from nothing is left, the changes are saved or let
/// go, in the words every save prompt in the application uses.
fn save_first(ctx: &Context, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    let Some(switch) = cx.state.workspace.switching.clone() else {
        return;
    };
    // What was asked for waits for a save under way, and goes on once the
    // model is saved.
    if cx.state.workspace.is_saving() {
        return;
    }
    let Some(edit) = cx.state.workspace.editing.as_ref() else {
        cx.state.workspace.switching = None;
        return;
    };
    if !edit.unsaved() {
        let workspace = &mut cx.state.workspace;
        workspace.switching = None;
        super::editor::go_on(workspace, catalog, &cx.model.model_library_manager, switch);
        return;
    }
    let name = edit.name.clone();
    let next = match &switch {
        // A model often takes the place of the copy made of it.
        Switch::Part { key, .. } => catalog.part(key).map(|part| {
            if part.name.eq_ignore_ascii_case(&name) {
                format!("{} from {}", part.name, part.source_name)
            } else {
                part.name.clone()
            }
        }),
        Switch::New { name, .. } => Some(name.clone()),
        Switch::Parts => None,
    };
    let (title, consequence) = match next {
        Some(next) => (
            format!("Save changes to {name}?"),
            format!(
                "One model is edited at a time, and {next} takes its place. Your changes to \
                 {name} are lost if you don't save them."
            ),
        ),
        None => (
            format!("Save {name}?"),
            if edit.is_from_scratch() {
                format!(
                    "{name} has never been saved, so the parts list has no row for it. It is \
                     lost if you don't save it."
                )
            } else {
                format!(
                    "This copy of {name} is not in the project yet. Your changes to it are lost \
                     if you don't save it."
                )
            },
        ),
    };
    let choice = Dialog::new(title, "Save")
        .description(consequence.clone())
        .size(DialogSize::Confirmation)
        .secondary("Don't save")
        .secondary_leading()
        .ghost("Cancel")
        .show(ctx, |ui| words(ui, &consequence));
    match choice {
        DialogChoice::Primary => {
            match super::save::save_edit(&mut cx.state.workspace, cx.model, cx.platform) {
                Ok(super::EditSave::Reading) => {}
                Ok(super::EditSave::Saved(said)) => {
                    cx.wb.prompt(said);
                    let workspace = &mut cx.state.workspace;
                    workspace.switching = None;
                    if workspace
                        .editing
                        .as_ref()
                        .is_some_and(|edit| edit.unsaved())
                    {
                        return;
                    }
                    super::editor::go_on(
                        workspace,
                        catalog,
                        &cx.model.model_library_manager,
                        switch,
                    );
                }
                // The changes stay, and so does the model, until it can be
                // saved or its changes are let go.
                Err(refusal) => {
                    cx.model.report_failure("Model not saved", refusal);
                    cx.state.workspace.switching = None;
                }
            }
        }
        DialogChoice::Secondary => {
            let workspace = &mut cx.state.workspace;
            workspace.editing = None;
            workspace.switching = None;
            super::editor::go_on(workspace, catalog, &cx.model.model_library_manager, switch);
        }
        DialogChoice::None => {}
        DialogChoice::Ghost | DialogChoice::Cancelled => cx.state.workspace.switching = None,
    }
}

fn words(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    ui.label(
        RichText::new(text)
            .font(theme::sans(tokens::FS_2, FontWeight::Regular))
            .color(t.color.text_dim),
    );
}

fn remove_file(ctx: &Context, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    let Some(library) = cx.state.workspace.removing.clone() else {
        return;
    };
    let key = SourceKey::File(library.clone());
    let Some(source) = catalog.source(&key) else {
        cx.state.workspace.removing = None;
        return;
    };
    // Every part of the file the design uses, whether or not another file
    // before it in the lookup order defines the name too: a part that names
    // this file runs this copy.
    let used = catalog
        .parts
        .iter()
        .filter(|part| part.source == key && !part.used_by.is_empty())
        .collect::<Vec<_>>();
    let count = used.iter().map(|part| part.used_by.len()).sum::<usize>();
    let falls_back = |name: &str| {
        catalog
            .parts
            .iter()
            .find(|other| other.source != key && other.name.eq_ignore_ascii_case(name))
            .map(|other| other.source_name.clone())
    };
    let title = format!("Remove {}?", source.name);
    let consequence = match source.kept {
        Kept::Project => {
            "The model is deleted from the project with its datasheet points, and the project \
             has the only copy of it. Undo brings it back until the project is closed."
        }
        Kept::Copied => {
            "The project's copy of the file is deleted with the datasheet points of its parts. \
             The file it was copied from stays where it is. Undo brings the copy back until \
             the project is closed."
        }
        Kept::Linked | Kept::Library | Kept::Folder => {
            "The project stops reading the file. The file itself stays where it is."
        }
    };
    let choice = Dialog::new(title, "Remove")
        .description(consequence)
        .size(DialogSize::Confirmation)
        .destructive()
        .secondary("Cancel")
        .show(ctx, |ui| {
            words(ui, consequence);
            ui.add_space(6.0);
            if used.is_empty() {
                let leave = match source.parts {
                    0 => "It holds no parts.".to_owned(),
                    1 => "Its one part leaves the list.".to_owned(),
                    parts => format!("Its {parts} parts leave the list."),
                };
                words(
                    ui,
                    &format!("No part of this design uses a model from it. {leave}"),
                );
            } else {
                // The parts left without a model first, then those another
                // file's copy serves, by that file.
                let mut left: BTreeMap<Option<String>, Vec<&PartRow>> = BTreeMap::new();
                for part in used {
                    left.entry(falls_back(&part.name)).or_default().push(part);
                }
                words(
                    ui,
                    &format!(
                        "{} of this design use{} a model from it.",
                        if count == 1 {
                            "1 part".to_owned()
                        } else {
                            format!("{count} parts")
                        },
                        if count == 1 { "s" } else { "" }
                    ),
                );
                for (copy, parts) in left {
                    let one = parts.iter().map(|part| part.used_by.len()).sum::<usize>() == 1;
                    ui.add_space(6.0);
                    words(
                        ui,
                        &match (copy, one) {
                            (None, true) => "This one will have no model, and the design will \
                                             not run until it gets one:"
                                .to_owned(),
                            (None, false) => "These will have no model, and the design will not \
                                              run until they get one:"
                                .to_owned(),
                            (Some(file), true) => {
                                format!("This one will run the copy in {file} instead:")
                            }
                            (Some(file), false) => {
                                format!("These will run the copy in {file} instead:")
                            }
                        },
                    );
                    for part in parts {
                        let users = super::users::listed(&part.used_by);
                        words(ui, &format!("{}: {users}", part.name));
                    }
                }
            }
        });
    match choice {
        DialogChoice::Primary => {
            match cx.model.remove_model_file(&library) {
                Ok(message) => {
                    cx.wb.prompt(message.clone());
                    cx.model
                        .record(LogSeverity::Info, LogSource::Studio, message);
                }
                Err(error) => cx.model.report_failure("Model file not removed", error),
            }
            cx.state.workspace.removing = None;
            cx.state.workspace.scope = SourceKey::All;
            cx.state.workspace.selected = None;
        }
        DialogChoice::None => {}
        _ => cx.state.workspace.removing = None,
    }
}

fn new_model(ctx: &Context, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    let Some(creating) = cx.state.workspace.creating.as_mut() else {
        return;
    };
    let name = creating.name.trim().to_owned();
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c));
    let manager = &cx.model.model_library_manager;
    let own = super::save::own_model(manager, &name, false)
        .and_then(|library| catalog.part_named(&library.name, &name));
    let mut open_own = false;
    let mut dialog = Dialog::new("New model", "Create")
        .description(
            "It opens in the editor with every parameter at the engine's default. When you save \
             it, it goes into the project's own models, which a run reads first.",
        )
        .size(DialogSize::Confirmation)
        .primary_enabled(valid && own.is_none())
        .secondary("Cancel");
    if let Some(own) = own {
        dialog = dialog
            .hint(format!(
                "The project already has a model of its own named {}. Choose another name, or \
                 open that one.",
                own.name
            ))
            .hint_tone(DialogHintTone::Error)
            .leading("Open it", &mut open_own);
    }
    let choice = dialog.show(ctx, |ui| {
        let refused = own.is_some() || !valid && !name.is_empty();
        property_row_input(ui, "Name", &mut creating.name, refused);
        let shown = NEW_TYPES
            .iter()
            .find(|(kind, _)| *kind == creating.spice_type)
            .map_or("", |(_, label)| label);
        if let Some(kind) =
            property_row_choice(ui, "Type", "workbench.models.new.type", shown, true, || {
                NEW_TYPES
                    .iter()
                    .map(|(kind, label)| ((*kind).to_owned(), (*label).to_owned()))
                    .collect()
            })
        {
            creating.spice_type = kind;
        }
    });
    let spice_type = creating.spice_type.clone();
    let workspace = &mut cx.state.workspace;
    match (own, choice) {
        (Some(own), _) if open_own => {
            workspace.creating = None;
            super::editor::open_part(workspace, catalog, manager, own, false);
        }
        (_, DialogChoice::Primary) => {
            workspace.creating = None;
            super::editor::open_new_card(workspace, &name, &spice_type);
        }
        (_, DialogChoice::None) => {}
        _ => workspace.creating = None,
    }
}
