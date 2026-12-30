//! The session each browser tab keeps. All the tabs of a browser share its
//! storage, so each keeps its session under keys of its own: one tab never
//! writes over the session another is to be reloaded with.
//!
//! A tab holds its session while its page is open, by a lock the browser
//! releases when the page goes, however it goes. A reloaded tab takes its own
//! session again; a new one takes the session last used that no open tab
//! holds, or starts one. A session nobody came back to is removed at a later
//! start.

use serde::{Deserialize, Serialize};

/// The local-storage key of the list of stored sessions.
pub const SESSIONS_KEY: &str = "rspice.sessions";

/// How long a session nobody returned to is kept, in seconds: four weeks.
const KEPT_FOR: u64 = 4 * 7 * 24 * 60 * 60;

/// The characters all other sessions may take together. A browser gives a
/// site about five million in local storage: the page that starts has half.
const ROOM_FOR_OTHERS: usize = 2_500_000;

/// The session a tab keeps, by its id, and the keys it is kept under.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TabSession(String);

impl TabSession {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The local-storage key of the layout and selections.
    pub fn shell_key(&self) -> String {
        format!("rspice.session.{}.shell", self.0)
    }

    /// The local-storage key of the open project's part of the session: its
    /// working content, written only when it changed.
    pub fn project_key(&self) -> String {
        format!("rspice.session.{}.project", self.0)
    }

    /// The local-storage key naming the autosave record that holds the
    /// session's project as the session left it. The project part beside it,
    /// if any, is older.
    pub fn autosave_key(&self) -> String {
        format!("rspice.session.{}.autosave", self.0)
    }

    /// The local-storage key naming the runs record the session was kept
    /// with.
    pub fn runs_record_key(&self) -> String {
        format!("rspice.session.{}.runs", self.0)
    }

    /// The durable record that holds the session's runs.
    pub fn runs_key(&self) -> String {
        format!("runs.{}", self.0)
    }

