//! The platform services' runtime state: what opening, saving and recovering
//! a project keeps between frames, the recovery catalog included.

use crate::services::recent_files::{RecentFile, RecentKind};
use rspice_app_state::workbench::app_state::model::Model;

/// The file of a schematic opened on its own, found holding another version
/// than the one opened by the save that would have replaced it.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedSchematicFile {
    pub path: std::path::PathBuf,
    /// What the file holds now: saving over it replaces this and nothing
    /// newer.
    pub found: rspice_app_state::product::ContentDigest,
}

/// What the platform services keep open between frames.
#[derive(Debug, Clone)]
pub struct PlatformState {
    /// The schematic file a save found changed, while the reader is asked
    /// what to do with it. Transient.
    #[cfg(not(target_arch = "wasm32"))]
    pub changed_schematic_file: Option<ChangedSchematicFile>,
    /// A saved-file open found a bound, eligible autosave checkpoint; the
    /// restore dialog resolves it before either exact byte snapshot is loaded.
    #[cfg(not(target_arch = "wasm32"))]
    pub pending_autosave_restore:
        Option<crate::workbench::lifecycle::recovery_checkpoint::AutosaveRestoreCandidate>,
    /// The open project's autosave: its timer, the checkpoint being written
    /// and the recovered work an open found. Transient.
    pub project_autosave: Box<crate::workbench::app_state::session::autosave::ProjectAutosave>,
    /// Unsaved work left of projects with no file in their place, which a
    /// start offers. Transient.
    #[cfg(not(target_arch = "wasm32"))]
    pub left_projects: crate::workbench::app_state::session::autosave::LeftProjects,
    /// Autosave checkpoint interval in minutes; 0 = off. Checkpoints write
    /// next to the project file and never touch it.
    pub autosave_minutes: u8,
    /// The last autosave checkpoint could not be written. A failure is said
    /// when it starts, not again at every interval it persists. Transient.
    pub autosave_failing: bool,
    /// What the last save of the session kept. Like `autosave_failing`, it
    /// makes a refusal said when it starts, not at every save. Transient.
    pub session_kept: crate::services::session::SessionKept,
    /// The session this browser tab keeps, and the keys it is kept under.
    /// Transient.
    pub tab_session: crate::workbench::app_state::session::browser_session::tabs::TabSession,
    /// The runs the browser keeps for the session, written only when they
    /// changed. Transient.
    pub session_runs: crate::workbench::app_state::session::browser_session::KeptRuns,
    /// What the browser's local storage holds of the session, each part
    /// written again only when it changed. Transient.
    pub session_parts: Box<crate::workbench::app_state::session::browser_session::KeptParts>,
    /// Whether the browser keeps what this site stores until the reader
    /// removes it. Transient.
    pub storage_kept: crate::workbench::app_state::session::browser_session::StorageKept,
    /// The scanned native checkpoint catalog the Project Launcher's recovery
    /// page lists. Runtime state, never project or user preferences.
    pub recovery_catalog: Box<crate::workbench::lifecycle::recovery::RecoveryCatalog>,
    /// Transactional document registry, accepted project baseline, and
    /// canonical persistence identity. Runtime-only apart from whether a
    /// project is open; session recovery keeps the working set separately and
    /// reconstructs this boundary at startup.
    pub project_lifecycle:
        Box<crate::workbench::lifecycle::project_lifecycle::ProjectLifecycleState>,
    /// Recently opened/saved schematic and project files, most recent first
    /// (persisted across sessions). The projects are the start page's recent
    /// list; the schematics are what crash recovery scans. Changed through
    /// [`Self::change_recent_files`].
    pub recent_files: Vec<crate::services::recent_files::RecentFile>,
    /// This window's part in the record all RSpice windows share. `None`
    /// where there is no settings folder to keep it in.
    #[cfg(not(target_arch = "wasm32"))]
    pub open_window: Option<std::sync::Arc<crate::services::open_windows::OpenWindow>>,
    /// The project the last RSpice had open when it ended without closing,
    /// until the start takes it up. Transient.
    #[cfg(not(target_arch = "wasm32"))]
    pub left_open: Option<crate::services::open_windows::LeftOpen>,
    /// What this close could not keep, in sentences for the next start to
    /// say. Transient.
    #[cfg(not(target_arch = "wasm32"))]
    pub not_kept: Vec<String>,
    /// Browser-only suggested filename for the next schematic download.
    pub browser_schematic_save_name: Option<String>,
    /// Browser-only suggested filename for the next project download.
    pub browser_project_save_name: Option<String>,
    /// Exact native canonical-file authority saved with the working session.
    /// A restored pathname alone never grants ordinary Save authority.
    pub native_project_binding_receipt:
        Option<crate::workbench::lifecycle::project_lifecycle::NativeBindingReceipt>,
    /// Exact browser canonical-binding authority saved with the working-set
    /// session.  The binding UUID is opaque and intentionally independent of
    /// the logical project UUID. Runtime file handles are never serialized.
    pub browser_project_binding_receipt:
        Option<crate::workbench::lifecycle::project_lifecycle::BrowserBindingReceipt>,
    /// A save keeping its results beside its file before it writes the file.
    #[cfg(not(target_arch = "wasm32"))]
    pub results_save: Option<crate::workbench::lifecycle::project_lifecycle::ResultsSave>,
    /// The result history's own writes: when it last changed, and a write
    /// that failed or met the file changed on disk. Transient.
    #[cfg(not(target_arch = "wasm32"))]
    pub results_writes: crate::workbench::lifecycle::project_lifecycle::ResultsWrites,
    /// The first checks of kept segments a project open or a save left to run beside them.
    #[cfg(not(target_arch = "wasm32"))]
    pub segment_checks: Vec<crate::io::result_segments::SegmentCheck>,
    /// The files with results that projects here name and that only another
    /// computer has. A project that misses nothing else says nothing of it.
    /// Transient.
    pub results_elsewhere: std::collections::HashSet<String>,
    /// A pack of the project with its results being written, or one being opened.
    #[cfg(not(target_arch = "wasm32"))]
    pub project_pack: Option<crate::io::project_pack::ProjectPackJob>,
}

