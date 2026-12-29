//! Background executor for the cloud account session (native).
//!
//! One thread owns every credential and network interaction: the OIDC tokens,
//! the typed cloud client, the protected session record, and the
//! client-integration startup sequence (principal → entitlements →
//! workspaces). The UI thread only ever receives owned
//! [`CloudSessionSnapshot`] values, so no token or cloud DTO can leak into
//! rendered or persisted application state.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};

use rspice_cloud_client::contract::{
    LiveSession, LiveSessionAdmission, LiveSessionCapability, LiveSessionTicketProtocol,
    UpdateLiveSessionParticipantRequest,
};
use rspice_cloud_client::{BearerToken, ClientConfig, CloudClient, PageRequest};

use super::config::CloudAccountConfig;
use super::contract_mapping::{
    LIVE_SESSION_UNREACHABLE, LiveSessionReadFailure, PAGE_LIMIT, SESSION_EXPIRED, SessionFailure,
    contract_policy, create_live_session, issue_live_session_ticket, join_live_session,
    live_session_error_message, live_session_summary, read_account, read_live_session,
};
use super::{
    CloudAccountCommand, CloudAccountEvent, CloudAccountEventReceiver, CloudAccountEventSender,
    CloudSessionPhase, CloudSessionSnapshot, LIVE_RELAY_INBOUND_QUEUE_CAPACITY,
    LIVE_RELAY_OUTBOUND_QUEUE_CAPACITY, LiveRelayClosure, LiveRelayPort, LiveRelayPortReceiver,
    LiveRelayPortSender, LiveSessionPolicySummary, LiveSessionState, PublicationSummary,
    PublishState, client_retry_delay, cloud_account_event_mailbox, live_relay,
    live_relay_port_mailbox, native_login, oidc, publish, store,
};

/// Idle loop period when nothing is scheduled.
const IDLE_PERIOD: std::time::Duration = std::time::Duration::from_secs(3600);
/// Retry period while the server does not confirm the session, when it names
/// none itself.
const OFFLINE_RETRY_PERIOD: std::time::Duration = std::time::Duration::from_secs(120);
/// Poll cadence while a just-published page is still preparing (the server's
/// own placeholder advertises `Retry-After: 5`).
const PAGE_POLL_PERIOD: std::time::Duration = std::time::Duration::from_secs(5);
/// Roster poll cadence while a live session is hosted or joined. Presence
/// and streaming arrive over the relay connection; this poll carries only
/// membership, admissions, and policy.
const LIVE_SESSION_POLL_PERIOD: std::time::Duration = std::time::Duration::from_secs(5);
/// UI commands are always finite. The executor's network operations have
/// deadlines, while the UI keeps a further small non-blocking overflow queue.
const COMMAND_CAPACITY: usize = 64;
/// Spawn the executor thread; it restores any stored session immediately.
pub(super) fn spawn(
    configuration: CloudAccountConfig,
    repaint: Option<egui::Context>,
) -> (
    SyncSender<CloudAccountCommand>,
    CloudAccountEventReceiver,
    LiveRelayPortReceiver,
) {
    let (command_sender, command_receiver) = std::sync::mpsc::sync_channel(COMMAND_CAPACITY);
    let (event_sender, event_receiver) = cloud_account_event_mailbox();
    let (port_sender, port_receiver) = live_relay_port_mailbox();
    let listener_commands = command_sender.clone();
    std::thread::Builder::new()
        .name("rspice-cloud-account".to_owned())
        .spawn(move || {
            run(
                configuration,
                repaint,
                command_receiver,
                listener_commands,
                event_sender,
                port_sender,
            );
        })
        .expect("spawning the cloud account executor thread");
    (command_sender, event_receiver, port_receiver)
}

