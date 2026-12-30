//! RSpice Cloud account boundary.
//!
//! This service owns everything the typed cloud client deliberately does not:
//! the OIDC authorization-code + PKCE sign-in, token refresh, protected
//! at-rest storage of the refresh token, and reading the account at the start.
//! All network work runs on one background executor thread; the UI reads an
//! owned [`CloudSessionSnapshot`] and never sees a token, a cloud crate type,
//! or a partially validated response.
//!
//! Availability is explicit and fails closed:
//! - a build without release-pinned cloud endpoints reports
//!   [`CloudAccountAvailability::UnconfiguredBuild`] and exposes no actions;
//! - configured browser builds use authorization-code + PKCE, memory-only
//!   tokens and bounded Fetch.
//!
//! Published pages are asked about in [`super::publishing`], and live sessions
//! held in [`super::live_sessions`], with the access token that this service
//! keeps current in [`super::access`].

#[cfg(target_arch = "wasm32")]
mod browser_executor;
pub(crate) mod config;
mod contract_mapping;
#[cfg(not(target_arch = "wasm32"))]
mod executor;
#[cfg(not(target_arch = "wasm32"))]
mod native_login;
mod oidc;
#[cfg(not(target_arch = "wasm32"))]
mod store;

use rspice_cloud_client::{ClientConfig, CloudClient};

use crate::services::access::Access;
use crate::services::live_sessions::Connector;
use crate::services::server::Server;

/// Entitlement feature key the service requires before accepting a
/// publication. Must match the API's `require_cloud_publishing_entitlement`.
pub const CLOUD_PUBLISHING_FEATURE: &str = "cloud_publishing";

/// Entitlement feature key for hosting or joining live sessions. Must match
/// the API's live-collaboration entitlement checks; every participant —
/// host and guest alike — needs it.
pub(crate) const LIVE_COLLABORATION_FEATURE: &str = "live_collaboration";

/// Whether this build can operate a cloud account session at all.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloudAccountAvailability {
    /// Native build with release-configured endpoints.
    Native,
    /// Browser build with release-pinned endpoints and callback URI. Account
    /// state is online-only and tokens live only in WebAssembly memory.
    ///
    /// Only a browser build ever constructs this, but every target matches on
    /// it: the availability tables answer what each host offers, and a desktop
    /// build still has to say that web publishing is the desktop's job.
    #[cfg_attr(
        not(target_arch = "wasm32"),
        allow(dead_code, reason = "constructed only by browser builds")
    )]
    Browser,
    /// This build was produced without pinned cloud endpoints, so every cloud
    /// account surface reports the boundary instead of offering actions.
    UnconfiguredBuild,
}

/// Lifecycle phase of the cloud session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CloudSessionPhase {
    /// No account session. `last_error` carries the most recent sign-in or
    /// refresh failure in presentation-safe form.
    SignedOut { last_error: Option<String> },
    /// The system browser is showing the identity provider's sign-in page.
    WaitingForBrowser,
    /// The authorization code arrived; tokens are being exchanged.
    ExchangingTokens,
    /// Tokens are held, and the account is read for the first time: after a
    /// sign-in, or since the application started.
    Bootstrapping,
    /// Fully established server-verified session.
    Active,
    /// Signed in, but the server cannot be reached right now. What was read of
    /// the account before stays shown.
    Offline,
}

impl CloudSessionPhase {
    /// Why a session that was held ended without the reader asking: expired,
    /// revoked, or refused on refresh. `None` while one is still held, for a
    /// sign-in attempt that failed, and for a sign-out the reader chose, which
    /// carries no error.
    pub(crate) fn lost_session_reason(&self, held_before: bool) -> Option<&str> {
        match self {
            Self::SignedOut {
                last_error: Some(reason),
            } if held_before => Some(reason),
            _ => None,
        }
    }
}

/// Server-owned identity facts about the signed-in principal.
///
/// Carries exactly what the console renders; richer projections arrive with
/// the surfaces that prove them.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PrincipalSummary {
    pub email: Option<String>,
    pub display_name: Option<String>,
}

