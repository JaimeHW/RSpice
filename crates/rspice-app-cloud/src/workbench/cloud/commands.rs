//! The commands the cloud feature declares, as the registry lists them: the
//! live session, the published pages, the projects in the cloud, the account
//! window and the update check.
//!
//! What each command does is the feature's own; what it declares here is all
//! the shell's order, menus, palette and shortcut profile read of it.

use crate::state::command_catalog::{CommandKey, ShortcutContext};
use crate::workbench::framework::command_registry::{CommandFlags, CommandOwner, CommandSpec, ids};

/// One command of the cloud feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudCommand {
    LiveSession,
    Publish,
    PublishedPages,
    OpenFromWeb,
    OpenFromCloud,
    SaveToCloud,
    CloudVersions,
    AccountOrganization,
    CheckForUpdates,
}

impl CloudCommand {
    /// Every command of the feature.
    pub const ALL: [Self; 9] = [
        Self::LiveSession,
        Self::Publish,
        Self::PublishedPages,
        Self::OpenFromWeb,
        Self::OpenFromCloud,
        Self::SaveToCloud,
        Self::CloudVersions,
        Self::AccountOrganization,
        Self::CheckForUpdates,
    ];

    /// The key a shortcut profile names this command by.
    pub const fn key(self) -> CommandKey {
        match self {
            Self::LiveSession => CommandKey::new("live-session"),
            Self::Publish => CommandKey::new("publish"),
            Self::PublishedPages => CommandKey::new("published-pages"),
            Self::OpenFromWeb => CommandKey::new("open-from-web"),
            Self::OpenFromCloud => CommandKey::new("open-from-cloud"),
            Self::SaveToCloud => CommandKey::new("save-to-cloud"),
            Self::CloudVersions => CommandKey::new("cloud-versions"),
            Self::AccountOrganization => ids::ACCOUNT_ORGANIZATION,
            Self::CheckForUpdates => CommandKey::new("check-for-updates"),
        }
    }

    /// What the command declares about itself. Every one is in the palette
    /// and has no binding of its own. Publishing needs an open project, and so
    /// does saving one in the cloud.
    /// Hosting a live session does too, but the same dialog joins by code
    /// from any state, so that command never requires one.
    pub const fn declared_spec(self) -> CommandSpec {
        let of_a_project =
            CommandFlags::PALETTE_VISIBLE.with(CommandFlags::REQUIRES_OPEN_PROJECT, true);
        let (label, group, flags) = match self {
            Self::LiveSession => ("Live session…", "File", CommandFlags::PALETTE_VISIBLE),
            Self::Publish => ("Publish…", "File", of_a_project),
            Self::PublishedPages => ("Published pages…", "File", CommandFlags::PALETTE_VISIBLE),
            Self::OpenFromWeb => ("Open from Web…", "File", CommandFlags::PALETTE_VISIBLE),
            Self::OpenFromCloud => ("Open from cloud…", "File", CommandFlags::PALETTE_VISIBLE),
            Self::SaveToCloud => ("Save to cloud…", "File", of_a_project),
            Self::CloudVersions => ("Versions in the cloud…", "File", of_a_project),
            Self::AccountOrganization => ("Account…", "Account", CommandFlags::PALETTE_VISIBLE),
            Self::CheckForUpdates => ("Check for updates…", "Help", CommandFlags::PALETTE_VISIBLE),
        };
        CommandSpec {
            key: self.key(),
            label,
            group,
            flags,
            context: ShortcutContext::Global,
            bindings: &[],
            owner: CommandOwner::Cloud,
        }
    }
}

/// Whether this build checks for updates: the desktop application does. A
/// browser is always served the current version, and a tablet's store
/// updates what it installed.
pub const fn checks_for_updates() -> bool {
    cfg!(not(any(
        target_arch = "wasm32",
        target_os = "android",
        target_os = "ios"
    )))
}

// The browser build offers no update check, in any menu or the palette.
#[cfg(target_arch = "wasm32")]
const _: () = assert!(!checks_for_updates());