fn run(
    configuration: CloudAccountConfig,
    repaint: Option<egui::Context>,
    commands: Receiver<CloudAccountCommand>,
    listener_commands: SyncSender<CloudAccountCommand>,
    events: CloudAccountEventSender,
    relay_ports: LiveRelayPortSender,
) {
    let client_config = match build_client_config(&configuration) {
        Ok(client_config) => client_config,
        Err(message) => {
            let snapshot = CloudSessionSnapshot {
                phase: CloudSessionPhase::SignedOut {
                    last_error: Some(message),
                },
                ..CloudSessionSnapshot::default()
            };
            let _ = events.send(CloudAccountEvent::Snapshot(Box::new(snapshot)));
            return;
        }
    };
    let Some(mut executor) = Executor::new(
        configuration,
        client_config,
        store::record_path(),
        listener_commands,
        events,
        relay_ports,
        repaint,
    ) else {
        return;
    };
    executor.restore();
    loop {
        let timeout = executor
            .next_deadline
            .map(|deadline| deadline.saturating_duration_since(std::time::Instant::now()))
            .unwrap_or(IDLE_PERIOD)
            .max(std::time::Duration::from_millis(250));
        match commands.recv_timeout(timeout) {
            Ok(command) => executor.handle(command),
            Err(RecvTimeoutError::Timeout) => executor.on_deadline(),
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

pub(super) fn build_client_config(
    configuration: &CloudAccountConfig,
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

struct PendingSignIn {
    state: String,
    verifier: String,
    redirect_uri: String,
    cancel: Arc<AtomicBool>,
}

/// Executor-held live-session facts that must never reach the UI: the
/// replay handle, the presented join code, and the connection identity.
struct LiveSessionRuntime {
    session_id: uuid::Uuid,
    hosting: bool,
    /// Idempotency key of this hosting run: replaying it rotates the join
    /// code, so it lives exactly as long as the hosted session.
    create_key: Option<String>,
    /// Stable per-run connection identity echoed by every issued ticket.
    client_instance_id: uuid::Uuid,
    /// The display-form join code, held only while hosting.
    join_code: Option<String>,
}

/// One spawned relay socket, identified by its generation for the lifetime
/// notifications the socket thread sends back.
struct RelayRuntime {
    generation: u64,
    /// Whether the socket finished its handshake and is streaming.
    attached: bool,
    /// Dropping or firing this asks the socket thread to close and exit.
    stop: tokio::sync::oneshot::Sender<()>,
}

struct Executor {
    configuration: CloudAccountConfig,
    http: oidc::IdentityHttpClient,
    cloud: CloudClient,
    endpoints: Option<oidc::ProviderEndpoints>,
    /// The stored sign-in, while someone is signed in.
    record: Option<store::CloudSessionRecord>,
    record_path: Option<std::path::PathBuf>,
    access: Option<String>,
    /// When to ask the server again: in good time before the access token
    /// expires, or once a pause after a failure is over.
    refresh_at: Option<std::time::Instant>,
    pending_sign_in: Option<PendingSignIn>,
    /// A published page whose render is still preparing: (circuit, url_path).
    page_poll: Option<(uuid::Uuid, String)>,
    /// The signed-in principal, for marking the roster's self and host rows.
    principal_id: Option<uuid::Uuid>,
    live_session: Option<LiveSessionRuntime>,
    /// The relay socket of the current session, when one is spawned.
    relay: Option<RelayRuntime>,
    /// Monotonic socket counter; stale socket notifications carry old values.
    relay_generation: u64,
    /// No relay (re)connection attempt before this instant.
    relay_retry_at: Option<std::time::Instant>,
    /// Consecutive failures since the last completed WebSocket handshake.
    relay_retry_attempt: u32,
    /// A relay closure blamed this client (protocol defect); reconnecting
    /// would loop, so attempts pause until the next explicit user action.
    relay_blocked: bool,
    /// Hands each attached socket's duplex port to the UI thread.
    relay_ports: LiveRelayPortSender,
    snapshot: CloudSessionSnapshot,
    next_deadline: Option<std::time::Instant>,
    listener_commands: SyncSender<CloudAccountCommand>,
    events: CloudAccountEventSender,
    repaint: Option<egui::Context>,
    runtime: tokio::runtime::Runtime,
}

impl Executor {
    fn new(
        configuration: CloudAccountConfig,
        client_config: ClientConfig,
        record_path: Option<std::path::PathBuf>,
        listener_commands: SyncSender<CloudAccountCommand>,
        events: CloudAccountEventSender,
        relay_ports: LiveRelayPortSender,
        repaint: Option<egui::Context>,
    ) -> Option<Self> {
        Some(Self {
            http: oidc::identity_http_client().ok()?,
            cloud: CloudClient::new(client_config).ok()?,
            configuration,
            endpoints: None,
            record: record_path.as_deref().and_then(store::load),
            record_path,
            access: None,
            refresh_at: None,
            pending_sign_in: None,
            page_poll: None,
            principal_id: None,
            live_session: None,
            relay: None,
            relay_generation: 0,
            relay_retry_at: None,
            relay_retry_attempt: 0,
            relay_blocked: false,
            relay_ports,
            snapshot: CloudSessionSnapshot::default(),
            next_deadline: None,
            listener_commands,
            events,
            repaint,
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?,
        })
    }

    // -- event plumbing ----------------------------------------------------

    fn publish(&mut self) {
        let _ = self
            .events
            .send(CloudAccountEvent::Snapshot(Box::new(self.snapshot.clone())));
        if let Some(repaint) = &self.repaint {
            repaint.request_repaint();
        }
    }

    fn open_browser(&mut self, url: String) {
        let _ = self.events.send(CloudAccountEvent::OpenBrowser(url));
        if let Some(repaint) = &self.repaint {
            repaint.request_repaint();
        }
    }

    /// Keep the sign-in on this device, or say that it could not be kept.
    fn save_record(&self) {
        let Some(record) = &self.record else {
            return;
        };
        let saved = match &self.record_path {
            Some(path) => store::save(path, record),
            None => Err(std::io::Error::other("no config directory")),
        };
        if let Err(error) = saved {
            let _ = self.events.send(storage_failure(
                "Your cloud sign-in could not be saved on this device, so the next session \
                 asks you to sign in again",
                &error,
            ));
        }
    }

    /// End the session, on this device too.
    fn set_signed_out(&mut self, error: Option<String>) {
        if self.record.take().is_some()
            && let Some(path) = &self.record_path
            && let Err(error) = store::clear(path)
        {
            let _ = self.events.send(storage_failure(
                "Your cloud sign-in could not be cleared from this device",
                &error,
            ));
        }
        self.access = None;
        self.refresh_at = None;
        self.page_poll = None;
        self.principal_id = None;
        self.stop_live_relay();
        self.relay_blocked = false;
        self.live_session = None;
        self.snapshot = CloudSessionSnapshot {
            phase: CloudSessionPhase::SignedOut { last_error: error },
            ..CloudSessionSnapshot::default()
        };
        self.next_deadline = None;
        self.publish();
    }

    // -- startup -----------------------------------------------------------

    fn restore(&mut self) {
        let Some(record) = &self.record else {
            self.publish();
            return;
        };
        self.snapshot = CloudSessionSnapshot {
            phase: CloudSessionPhase::Bootstrapping,
            principal: Some(record.principal.clone()),
            entitlements: record.entitlements.clone(),
            ..CloudSessionSnapshot::default()
        };
        self.publish();
        self.establish_online();
    }

    // -- sign-in -----------------------------------------------------------

    fn handle(&mut self, command: CloudAccountCommand) {
        match command {
            CloudAccountCommand::SignIn => self.begin_sign_in(),
            CloudAccountCommand::CancelSignIn => self.cancel_sign_in(),
            CloudAccountCommand::SignOut => self.sign_out(),
            CloudAccountCommand::Refresh => self.establish_online(),
            CloudAccountCommand::PublishSnapshot { request } => self.publish_snapshot(&request),
            CloudAccountCommand::RefreshPublications { circuit_id } => {
                if let Ok(parsed) = circuit_id.parse() {
                    self.refresh_publications(parsed);
                }
            }
            CloudAccountCommand::Unpublish {
                circuit_id,
                publication_id,
            } => self.unpublish(&circuit_id, &publication_id),
            CloudAccountCommand::StartLiveSession { policy, circuit_id } => {
                self.start_live_session(policy, circuit_id.as_deref());
            }
            CloudAccountCommand::RegenerateLiveSessionCode => self.regenerate_live_session_code(),
            CloudAccountCommand::JoinLiveSession { code } => self.join_live_session(&code),
            CloudAccountCommand::RefreshLiveSession => {
                // An explicit refresh is the user's way back from a blocked
                // relay: lift the pause, then let the roster read reattach.
                self.relay_blocked = false;
                self.relay_retry_at = None;
                self.relay_retry_attempt = 0;
                self.refresh_live_session();
            }
            CloudAccountCommand::ApplyLiveSessionPolicy { policy } => {
                self.apply_live_session_policy(policy);
            }
            CloudAccountCommand::ApproveLiveSessionParticipant { principal_id } => {
                self.approve_live_session_participant(&principal_id);
            }
            CloudAccountCommand::SetLiveSessionParticipantEditor {
                principal_id,
                editor,
            } => self.set_live_session_participant_editor(&principal_id, editor),
            CloudAccountCommand::RemoveLiveSessionParticipant { principal_id } => {
                self.remove_live_session_participant(&principal_id);
            }
            CloudAccountCommand::EndLiveSession => self.end_live_session(),
            CloudAccountCommand::LeaveLiveSession => self.leave_live_session(),
            CloudAccountCommand::CompleteSignIn { code, state } => {
                self.complete_sign_in(&code, &state);
            }
            CloudAccountCommand::SignInFailed { reason } => {
                if self.pending_sign_in.take().is_some() {
                    self.set_signed_out(Some(reason));
                }
            }
            CloudAccountCommand::LiveRelayAttached { generation } => {
                if let Some(relay) = self
                    .relay
                    .as_mut()
                    .filter(|relay| relay.generation == generation)
                {
                    relay.attached = true;
                    self.relay_retry_at = None;
                    self.relay_retry_attempt = 0;
                    self.set_relay_connected(true);
                }
            }
            CloudAccountCommand::LiveRelayClosed {
                generation,
                closure,
            } => self.on_live_relay_closed(generation, closure),
        }
    }

    fn begin_sign_in(&mut self) {
        if !matches!(self.snapshot.phase, CloudSessionPhase::SignedOut { .. }) {
            return;
        }
        let endpoints = match self.provider_endpoints() {
            Ok(endpoints) => endpoints,
            Err(error) => {
                self.set_signed_out(Some(error.to_string()));
                return;
            }
        };
        let (pkce, state) = match (oidc::pkce_pair(), oidc::state_value()) {
            (Ok(pkce), Ok(state)) => (pkce, state),
            _ => {
                self.set_signed_out(Some("No entropy source for sign-in.".to_owned()));
                return;
            }
        };
        let listener =
            match native_login::LoopbackListener::bind(&self.configuration.loopback_ports) {
                Ok(listener) => listener,
                Err(_) => {
                    self.set_signed_out(Some(
                        "No local sign-in port is free; close other RSpice sign-ins and retry."
                            .to_owned(),
                    ));
                    return;
                }
            };
        let redirect_uri = listener.redirect_uri();
        let url = match oidc::authorization_url(
            &endpoints,
            &self.configuration.oidc_client_id,
            &redirect_uri,
            &state,
            &pkce,
        ) {
            Ok(url) => url,
            Err(error) => {
                self.set_signed_out(Some(error.to_string()));
                return;
            }
        };

        let cancel = Arc::new(AtomicBool::new(false));
        {
            let cancel = Arc::clone(&cancel);
            let commands = self.listener_commands.clone();
            let expected_state = state.clone();
            std::thread::Builder::new()
                .name("rspice-cloud-signin".to_owned())
                .spawn(move || listener.run(expected_state, cancel, commands))
                .expect("spawning the sign-in listener thread");
        }
        self.pending_sign_in = Some(PendingSignIn {
            state,
            verifier: pkce.verifier,
            redirect_uri,
            cancel,
        });
        self.snapshot.phase = CloudSessionPhase::WaitingForBrowser;
        self.snapshot.authorization_url = Some(url.clone());
        self.publish();
        self.open_browser(url);
    }

    fn cancel_sign_in(&mut self) {
        if let Some(pending) = self.pending_sign_in.take() {
            pending.cancel.store(true, Ordering::Relaxed);
            self.set_signed_out(None);
        }
    }

    fn complete_sign_in(&mut self, code: &str, state: &str) {
        let Some(pending) = self.pending_sign_in.take() else {
            return;
        };
        pending.cancel.store(true, Ordering::Relaxed);
        if pending.state != state {
            self.set_signed_out(Some("The sign-in response did not match.".to_owned()));
            return;
        }
        self.snapshot.phase = CloudSessionPhase::ExchangingTokens;
        self.snapshot.authorization_url = None;
        self.publish();

        let endpoints = match self.provider_endpoints() {
            Ok(endpoints) => endpoints,
            Err(error) => {
                self.set_signed_out(Some(error.to_string()));
                return;
            }
        };
        let grant = self.runtime.block_on(oidc::exchange_code(
            &self.http,
            &endpoints,
            &self.configuration.oidc_client_id,
            &pending.redirect_uri,
            code,
            &pending.verifier,
        ));
        match grant {
            Ok(grant) => {
                self.adopt_grant(grant);
                self.snapshot.phase = CloudSessionPhase::Bootstrapping;
                self.publish();
                self.bootstrap();
            }
            Err(error) => self.set_signed_out(Some(error.to_string())),
        }
    }

    fn provider_endpoints(&mut self) -> Result<oidc::ProviderEndpoints, oidc::IdentityError> {
        if let Some(endpoints) = &self.endpoints {
            return Ok(endpoints.clone());
        }
        let endpoints = self.runtime.block_on(oidc::discover(
            &self.http,
            &self.configuration.oidc_issuer,
            self.configuration.development,
        ))?;
        self.endpoints = Some(endpoints.clone());
        Ok(endpoints)
    }

    /// Hold the grant in memory and persist the rotated refresh token.
    fn adopt_grant(&mut self, grant: oidc::TokenGrant) {
        let lifetime = std::time::Duration::from_secs(grant.expires_in);
        self.access = Some(grant.access_token);
        self.refresh_at = Some(std::time::Instant::now() + lifetime.mul_f32(0.6));
        if let Some(refresh_token) = grant.refresh_token {
            self.record.get_or_insert_default().refresh_token = refresh_token;
            self.save_record();
        }
        self.arm_deadline();
    }

    // -- session maintenance -----------------------------------------------

    fn establish_online(&mut self) {
        let Some(refresh_token) = self
            .record
            .as_ref()
            .map(|record| record.refresh_token.clone())
        else {
            // Without a refresh token the session is as long as its access token.
            if self.access.is_some() {
                self.set_signed_out(Some(SESSION_EXPIRED.to_owned()));
            }
            return;
        };
        match self.refresh_tokens(&refresh_token) {
            Ok(()) => self.bootstrap(),
            Err(error) => self.session_not_confirmed(error.into()),
        }
    }

    fn refresh_tokens(&mut self, refresh_token: &str) -> Result<(), oidc::IdentityError> {
        let endpoints = self.provider_endpoints()?;
        let grant = self.runtime.block_on(oidc::refresh_grant(
            &self.http,
            &endpoints,
            &self.configuration.oidc_client_id,
            refresh_token,
        ))?;
        self.adopt_grant(grant);
        Ok(())
    }

    /// Read the account with a fresh access token, and show it.
    fn bootstrap(&mut self) {
        let Some(access) = self.access.clone() else {
            return;
        };
        match self.runtime.block_on(read_account(&self.cloud, &access)) {
            Ok(account) => {
                if let Some(record) = self.record.as_mut() {
                    record.principal = account.principal.clone();
                    record.entitlements = account.entitlements.clone();
                    self.save_record();
                }
                self.principal_id = Some(account.principal_id);
                self.snapshot.show_account(account);
                self.publish();
            }
            Err(failure) => self.session_not_confirmed(failure),
        }
    }

    /// End a session the server says is over; keep any other, and ask again
    /// later.
    fn session_not_confirmed(&mut self, failure: SessionFailure) {
        let phase = failure.held_phase(&self.snapshot.phase);
        let pause = match failure {
            SessionFailure::Ended(reason) => {
                self.set_signed_out(Some(reason.to_owned()));
                return;
            }
            SessionFailure::NoAnswer { retry_after } => retry_after,
            SessionFailure::Unusable(answer) => {
                log::warn!("RSpice Cloud did not confirm the session: {answer}");
                None
            }
        };
        self.snapshot.phase = phase;
        self.refresh_at = Some(std::time::Instant::now() + pause.unwrap_or(OFFLINE_RETRY_PERIOD));
        self.arm_deadline();
        self.publish();
    }

    /// Why nothing can be sent without an access token: no one is signed in,
    /// as `signed_out` says, or the server has not answered yet.
    fn without_access(&self, signed_out: &str) -> String {
        if self.snapshot.signed_in() {
            "RSpice Cloud cannot be reached.".to_owned()
        } else {
            signed_out.to_owned()
        }
    }

    fn on_deadline(&mut self) {
        self.next_deadline = None;
        if let Some((circuit_id, _)) = self.page_poll {
            self.refresh_publications(circuit_id);
        }
        if self.live_session.is_some() {
            self.refresh_live_session();
        }
        if self
            .refresh_at
            .is_some_and(|refresh_at| std::time::Instant::now() >= refresh_at)
        {
            self.establish_online();
        }
        self.arm_deadline();
    }

    /// Wake for whichever comes first: the next refresh, a page or roster
    /// poll, or a relay reconnection.
    fn arm_deadline(&mut self) {
        self.next_deadline = self.refresh_at;
        self.arm_page_poll();
        self.arm_live_session_poll();
        self.arm_live_relay_retry();
    }

    /// Keep the wake-up early enough for a pending page-status poll.
    fn arm_page_poll(&mut self) {
        if self.page_poll.is_some() {
            let poll_at = std::time::Instant::now() + PAGE_POLL_PERIOD;
            self.next_deadline = Some(match self.next_deadline {
                Some(existing) => existing.min(poll_at),
                None => poll_at,
            });
        }
    }

    /// Keep the wake-up early enough for the live-session roster poll.
    fn arm_live_session_poll(&mut self) {
        if self.live_session.is_some() {
            let poll_at = std::time::Instant::now() + LIVE_SESSION_POLL_PERIOD;
            self.next_deadline = Some(match self.next_deadline {
                Some(existing) => existing.min(poll_at),
                None => poll_at,
            });
        }
    }

    /// Keep the wake-up early enough for a pending relay reconnection.
    fn arm_live_relay_retry(&mut self) {
        if self.live_session.is_some()
            && self.relay.is_none()
            && !self.relay_blocked
            && let Some(retry_at) = self.relay_retry_at
        {
            self.next_deadline = Some(match self.next_deadline {
                Some(existing) => existing.min(retry_at),
                None => retry_at,
            });
        }
    }

    // -- publishing ----------------------------------------------------------

    fn publish_snapshot(&mut self, request: &super::PublishRequest) {
        let Some(access) = self.access.clone() else {
            self.snapshot.publish = Some(PublishState::Failed {
                message: self.without_access("Sign in before publishing."),
            });
            self.publish();
            return;
        };
        self.snapshot.publish = Some(PublishState::Publishing);
        self.publish();
        let outcome = self
            .runtime
            .block_on(publish::publish(&self.cloud, &access, request));
        match outcome {
            Ok(receipt) => {
                self.snapshot.publish = Some(PublishState::AwaitingPage {
                    url_path: receipt.url_path.clone(),
                });
                if let Ok(circuit_id) = receipt.circuit_id.parse() {
                    self.page_poll = Some((circuit_id, receipt.url_path.clone()));
                }
                let _ = self
                    .events
                    .send(CloudAccountEvent::PublishCompleted(Box::new(receipt)));
                self.publish();
                if let Some((circuit_id, _)) = self.page_poll {
                    self.refresh_publications(circuit_id);
                }
                self.arm_page_poll();
            }
            Err(error) => {
                self.snapshot.publish = Some(PublishState::Failed {
                    message: error.to_string(),
                });
                self.publish();
            }
        }
    }

    fn refresh_publications(&mut self, circuit_id: uuid::Uuid) {
        let Some(access) = self.access.clone() else {
            return;
        };
        let Some(rows) = self
            .runtime
            .block_on(read_publications(&self.cloud, &access, circuit_id))
        else {
            return;
        };
        if let Some((_, url_path)) = self.page_poll.clone() {
            let status = rows
                .iter()
                .find(|publication| publication.url_path == url_path)
                .map(|publication| publication.page_status.clone());
            match status.as_deref() {
                Some("live") => {
                    self.snapshot.publish = Some(PublishState::Live { url_path });
                    self.page_poll = None;
                }
                Some("failed") => {
                    self.snapshot.publish = Some(PublishState::Failed {
                        message: "The page could not be rendered; the publication was not \
                                  taken live."
                            .to_owned(),
                    });
                    self.page_poll = None;
                }
                _ => {}
            }
        }
        self.snapshot.publications = rows;
        self.publish();
    }

    fn unpublish(&mut self, circuit_id: &str, publication_id: &str) {
        let (Ok(circuit), Ok(publication)) = (
            circuit_id.parse::<uuid::Uuid>(),
            publication_id.parse::<uuid::Uuid>(),
        ) else {
            return;
        };
        let Some(access) = self.access.clone() else {
            return;
        };
        let revoked = self.runtime.block_on(async {
            let token = BearerToken::new(&access).map_err(|_| ())?;
            self.cloud
                .unpublish_circuit_publication(&token, circuit, publication)
                .await
                .map_err(|_| ())
        });
        if revoked.is_ok() {
            self.refresh_publications(circuit);
        }
    }

    // -- live sessions -------------------------------------------------------

    fn start_live_session(&mut self, policy: LiveSessionPolicySummary, circuit_id: Option<&str>) {
        let Some(access) = self.access.clone() else {
            self.snapshot.live_session = Some(LiveSessionState::Failed {
                message: self.without_access("Sign in before going live."),
            });
            self.publish();
            return;
        };
        // The binding is provenance only and grants nothing; a malformed one
        // must not block going live on a local project.
        let circuit = circuit_id.and_then(|raw| raw.parse().ok());
        let create_key = uuid::Uuid::now_v7().to_string();
        let client_instance_id = uuid::Uuid::now_v7();
        self.stop_live_relay();
        self.relay_blocked = false;
        self.snapshot.live_session = Some(LiveSessionState::Starting);
        self.publish();
        let outcome = self.runtime.block_on(create_live_session(
            &self.cloud,
            &access,
            &create_key,
            contract_policy(policy),
            circuit,
            client_instance_id,
        ));
        match outcome {
            Ok(created) => {
                self.live_session = Some(LiveSessionRuntime {
                    session_id: created.session.id,
                    hosting: true,
                    create_key: Some(create_key),
                    client_instance_id,
                    join_code: Some(created.join_code.clone()),
                });
                let summary = live_session_summary(
                    &created.session,
                    self.principal_id,
                    true,
                    Some(created.join_code),
                );
                self.snapshot.live_session = Some(LiveSessionState::Hosting(summary));
                self.publish();
                self.arm_live_session_poll();
                // The creation ticket is single-use and short-lived, minted
                // exactly for this moment: attach the relay with it now.
                self.attach_live_relay(&created.ticket);
            }
            Err(message) => {
                self.snapshot.live_session = Some(LiveSessionState::Failed { message });
                self.publish();
            }
        }
    }

    /// Replay the hosting run's idempotency key: the server rotates the join
    /// code, and an over-age session is superseded by a fresh one instead.
    fn regenerate_live_session_code(&mut self) {
        let Some(runtime) = self.live_session.as_ref() else {
            return;
        };
        if !runtime.hosting {
            return;
        }
        let Some(create_key) = runtime.create_key.clone() else {
            return;
        };
        let client_instance_id = runtime.client_instance_id;
        let Some(access) = self.access.clone() else {
            return;
        };
        let policy = match &self.snapshot.live_session {
            Some(
                LiveSessionState::Hosting(summary)
                | LiveSessionState::AwaitingApproval(summary)
                | LiveSessionState::Participating(summary),
            ) => summary.policy,
            _ => return,
        };
        self.relay_blocked = false;
        let outcome = self.runtime.block_on(create_live_session(
            &self.cloud,
            &access,
            &create_key,
            contract_policy(policy),
            None,
            client_instance_id,
        ));
        match outcome {
            Ok(created) => {
                let superseded = self
                    .live_session
                    .as_ref()
                    .is_some_and(|runtime| runtime.session_id != created.session.id);
                if let Some(runtime) = self.live_session.as_mut() {
                    runtime.session_id = created.session.id;
                    runtime.join_code = Some(created.join_code.clone());
                }
                let mut summary = live_session_summary(
                    &created.session,
                    self.principal_id,
                    true,
                    Some(created.join_code),
                );
                summary.relay_connected = self.relay.as_ref().is_some_and(|relay| relay.attached);
                self.snapshot.live_session = Some(LiveSessionState::Hosting(summary));
                self.publish();
                // A rotation keeps current participants connected, but an
                // over-age session is superseded by a fresh one whose relay
                // room is new; the replay ticket exists for exactly that.
                if superseded || self.relay.is_none() {
                    self.attach_live_relay(&created.ticket);
                }
            }
            Err(message) => self.set_live_notice(message),
        }
    }

    fn join_live_session(&mut self, code: &str) {
        let Some(access) = self.access.clone() else {
            self.snapshot.live_session = Some(LiveSessionState::Failed {
                message: self.without_access("Sign in before joining a live session."),
            });
            self.publish();
            return;
        };
        let client_instance_id = uuid::Uuid::now_v7();
        self.stop_live_relay();
        self.relay_blocked = false;
        self.snapshot.live_session = Some(LiveSessionState::Joining);
        self.publish();
        let outcome = self.runtime.block_on(join_live_session(
            &self.cloud,
            &access,
            code,
            client_instance_id,
        ));
        match outcome {
            Ok(joined) => {
                self.live_session = Some(LiveSessionRuntime {
                    session_id: joined.session.id,
                    hosting: false,
                    create_key: None,
                    client_instance_id,
                    join_code: None,
                });
                let summary = live_session_summary(&joined.session, self.principal_id, false, None);
                let state = if joined.admission == LiveSessionAdmission::Pending {
                    LiveSessionState::AwaitingApproval(summary)
                } else {
                    LiveSessionState::Participating(summary)
                };
                self.snapshot.live_session = Some(state);
                self.publish();
                self.arm_live_session_poll();
                // An admitted join carries its connect ticket; a pending one
                // attaches later, when the roster poll sees the approval.
                if let Some(ticket) = joined.ticket.as_ref() {
                    self.attach_live_relay(ticket);
                }
            }
            Err(message) => {
                self.snapshot.live_session = Some(LiveSessionState::Failed { message });
                self.publish();
            }
        }
    }

    fn refresh_live_session(&mut self) {
        let Some(runtime) = self.live_session.as_ref() else {
            return;
        };
        let session_id = runtime.session_id;
        let Some(access) = self.access.clone() else {
            return;
        };
        let outcome = self
            .runtime
            .block_on(read_live_session(&self.cloud, &access, session_id));
        match outcome {
            Ok(session) => self.publish_live_state_from(&session),
            Err(LiveSessionReadFailure::Gone) => {
                // The server no longer admits us: the session ended, aged
                // out, or we were removed — indistinguishable by design.
                self.stop_live_relay();
                self.relay_blocked = false;
                self.live_session = None;
                self.snapshot.live_session = Some(LiveSessionState::Failed {
                    message: "This live session has ended.".to_owned(),
                });
                self.publish();
            }
            Err(LiveSessionReadFailure::Transient) => {}
        }
    }

    fn apply_live_session_policy(&mut self, policy: LiveSessionPolicySummary) {
        let Some(runtime) = self.live_session.as_ref() else {
            return;
        };
        if !runtime.hosting {
            return;
        }
        let session_id = runtime.session_id;
        let Some(access) = self.access.clone() else {
            return;
        };
        let outcome = self.runtime.block_on(async {
            let token =
                BearerToken::new(&access).map_err(|_| LIVE_SESSION_UNREACHABLE.to_owned())?;
            self.cloud
                .update_live_session_policy(&token, session_id, contract_policy(policy))
                .await
                .map(rspice_cloud_client::CloudResponse::into_body)
                .map_err(|error| live_session_error_message(&error))
        });
        match outcome {
            Ok(session) => self.publish_live_state_from(&session),
            Err(message) => self.set_live_notice(message),
        }
    }

    fn approve_live_session_participant(&mut self, principal_id: &str) {
        self.manage_live_participant(principal_id, LiveParticipantAction::Approve);
    }

    fn set_live_session_participant_editor(&mut self, principal_id: &str, editor: bool) {
        self.manage_live_participant(principal_id, LiveParticipantAction::SetEditor(editor));
    }

    fn remove_live_session_participant(&mut self, principal_id: &str) {
        self.manage_live_participant(principal_id, LiveParticipantAction::Remove);
    }

    fn manage_live_participant(&mut self, principal_id: &str, action: LiveParticipantAction) {
        let Some(runtime) = self.live_session.as_ref() else {
            return;
        };
        if !runtime.hosting {
            return;
        }
        let session_id = runtime.session_id;
        let Ok(participant) = principal_id.parse::<uuid::Uuid>() else {
            return;
        };
        let Some(access) = self.access.clone() else {
            return;
        };
        let outcome = self.runtime.block_on(async {
            let token =
                BearerToken::new(&access).map_err(|_| LIVE_SESSION_UNREACHABLE.to_owned())?;
            let result = match action {
                LiveParticipantAction::Approve => {
                    self.cloud
                        .approve_live_session_participant(&token, session_id, participant)
                        .await
                }
                LiveParticipantAction::SetEditor(editor) => {
                    self.cloud
                        .update_live_session_participant(
                            &token,
                            session_id,
                            participant,
                            &UpdateLiveSessionParticipantRequest {
                                capability: if editor {
                                    LiveSessionCapability::Edit
                                } else {
                                    LiveSessionCapability::View
                                },
                            },
                        )
                        .await
                }
                LiveParticipantAction::Remove => {
                    self.cloud
                        .remove_live_session_participant(&token, session_id, participant)
                        .await
                }
            };
            result
                .map(|_| ())
                .map_err(|error| live_session_error_message(&error))
        });
        match outcome {
            Ok(()) => self.refresh_live_session(),
            Err(message) => self.set_live_notice(message),
        }
    }

    fn end_live_session(&mut self) {
        let Some(runtime) = self.live_session.as_ref() else {
            return;
        };
        if !runtime.hosting {
            return;
        }
        let session_id = runtime.session_id;
        let Some(access) = self.access.clone() else {
            return;
        };
        let outcome = self.runtime.block_on(async {
            let token =
                BearerToken::new(&access).map_err(|_| LIVE_SESSION_UNREACHABLE.to_owned())?;
            self.cloud
                .end_live_session(&token, session_id)
                .await
                .map(|_| ())
                .map_err(|error| live_session_error_message(&error))
        });
        match outcome {
            Ok(()) => {
                self.stop_live_relay();
                self.relay_blocked = false;
                self.live_session = None;
                self.snapshot.live_session = None;
                self.publish();
            }
            Err(message) => self.set_live_notice(message),
        }
    }

    fn leave_live_session(&mut self) {
        let Some(runtime) = self.live_session.as_ref() else {
            return;
        };
        if runtime.hosting {
            return;
        }
        // Guests hold no end authority and the service has no leave route by
        // design: membership is the roster's record, presence leaves with
        // the relay connection.
        self.stop_live_relay();
        self.relay_blocked = false;
        self.live_session = None;
        self.snapshot.live_session = None;
        self.publish();
    }

    /// Rebuild the rendered state from a fresh server projection.
    fn publish_live_state_from(&mut self, session: &LiveSession) {
        let Some(runtime) = self.live_session.as_ref() else {
            return;
        };
        let mut summary = live_session_summary(
            session,
            self.principal_id,
            runtime.hosting,
            runtime.join_code.clone(),
        );
        summary.relay_connected = self.relay.as_ref().is_some_and(|relay| relay.attached);
        let self_pending = self.principal_id.is_some_and(|own| {
            session.participants.iter().any(|participant| {
                participant.principal_id == own
                    && participant.admission == LiveSessionAdmission::Pending
            })
        });
        let state = if runtime.hosting {
            LiveSessionState::Hosting(summary)
        } else if self_pending {
            LiveSessionState::AwaitingApproval(summary)
        } else {
            LiveSessionState::Participating(summary)
        };
        self.snapshot.live_session = Some(state);
        self.publish();
        // Every fresh projection is a chance to (re)attach: a just-approved
        // guest, a healed network, or an elapsed retry pause all pass here.
        self.ensure_live_relay();
    }

    // -- live relay ----------------------------------------------------------

    /// Spawn the relay socket for a freshly minted connect ticket and hand
    /// the workbench its duplex port. Tickets are single-use and short-lived,
    /// so this runs immediately after minting, and the credential travels
    /// only inside the socket thread's subprotocol offer.
    fn attach_live_relay(&mut self, ticket: &LiveSessionTicketProtocol) {
        if let Some(relay) = self.relay.take() {
            let _ = relay.stop.send(());
        }
        self.relay_retry_at = None;
        let Some(client_instance_id) = self
            .live_session
            .as_ref()
            .map(|runtime| runtime.client_instance_id)
        else {
            return;
        };
        let Some((url, origin)) =
            live_relay::relay_endpoint(&self.configuration.api_origin, &ticket.websocket_endpoint)
        else {
            // Unreachable with a validated ticket and release-pinned origin.
            log::warn!("live relay endpoint could not be derived from the release origin");
            self.schedule_live_relay_retry();
            return;
        };
        self.relay_generation += 1;
        let generation = self.relay_generation;
        let (stop, stop_receiver) = tokio::sync::oneshot::channel();
        let (outbound, outbound_receiver) =
            tokio::sync::mpsc::channel(LIVE_RELAY_OUTBOUND_QUEUE_CAPACITY);
        let (inbound_sender, inbound) =
            std::sync::mpsc::sync_channel(LIVE_RELAY_INBOUND_QUEUE_CAPACITY);
        live_relay::spawn(
            live_relay::LiveRelayConnection {
                url,
                origin,
                protocols: live_relay::subprotocol_offer(&ticket.ticket_protocol),
                generation,
            },
            outbound_receiver,
            inbound_sender,
            stop_receiver,
            self.listener_commands.clone(),
            self.repaint.clone(),
        );
        let _ = self.relay_ports.send(LiveRelayPort {
            client_instance_id,
            outbound,
            inbound,
        });
        self.relay = Some(RelayRuntime {
            generation,
            attached: false,
            stop,
        });
        if let Some(repaint) = &self.repaint {
            // Wake the UI so it picks the fresh port up promptly.
            repaint.request_repaint();
        }
    }

    /// Tear down any live socket. The socket thread answers with a `Local`
    /// closure that the generation bookkeeping then ignores.
    fn stop_live_relay(&mut self) {
        if let Some(relay) = self.relay.take() {
            let _ = relay.stop.send(());
        }
        self.relay_retry_at = None;
        self.relay_retry_attempt = 0;
    }

    fn schedule_live_relay_retry(&mut self) {
        let Some(client_instance_id) = self
            .live_session
            .as_ref()
            .map(|runtime| runtime.client_instance_id)
        else {
            self.relay_retry_at = None;
            return;
        };
        let delay = client_retry_delay(self.relay_retry_attempt, client_instance_id);
        self.relay_retry_attempt = self.relay_retry_attempt.saturating_add(1);
        self.relay_retry_at = Some(std::time::Instant::now() + delay);
        self.arm_live_relay_retry();
    }

    /// Attach the relay when the session is admitted and no socket is live.
    /// Reconnections re-mint a single-use ticket through the session-scoped
    /// admitted-participant endpoint. The human join code is never retained
    /// as a reconnect credential; failures use capped per-client jittered
    /// exponential backoff beneath the server's ticket-rate admission gate.
    fn ensure_live_relay(&mut self) {
        if self.relay.is_some() || self.relay_blocked {
            return;
        }
        if !matches!(
            self.snapshot.live_session,
            Some(LiveSessionState::Hosting(_) | LiveSessionState::Participating(_))
        ) {
            return;
        }
        if let Some(retry_at) = self.relay_retry_at
            && std::time::Instant::now() < retry_at
        {
            self.arm_live_relay_retry();
            return;
        }
        let Some(runtime) = self.live_session.as_ref() else {
            return;
        };
        let session_id = runtime.session_id;
        let client_instance_id = runtime.client_instance_id;
        let Some(access) = self.access.clone() else {
            return;
        };
        // Rate-limit before attempting: every attempt is a ticket round-trip.
        self.relay_retry_at = Some(std::time::Instant::now() + LIVE_SESSION_POLL_PERIOD);
        let outcome = self.runtime.block_on(issue_live_session_ticket(
            &self.cloud,
            &access,
            session_id,
            client_instance_id,
        ));
        match outcome {
            Ok(ticket) => self.attach_live_relay(&ticket),
            // A session the server no longer admits surfaces through the
            // roster poll; transient failures retain the session and back off.
            Err(_) => self.schedule_live_relay_retry(),
        }
    }

    /// A socket thread reported its end; only the current socket's report
    /// changes anything.
    fn on_live_relay_closed(&mut self, generation: u64, closure: LiveRelayClosure) {
        if self
            .relay
            .as_ref()
            .is_none_or(|relay| relay.generation != generation)
        {
            return;
        }
        self.relay = None;
        match closure {
            LiveRelayClosure::Local => {}
            LiveRelayClosure::SessionOver { message } => {
                self.relay_retry_at = None;
                self.relay_retry_attempt = 0;
                self.relay_blocked = false;
                self.live_session = None;
                self.snapshot.live_session = Some(LiveSessionState::Failed { message });
                self.publish();
            }
            LiveRelayClosure::Rejected => {
                self.relay_retry_attempt = 0;
                self.relay_blocked = true;
                self.set_relay_connected(false);
                self.set_live_notice("The live connection failed.".to_owned());
            }
            LiveRelayClosure::Interrupted => {
                self.set_relay_connected(false);
                self.schedule_live_relay_retry();
            }
        }
    }

    /// Reflect the socket's health on the rendered summary.
    fn set_relay_connected(&mut self, connected: bool) {
        if let Some(
            LiveSessionState::Hosting(summary)
            | LiveSessionState::AwaitingApproval(summary)
            | LiveSessionState::Participating(summary),
        ) = self.snapshot.live_session.as_mut()
            && summary.relay_connected != connected
        {
            summary.relay_connected = connected;
            self.publish();
        }
    }

    /// Surface a failed host action on the current summary without losing
    /// the session view.
    fn set_live_notice(&mut self, message: String) {
        if let Some(
            LiveSessionState::Hosting(summary)
            | LiveSessionState::AwaitingApproval(summary)
            | LiveSessionState::Participating(summary),
        ) = self.snapshot.live_session.as_mut()
        {
            summary.notice = Some(message);
            self.publish();
        }
    }

    fn sign_out(&mut self) {
        if let Some(pending) = self.pending_sign_in.take() {
            pending.cancel.store(true, Ordering::Relaxed);
        }
        // A hosted session dies with the account session that owns it.
        self.end_live_session();
        // Best-effort server-side cleanup before wiping local state.
        if let (Some(endpoints), Some(record)) = (&self.endpoints, &self.record) {
            self.runtime.block_on(oidc::revoke_refresh_token(
                &self.http,
                endpoints,
                &self.configuration.oidc_client_id,
                &record.refresh_token,
            ));
        }
        self.set_signed_out(None);
    }
}

/// The Console line for a sign-in record this device would not keep.
fn storage_failure(what: &str, error: &dyn std::fmt::Display) -> CloudAccountEvent {
    CloudAccountEvent::StorageFailed(format!("{what}: {error}"))
}

async fn read_publications(
    cloud: &CloudClient,
    access: &str,
    circuit_id: uuid::Uuid,
) -> Option<Vec<PublicationSummary>> {
    let token = BearerToken::new(access).ok()?;
    let mut publications = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let request = match cursor.as_deref() {
            Some(value) => PageRequest::after(PAGE_LIMIT, value).ok()?,
            None => PageRequest::first(PAGE_LIMIT).ok()?,
        };
        let page = cloud
            .list_circuit_publications(&token, circuit_id, request)
            .await
            .ok()?
            .into_body();
        publications.extend(
            page.items
                .into_iter()
                .map(|publication| PublicationSummary {
                    id: publication.id.to_string(),
                    title: publication.title,
                    url_path: publication.url_path,
                    page_status: publish::page_status_str(publication.page_status).to_owned(),
                    published_at: publication.published_at,
                    unpublished_at: publication.unpublished_at,
                }),
        );
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Some(publications)
}

// -- live sessions -------------------------------------------------------------

enum LiveParticipantAction {
    Approve,
    SetEditor(bool),
    Remove,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// Status, one header line and body of an answer.
    type Answer = (u16, &'static str, &'static str);
    /// The connection closes with no answer.
    const HANG_UP: Answer = (0, "", "");
    const GRANT: Answer = (
        200,
        "",
        r#"{"access_token":"access","expires_in":300,"refresh_token":"rotated","token_type":"Bearer"}"#,
    );
    const PRINCIPAL: Answer = (
        200,
        "",
        r#"{"id":"00000000-0000-0000-0000-000000000001","email":"engineer@example.com","display_name":"Example Engineer","created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-01T00:00:00Z"}"#,
    );
    const ENTITLEMENTS: &str = r#"{"items":[{"id":"00000000-0000-0000-0000-000000000002","principal_id":"00000000-0000-0000-0000-000000000001","workspace_id":null,"product":"rspice","plan":"professional","status":"active","features":{"cloud_publishing":true},"valid_from":"2026-08-01T00:00:00Z","valid_until":null,"created_at":"2026-08-01T00:00:00Z"}],"next_cursor":null}"#;

    /// An executor with a stored sign-in, against a stand-in for the identity
    /// provider and the API.
    struct Session {
        executor: Executor,
        record_path: std::path::PathBuf,
        /// What the token endpoint and the API's account answer.
        answers: Arc<Mutex<(Answer, Answer)>>,
        /// Every phase that was shown while a request was on its way.
        shown: Arc<Mutex<Vec<CloudSessionPhase>>>,
    }

    impl Session {
        fn stored() -> Self {
            let (events, event_receiver) = cloud_account_event_mailbox();
            let answers = Arc::new(Mutex::new((GRANT, PRINCIPAL)));
            let shown = Arc::new(Mutex::new(Vec::new()));
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback port");
            let origin = format!("http://{}", listener.local_addr().expect("address"));
            {
                let (origin, answers, shown) = (origin.clone(), answers.clone(), shown.clone());
                std::thread::spawn(move || {
                    for stream in listener.incoming() {
                        let stream = stream.expect("connection");
                        let mut request = BufReader::new(&stream);
                        let mut line = String::new();
                        request.read_line(&mut line).expect("request line");
                        let path = line.split(' ').nth(1).expect("path").to_owned();
                        let mut length = 0;
                        while line != "\r\n" {
                            line.clear();
                            request.read_line(&mut line).expect("header");
                            if let Some(value) =
                                line.to_ascii_lowercase().strip_prefix("content-length:")
                            {
                                length = value.trim().parse().expect("length");
                            }
                        }
                        let mut form = vec![0; length];
                        request.read_exact(&mut form).expect("request body");
                        while let Ok(event) = event_receiver.try_recv() {
                            if let CloudAccountEvent::Snapshot(snapshot) = event {
                                shown.lock().unwrap().push(snapshot.phase);
                            }
                        }
                        let discovery = format!(
                            r#"{{"issuer":"{origin}","authorization_endpoint":"{origin}/auth","token_endpoint":"{origin}/token"}}"#
                        );
                        let (token, principal) = *answers.lock().unwrap();
                        let (status, header, body) = match path.split('?').next().unwrap() {
                            "/.well-known/openid-configuration" => (200, "", discovery.as_str()),
                            "/token" => token,
                            "/api/v1/me" => principal,
                            "/api/v1/entitlements" => (200, "", ENTITLEMENTS),
                            _ => (200, "", r#"{"items":[],"next_cursor":null}"#),
                        };
                        if status != 0 {
                            write!(
                                &stream,
                                "HTTP/1.1 {status} \r\ncontent-type: application/json\r\n{header}\
                                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                                body.len()
                            )
                            .expect("answer");
                        }
                    }
                });
            }
            let configuration = CloudAccountConfig {
                api_origin: origin.clone(),
                object_storage_origin: "http://127.0.0.1:9".to_owned(),
                oidc_issuer: origin,
                oidc_client_id: "rspice-local".to_owned(),
                loopback_ports: Vec::new(),
                development: true,
            };
            let record_path = std::env::temp_dir()
                .join(format!("rspice-cloud-session-{}", uuid::Uuid::new_v4()))
                .join("cloud-session.dat");
            store::save(
                &record_path,
                &store::CloudSessionRecord {
                    refresh_token: "stored".to_owned(),
                    principal: super::super::PrincipalSummary {
                        email: None,
                        display_name: Some("Stored Name".to_owned()),
                    },
                    entitlements: vec![super::super::EntitlementSummary {
                        status: "active".to_owned(),
                        granted_features: vec!["cloud_publishing".to_owned()],
                        valid_until: None,
                    }],
                },
            )
            .expect("stored sign-in");
            let executor = Executor::new(
                configuration.clone(),
                build_client_config(&configuration).expect("loopback endpoints"),
                Some(record_path.clone()),
                std::sync::mpsc::sync_channel(1).0,
                events,
                live_relay_port_mailbox().0,
                None,
            )
            .expect("executor");
            Self {
                executor,
                record_path,
                answers,
                shown,
            }
        }

        fn answer(&self, token: Answer, principal: Answer) {
            *self.answers.lock().unwrap() = (token, principal);
        }

        fn name(&self) -> Option<&str> {
            self.executor
                .snapshot
                .principal
                .as_ref()?
                .display_name
                .as_deref()
        }

        /// Whether the next request waits for about `pause`.
        fn asks_again_after(&self, pause: Duration) -> bool {
            let wait = self
                .executor
                .refresh_at
                .expect("a held session is confirmed again")
                .saturating_duration_since(Instant::now());
            wait <= pause && wait + Duration::from_secs(5) > pause
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.record_path.parent().expect("own directory"));
        }
    }

    /// A stored sign-in outlives a start with no answer, name and features
    /// included, and is confirmed by itself once the server answers. From then
    /// on a refresh shows nothing until it is done.
    #[test]
    fn a_stored_sign_in_waits_for_the_server_and_refreshes_out_of_sight() {
        let mut session = Session::stored();
        session.answer(HANG_UP, PRINCIPAL);
        session.executor.restore();
        assert_eq!(
            *session.shown.lock().unwrap(),
            [CloudSessionPhase::Bootstrapping]
        );
        assert_eq!(session.executor.snapshot.phase, CloudSessionPhase::Offline);
        assert_eq!(session.name(), Some("Stored Name"));
        assert!(
            session
                .executor
                .snapshot
                .cloud_feature_enabled("cloud_publishing")
        );
        assert!(session.asks_again_after(OFFLINE_RETRY_PERIOD));

        session.answer(GRANT, PRINCIPAL);
        session.executor.refresh_at = Some(Instant::now());
        session.executor.on_deadline();
        assert_eq!(session.executor.snapshot.phase, CloudSessionPhase::Active);
        assert_eq!(session.name(), Some("Example Engineer"));
        let record = store::load(&session.record_path).expect("kept sign-in");
        assert_eq!(record.refresh_token, "rotated");
        assert_eq!(
            Some(record.principal),
            session.executor.snapshot.principal.clone()
        );

        session.shown.lock().unwrap().clear();
        session.executor.handle(CloudAccountCommand::Refresh);
        // What the confirmation above left to show, and nothing new.
        assert_eq!(*session.shown.lock().unwrap(), [CloudSessionPhase::Active]);
        assert_eq!(session.executor.snapshot.phase, CloudSessionPhase::Active);
    }

    /// Only a grant the provider calls invalid, or a fresh token the API
    /// refuses, ends a session. Anything else keeps it whole.
    #[test]
    fn only_a_refused_sign_in_ends_a_session() {
        let ended = |reason: &str| CloudSessionPhase::SignedOut {
            last_error: Some(reason.to_owned()),
        };
        let expired = ended(SESSION_EXPIRED);
        let refused = ended("The cloud service no longer accepts this session; sign in again.");
        let retry = OFFLINE_RETRY_PERIOD;
        for (token, principal, phase, pause) in [
            (
                GRANT,
                PRINCIPAL,
                CloudSessionPhase::Active,
                Duration::from_secs(180),
            ),
            (HANG_UP, PRINCIPAL, CloudSessionPhase::Offline, retry),
            (GRANT, HANG_UP, CloudSessionPhase::Offline, retry),
            ((408, "", ""), PRINCIPAL, CloudSessionPhase::Offline, retry),
            (
                (500, "", "<html>"),
                PRINCIPAL,
                CloudSessionPhase::Offline,
                retry,
            ),
            (
                (429, "retry-after: 7\r\n", ""),
                PRINCIPAL,
                CloudSessionPhase::Offline,
                Duration::from_secs(7),
            ),
            (
                GRANT,
                (503, "retry-after: 9\r\n", "<html>"),
                CloudSessionPhase::Offline,
                Duration::from_secs(9),
            ),
            (
                (400, "", r#"{"error":"invalid_client"}"#),
                PRINCIPAL,
                CloudSessionPhase::Active,
                retry,
            ),
            (
                (404, "", "gone"),
                PRINCIPAL,
                CloudSessionPhase::Active,
                retry,
            ),
            (
                (200, "", "not JSON"),
                PRINCIPAL,
                CloudSessionPhase::Active,
                retry,
            ),
            (GRANT, (403, "", "{}"), CloudSessionPhase::Active, retry),
            (GRANT, (200, "", "{}"), CloudSessionPhase::Active, retry),
            (
                (400, "", r#"{"error":"invalid_grant"}"#),
                PRINCIPAL,
                expired,
                retry,
            ),
            (GRANT, (401, "", "{}"), refused, retry),
        ] {
            let mut session = Session::stored();
            session.executor.restore();
            let before = session.executor.snapshot.clone();
            assert_eq!(before.phase, CloudSessionPhase::Active);

            session.answer(token, principal);
            session.executor.handle(CloudAccountCommand::Refresh);
            let case = format!("{token:?} {principal:?}");
            let after = &session.executor.snapshot;
            assert_eq!(after.phase, phase, "{case}");
            assert_eq!(session.record_path.exists(), after.signed_in(), "{case}");
            if after.signed_in() {
                assert_eq!(after.principal, before.principal, "{case}");
                assert_eq!(after.entitlements, before.entitlements, "{case}");
                assert!(session.asks_again_after(pause), "{case}");
            } else {
                assert_eq!(session.executor.refresh_at, None, "{case}");
            }
        }
    }
}