/// Per-client full-jitter exponential retry delay. It is deterministic
/// for one installation/run identity and attempt, but distinct client UUIDs
/// spread a replica or bus recovery over the whole backoff window without
/// relying on another runtime entropy source. Server-side admission remains
/// the final protection against an unhealthy or malicious client.
#[cfg(any(target_arch = "wasm32", test))]
fn client_retry_delay(attempt: u32, client_instance_id: uuid::Uuid) -> std::time::Duration {
    const BASE_MILLISECONDS: u64 = 1_000;
    const MAX_MILLISECONDS: u64 = 30_000;
    let multiplier = 1_u64 << attempt.min(5);
    let ceiling = BASE_MILLISECONDS
        .saturating_mul(multiplier)
        .min(MAX_MILLISECONDS);
    let floor = ceiling / 2;

    let bytes = client_instance_id.as_bytes();
    let mut seed = u64::from_be_bytes(bytes[..8].try_into().expect("UUID half is eight bytes"))
        ^ u64::from_be_bytes(bytes[8..].try_into().expect("UUID half is eight bytes"))
        ^ u64::from(attempt).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    // SplitMix64 finalizer: stable, cheap diffusion for timing jitter only.
    seed ^= seed >> 30;
    seed = seed.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    seed ^= seed >> 27;
    seed = seed.wrapping_mul(0x94d0_49bb_1331_11eb);
    seed ^= seed >> 31;
    let milliseconds = floor + seed % (ceiling - floor + 1);
    std::time::Duration::from_millis(milliseconds)
}

/// The typed client's settings for the endpoints this build carries.
pub(super) fn client_config(
    configuration: &config::CloudAccountConfig,
) -> Result<ClientConfig, String> {
    let build = if configuration.development {
        ClientConfig::loopback_development(
            &configuration.api_origin,
            &configuration.object_storage_origin,
        )
    } else {
        ClientConfig::production(
            &configuration.api_origin,
            &configuration.object_storage_origin,
        )
    };
    build.map_err(|_| "The cloud endpoints this build carries are invalid.".to_owned())
}

/// Everything the UI may render about the cloud session. Carries no secrets.
#[derive(Clone, Debug, PartialEq)]
pub struct CloudSessionSnapshot {
    pub phase: CloudSessionPhase,
    pub principal: Option<PrincipalSummary>,
    /// The paid cloud features the account holds, by name.
    pub features: Vec<String>,
    /// RFC 3339 stamp of the last successful server contact this run.
    pub verified_at: Option<String>,
    /// Sign-in URL while [`CloudSessionPhase::WaitingForBrowser`], so the
    /// dialog can offer "open the sign-in page again".
    pub authorization_url: Option<String>,
}

impl Default for CloudSessionSnapshot {
    fn default() -> Self {
        Self {
            phase: CloudSessionPhase::SignedOut { last_error: None },
            principal: None,
            features: Vec::new(),
            verified_at: None,
            authorization_url: None,
        }
    }
}

impl CloudSessionSnapshot {
    /// Whether the signed-in account holds `feature`.
    pub(crate) fn cloud_feature_enabled(&self, feature: &str) -> bool {
        self.signed_in() && self.features.iter().any(|name| name == feature)
    }

    /// Whether a session is held, in reach of the server or not.
    pub fn signed_in(&self) -> bool {
        matches!(
            self.phase,
            CloudSessionPhase::Active | CloudSessionPhase::Offline
        )
    }
}

/// Commands the UI can issue. Everything runs on the background executor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CloudAccountCommand {
    /// Begin interactive sign-in (discovery, loopback listener, browser).
    SignIn,
    /// Abandon a sign-in that is waiting on the browser.
    CancelSignIn,
    /// Drop the session: best-effort server-side revocation, then local wipe.
    SignOut,
    /// Refresh the tokens and read the account again.
    Refresh,
    /// Read the account again: its plan may have changed.
    ReadAccount,
    /// Authorization code + state delivered by the loopback listener.
    #[cfg(not(target_arch = "wasm32"))]
    CompleteSignIn { code: String, state: String },
    /// The loopback listener failed or timed out.
    #[cfg(not(target_arch = "wasm32"))]
    SignInFailed { reason: String },
}

