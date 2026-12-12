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

use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::framework::command_registry::{CommandAvailability, CommandSpec};
use crate::workbench::framework::dialogs::DialogKey;
use crate::workbench::framework::feature::{
    CommandSet, Cx, Feature, FeatureDialog, FeatureInspector, FeatureNavigator, FeatureRegistry,
    FeatureSurface, NoHandles, Reads,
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

    fn register(registry: &mut FeatureRegistry<Self>) {
        registry.commands::<ModelsCommand>();
        registry.dialogs(DIALOGS);
        registry.surface(FeatureSurface {
            show: ModelsFeature::show_workspace,
        });
        registry.navigator(FeatureNavigator {
            show: show_navigator,
        });
        registry.inspector(FeatureInspector {
            show: show_inspector,
            // The section only reports: it holds nothing typed to commit.
            commit_pending_edit: |_, _| {},
        });
    }
}

/// The dialogs the feature draws, each under the key the shell lists it by.
/// The dialog order takes the model operations that finished since the last
/// frame at the model files' step, whatever workspace is in front, and asks
/// the question a model-file read waits on there too. Locate… takes its read
/// at its own step, whatever workspace it was pressed in, and asks there
/// about the other files the same move found.
const DIALOGS: &[FeatureDialog<ModelsFeature>] = &[
    FeatureDialog {
        key: DialogKey("models.model_files"),
        is_open: |models| models.model_files.is_open(),
        render: |cx, ctx| {
            ModelsFeature::pump_model_catalog_operations(cx, ctx);
            ModelsFeature::show_model_file_sheet(cx, ctx);
        },
    },
    FeatureDialog {
        key: DialogKey("models.locate"),
        is_open: |models| models.locate.is_open(),
        render: ModelsFeature::show_locate,
    },
    FeatureDialog {
        key: DialogKey("models.models_view"),
        is_open: |models| models.models_view.dialog.is_some(),
        render: ModelsFeature::show_model_read_question,
    },
];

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

/// What the inspector says about the model library a reader has selected.
fn show_inspector(cx: &mut Cx<'_, ModelsFeature>, ui: &mut egui::Ui) {
    crate::workbench::docks::inspector::models::show(
        ui,
        cx.state.selected_model.as_deref(),
        cx.model,
    );
}

/// What the model commands' rules read: the feature's state, the model and
/// the platform state.
struct CommandReads<'a> {
    state: &'a ModelsState,
    model: &'a Model,
    platform: &'a PlatformState,
}

/// Whether `command` can run, and why not, once the shell's guards (a
/// project operation in flight, no project open) have passed.
fn rule_availability(command: ModelsCommand, reads: &CommandReads<'_>) -> CommandAvailability {
    let read_only = reads.model.safe_mode.project_read_only();
    let workspace = &reads.state.workspace;
    let refusal = match command {
        ModelsCommand::Workspace => None,
        ModelsCommand::ModelNew | ModelsCommand::AddModelFile => {
            read_only.then_some("the project is open read-only")
        }
        ModelsCommand::ModelCreateProjectCopy => match workspace.part_in_hand_owned() {
            _ if read_only => Some("the project is open read-only"),
            None => Some("no part is chosen in the Models workspace"),
            Some(true) => Some("the project already owns the chosen part"),
            Some(false) => None,
        },
        ModelsCommand::ModelEditor => workspace
            .part_in_hand_owned()
            .is_none()
            .then_some("no part is chosen in the Models workspace"),
        ModelsCommand::ModelSaveRevision => match workspace.editing.as_ref() {
            _ if read_only => Some("the project is open read-only"),
            _ if !reads.platform.project_lifecycle.is_open() => Some("no project is open"),
            None => Some("no model is being edited"),
            Some(edit) if !edit.unsaved() => Some("the model being edited has no changes to save"),
            Some(_) => None,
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

    /// Opening the workspace runs whenever the shell lets it through, and
    /// adding or starting a model whenever the project can change. Editing
    /// needs a part in hand, a copy one the project does not own, and Save
    /// a model being edited with changes.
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
            Self::Workspace => cx.wb.activate(Workspace::Models),
            Self::AddModelFile => ModelsFeature::add_model_files(cx),
            // The Models workspace draws its own dialogs.
            Self::ModelNew => {
                cx.wb.activate(Workspace::Models);
                workspace::ask_new(&mut cx.state.workspace);
            }
            // Disabled, with the reason, while there is nothing to open.
            Self::ModelCreateProjectCopy => {
                cx.wb.activate(Workspace::Models);
                workspace::edit_part_in_hand(&mut cx.state.workspace, true);
            }
            Self::ModelEditor => {
                cx.wb.activate(Workspace::Models);
                workspace::edit_part_in_hand(&mut cx.state.workspace, false);
            }
            Self::ModelSaveRevision => {
                let said = workspace::save_edit(&mut cx.state.workspace, cx.model, cx.platform)
                    .unwrap_or_else(|refusal| format!("The model was not saved. {refusal}"));
                cx.wb.prompt(said);
            }
        }
    }
}

/// What the models feature's tests build from.
#[cfg(any(test, feature = "test-support"))]
pub mod tests;
