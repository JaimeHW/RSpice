//! The models feature: the Models workspace, the model editor, and the
//! dialogs that add, locate and remove a model file.
//!
//! What the workspace keeps between frames is declared here, beneath the
//! session aggregate that holds the models slot and the wire that persists
//! it, so both name it without reaching up into the surfaces.

pub mod commands;
pub(crate) mod locate;
pub mod model_files;
pub mod pdk_workflow;
pub mod workspace_state;

use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::command_catalog::CommandKey;
use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::framework::command_registry::{CommandAvailability, CommandSpec, ids};
use crate::workbench::framework::dialogs::DialogKey;
use crate::workbench::framework::feature::{
    CommandSet, Cx, Feature, FeatureDialog, FeatureNavigator, FeatureRegistry, FeatureSurface,
    NoHandles, Reads, RoutedCommand,
};
use crate::workbench::slots::ModelsState;
use crate::workbench::state::{WorkbenchSession, Workspace};
use crate::workbench::surfaces::workspace;
use commands::ModelsCommand;

/// The models feature.
pub struct ModelsFeature;

impl Feature for ModelsFeature {
    type State = ModelsState;
    type Session = WorkbenchSession;
    type Handles = NoHandles;
    /// The right-click menus of the workspace's parts and model files offer
    /// these, each greyed while the dispatcher would not run it.
    const MENU_AVAILABILITY: &'static [CommandKey] = &[
        ModelsCommand::AddModelFile.key(),
        ModelsCommand::AddModelFolder.key(),
        ModelsCommand::FindPart.key(),
        ModelsCommand::PlacePart.key(),
        ModelsCommand::ReplaceModel.key(),
        ModelsCommand::UpdatePart.key(),
        ModelsCommand::ModelNew.key(),
        ModelsCommand::ModelEditor.key(),
        ModelsCommand::ModelCreateProjectCopy.key(),
        ModelsCommand::ModelSaveRevision.key(),
        ModelsCommand::LocateModelFile.key(),
        ModelsCommand::ReloadModelFile.key(),
        ModelsCommand::CopyModelFileIntoProject.key(),
        ModelsCommand::RemoveModelFile.key(),
    ];

    fn register(registry: &mut FeatureRegistry<Self>) {
        registry.commands::<ModelsCommand>();
        registry.routed(ROUTED);
        registry.dialogs(DIALOGS);
        registry.surface(FeatureSurface {
            show: ModelsFeature::show_workspace,
        });
        registry.navigator(FeatureNavigator {
            show: show_navigator,
        });
    }
}

/// The dialogs the feature draws, each under the key the shell lists it by.
/// The dialog order takes the model files read again since the last frame at
/// the model files' step, whatever workspace is in front, and asks there
/// which of a folder's files to add. Locate… takes its read at its own step,
/// whatever workspace it was pressed in, and asks there about the other files
/// the same move found.
const DIALOGS: &[FeatureDialog<ModelsFeature>] = &[
    FeatureDialog {
        key: DialogKey("models.model_files"),
        is_open: |models| models.model_files.is_open(),
        render: |cx, ctx| {
            carry_out_asked(cx, ctx);
            ModelsFeature::take_reloaded_model_files(cx);
            ModelsFeature::show_model_file_sheet(cx, ctx);
            ModelsFeature::show_folder_choice(cx, ctx);
        },
    },
    FeatureDialog {
        key: DialogKey("models.locate"),
        is_open: |models| models.locate.is_open(),
        render: ModelsFeature::show_locate,
    },
];

/// The workbench commands the feature takes a part in. Edit > Find… in the
/// Models workspace is Find part…; while a model is being edited, Undo and
/// Redo step its own history, whichever tab of the editor is open and
/// wherever on the page the keyboard is.
const ROUTED: &[RoutedCommand<ModelsFeature>] = &[
    RoutedCommand {
        key: ids::FIND_IN_DESIGN,
        takes: |reads| reads.wb.workspace == Workspace::Models,
        enabled: |_| true,
        execute: find_part,
    },
    RoutedCommand {
        key: ids::UNDO,
        takes: edits_a_model,
        enabled: |reads| {
            let edit = reads.state.workspace.edit_in_front();
            edit.is_some_and(|edit| !edit.undo.is_empty())
        },
        execute: |cx| cx.state.workspace.step_history(true),
    },
    RoutedCommand {
        key: ids::REDO,
        takes: edits_a_model,
        enabled: |reads| {
            let edit = reads.state.workspace.edit_in_front();
            edit.is_some_and(|edit| !edit.redo.is_empty())
        },
        execute: |cx| cx.state.workspace.step_history(false),
    },
];

