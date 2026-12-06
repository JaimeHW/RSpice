//! Project-lifecycle dialogs: the transactions that create or replace the
//! whole session project rather than editing something inside one, and the
//! configuration transactions that decide how the project netlists.
//!
//! The project surface draws one more project-wide transaction, attaching a
//! technology; its draft lives here, below the dialog aggregate that holds
//! it.

pub mod configuration;
pub mod configuration_dialogs;
pub mod new_project;
#[cfg(not(target_arch = "wasm32"))]
pub mod save_conflict;

/// Retained draft for the mockup-owned project technology transaction.
/// Selection remains isolated until the primary action verifies every pinned
/// source and commits one project metadata revision.
#[derive(Debug, Clone, Default)]
pub struct TechnologyAttachmentDialogState {
    pub open: bool,
    /// The dialog detaches the project's technology rather than attaching
    /// one.
    pub(crate) detach: bool,
    pub(crate) selected_library: Option<String>,
    pub(crate) selected_pdk_package: Option<String>,
    pub(crate) actor_id: String,
    pub(crate) authority_id: String,
    pub(crate) reason: String,
    pub(crate) migration_reviewed: bool,
    pub(crate) validation_error: Option<String>,
    /// The change waiting on its checkpoint, while that is written.
    pub(crate) in_flight: Option<TechnologyChangeInFlight>,
}

/// What a technology transaction does once its checkpoint is written.
/// The attachment is boxed: it is large, and a change waits in the dialog's
/// state on every frame the checkpoint takes.
#[derive(Debug, Clone)]
pub(crate) enum TechnologyChange {
    Attach(Box<TechnologyAttachment>),
    /// The project's technology removed.
    Detach,
}

/// A technology attached, with the evidence of the migration the reader
/// reviewed when it replaces another.
#[derive(Debug, Clone)]
pub(crate) struct TechnologyAttachment {
    pub(crate) binding: crate::state::ProjectTechnologyBinding,
    pub(crate) migration_evidence: Option<crate::state::pdk_config::PdkTechnologyMigrationEvidence>,
}

/// A technology change waiting on the whole-project checkpoint written
/// before it, off the frame: the project it was asked of, at the revision
/// the checkpoint captures, and the change with who made it.
#[derive(Debug, Clone)]
pub(crate) struct TechnologyChangeInFlight {
    pub(crate) project_id: String,
    pub(crate) expected_revision: u64,
    pub(crate) change: TechnologyChange,
    pub(crate) authority: crate::state::ProjectTechnologyChangeAuthority,
    /// The working project as the checkpoint captured it: the change
    /// commits only onto that project.
    pub(crate) captured: crate::workbench::lifecycle::project_lifecycle::WorkingStamp,
    /// The checkpoint being written on a background thread.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) job: CheckpointJob,
}

/// Checkpoint work the Project workspace starts on a background thread.
#[derive(Debug, Clone, Default)]
pub struct CheckpointJobs {
    /// Holds each job started from here until the test releases it.
    #[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
    pub job_hold: Option<CheckpointJobHold>,
}

/// The notice a checkpoint that could not be written raises: the action that
/// asked for it otherwise looks as if it did nothing.
#[cfg(target_arch = "wasm32")]
pub(crate) const CHECKPOINT_NOT_CREATED: &str = "Checkpoint not created";

/// A checkpoint a transaction took in the browser and did not wait for,
/// once it is written or could not be.
#[cfg(target_arch = "wasm32")]
pub(crate) struct BrowserCheckpointChange {
    pub(crate) project_id: String,
    pub(crate) result: Result<(), String>,
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    pub(crate) static BROWSER_CHECKPOINT_CHANGES: std::cell::RefCell<std::collections::VecDeque<BrowserCheckpointChange>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

/// The completion of a checkpoint a transaction took and did not wait for:
/// one that could not be written raises a notice.
#[cfg(target_arch = "wasm32")]
pub(crate) fn checkpoint_written_later(
    project_id: String,
) -> impl FnOnce(
    Result<crate::workbench::lifecycle::project_checkpoint::ProjectCheckpointSummary, String>,
) + 'static {
    move |result| {
        BROWSER_CHECKPOINT_CHANGES.with(|queue| {
            queue.borrow_mut().push_back(BrowserCheckpointChange {
                project_id,
                result: result.map(|_| ()),
            });
        });
    }
}

/// What a checkpoint written on a background thread came to.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type CheckpointWritten =
    Result<crate::workbench::lifecycle::project_checkpoint::CheckpointCreated, String>;

/// A checkpoint written on a background thread: the page goes on painting
/// while it is written, and takes the answer on the first frame after it is
/// in.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub(crate) struct CheckpointJob {
    answer: std::sync::Arc<std::sync::Mutex<Option<CheckpointWritten>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl CheckpointJob {
    /// Run `work` on a background thread and ask `ctx` for a frame when it
    /// has answered.
    pub(crate) fn start(
        ctx: &egui::Context,
        jobs: &CheckpointJobs,
        work: impl FnOnce() -> CheckpointWritten + Send + 'static,
    ) -> Self {
        let answer = std::sync::Arc::new(std::sync::Mutex::new(None));
        let slot = std::sync::Arc::clone(&answer);
        let repaint = ctx.clone();
        #[cfg(any(test, feature = "test-support"))]
        let hold = jobs.job_hold.clone();
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = jobs;
        rspice_app_services::workbench::platform::spawn_or_inline(move || {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(hold) = hold {
                hold.wait();
            }
            let found = work();
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(found);
            }
            repaint.request_repaint();
        });
        Self { answer }
    }

    /// The answer, once, if it is in.
    pub(crate) fn take_answer(&self) -> Option<CheckpointWritten> {
        self.answer.lock().ok()?.take()
    }
}

