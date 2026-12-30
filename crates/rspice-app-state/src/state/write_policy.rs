//! What this process may write: the safe-mode policy it was started under, how
//! the project was opened, and who edits what in a live session.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::RunChanges;
use crate::product::RunId;

/// Safe-mode controls requested for this process. Each option is one the
/// running process enforces; an option with nothing behind it is not offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalSafeModeOptions {
    pub isolate_prior_documents: bool,
    pub reset_layout: bool,
    pub open_project_read_only: bool,
}

impl Default for LocalSafeModeOptions {
    fn default() -> Self {
        Self {
            isolate_prior_documents: true,
            reset_layout: false,
            open_project_read_only: false,
        }
    }
}

impl LocalSafeModeOptions {
    pub const fn has_effect(self) -> bool {
        self.isolate_prior_documents || self.reset_layout || self.open_project_read_only
    }
}

/// Why this window opened the project read-only: it cannot write the file,
/// or another window has the project open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenedReadOnly {
    /// The project's folder takes no new file, as a read-only share, medium
    /// or folder answers, so no save can be published there.
    FolderNotWritable { folder: std::path::PathBuf },
    /// The project file is marked read-only.
    FileReadOnly,
    /// A later RSpice saved the project: a save by this one would leave out
    /// whatever it does not know.
    SavedByNewer,
    /// Another RSpice window, or another tab of this browser, has the
    /// project open: who and since when, when that window's record could be
    /// read. A browser tab is never named.
    OpenElsewhere { holder: Option<ProjectHolder> },
    /// It is the project of the host of a live session, by their name. The
    /// host decides whether a guest may keep a copy.
    LiveSession { host: String, may_keep_copy: bool },
}

/// The window that holds a project open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectHolder {
    pub user: String,
    pub machine: String,
    pub since_unix_ms: u64,
}

impl ProjectHolder {
    /// Who holds the project, as a sentence names them: "ada on BENCH-7".
    pub fn display_name(&self) -> String {
        match (self.user.is_empty(), self.machine.is_empty()) {
            (false, false) => format!("{} on {}", self.user, self.machine),
            (false, true) => self.user.clone(),
            (true, false) => format!("a window on {}", self.machine),
            (true, true) => "another RSpice window".to_owned(),
        }
    }
}

impl OpenedReadOnly {
    /// What the read-only notice says.
    pub fn sentence(&self) -> String {
        match self {
            Self::FolderNotWritable { folder } => format!(
                "Opened read-only: the folder \u{201c}{}\u{201d} cannot be written.",
                folder.display()
            ),
            Self::FileReadOnly => {
                "Opened read-only: the project file is marked read-only.".to_owned()
            }
            Self::SavedByNewer => "Opened read-only: a newer version of RSpice saved this \
                 project. A copy saved from here leaves out the settings this version does not \
                 know."
                .to_owned(),
            Self::OpenElsewhere {
                holder: Some(holder),
            } => format!(
                "Opened read-only: {} has had this project open since {}.",
                holder.display_name(),
                crate::time_compat::local_stamp(holder.since_unix_ms)
            ),
            Self::OpenElsewhere { holder: None } if cfg!(target_arch = "wasm32") => {
                "Opened read-only: another tab of this browser has this project open.".to_owned()
            }
            Self::OpenElsewhere { holder: None } => {
                "Opened read-only: another RSpice window has this project open.".to_owned()
            }
            Self::LiveSession { host, .. } => {
                format!("This is {host}\u{2019}s project. Only {host} can change this.")
            }
        }
    }

    /// Whether the reader may take the project for writing anyway: only when
    /// the file could be written, and another window is what holds it.
    pub const fn can_open_anyway(&self) -> bool {
        matches!(self, Self::OpenElsewhere { .. })
    }
}

/// Current-launch safe-mode state. The serialized pre-safe-mode session is
/// retained only so application persistence can keep it byte-for-byte
/// equivalent for the next normal launch.
#[derive(Debug, Clone, Default)]
pub struct LocalSafeModeState {
    pub active: bool,
    pub draft: LocalSafeModeOptions,
    pub applied: LocalSafeModeOptions,
    preserved_session: Option<String>,
    /// Why the open project was opened read-only, when this window could not
    /// or should not write it. Set and cleared by the project lifecycle.
    pub opened_read_only: Option<OpenedReadOnly>,
}

impl LocalSafeModeState {
    pub fn activate(&mut self, options: LocalSafeModeOptions, session: String) {
        self.active = true;
        self.draft = options;
        self.applied = options;
        self.preserved_session = Some(session);
    }