/// Whether the editor of a model is the page in front of the reader.
fn edits_a_model(reads: &Reads<'_, ModelsFeature>) -> bool {
    reads.wb.workspace == Workspace::Models && reads.state.workspace.edit_in_front().is_some()
}

impl ModelsFeature {
    /// Show the part `model` of `library` in the Models workspace, saying on
    /// the status bar when the project no longer holds the library.
    pub fn reveal_model(cx: &mut Cx<'_, ModelsFeature>, library: &str, model: String) {
        workspace_state::select_library_or_prompt(cx.model, cx.wb, library);
        if cx
            .model
            .model_library_manager
            .get_library(library)
            .is_some()
        {
            workspace::reveal(&mut cx.state.workspace, cx.model, library, &model);
        }
        cx.state.selected_model = Some(model);
        cx.wb.activate(Workspace::Models);
    }

    /// Show `model`, a name the design gives that no model file defines,
    /// under Used in this design, as a part's Show in Models asks.
    pub fn reveal_undefined_model(cx: &mut Cx<'_, ModelsFeature>, model: String) {
        workspace::reveal_undefined(&mut cx.state.workspace, cx.model, &model);
        cx.state.clear_selected_model();
        cx.wb.activate(Workspace::Models);
    }

    /// Edit the model `model` of the model file `library`, as a part's Edit
    /// model… asks: the editor's Back returns to the design.
    pub fn edit_model(cx: &mut Cx<'_, ModelsFeature>, library: &str, model: String) {
        if workspace::edit_from_design(&mut cx.state.workspace, cx.model, library, &model) {
            cx.state.selected_model = Some(model);
            cx.wb.activate(Workspace::Models);
        } else {
            cx.wb
                .prompt(format!("No model file of the project holds {model} now."));
        }
    }

    /// Leave no model selected, as a history step that took away the
    /// selected model's library asks.
    pub fn clear_selected_model(cx: &mut Cx<'_, ModelsFeature>) {
        cx.state.clear_selected_model();
    }
}

/// The Models workspace's navigator: every part, the parts the design uses,
/// and the model files a run reads, first to last.
fn show_navigator(cx: &mut Cx<'_, ModelsFeature>, ui: &mut egui::Ui) {
    crate::workbench::surfaces::workspace::show_navigator(ui, cx);
}

/// Show the parts, with the keyboard in their filter and what it holds
/// selected. A model written from nothing and not saved asks first.
fn find_part(cx: &mut Cx<'_, ModelsFeature>) {
    cx.wb.activate(Workspace::Models);
    cx.state.workspace.show_parts();
    cx.state.find_part = true;
}

/// Carry out what a command asked for that needs the window: a command runs
/// before the frame it changes is drawn.
fn carry_out_asked(cx: &mut Cx<'_, ModelsFeature>, ctx: &egui::Context) {
    if std::mem::take(&mut cx.state.focus_schematic) {
        rspice_schematic_editor::view::canvas::request_focus(ctx);
    }
    if let Some(library) = cx.state.reload.take() {
        ModelsFeature::reload_model_file(cx, ctx, library);
    }
}

/// What the model commands' rules read: the feature's state, the model and
/// the platform state.
struct CommandReads<'a> {
    state: &'a ModelsState,
    model: &'a Model,
    platform: &'a PlatformState,
}

/// Nothing in the workspace is chosen for a command that acts on a part.
const NO_PART: &str = "no part is chosen in the Models workspace";

/// The part in hand is a library folder's, which the project has no copy of.
const NOT_IN_PROJECT: &str = "the file that holds the chosen part is not in the project yet";

/// A refusal said as a sentence, as a command's reason: menus and the
/// palette say it after words of their own.
fn refused(sentence: &str) -> CommandAvailability {
    let reason = sentence.trim_end_matches('.');
    for word in ["The ", "A ", "No ", "Open "] {
        if let Some(rest) = reason.strip_prefix(word) {
            return CommandAvailability::refused(format!("{}{rest}", word.to_lowercase()));
        }
    }
    CommandAvailability::refused(reason)
}