/// Events the executor posts back to the UI thread.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CloudAccountEvent {
    /// Replace the UI's snapshot wholesale.
    Snapshot(Box<CloudSessionSnapshot>),
    /// Ask the UI to open the sign-in page in the system browser.
    OpenBrowser(String),
    /// The device would not keep the sign-in record: the UI records why.
    #[cfg(not(target_arch = "wasm32"))]
    StorageFailed(String),
}

/// Fixed-size, coalescing executor-to-UI mailbox. Only the newest value of
/// each event class can be useful to the application: snapshots supersede
/// snapshots, a later browser request replaces an unopened predecessor, and
/// the service itself exposes only the newest unconsumed storage failure.
/// Keeping one slot per class here prevents a paused/minimized UI from growing
/// an unbounded cross-thread queue.
#[derive(Default)]
struct CloudAccountEventSlots {
    snapshot: Option<Box<CloudSessionSnapshot>>,
    browser_url: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    storage_failure: Option<String>,
}

#[derive(Clone)]
pub(super) struct CloudAccountEventSender {
    slots: std::sync::Arc<std::sync::Mutex<CloudAccountEventSlots>>,
}

pub(super) struct CloudAccountEventReceiver {
    slots: std::sync::Arc<std::sync::Mutex<CloudAccountEventSlots>>,
}

pub(super) fn cloud_account_event_mailbox() -> (CloudAccountEventSender, CloudAccountEventReceiver)
{
    let slots = std::sync::Arc::new(std::sync::Mutex::new(CloudAccountEventSlots::default()));
    (
        CloudAccountEventSender {
            slots: std::sync::Arc::clone(&slots),
        },
        CloudAccountEventReceiver { slots },
    )
}

impl CloudAccountEventSender {
    pub(super) fn send(&self, event: CloudAccountEvent) -> Result<(), ()> {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match event {
            CloudAccountEvent::Snapshot(snapshot) => slots.snapshot = Some(snapshot),
            CloudAccountEvent::OpenBrowser(url) => slots.browser_url = Some(url),
            #[cfg(not(target_arch = "wasm32"))]
            CloudAccountEvent::StorageFailed(failure) => slots.storage_failure = Some(failure),
        }
        Ok(())
    }
}

