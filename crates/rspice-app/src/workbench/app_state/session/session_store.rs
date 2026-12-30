//! The runs, and the project, the browser kept for the session.
//!
//! The browser keeps its session in local storage, as eframe's store, and
//! the runs it holds apart from it, in its durable records
//! (`rspice_app_services::workbench::app_state::session::browser_session`).
//! A session kept while the project's autosave held the work names that
//! record in place of the project. Records answer later, so both are read
//! before the application starts, and the start puts them back under the
//! session that names them.

use std::cell::RefCell;

use rspice_app_services::io::ProjectSnapshot;
use rspice_app_services::workbench::app_state::session::browser_session::tabs::TabSession;
use rspice_app_services::workbench::app_state::session::browser_session::{self, RestoredRuns};
#[cfg(any(target_arch = "wasm32", test))]
use rspice_app_services::workbench::lifecycle::project_checkpoint;
use rspice_app_state::diagnostics::{LogSeverity, LogSource};

use crate::workbench::app_state::AppState;

thread_local! {
    /// The session this tab keeps, taken before the application started.
    static TAB_AT_START: RefCell<TabSession> = RefCell::new(TabSession::default());
    /// The runs record the browser read before the application started.
    static READ_AT_START: RefCell<Option<String>> = const { RefCell::new(None) };
    /// The autosave the session names in place of its project, by its
    /// record's key, read before the application started.
    static AUTOSAVE_AT_START: RefCell<Option<(String, uuid::Uuid, ProjectSnapshot)>> =
        const { RefCell::new(None) };
}

/// Take the session this tab keeps, and read what its start needs of it,
/// before the application starts.
#[cfg(target_arch = "wasm32")]
pub async fn start_browser_session() {
    let tab = browser_session::tabs::take_tab_session().await;
    let named_autosave = web_sys::window()
        .and_then(|window| window.local_storage().ok().flatten())
        .and_then(|local| local.get_item(&tab.autosave_key()).ok().flatten());
    read_browser_session(tab, named_autosave).await;
}

/// The application starts with the session `tab` keeps: read the runs the
/// browser kept for it, and the autosave record `named_autosave` it names in
/// place of its project.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) async fn read_browser_session(tab: TabSession, named_autosave: Option<String>) {
    let runs_key = tab.runs_key();
    TAB_AT_START.with(|start| *start.borrow_mut() = tab);
    let Some(records) =
        rspice_app_services::workbench::lifecycle::durable_records::browser_records()
    else {
        return;
    };
    let runs = browser_session::read_runs(&*records.session, &runs_key).await;
    READ_AT_START.with(|read| *read.borrow_mut() = runs);
    let mut autosave = None;
    if let Some(key) = named_autosave {
        match project_checkpoint::load_named_record(&*records.checkpoints, &key).await {
            Ok(found) => {
                autosave =
                    found.map(|(summary, snapshot)| (key, summary.checkpoint_id(), snapshot));
            }
            Err(error) => log::warn!("the autosave the session names was not read: {error}"),
        }
    }
    AUTOSAVE_AT_START.with(|read| *read.borrow_mut() = autosave);
}

/// The session this tab starts with.
pub(super) fn tab_at_start() -> TabSession {
    TAB_AT_START.with(|start| start.borrow().clone())
}

impl AppState {
    /// Put back the project the restored session names in place of its own
    /// part: the autosave that held it as the session left it, read before
    /// the start. When that autosave is gone, the older project part the
    /// session kept beside it stays: the work it holds is not given up, and
    /// a newer autosave is still found for it.
    pub(crate) fn restore_browser_project(&mut self, storage: Option<&dyn eframe::Storage>) {
        let read = AUTOSAVE_AT_START.with(|read| read.borrow_mut().take());
        let Some(named) = storage
            .and_then(|storage| storage.get_string(&self.platform.tab_session.autosave_key()))
        else {
            return;
        };
        if !self.platform.project_lifecycle.is_open() {
            return;
        }
        let restored = match read {
            Some((key, autosave, snapshot)) if key == named => {
                if snapshot.file.workspace.project.id() == self.model.workspace.content.project.id()
                {
                    // The autosave holds the project as the session left it,
                    // who it is included; where its file is, it does not keep.
                    let path = self.model.workspace.content.project.path.clone();
                    let mut project = snapshot.file.workspace.project.clone();
                    project.path = path;
                    self.model.workspace.content.project = project;
                    crate::workbench::app_state::services_access::restore_checkpoint_in_place(
                        self, snapshot,
                    )
                    .map(|()| self.platform.project_autosave.restart_from = Some(autosave))
                } else {
                    Err("it belongs to another project".to_owned())
                }
            }
            _ => Err("it is no longer kept".to_owned()),
        };
        if let Err(error) = restored {
            log::warn!("the session's project was not read from its autosave: {error}");
        }
    }

    /// Put back the runs the restored session was kept with, read from the
    /// browser's records before the start. Runs the page was left before
    /// keeping are said to be lost.
    pub(crate) fn restore_browser_runs(&mut self, storage: Option<&dyn eframe::Storage>) {
        let expected = storage
            .and_then(|storage| storage.get_string(&self.platform.tab_session.runs_record_key()))
            .and_then(|record| record.parse::<u64>().ok());
        let stored = READ_AT_START.with(|read| read.borrow_mut().take());
        match browser_session::restore_runs(
            expected,
            stored.as_deref(),
            &mut self.platform.session_runs,
        ) {
            RestoredRuns::None => {}
            RestoredRuns::Kept(results) => {
                if let Some(warning) = self.restore_session_results(results) {
                    self.record(LogSeverity::Warning, LogSource::Studio, warning);
                }
                // What the store holds is these runs: they are not written
                // again until they change.
                self.platform.session_runs.history =
                    Some(self.model.simulation.retained.runs.revision());
            }
            RestoredRuns::Lost => {
                self.record(
                    LogSeverity::Warning,
                    LogSource::Studio,
                    "The run results of the previous session were not restored: the page was left \
                     before the browser kept them. Saved projects are unchanged.",
                );
            }
        }
    }
}