/// Whether the command can act on the model file the workspace shows, which
/// `refusal` answers for its library.
fn file_availability(
    reads: &CommandReads<'_>,
    refusal: impl FnOnce(&str) -> Option<String>,
) -> CommandAvailability {
    let Some(library) = reads.state.workspace.file_shown() else {
        return CommandAvailability::Disabled("no model file is chosen in the Models workspace");
    };
    if reads.state.reading_model_files() {
        return CommandAvailability::Disabled("a model file is being read");
    }
    refusal(library).map_or(CommandAvailability::Available, |refusal| refused(&refusal))
}

/// Whether `command` can run, and why not, once the shell's guards (a
/// project operation in flight, no project open) have passed.
fn rule_availability(command: ModelsCommand, reads: &CommandReads<'_>) -> CommandAvailability {
    let read_only = reads.model.safe_mode.project_read_only();
    let workspace = &reads.state.workspace;
    let in_folder = workspace
        .part_in_hand()
        .is_some_and(|part| part.in_folder.is_some());
    let no_text = workspace
        .part_in_hand()
        .and_then(|part| part.text_refusal())
        .map(|_| "the project keeps no text of the chosen part");
    let refusal = match command {
        ModelsCommand::FindPart => None,
        ModelsCommand::PlacePart => {
            return match workspace.part_in_hand_placement(reads.model) {
                None => CommandAvailability::Disabled(NO_PART),
                Some(Ok(_)) => CommandAvailability::Available,
                Some(Err(why)) => refused(&why),
            };
        }
        ModelsCommand::ReplaceModel => {
            let Some(part) = workspace.part_in_hand() else {
                return CommandAvailability::Disabled(NO_PART);
            };
            if part.used_by.is_empty() {
                return CommandAvailability::Disabled(
                    "nothing in this design uses the chosen part",
                );
            }
            return match workspace::replaceable(reads.model, &part.used_by) {
                None => CommandAvailability::Disabled(
                    "a placed subcircuit runs the model its symbol was made for",
                ),
                Some(Ok(())) => CommandAvailability::Available,
                Some(Err(why)) => refused(&why),
            };
        }
        ModelsCommand::UpdatePart => match workspace.part_in_hand() {
            _ if read_only => Some("the project is open read-only"),
            None => Some(NO_PART),
            Some(part) if part.older.is_empty() => {
                Some("no copy of the chosen part in this design has a newer model")
            }
            Some(_) => None,
        },
        ModelsCommand::LocateModelFile => {
            return file_availability(reads, |file| reads.model.model_file_locate_refusal(file));
        }
        ModelsCommand::ReloadModelFile => {
            return file_availability(reads, |file| reads.model.model_file_reload_refusal(file));
        }
        ModelsCommand::CopyModelFileIntoProject => {
            if in_folder {
                return (reads.model.folder_file_copy_refusal())
                    .map_or(CommandAvailability::Available, |refusal| refused(&refusal));
            }
            return file_availability(reads, |file| reads.model.model_file_copy_refusal(file));
        }
        ModelsCommand::RemoveModelFile => {
            return file_availability(reads, |_| {
                read_only.then(|| "The project is open read-only.".to_owned())
            });
        }
        ModelsCommand::ModelNew | ModelsCommand::AddModelFile | ModelsCommand::AddModelFolder => {
            read_only.then_some("the project is open read-only")
        }
        ModelsCommand::ModelCreateProjectCopy => match workspace.part_in_hand_owned() {
            _ if read_only => Some("the project is open read-only"),
            None => Some(NO_PART),
            Some(true) => Some("the project already owns the chosen part"),
            Some(false) if in_folder => Some(NOT_IN_PROJECT),
            Some(false) => no_text,
        },
        ModelsCommand::ModelEditor => match workspace.part_in_hand() {
            None => Some(NO_PART),
            Some(_) if in_folder => Some(NOT_IN_PROJECT),
            Some(part) if part.built_in_veriloga().is_some() => {
                Some("a Verilog-A model is edited as a copy in the project")
            }
            Some(_) => no_text,
        },
        ModelsCommand::ModelSaveRevision => match workspace.editing.as_ref() {
            _ if read_only => Some("the project is open read-only"),
            _ if !reads.platform.project_lifecycle.is_open() => Some("no project is open"),
            None => Some("no model is being edited"),
            Some(edit) if !edit.unsaved() => Some("the model being edited has no changes to save"),
            Some(edit) => {
                return edit
                    .save_refusal(reads.model)
                    .map_or(CommandAvailability::Available, |why| refused(&why));
            }
        },
    };
    refusal.map_or(
        CommandAvailability::Available,
        CommandAvailability::Disabled,
    )
}