impl CloudAccountEventReceiver {
    fn try_recv(&self) -> Result<CloudAccountEvent, std::sync::mpsc::TryRecvError> {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(snapshot) = slots.snapshot.take() {
            return Ok(CloudAccountEvent::Snapshot(snapshot));
        }
        if let Some(url) = slots.browser_url.take() {
            return Ok(CloudAccountEvent::OpenBrowser(url));
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(failure) = slots.storage_failure.take() {
            return Ok(CloudAccountEvent::StorageFailed(failure));
        }
        Err(std::sync::mpsc::TryRecvError::Empty)
    }
}

const MAX_PENDING_CLOUD_COMMANDS: usize = 8;

/// The application-facing service. Owns the executor and the latest snapshot.
pub struct CloudAccountService {
    availability: CloudAccountAvailability,
    snapshot: CloudSessionSnapshot,
    pending_browser_url: Option<String>,
    /// A presentation-safe local service error awaiting the application
    /// message center. It never replaces a still-valid authenticated snapshot.
    pending_local_error: Option<String>,
    /// Why the device would not keep the sign-in record, awaiting the Console.
    pending_storage_failure: Option<String>,
    pending_commands: std::collections::VecDeque<CloudAccountCommand>,
    #[cfg(target_arch = "wasm32")]
    commands: Option<tokio::sync::mpsc::Sender<CloudAccountCommand>>,
    #[cfg(not(target_arch = "wasm32"))]
    commands: Option<std::sync::mpsc::SyncSender<CloudAccountCommand>>,
    events: Option<CloudAccountEventReceiver>,
    /// The server of pages and saved projects, asked in the name of this account.
    server: Option<Server>,
    /// What it takes to open a live session with this account.
    live: Option<Connector>,
}

impl CloudAccountService {
    /// Resolve configuration and, when this build can operate a session,
    /// start the background executor (which restores any stored session).
    pub fn new(repaint: Option<egui::Context>) -> Self {
        #[cfg(target_arch = "wasm32")]
        use browser_executor as executor;

        let Some(configuration) = config::CloudAccountConfig::resolve() else {
            return Self::without_endpoints();
        };
        let access = Access::default();
        let server = client_config(&configuration)
            .ok()
            .and_then(|client| CloudClient::new(client).ok())
            .map(|cloud| Server::new(cloud, access.clone(), &configuration, repaint.clone()));
        let live = Connector::new(configuration.clone(), access.clone(), repaint.clone());
        let (commands, events) = executor::spawn(configuration, access.clone(), repaint);
        let refresh = commands.clone();
        access.renew_with(move || {
            let _ = refresh.try_send(CloudAccountCommand::Refresh);
        });
        Self {
            availability: if cfg!(target_arch = "wasm32") {
                CloudAccountAvailability::Browser
            } else {
                CloudAccountAvailability::Native
            },
            commands: Some(commands),
            events: Some(events),
            server,
            live: Some(live),
            ..Self::without_endpoints()
        }
    }

    fn without_endpoints() -> Self {
        Self {
            availability: CloudAccountAvailability::UnconfiguredBuild,
            snapshot: CloudSessionSnapshot::default(),
            pending_browser_url: None,
            pending_local_error: None,
            pending_storage_failure: None,
            pending_commands: std::collections::VecDeque::new(),
            commands: None,
            events: None,
            server: None,
            live: None,
        }
    }

    /// The server of pages and saved projects. `None` in a build without
    /// endpoints.
    pub(crate) fn server(&self) -> Option<&Server> {
        self.server.as_ref()
    }

    /// What it takes to open a live session with this account.
    pub(crate) const fn live_connector(&self) -> Option<&Connector> {
        self.live.as_ref()
    }

    /// A service that never operates a session, so test instances start no
    /// thread and touch no network.
    #[cfg(any(test, feature = "test-support"))]
    pub fn unconfigured() -> Self {
        Self::without_endpoints()
    }

    /// An inert service that reports `snapshot`, so a surface can be drawn in
    /// a session state no test can reach without a server.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_snapshot(
        availability: CloudAccountAvailability,
        snapshot: CloudSessionSnapshot,
    ) -> Self {
        Self {
            availability,
            snapshot,
            ..Self::unconfigured()
        }
    }

