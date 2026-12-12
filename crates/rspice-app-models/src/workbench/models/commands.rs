//! The commands the models feature declares, as the registry lists them:
//! adding model files, finding and placing a part, starting, editing and
//! saving a model in the workspace's editor, and what is done to the model
//! file the Models workspace shows.
//!
//! What each command does is the feature's own; what it declares here is all
//! the shell's order, menus, palette and shortcut profile read of it. Opening
//! the workspace is the shell's, as it is for every workspace.

use egui::Key;

use crate::state::command_catalog::{
    CommandKey, CommandPlatform, ShortcutBinding, ShortcutChord, ShortcutContext, ShortcutKind,
};
use crate::workbench::framework::command_registry::{CommandFlags, CommandOwner, CommandSpec, ids};

/// One command of the models feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelsCommand {
    /// Read model files the engineer picks and add them to the project.
    AddModelFile,
    /// Read every file of a folder the engineer picks and add the model
    /// files ticked in it: a browser reaches no file beside a picked one.
    AddModelFolder,
    /// Show the parts and put the keyboard in their filter.
    FindPart,
    /// Go to the schematic with the part in hand on the pointer.
    PlacePart,
    /// Give every part of the design that uses the part in hand another
    /// model.
    ReplaceModel,
    /// See what the newer model of the part in hand changes, and take it.
    UpdatePart,
    /// Start a new model: its name and device type first, then its card in
    /// the workspace's editor.
    ModelNew,
    /// Edit the part in hand in the workspace's editor.
    ModelEditor,
    /// Edit a copy, in this project, of the part in hand.
    ModelCreateProjectCopy,
    /// Save the model being edited into the project's own models.
    ModelSaveRevision,
    /// Point the project at the chosen model file where it now is.
    LocateModelFile,
    /// Read the chosen model file from its disk again.
    ReloadModelFile,
    /// Keep the chosen model file in the project.
    CopyModelFileIntoProject,
    /// Take the chosen model file out of the project.
    RemoveModelFile,
}

const ALL_PLATFORMS: &[CommandPlatform] = &CommandPlatform::ALL;

/// One binding for every platform: no browser keeps any of these chords.
const fn everywhere(chord: ShortcutChord) -> ShortcutBinding {
    ShortcutBinding {
        chord,
        platforms: ALL_PLATFORMS,
        kind: ShortcutKind::Primary,
    }
}

const NONE: &[ShortcutBinding] = &[];
// Find is Ctrl+F in every workspace that finds anything.
const FIND_PART: &[ShortcutBinding] = &[everywhere(ShortcutChord::new(
    Key::F,
    true,
    false,
    false,
    "Ctrl+F",
))];
// Ctrl+E is KiCad's Edit with Symbol Editor and OrCAD's Edit Properties: the
// thing selected, opened to be edited.
const EDIT_MODEL: &[ShortcutBinding] = &[everywhere(ShortcutChord::new(
    Key::E,
    true,
    false,
    false,
    "Ctrl+E",
))];
// OrCAD places a part with P and Altium opens its Place menu with it. A bare
// letter in the parts table finds a name by its first letters, so here it
// takes Alt.
const PLACE_PART: &[ShortcutBinding] = &[everywhere(ShortcutChord::new(
    Key::P,
    false,
    true,
    false,
    "Alt+P",
))];
// Vivado's Add Sources and OrCAD's Add Library are both Alt+A.
const ADD_MODEL_FILE: &[ShortcutBinding] = &[everywhere(ShortcutChord::new(
    Key::A,
    false,
    true,
    false,
    "Alt+A",
))];

impl ModelsCommand {
    /// Every command of the feature.
    pub const ALL: [Self; 14] = [
        Self::AddModelFile,
        Self::AddModelFolder,
        Self::FindPart,
        Self::PlacePart,
        Self::ReplaceModel,
        Self::UpdatePart,
        Self::ModelNew,
        Self::ModelEditor,
        Self::ModelCreateProjectCopy,
        Self::ModelSaveRevision,
        Self::LocateModelFile,
        Self::ReloadModelFile,
        Self::CopyModelFileIntoProject,
        Self::RemoveModelFile,
    ];

    /// The key a shortcut profile names this command by.
    pub const fn key(self) -> CommandKey {
        match self {
            Self::AddModelFile => ids::ADD_MODEL_FILE,
            Self::AddModelFolder => ids::ADD_MODEL_FOLDER,
            Self::FindPart => CommandKey::new("find-part"),
            Self::PlacePart => CommandKey::new("place-model-part"),
            Self::ReplaceModel => CommandKey::new("replace-model"),
            Self::UpdatePart => CommandKey::new("update-part"),
            Self::ModelNew => CommandKey::new("model-new"),
            Self::ModelEditor => CommandKey::new("model-editor"),
            Self::ModelCreateProjectCopy => CommandKey::new("model-create-project-copy"),
            Self::ModelSaveRevision => CommandKey::new("model-save-revision"),
            Self::LocateModelFile => CommandKey::new("locate-model-file"),
            Self::ReloadModelFile => CommandKey::new("reload-model-file"),
            Self::CopyModelFileIntoProject => CommandKey::new("copy-model-file-into-project"),
            Self::RemoveModelFile => CommandKey::new("remove-model-file"),
        }
    }

    /// The command `key` names; `None` for a key the feature does not
    /// declare.
    pub fn from_key(key: CommandKey) -> Option<Self> {
        Self::ALL.into_iter().find(|command| command.key() == key)
    }

    /// What the command declares about itself. Every one is in the palette
    /// and needs an open project, and the commands that write the project or
    /// its model files wait for a project operation in flight. A command with
    /// a shortcut answers it on the Models workspace, where the part or the
    /// file it acts on is shown.
    pub const fn declared_spec(self) -> CommandSpec {
        let open = CommandFlags::PALETTE_VISIBLE.with(CommandFlags::REQUIRES_OPEN_PROJECT, true);
        let writes = open.with(CommandFlags::BLOCKED_BY_PROJECT_OPERATION, true);
        let (label, flags, bindings) = match self {
            Self::AddModelFile => ("Add model file…", writes, ADD_MODEL_FILE),
            Self::AddModelFolder => ("Add model folder…", writes, NONE),
            Self::FindPart => ("Find part…", open, FIND_PART),
            Self::PlacePart => ("Place part", writes, PLACE_PART),
            Self::ReplaceModel => ("Replace model with…", writes, NONE),
            Self::UpdatePart => ("Update part to newer model…", writes, NONE),
            Self::ModelNew => ("New model…", writes, NONE),
            Self::ModelEditor => ("Edit model…", open, EDIT_MODEL),
            Self::ModelCreateProjectCopy => ("Edit a copy in this project", writes, NONE),
            Self::ModelSaveRevision => ("Save model", writes, NONE),
            Self::LocateModelFile => ("Locate model file…", writes, NONE),
            Self::ReloadModelFile => ("Reload model file", writes, NONE),
            Self::CopyModelFileIntoProject => ("Copy model file into project", writes, NONE),
            Self::RemoveModelFile => ("Remove model file…", writes, NONE),
        };
        CommandSpec {
            key: self.key(),
            label,
            group: "Models",
            flags,
            context: if bindings.is_empty() {
                ShortcutContext::Global
            } else {
                ShortcutContext::ModelsWorkspace
            },
            bindings,
            owner: CommandOwner::Models,
        }
    }
}