impl CommandSet for ModelsCommand {
    type Feature = ModelsFeature;
    const REGISTERED: &'static [Self] = &Self::ALL;

    fn spec(self) -> CommandSpec {
        self.declared_spec()
    }

    /// A file the desktop picks or is given by a drop finds the files beside
    /// it on disk; a browser is handed them, so only there is a folder added.
    fn offered(self, _reads: &Reads<'_, ModelsFeature>) -> bool {
        self != Self::AddModelFolder || cfg!(target_arch = "wasm32")
    }

    /// Finding runs whenever the shell lets it through, and adding or
    /// starting a model whenever the project can change. Placing and editing
    /// need a part in hand, replacing its model one the design uses, updating
    /// it one the design has an older copy of, a copy one the project does not
    /// own, Save a model being edited with changes, and what is done to a
    /// model file the file the navigator shows.
    fn availability(self, reads: &Reads<'_, ModelsFeature>) -> CommandAvailability {
        rule_availability(
            self,
            &CommandReads {
                state: reads.state,
                model: reads.model,
                platform: reads.platform,
            },
        )
    }

    fn execute(self, cx: &mut Cx<'_, ModelsFeature>) {
        match self {
            Self::AddModelFile => ModelsFeature::add_model_files(cx),
            Self::AddModelFolder => {
                #[cfg(target_arch = "wasm32")]
                ModelsFeature::add_model_folder(cx);
            }
            Self::FindPart => find_part(cx),
            Self::PlacePart => {
                workspace::place_part_in_hand(cx);
            }
            Self::ReplaceModel => workspace::replace_model_in_hand(cx),
            Self::UpdatePart => {
                cx.wb.activate(Workspace::Models);
                cx.state.workspace.updating = cx
                    .state
                    .workspace
                    .part_in_hand()
                    .map(|part| part.key.clone());
            }
            Self::LocateModelFile => {
                if let Some(library) = cx.state.workspace.file_shown().map(str::to_owned) {
                    ModelsFeature::locate_model_file(cx, &library);
                }
            }
            Self::ReloadModelFile => {
                cx.state.reload = cx.state.workspace.file_shown().map(str::to_owned);
            }
            Self::CopyModelFileIntoProject => {
                if let Some(library) = cx.state.workspace.file_shown().map(str::to_owned) {
                    copy_model_file_into_project(cx, &library);
                } else {
                    let _ = workspace::copy_part_in_hand_into_project(cx);
                }
            }
            // The workspace asks first, saying what the design loses.
            Self::RemoveModelFile => {
                cx.wb.activate(Workspace::Models);
                cx.state.workspace.removing = cx.state.workspace.file_shown().map(str::to_owned);
            }
            // The Models workspace draws its own dialogs.
            Self::ModelNew => {
                cx.wb.activate(Workspace::Models);
                workspace::ask_new(&mut cx.state.workspace);
            }
            // Disabled, with the reason, while there is nothing to open.
            Self::ModelCreateProjectCopy => {
                cx.wb.activate(Workspace::Models);
                workspace::edit_part_in_hand(cx, true);
            }
            Self::ModelEditor => {
                cx.wb.activate(Workspace::Models);
                workspace::edit_part_in_hand(cx, false);
            }
            Self::ModelSaveRevision => {
                match workspace::save_edit(&mut cx.state.workspace, cx.model, cx.platform) {
                    Ok(said) => cx.wb.prompt(said),
                    // A refusal stays in the corner, with why, until it is
                    // dismissed, as any failure of something asked for does.
                    Err(refusal) => {
                        cx.model.report_failure("Model not saved", refusal);
                    }
                }
            }
        }
    }
}

/// Copy the linked model file `library` into the project, saying on the
/// status bar and in the log that a run reads the copy now.
fn copy_model_file_into_project(cx: &mut Cx<'_, ModelsFeature>, library: &str) {
    match cx.model.copy_model_file_into_project(library) {
        Ok(message) => {
            cx.wb.prompt(message.clone());
            cx.model
                .record(LogSeverity::Info, LogSource::Studio, message);
        }
        Err(error) => cx.model.report_failure("Model file not copied", error),
    }
}

/// What the models feature's tests build from.
#[cfg(any(test, feature = "test-support"))]
pub mod tests;
