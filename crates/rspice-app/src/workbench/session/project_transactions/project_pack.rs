//! Pack project with results, and opening a pack, as the File menu runs them.

use std::path::{Path, PathBuf};

use rspice_app_services::io::project_pack::{ProjectPackJob, start_pack_open, start_project_pack};
use rspice_app_services::workbench::results_job::{JobOutcome, JobState};

use crate::workbench::app_state::AppState;
use rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationAction;

impl AppState {
    /// Write the open project, as it is saved, and its results folder as one pack the reader
    /// picks, as a job the status bar shows.
    pub(crate) fn pack_project_with_results(&mut self) {
        if self.platform.project_pack.is_some() {
            self.prompt("A pack is being written or opened already.");
            return;
        }
        let Some(project) = self
            .platform
            .project_lifecycle
            .canonical_native_path()
            .map(Path::to_path_buf)
        else {
            self.prompt(
                "Save the project first: a pack holds the project file and the results beside it.",
            );
            return;
        };
        // A pack holds the project as saved, so unsaved changes are saved first, in one prompt.
        if self.file_changes() {
            self.workbench
                .confirmation_dialog
                .show(ConfirmationAction::PackWithResults);
            return;
        }
        let Some(archive) = pick_pack_destination(&project) else {
            return;
        };
        self.start_project_pack(project, archive);
    }

    /// Start writing `project` and its results folder as the pack `archive`.
    pub(crate) fn start_project_pack(&mut self, project: PathBuf, archive: PathBuf) {
        self.platform.project_pack = Some(start_project_pack(project, archive));
    }

    /// Open the pack `archive`: unpacked into a folder of its own beside it, as a job, then
    /// opened as the project it holds. Returns whether the job started.
    pub(crate) fn open_pack(&mut self, archive: PathBuf) -> bool {
        if self.platform.project_pack.is_some() {
            self.report_failure(
                "Pack not opened",
                "A pack is being written or opened already. Open this one once it has finished.",
            );
            return false;
        }
        self.platform.project_pack = Some(start_pack_open(archive));
        true
    }

    /// Stop the pack being written or opened; it leaves nothing.
    pub(crate) fn cancel_project_pack(&mut self) {
        if let Some(pack) = &self.platform.project_pack {
            pack.cancel();
        }
    }

    /// The pack job that ended since the last frame, if one did: a written pack is said, and an
    /// opened one opens as its project. While one runs, asks for the frames that show it.
    pub(crate) fn poll_project_pack(&mut self, ctx: &egui::Context) {
        let Some(pack) = &self.platform.project_pack else {
            return;
        };
        if matches!(pack.state(), JobState::Running { .. }) {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        match self.platform.project_pack.take() {
            Some(ProjectPackJob::Packing { job, archive }) => match job.take_outcome() {
                Some(JobOutcome::Done(())) => self.prompt(format!(
                    "Packed the project with its results as {}.",
                    archive.display()
                )),
                Some(JobOutcome::Failed(reason)) => self.report_failure("Pack failed", reason),
                Some(JobOutcome::Cancelled) | None => {
                    self.prompt("The pack was cancelled; nothing was written.");
                }
            },
            Some(ProjectPackJob::Opening { job, .. }) => match job.take_outcome() {
                Some(JobOutcome::Done(project)) => {
                    let kind = rspice_app_services::services::recent_files::RecentKind::Project;
                    if crate::workbench::app::project_transactions::hold_for_configuration_edits(
                        self,
                        ConfirmationAction::OpenRecent,
                        Some((project.clone(), kind)),
                    ) {
                        return;
                    }
                    if self.file_changes() || rspice_app_workbench::workbench::framework::feature::ModelsPort::model_editor_has_unsaved_changes(&*self.models) {
                        self.workbench.confirmation_dialog.show_recent(project, rspice_app_services::services::recent_files::RecentKind::Project);
                    } else {
                        self.load_project_from_path(&project);
                    }
                }
                Some(JobOutcome::Failed(reason)) => {
                    self.report_failure("Project open failed", reason);
                }
                Some(JobOutcome::Cancelled) | None => {
                    self.prompt("Opening the pack was cancelled; nothing was unpacked.");
                }
            },
            None => {}
        }
    }
}

#[cfg(test)]
thread_local! {
    static PACK_INTO: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Make packs asked for on this thread go to `archive`, as the reader would pick it; `None`
/// picks nothing. A test never opens a dialog.
#[cfg(test)]
pub(crate) fn pack_into_for_tests(archive: Option<PathBuf>) {
    PACK_INTO.with(|into| *into.borrow_mut() = archive);
}

/// Where the reader puts the pack of `project`: what the test named, never a dialog.
#[cfg(test)]
fn pick_pack_destination(_project: &Path) -> Option<PathBuf> {
    PACK_INTO.with(|into| into.borrow().clone())
}

#[cfg(not(test))]
fn pick_pack_destination(project: &Path) -> Option<PathBuf> {
    use rspice_app_services::io::project_pack::PACK_EXTENSION;
    let stem = project.file_stem().map_or_else(
        || "project".into(),
        |stem| stem.to_string_lossy().into_owned(),
    );
    let mut archive = rspice_app_services::io::native_window::FileDialog::new()
        .add_filter("RSpice Project with Results", &[PACK_EXTENSION])
        .set_title("Pack Project with Results")
        .set_file_name(format!("{stem}.{PACK_EXTENSION}"))
        .save_file()?;
    if !rspice_app_services::io::project_pack::is_pack(&archive) {
        archive.set_extension(PACK_EXTENSION);
    }
    Some(archive)
}