/// A gate a test closes to keep checkpoint jobs running while it paints.
#[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
#[derive(Debug, Clone, Default)]
pub struct CheckpointJobHold(std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);

#[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
impl CheckpointJobHold {
    fn wait(&self) {
        let (released, signal) = &*self.0;
        let mut released = released.lock().unwrap_or_else(|poison| poison.into_inner());
        while !*released {
            released = signal
                .wait(released)
                .unwrap_or_else(|poison| poison.into_inner());
        }
    }

    /// Let every held job, and every job started after, run.
    pub fn release(&self) {
        let (released, signal) = &*self.0;
        *released.lock().unwrap_or_else(|poison| poison.into_inner()) = true;
        signal.notify_all();
    }
}

impl TechnologyAttachmentDialogState {
    /// Open on `selected_library` and `selected_pdk_package`, the change
    /// made and approved by `actor`, the person at this application, and no
    /// reason given yet.
    pub(crate) fn open(
        &mut self,
        selected_library: Option<String>,
        selected_pdk_package: Option<String>,
        actor: String,
    ) {
        *self = Self {
            open: true,
            detach: false,
            selected_library,
            selected_pdk_package,
            authority_id: actor.clone(),
            actor_id: actor,
            reason: String::new(),
            migration_reviewed: false,
            validation_error: None,
            in_flight: None,
        };
    }

    /// Open on detaching the project's technology, the change made and
    /// approved by `actor`, the person at this application.
    pub(crate) fn open_detach(&mut self, actor: String) {
        *self = Self {
            open: true,
            detach: true,
            authority_id: actor.clone(),
            actor_id: actor,
            ..Self::default()
        };
    }

    pub(crate) fn close(&mut self) {
        *self = Self::default();
    }
}

/// The Dependencies page: its bar's filter and kind, its table, and the
/// model library it is reading.
#[derive(Clone, Default)]
pub struct DependencyPageState {
    /// What the bar's filter holds: a row is listed when anything it shows
    /// contains it.
    pub filter: String,
    /// The one kind the bar lists, or every kind.
    pub kind: Option<crate::workbench::project::DependencyKind>,
    /// The table's sort, selection and sideways scroll.
    pub(crate) table: crate::ui::widgets::table::TableState,
    /// The table had the keyboard last frame, so Alt+Up and Alt+Down move
    /// the selected include search path.
    pub(crate) focused: bool,
    /// A model library's files being read again, off the frame.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) read: Option<ModelLibraryRead>,
}

impl std::fmt::Debug for DependencyPageState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DependencyPageState")
            .field("filter", &self.filter)
            .field("kind", &self.kind)
            .field("table", &self.table)
            .field("reading", &self.reading())
            .finish()
    }
}

impl DependencyPageState {
    /// The one line the page states while a model library is read.
    pub(crate) fn reading(&self) -> Option<String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.read
                .as_ref()
                .map(|read| format!("Reading {}\u{2026}", read.file))
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
    }
}

/// A model library read again from its files on a background thread: the
/// catalogue as it will be with the library in it, once that is read.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub(crate) struct ModelLibraryRead {
    pub(crate) library: String,
    /// The file it is read from, by name, as the page states it.
    pub(crate) file: String,
    /// Read from a file the reader chose, rather than where it was attached.
    pub(crate) relink: bool,
    /// The project revision the read started from: a change since leaves the
    /// read unused.
    pub(crate) project_revision: u64,
    answer: ModelLibraryAnswer,
}

#[cfg(not(target_arch = "wasm32"))]
type ModelLibraryAnswer = std::sync::Arc<
    std::sync::Mutex<Option<Result<crate::state::model_library::ModelLibraryManager, String>>>,
>;

#[cfg(not(target_arch = "wasm32"))]
impl ModelLibraryRead {
    /// Run `work` on a background thread and ask `ctx` for a frame when it
    /// has answered.
    pub(crate) fn start(
        ctx: &egui::Context,
        library: String,
        file: String,
        relink: bool,
        project_revision: u64,
        work: impl FnOnce() -> Result<crate::state::model_library::ModelLibraryManager, String>
        + Send
        + 'static,
    ) -> Self {
        let answer = ModelLibraryAnswer::default();
        let slot = std::sync::Arc::clone(&answer);
        let repaint = ctx.clone();
        rspice_app_services::workbench::platform::spawn_or_inline(move || {
            let found = work();
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(found);
            }
            repaint.request_repaint();
        });
        Self {
            library,
            file,
            relink,
            project_revision,
            answer,
        }
    }

    /// The answer, once, if it is in.
    pub(crate) fn take_answer(
        &self,
    ) -> Option<Result<crate::state::model_library::ModelLibraryManager, String>> {
        self.answer.lock().ok()?.take()
    }
}

#[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
thread_local! {
    /// The folders the Dependencies page was asked to show, in a test build,
    /// in place of a file manager.
    pub static SHOWN_FOLDERS: std::cell::RefCell<Vec<std::path::PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The file the Dependencies page's Relink picks, in a test build, in
    /// place of a file dialog.
    pub static RELINK_PICK: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}