impl PlatformState {
    /// Change the recent files, here and in the record all RSpice windows
    /// share, where the change is made to what the other windows left there.
    pub fn change_recent_files<T>(
        &mut self,
        change: impl Fn(&mut Vec<RecentFile>) -> T + Send + 'static,
    ) -> T {
        let changed = change(&mut self.recent_files);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(window) = &self.open_window {
            window.change_recent_files(move |recent_files| drop(change(recent_files)));
        }
        changed
    }
}

impl Default for PlatformState {
    fn default() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            changed_schematic_file: None,
            #[cfg(not(target_arch = "wasm32"))]
            pending_autosave_restore: None,
            project_autosave: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            left_projects: Default::default(),
            // Crash recovery is not opt-in; Off stays available.
            autosave_minutes: 5,
            autosave_failing: false,
            session_kept: Default::default(),
            tab_session: Default::default(),
            storage_kept: Default::default(),
            session_runs: Default::default(),
            session_parts: Box::default(),
            recovery_catalog: Default::default(),
            project_lifecycle: Box::default(),
            recent_files: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            open_window: None,
            #[cfg(not(target_arch = "wasm32"))]
            left_open: None,
            #[cfg(not(target_arch = "wasm32"))]
            not_kept: Vec::new(),
            browser_schematic_save_name: None,
            browser_project_save_name: None,
            native_project_binding_receipt: None,
            browser_project_binding_receipt: None,
            #[cfg(not(target_arch = "wasm32"))]
            results_save: None,
            #[cfg(not(target_arch = "wasm32"))]
            results_writes: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            segment_checks: Vec::new(),
            results_elsewhere: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            project_pack: None,
        }
    }
}

/// The open project as its window's title names it.
pub fn open_project_title(model: &Model, platform: &PlatformState) -> String {
    let project = &model.workspace.content.project;
    let file_name = project
        .path
        .as_deref()
        .and_then(std::path::Path::file_name)
        .and_then(std::ffi::OsStr::to_str)
        .or(platform.browser_project_save_name.as_deref());
    rspice_project::project_title(project.display_name(), file_name)
}

/// Record a file in the recent-files list (most recent first, deduped,
/// capped at Projects and files ▸ Recent projects listed). A file already
/// listed keeps its pin.
pub fn remember_recent_file(
    model: &Model,
    platform: &mut PlatformState,
    kind: RecentKind,
    path: &std::path::Path,
) {
    let entry = RecentFile {
        kind,
        path: path.to_path_buf(),
        opened_at_unix_ms: crate::time_compat::unix_epoch()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX),
        pinned: false,
        missing: false,
        project_name: match kind {
            RecentKind::Project => model.workspace.content.project.display_name().to_owned(),
            RecentKind::Schematic => String::new(),
        },
    };
    let listed = model.preferences.recent_files_listed();
    platform.change_recent_files(move |recent_files| {
        let mut entry = entry.clone();
        entry.pinned = recent_files
            .iter()
            .any(|recent| recent.path == entry.path && recent.pinned);
        recent_files.retain(|recent| recent.path != entry.path);
        recent_files.insert(0, entry);
        keep_newest(recent_files, listed);
    });
}

/// Drop the oldest recent projects beyond what Projects and files ▸ Recent
/// projects listed keeps, so lowering it shortens the start page's list at
/// once. The count is of projects, the only kind that list shows: schematics
/// are capped at the same count on their own, so opening them never pushes a
/// project off the page. A pinned entry is the reader's to remove: it is
/// kept and not counted.
pub fn trim_recent_files(model: &Model, platform: &mut PlatformState) {
    let listed = model.preferences.recent_files_listed();
    platform.change_recent_files(move |recent_files| keep_newest(recent_files, listed));
}

fn keep_newest(recent_files: &mut Vec<RecentFile>, listed: usize) {
    let (mut projects, mut schematics) = (0, 0);
    recent_files.retain(|recent| {
        if recent.pinned {
            return true;
        }
        let kept = match recent.kind {
            RecentKind::Project => &mut projects,
            RecentKind::Schematic => &mut schematics,
        };
        *kept += 1;
        *kept <= listed
    });
}

/// Why the LTspice or QSPICE schematic import cannot run now, if it cannot:
/// natively, what the model and the platform state refuse; in the browser,
/// always, since the source program's symbol library is read from this
/// computer's disk. With no project open the import makes one, so that
/// refuses nothing.
pub fn foreign_import_refusal_in(model: &Model, platform: &PlatformState) -> Option<&'static str> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if platform.project_lifecycle.is_open() && model.safe_mode.project_read_only() {
            Some("the project is open read-only")
        } else if model.simulation.execution.has_active_execution() {
            Some("an active simulation execution still owns the project")
        } else {
            None
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (model, platform);
        Some("the source program's symbol library is read from this computer's disk")
    }
}
