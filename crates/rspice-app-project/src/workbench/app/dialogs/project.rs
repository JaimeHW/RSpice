//! Project-lifecycle dialogs: the transactions that create or replace the
//! whole session project rather than editing something inside one, and the
//! configuration transactions that decide how the project netlists.

pub mod configuration;
pub mod configuration_dialogs;
pub mod new_project;
#[cfg(not(target_arch = "wasm32"))]
pub mod save_conflict;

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

/// A gate a test closes to keep background jobs running while it paints.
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