    /// Every key of the session in local storage.
    #[cfg(target_arch = "wasm32")]
    fn local_keys(&self) -> [String; 4] {
        [
            self.shell_key(),
            self.project_key(),
            self.autosave_key(),
            self.runs_record_key(),
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredSession {
    id: String,
    /// When it was last kept or taken up, in seconds since 1970.
    used: u64,
}

/// The stored sessions, the last used first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoredSessions(Vec<StoredSession>);

impl StoredSessions {
    /// Read the stored list. One that does not read is as none.
    pub fn read(text: Option<&str>) -> Self {
        Self(
            text.and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or_default(),
        )
    }

    pub fn text(&self) -> String {
        serde_json::to_string(&self.0).unwrap_or_default()
    }

    /// `session` was kept now.
    pub fn keep(&mut self, session: &TabSession, now: u64) {
        self.remove(session);
        self.0.insert(
            0,
            StoredSession {
                id: session.0.clone(),
                used: now,
            },
        );
    }

    /// `session` was taken up now by a tab: it is the last used from here
    /// on, when anything was ever kept of it.
    pub fn take_up(&mut self, session: &TabSession, now: u64) {
        if self.0.iter().any(|stored| stored.id == session.0) {
            self.keep(session, now);
        }
    }

    pub fn remove(&mut self, session: &TabSession) {
        self.0.retain(|stored| stored.id != session.0);
    }

    /// The sessions a starting tab tries to take, in order: its `own` when it
    /// is reloaded, then the others, the last used first.
    pub fn to_try(&self, own: Option<&TabSession>) -> Vec<TabSession> {
        own.cloned()
            .into_iter()
            .chain(
                self.0
                    .iter()
                    .map(|stored| TabSession(stored.id.clone()))
                    .filter(|session| Some(session) != own),
            )
            .collect()
    }

    /// The sessions to remove when a tab starts with `taken`: those not used
    /// for [`KEPT_FOR`], and the longest unused of those that together take
    /// more than [`ROOM_FOR_OTHERS`], each measured by `size`.
    pub fn to_remove(
        &self,
        taken: &TabSession,
        now: u64,
        size: impl Fn(&TabSession) -> usize,
    ) -> Vec<TabSession> {
        let mut room = ROOM_FOR_OTHERS;
        self.0
            .iter()
            .filter(|stored| stored.id != taken.0)
            .filter_map(|stored| {
                let session = TabSession(stored.id.clone());
                let left = room.checked_sub(size(&session));
                room = left.unwrap_or(0);
                let old = now.saturating_sub(stored.used) > KEPT_FOR;
                (old || left.is_none()).then_some(session)
            })
            .collect()
    }
}

/// The key, in the storage the browser keeps for one tab through its reloads,
/// of the session that tab keeps.
#[cfg(target_arch = "wasm32")]
const TAB_KEY: &str = "rspice.tab";

/// Take the session this tab keeps, before the application starts, and
/// remove the sessions nobody came back to.
#[cfg(target_arch = "wasm32")]
pub async fn take_tab_session() -> TabSession {
    use crate::workbench::lifecycle::durable_records;

    let window = web_sys::window();
    let local = window
        .as_ref()
        .and_then(|window| window.local_storage().ok().flatten());
    let tab = window
        .as_ref()
        .and_then(|window| window.session_storage().ok().flatten());
    let read = |key: &str| {
        local
            .as_ref()
            .and_then(|local| local.get_item(key).ok().flatten())
    };
    // The list is read again for each change: other tabs change it too, while
    // this one waits for the browser.
    let change = |change: &dyn Fn(&mut StoredSessions)| {
        let mut sessions = StoredSessions::read(read(SESSIONS_KEY).as_deref());
        change(&mut sessions);
        if let Some(local) = &local
            && local.set_item(SESSIONS_KEY, &sessions.text()).is_err()
        {
            log::warn!("the list of stored sessions was not written");
        }
    };

    let own = tab
        .as_ref()
        .and_then(|tab| tab.get_item(TAB_KEY).ok().flatten())
        .map(TabSession);
    let sessions = StoredSessions::read(read(SESSIONS_KEY).as_deref());
    let mut taken = None;
    for session in sessions.to_try(own.as_ref()) {
        // The page a reload replaces may hold the tab's session a moment
        // longer. A copy of the tab finds it held for good.
        let wait_ms = if own.as_ref() == Some(&session) {
            1_000
        } else {
            0
        };
        if hold(&session, wait_ms).await {
            taken = Some(session);
            break;
        }
    }
    let taken = match taken {
        Some(taken) => taken,
        None => {
            let started = TabSession(uuid::Uuid::new_v4().to_string());
            hold(&started, 0).await;
            started
        }
    };
    if let Some(tab) = &tab
        && tab.set_item(TAB_KEY, &taken.0).is_err()
    {
        log::warn!("this tab's session was not named for its reload");
    }

    let now = crate::time_compat::unix_epoch().as_secs();
    let size = |session: &TabSession| {
        session
            .local_keys()
            .iter()
            .filter_map(|key| read(key))
            .map(|text| text.len())
            .sum()
    };
    for session in sessions.to_remove(&taken, now, size) {
        if !hold(&session, 0).await {
            continue;
        }
        if let Some(local) = &local {
            for key in session.local_keys() {
                let _ = local.remove_item(&key);
            }
        }
        if let Some(records) = durable_records::browser_records()
            && let Err(error) = records.session.delete(&session.runs_key()).await
        {
            log::warn!("the runs of a session nobody returned to were not removed: {error}");
        }
        change(&|sessions| sessions.remove(&session));
    }
    change(&|sessions| sessions.take_up(&taken, now));
    taken
}

/// Hold `session` for as long as this page is open. Whether it does: not when
/// another tab holds it. In a browser that has no such locks it always does.
#[cfg(target_arch = "wasm32")]
async fn hold(session: &TabSession, wait_ms: u32) -> bool {
    rspice_app_state::browser_store::hold_while_open(
        &format!("rspice.session.{}", session.0),
        wait_ms,
    )
    .await
    .unwrap_or_else(|error| {
        log::warn!("the browser did not say whether a session is in use: {error}");
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: &str) -> TabSession {
        TabSession::new(id)
    }

    /// Two tabs keep their sessions under keys that have nothing in common.
    #[test]
    fn two_tabs_keep_their_sessions_apart() {
        let keys = |tab: TabSession| {
            [
                tab.shell_key(),
                tab.project_key(),
                tab.autosave_key(),
                tab.runs_record_key(),
                tab.runs_key(),
            ]
        };
        let (first, second) = (keys(tab("a")), keys(tab("b")));
        assert!(first.iter().all(|key| !second.contains(key)));
    }

    /// A reloaded tab tries its own session before any other, and a new tab
    /// the one last used. Taking a session up makes it the last used, unless
    /// nothing was ever kept of it.
    #[test]
    fn a_starting_tab_tries_its_own_session_and_then_the_last_used() {
        let mut sessions = StoredSessions::default();
        sessions.keep(&tab("a"), 10);
        sessions.keep(&tab("b"), 20);
        sessions.keep(&tab("c"), 30);
        assert_eq!(sessions.to_try(None), [tab("c"), tab("b"), tab("a")]);
        assert_eq!(
            sessions.to_try(Some(&tab("a"))),
            [tab("a"), tab("c"), tab("b")]
        );
        sessions.take_up(&tab("b"), 40);
        sessions.take_up(&tab("new"), 50);
        let sessions = StoredSessions::read(Some(&sessions.text()));
        assert_eq!(sessions.to_try(None), [tab("b"), tab("c"), tab("a")]);
        assert_eq!(StoredSessions::read(Some("not a list")).to_try(None), []);
    }

    /// Sessions not used for weeks go at a start, and so do the longest unused
    /// of those that would leave the page too little room, but never the one
    /// the page starts with.
    #[test]
    fn sessions_nobody_returned_to_are_removed_before_storage_is_full() {
        let now = 100 * KEPT_FOR;
        let mut sessions = StoredSessions::default();
        sessions.keep(&tab("mine"), 0);
        sessions.keep(&tab("weeks old"), now - KEPT_FOR - 1);
        sessions.keep(&tab("older"), now - 30);
        sessions.keep(&tab("large"), now - 20);
        sessions.keep(&tab("recent"), now - 10);
        let size = |session: &TabSession| match session {
            session if *session == tab("large") => ROOM_FOR_OTHERS - 10,
            _ => 10,
        };
        assert_eq!(
            sessions.to_remove(&tab("mine"), now, size),
            [tab("older"), tab("weeks old")]
        );
        assert_eq!(
            sessions.to_remove(&tab("mine"), now, |_| 10),
            [tab("weeks old")]
        );
    }
}
