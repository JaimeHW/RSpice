//! The commands the models feature declares, as the registry lists them: the
//! Models workspace, adding model files, and starting, editing and saving a
//! model in the workspace's editor.
//!
//! What each command does is the feature's own; what it declares here is all
//! the shell's order, menus, palette and shortcut profile read of it.

use crate::state::command_catalog::{CommandKey, ShortcutContext};
use crate::workbench::framework::command_registry::{CommandFlags, CommandOwner, CommandSpec, ids};

/// One command of the models feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelsCommand {
    /// Open the Models workspace.
    Workspace,
    /// Read model files the engineer picks and add them to the project.
    AddModelFile,
    /// Start a new model: its name and device type first, then its card in
    /// the workspace's editor.
    ModelNew,
    /// Edit a copy, in this project, of the part in hand.
    ModelCreateProjectCopy,
    /// Edit the part in hand in the workspace's editor.
    ModelEditor,
    /// Save the model being edited into the project's own models.
    ModelSaveRevision,
}

impl ModelsCommand {
    /// Every command of the feature.
    pub const ALL: [Self; 6] = [
        Self::Workspace,
        Self::AddModelFile,
        Self::ModelNew,
        Self::ModelCreateProjectCopy,
        Self::ModelEditor,
        Self::ModelSaveRevision,
    ];

    /// The key a shortcut profile names this command by.
    pub const fn key(self) -> CommandKey {
        match self {
            Self::Workspace => ids::MODELS_CATALOG,
            Self::AddModelFile => CommandKey::new("add-model-file"),
            Self::ModelNew => CommandKey::new("model-new"),
            Self::ModelCreateProjectCopy => CommandKey::new("model-create-project-copy"),
            Self::ModelEditor => CommandKey::new("model-editor"),
            Self::ModelSaveRevision => CommandKey::new("model-save-revision"),
        }
    }

    /// The command `key` names; `None` for a key the feature does not
    /// declare.
    pub fn from_key(key: CommandKey) -> Option<Self> {
        Self::ALL.into_iter().find(|command| command.key() == key)
    }

    /// What the command declares about itself. Every one is in the palette,
    /// has no binding of its own and needs an open project. Opening the
    /// workspace commits a pending inspector edit before it navigates, and
    /// the commands that write the project or its model libraries wait for a
    /// project operation in flight.
    pub const fn declared_spec(self) -> CommandSpec {
        let page = CommandFlags::PALETTE_VISIBLE
            .with(CommandFlags::REQUIRES_OPEN_PROJECT, true)
            .with(CommandFlags::COMMITS_INSPECTOR_EDIT, true);
        let open = CommandFlags::PALETTE_VISIBLE.with(CommandFlags::REQUIRES_OPEN_PROJECT, true);
        let writes = open.with(CommandFlags::BLOCKED_BY_PROJECT_OPERATION, true);
        let (label, flags) = match self {
            Self::Workspace => ("Models", page),
            Self::AddModelFile => ("Add model file…", writes),
            Self::ModelNew => ("New model…", writes),
            Self::ModelCreateProjectCopy => ("Edit a copy in this project", writes),
            Self::ModelEditor => ("Edit model", open),
            Self::ModelSaveRevision => ("Save model", writes),
        };
        CommandSpec {
            key: self.key(),
            label,
            group: "Models",
            flags,
            context: ShortcutContext::Global,
            bindings: &[],
            owner: CommandOwner::Models,
        }
    }
}
