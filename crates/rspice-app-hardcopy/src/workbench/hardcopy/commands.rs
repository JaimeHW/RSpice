//! The commands the hardcopy feature declares: the schematic and publication
//! exports, Print, Export active view and Copy as image, as the registry
//! lists them.
//!
//! What each command does is the feature's own; what it declares here is all
//! the shell's order, menus, palette and shortcut profile read of it.

use egui::Key;

use crate::state::command_catalog::{
    CommandKey, CommandPlatform, ShortcutBinding, ShortcutChord, ShortcutContext, ShortcutKind,
};
use crate::workbench::framework::command_registry::{CommandFlags, CommandOwner, CommandSpec, ids};

/// One command of the hardcopy feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardcopyCommand {
    PrintHardcopy,
    ExportActiveView,
    /// Draw the selection, or the view, as a picture on the clipboard.
    CopyAsImage,
}

const NONE: &[ShortcutBinding] = &[];

const DESKTOP: &[CommandPlatform] = &[CommandPlatform::Desktop];
/// The browser keeps Ctrl+P and Ctrl+Shift+P for itself, so a browser,
/// tablet or phone profile takes the Alt chords instead.
const HOST: &[CommandPlatform] = &[
    CommandPlatform::Browser,
    CommandPlatform::Tablet,
    CommandPlatform::Phone,
];

const fn binding(
    kind: ShortcutKind,
    platforms: &'static [CommandPlatform],
    key: Key,
    alt: bool,
    shift: bool,
    label: &'static str,
) -> ShortcutBinding {
    ShortcutBinding {
        chord: ShortcutChord::new(key, true, alt, shift, label),
        platforms,
        kind,
    }
}

const PRINT_HARDCOPY: &[ShortcutBinding] = &[
    binding(
        ShortcutKind::Primary,
        DESKTOP,
        Key::P,
        false,
        false,
        "Ctrl+P",
    ),
    binding(
        ShortcutKind::Alternate,
        HOST,
        Key::P,
        true,
        false,
        "Ctrl+Alt+P",
    ),
];
/// One chord on every platform: the browser keeps Ctrl+Shift+P, so the
/// desktop takes the chord the browser's profile always had.
const EXPORT_ACTIVE_VIEW: &[ShortcutBinding] = &[binding(
    ShortcutKind::Primary,
    &CommandPlatform::ALL,
    Key::E,
    true,
    true,
    "Ctrl+Alt+Shift+E",
)];

/// What every listed hardcopy command declares: it is in the palette and
/// needs an open project.
const LISTED_COMMAND: CommandFlags =
    CommandFlags::PALETTE_VISIBLE.with(CommandFlags::REQUIRES_OPEN_PROJECT, true);

/// A [`LISTED_COMMAND`] that resolves the active view, so it waits for a
/// project operation.
const ACTIVE_VIEW_OUTPUT: CommandFlags =
    LISTED_COMMAND.with(CommandFlags::BLOCKED_BY_PROJECT_OPERATION, true);

impl HardcopyCommand {
    /// The commands the registry lists, in the shell's order.
    pub const LISTED: [Self; 3] = [
        Self::PrintHardcopy,
        Self::ExportActiveView,
        Self::CopyAsImage,
    ];

    /// The command `key` names.
    pub fn from_key(key: CommandKey) -> Option<Self> {
        Self::LISTED
            .into_iter()
            .find(|command| command.key() == key)
    }

    /// The key a shortcut profile names this command by.
    pub const fn key(self) -> CommandKey {
        match self {
            Self::PrintHardcopy => ids::PRINT_HARDCOPY,
            Self::ExportActiveView => CommandKey::new("export-active-view"),
            Self::CopyAsImage => CommandKey::new("copy-as-image"),
        }
    }

    /// What the command declares about itself.
    pub const fn declared_spec(self) -> CommandSpec {
        let (label, group, flags, context, bindings) = match self {
            Self::PrintHardcopy => (
                "Print\u{2026}",
                "File",
                ACTIVE_VIEW_OUTPUT,
                ShortcutContext::Global,
                PRINT_HARDCOPY,
            ),
            Self::ExportActiveView => (
                "Export image or PDF\u{2026}",
                "File",
                ACTIVE_VIEW_OUTPUT,
                ShortcutContext::Global,
                EXPORT_ACTIVE_VIEW,
            ),
            // No chord: the browser keeps Ctrl+Shift+C for its inspector.
            Self::CopyAsImage => (
                "Copy as image",
                "Edit",
                ACTIVE_VIEW_OUTPUT,
                ShortcutContext::Global,
                NONE,
            ),
        };
        CommandSpec {
            key: self.key(),
            label,
            group,
            flags,
            context,
            bindings,
            owner: CommandOwner::Hardcopy,
        }
    }
}