    /// A service whose pages and saved projects are on a server on this
    /// computer: the addresses of its interface and of its files. Nobody is
    /// signed in until [`Self::sign_in_as`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn at(api: &str, files: &str) -> Self {
        Self {
            server: Some(Server::at(api, files)),
            ..Self::with_snapshot(CloudAccountAvailability::Native, Default::default())
        }
    }

    /// Have `person` signed in from now on, with these features of a plan, or
    /// nobody.
    #[cfg(any(test, feature = "test-support"))]
    pub fn sign_in_as(&mut self, person: Option<rspice_cloud_live::Uuid>, features: &[&str]) {
        if let Some(server) = &self.server {
            server.sign_in_as(person);
        }
        self.snapshot = CloudSessionSnapshot::default();
        if let Some(person) = person {
            self.snapshot.phase = CloudSessionPhase::Active;
            self.snapshot.principal = Some(PrincipalSummary {
                email: Some(format!("{person}@example.com")),
                display_name: None,
            });
            self.snapshot.features = features.iter().map(|&name| name.to_owned()).collect();
        }
    }

    pub fn availability(&self) -> CloudAccountAvailability {
        self.availability
    }

    pub fn snapshot(&self) -> &CloudSessionSnapshot {
        &self.snapshot
    }

    /// [`Self::poll`], returning why a held session ended on its own during
    /// it, when one did. The shell says that once, when it happens: the
    /// Account page states it too, but only to someone already there.
    pub(crate) fn poll_for_lost_session(&mut self) -> Option<String> {
        // A stored sign-in names its account while it waits for the first answer.
        let held_before = self.snapshot.signed_in() || self.snapshot.principal.is_some();
        self.poll();
        self.snapshot
            .phase
            .lost_session_reason(held_before)
            .map(str::to_owned)
    }

    /// Drain executor events into the snapshot. Returns whether it changed.
    pub(crate) fn poll(&mut self) -> bool {
        let mut changed = false;
        self.flush_pending_commands();
        let Some(events) = self.events.as_ref() else {
            return changed;
        };
        while let Ok(event) = events.try_recv() {
            match event {
                CloudAccountEvent::Snapshot(snapshot) => {
                    self.snapshot = *snapshot;
                    changed = true;
                }
                CloudAccountEvent::OpenBrowser(url) => {
                    self.pending_browser_url = Some(url);
                    changed = true;
                }
                #[cfg(not(target_arch = "wasm32"))]
                CloudAccountEvent::StorageFailed(failure) => {
                    self.pending_storage_failure = Some(failure);
                    changed = true;
                }
            }
        }
        changed
    }

    /// Why the device would not keep the sign-in record, at most once.
    pub(crate) fn take_storage_failure(&mut self) -> Option<String> {
        self.pending_storage_failure.take()
    }

    /// A sign-in URL the UI should open in the system browser, at most once.
    pub(crate) fn take_browser_request(&mut self) -> Option<String> {
        self.pending_browser_url.take()
    }

    pub(crate) fn take_local_error(&mut self) -> Option<String> {
        self.pending_local_error.take()
    }

    pub(crate) fn sign_in(&mut self) {
        self.send(CloudAccountCommand::SignIn);
    }

    /// Queue the pending sign-in page to open again (lost browser window).
    pub(crate) fn reopen_sign_in_page(&mut self) {
        if let Some(url) = self.snapshot.authorization_url.clone() {
            self.pending_browser_url = Some(url);
        }
    }

    pub(crate) fn cancel_sign_in(&mut self) {
        self.send(CloudAccountCommand::CancelSignIn);
    }

    pub(crate) fn sign_out(&mut self) {
        self.send(CloudAccountCommand::SignOut);
    }

    pub(crate) fn refresh(&mut self) {
        self.send(CloudAccountCommand::Refresh);
    }

    pub(crate) fn read_account(&mut self) {
        self.send(CloudAccountCommand::ReadAccount);
    }

    fn send(&mut self, command: CloudAccountCommand) {
        // Once one action is deferred, every later action must join the same
        // FIFO. Sending a newer action straight to newly available executor
        // capacity would let it overtake an earlier one before the next UI
        // poll flushes the backlog.
        if !self.pending_commands.is_empty() {
            self.defer_command(command);
            return;
        }
        #[cfg(target_arch = "wasm32")]
        if let Some(commands) = self.commands.as_ref() {
            match commands.try_send(command) {
                Ok(()) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Full(command)) => {
                    self.defer_command(command);
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    self.snapshot = CloudSessionSnapshot {
                        phase: CloudSessionPhase::SignedOut {
                            last_error: Some(
                                "The cloud session service stopped; reload RSpice to sign in."
                                    .to_owned(),
                            ),
                        },
                        ..CloudSessionSnapshot::default()
                    };
                    self.commands = None;
                    self.events = None;
                    self.live = None;
                    self.pending_commands.clear();
                }
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(commands) = self.commands.as_ref() {
            match commands.try_send(command) {
                Ok(()) => {}
                Err(std::sync::mpsc::TrySendError::Full(command)) => {
                    self.defer_command(command);
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                    self.snapshot = CloudSessionSnapshot {
                        phase: CloudSessionPhase::SignedOut {
                            last_error: Some(
                                "The cloud session service stopped; restart RSpice to sign in."
                                    .to_owned(),
                            ),
                        },
                        ..CloudSessionSnapshot::default()
                    };
                    self.commands = None;
                    self.events = None;
                    self.live = None;
                    self.pending_commands.clear();
                }
            }
        }
    }

    fn defer_command(&mut self, command: CloudAccountCommand) {
        if self.pending_commands.len() < MAX_PENDING_CLOUD_COMMANDS {
            self.pending_commands.push_back(command);
        } else {
            self.pending_local_error = Some(
                "The cloud service is busy and could not accept that action. Wait a moment and retry."
                    .to_owned(),
            );
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn flush_pending_commands(&mut self) {
        let Some(commands) = self.commands.as_ref() else {
            self.pending_commands.clear();
            return;
        };
        while let Some(command) = self.pending_commands.pop_front() {
            match commands.try_send(command) {
                Ok(()) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Full(command)) => {
                    self.pending_commands.push_front(command);
                    return;
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    self.pending_commands.clear();
                    self.snapshot = CloudSessionSnapshot {
                        phase: CloudSessionPhase::SignedOut {
                            last_error: Some(
                                "The cloud session service stopped; reload RSpice to sign in."
                                    .to_owned(),
                            ),
                        },
                        ..CloudSessionSnapshot::default()
                    };
                    self.commands = None;
                    self.events = None;
                    self.live = None;
                    return;
                }
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn flush_pending_commands(&mut self) {
        let Some(commands) = self.commands.as_ref() else {
            self.pending_commands.clear();
            return;
        };
        while let Some(command) = self.pending_commands.pop_front() {
            match commands.try_send(command) {
                Ok(()) => {}
                Err(std::sync::mpsc::TrySendError::Full(command)) => {
                    self.pending_commands.push_front(command);
                    return;
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                    self.pending_commands.clear();
                    self.snapshot = CloudSessionSnapshot {
                        phase: CloudSessionPhase::SignedOut {
                            last_error: Some(
                                "The cloud session service stopped; restart RSpice to sign in."
                                    .to_owned(),
                            ),
                        },
                        ..CloudSessionSnapshot::default()
                    };
                    self.commands = None;
                    self.events = None;
                    self.live = None;
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a held session that ended on its own is a loss worth saying.
    #[test]
    fn a_session_is_lost_only_when_one_was_held_and_ended_with_a_reason() {
        let expired = CloudSessionPhase::SignedOut {
            last_error: Some("Your session has expired; sign in again to reconnect.".to_owned()),
        };
        assert_eq!(
            expired.lost_session_reason(true),
            Some("Your session has expired; sign in again to reconnect."),
        );
        // A sign-in that failed never held a session.
        assert_eq!(expired.lost_session_reason(false), None);
        // The reader signed out.
        let chosen = CloudSessionPhase::SignedOut { last_error: None };
        assert_eq!(chosen.lost_session_reason(true), None);
        // Still held.
        assert_eq!(CloudSessionPhase::Active.lost_session_reason(true), None);
    }

    #[test]
    fn executor_mailboxes_coalesce_to_finite_latest_state() {
        let (events, event_receiver) = cloud_account_event_mailbox();
        let mut first = CloudSessionSnapshot::default();
        first.phase = CloudSessionPhase::WaitingForBrowser;
        let mut latest = CloudSessionSnapshot::default();
        latest.phase = CloudSessionPhase::Active;
        events
            .send(CloudAccountEvent::Snapshot(Box::new(first)))
            .expect("mailbox remains available");
        events
            .send(CloudAccountEvent::Snapshot(Box::new(latest.clone())))
            .expect("mailbox remains available");
        events
            .send(CloudAccountEvent::OpenBrowser(
                "https://old.invalid".to_owned(),
            ))
            .expect("mailbox remains available");
        events
            .send(CloudAccountEvent::OpenBrowser(
                "https://identity.example/authorize".to_owned(),
            ))
            .expect("mailbox remains available");

        assert_eq!(
            event_receiver.try_recv(),
            Ok(CloudAccountEvent::Snapshot(Box::new(latest)))
        );
        assert_eq!(
            event_receiver.try_recv(),
            Ok(CloudAccountEvent::OpenBrowser(
                "https://identity.example/authorize".to_owned()
            ))
        );
        assert_eq!(
            event_receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn native_ui_command_backpressure_is_finite_and_nonblocking() {
        let (commands, receiver) = std::sync::mpsc::sync_channel(1);
        let mut service = CloudAccountService::unconfigured();
        service.commands = Some(commands);

        service.refresh();
        for _ in 0..MAX_PENDING_CLOUD_COMMANDS {
            service.refresh();
        }
        assert_eq!(service.pending_commands.len(), MAX_PENDING_CLOUD_COMMANDS);
        assert!(service.pending_local_error.is_none());

        service.refresh();
        assert_eq!(service.pending_commands.len(), MAX_PENDING_CLOUD_COMMANDS);
        assert!(service.pending_local_error.is_some());

        assert!(matches!(
            receiver.try_recv(),
            Ok(CloudAccountCommand::Refresh)
        ));
        service.sign_out();
        assert!(matches!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        assert_eq!(service.pending_commands.len(), MAX_PENDING_CLOUD_COMMANDS);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn deferred_ui_commands_preserve_fifo_order_when_executor_capacity_reopens() {
        let (commands, receiver) = std::sync::mpsc::sync_channel(1);
        let mut service = CloudAccountService::unconfigured();
        service.commands = Some(commands);

        service.refresh();
        service.refresh();
        assert!(matches!(
            receiver.try_recv(),
            Ok(CloudAccountCommand::Refresh)
        ));

        // Capacity is available again, but SignOut must not jump ahead of the
        // Refresh already waiting in the service FIFO.
        service.sign_out();
        assert!(matches!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));

        service.poll();
        assert!(matches!(
            receiver.try_recv(),
            Ok(CloudAccountCommand::Refresh)
        ));
        service.poll();
        assert!(matches!(
            receiver.try_recv(),
            Ok(CloudAccountCommand::SignOut)
        ));
    }

    #[test]
    fn signed_in_covers_exactly_the_verified_phases() {
        let mut snapshot = CloudSessionSnapshot::default();
        assert!(!snapshot.signed_in());
        snapshot.phase = CloudSessionPhase::Bootstrapping;
        assert!(!snapshot.signed_in());
        snapshot.phase = CloudSessionPhase::Active;
        assert!(snapshot.signed_in());
        snapshot.phase = CloudSessionPhase::Offline;
        assert!(snapshot.signed_in());
    }

    #[test]
    fn client_retry_is_capped_deterministic_and_client_jittered() {
        let first = uuid::Uuid::from_u128(11);
        let second = uuid::Uuid::from_u128(12);
        for attempt in 0..16 {
            let delay = client_retry_delay(attempt, first);
            let ceiling = std::time::Duration::from_millis(
                1_000_u64
                    .saturating_mul(1_u64 << attempt.min(5))
                    .min(30_000),
            );
            assert!(delay >= ceiling / 2 && delay <= ceiling);
            assert_eq!(delay, client_retry_delay(attempt, first));
        }
        assert_ne!(
            client_retry_delay(4, first),
            client_retry_delay(4, second),
            "different clients should not synchronize their fourth reconnect"
        );
    }

    #[test]
    fn unconfigured_service_accepts_commands_without_a_session() {
        let mut service = CloudAccountService::unconfigured();
        service.sign_in();
        service.refresh();
        assert!(!service.poll());
        assert_eq!(
            service.availability(),
            CloudAccountAvailability::UnconfiguredBuild
        );
        assert_eq!(
            service.snapshot().phase,
            CloudSessionPhase::SignedOut { last_error: None }
        );
    }
}