    pub fn preserved_session(&self) -> Option<&str> {
        self.preserved_session.as_deref()
    }

    /// Whether safe mode, rather than the project's file, keeps the project
    /// read-only.
    pub const fn safe_mode_read_only(&self) -> bool {
        self.active && self.applied.open_project_read_only
    }

    /// Whether no write to the project may be made from this window.
    pub const fn project_read_only(&self) -> bool {
        (self.active && self.applied.open_project_read_only) || self.opened_read_only.is_some()
    }

    /// Whether the open project is that of the host of a live session.
    pub const fn hosts_project(&self) -> bool {
        matches!(
            self.opened_read_only,
            Some(OpenedReadOnly::LiveSession { .. })
        )
    }

    /// Why a guest in a live session does not save the host's project: never
    /// in its place, and as a `copy` only when the host allows that. `None`
    /// for a project of one's own.
    pub fn guest_save_refusal(&self, copy: bool) -> Option<String> {
        let Some(OpenedReadOnly::LiveSession {
            host,
            may_keep_copy,
        }) = &self.opened_read_only
        else {
            return None;
        };
        match (may_keep_copy, copy) {
            (true, true) => None,
            (true, false) => Some(format!(
                "This is {host}\u{2019}s project, and {host} saves it. To keep it, save a copy."
            )),
            (false, _) => Some(format!(
                "This is {host}\u{2019}s project, and {host} does not let guests keep a copy."
            )),
        }
    }

    /// Why the project is read-only, in the words every refused write gives.
    pub fn read_only_reason(&self) -> Option<String> {
        if self.active && self.applied.open_project_read_only {
            Some("Safe mode opened this project read-only.".to_owned())
        } else {
            self.opened_read_only.as_ref().map(OpenedReadOnly::sentence)
        }
    }

    /// Why the project is read-only, as a greyed command's reason gives it:
    /// a clause naming the folder that cannot be written, or the window that
    /// holds the project and since when, as [`Self::read_only_reason`] names
    /// them, so the greyed command says what the press said.
    pub fn read_only_summary(&self) -> Option<String> {
        if self.safe_mode_read_only() {
            return Some("safe mode opened this project read-only".to_owned());
        }
        Some(match self.opened_read_only.as_ref()? {
            OpenedReadOnly::FolderNotWritable { folder } => format!(
                "the project is open read-only because its folder \u{201c}{}\u{201d} cannot be \
                 written",
                folder.display()
            ),
            OpenedReadOnly::FileReadOnly => {
                "the project is open read-only because its file is marked read-only".to_owned()
            }
            OpenedReadOnly::SavedByNewer => {
                "the project is open read-only because a newer version of RSpice saved it"
                    .to_owned()
            }
            OpenedReadOnly::OpenElsewhere {
                holder: Some(holder),
            } => format!(
                "the project is open read-only because {} has had it open since {}",
                holder.display_name(),
                crate::time_compat::local_stamp(holder.since_unix_ms)
            ),
            OpenedReadOnly::OpenElsewhere { holder: None } if cfg!(target_arch = "wasm32") => {
                "the project is open read-only because another tab of this browser has it open"
                    .to_owned()
            }
            OpenedReadOnly::OpenElsewhere { holder: None } => {
                "the project is open read-only because another RSpice window has it open".to_owned()
            }
            OpenedReadOnly::LiveSession { host, .. } => {
                format!("this is {host}\u{2019}s project, and only {host} can change this")
            }
        })
    }
}

/// How the open project stands with the others in a live session. Empty while
/// there is no session. Only the live session writes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveEditing {
    /// This window is the host's.
    pub hosting: bool,
    /// This window may draw on the sheets.
    pub may_edit: bool,
    /// The sheets that the host removed and that are still on this guest's
    /// screen, by the key of the cell view.
    pub removed: HashSet<String>,
    /// What others are changing at the moment: for the sheet under each key,
    /// the objects, and who has them.
    pub held: HashMap<String, BTreeMap<u64, String>>,
    /// The host's results that this guest's window has, and what the host's
    /// app says has changed since each. A guest's copy of the project leaves
    /// out what only the host's computer has, so it cannot say that itself.
    /// `None` until the host's app has said it.
    pub hosts_results: HashMap<RunId, Option<RunChanges>>,
    /// Something that was drawn here has not reached the host.
    pub unsent: bool,
}
