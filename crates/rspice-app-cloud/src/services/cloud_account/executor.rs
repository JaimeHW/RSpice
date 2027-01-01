//! Background executor for the cloud account session (native).
//!
//! One thread owns every credential and network interaction: the OIDC tokens,
//! the typed cloud client, the protected session record, and the account
//! reads. The UI thread only ever receives owned [`CloudSessionSnapshot`]
//! values, so no token or cloud DTO can leak into rendered or persisted
//! application state.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};

use rspice_cloud_client::{ClientConfig, CloudClient};

use super::config::CloudAccountConfig;
use super::contract_mapping::{Account, SESSION_EXPIRED, SessionFailure, read_account};
use super::{
    CloudAccountCommand, CloudAccountEvent, CloudAccountEventReceiver, CloudAccountEventSender,
    CloudSessionPhase, CloudSessionSnapshot, client_config, cloud_account_event_mailbox,
    native_login, oidc, store,
};
use crate::services::access::Access;

/// Idle loop period when nothing is scheduled.
const IDLE_PERIOD: std::time::Duration = std::time::Duration::from_secs(3600);
/// Retry period while the server does not confirm the session, when it names
/// none itself.
const OFFLINE_RETRY_PERIOD: std::time::Duration = std::time::Duration::from_secs(120);
/// UI commands are always finite. The executor's network operations have
/// deadlines, while the UI keeps a further small non-blocking overflow queue.
const COMMAND_CAPACITY: usize = 64;
/// Spawn the executor thread; it restores any stored session immediately.
pub(super) fn spawn(
    configuration: CloudAccountConfig,
    shared: Access,
    repaint: Option<egui::Context>,
) -> (SyncSender<CloudAccountCommand>, CloudAccountEventReceiver) {
    let (command_sender, command_receiver) = std::sync::mpsc::sync_channel(COMMAND_CAPACITY);
    let (event_sender, event_receiver) = cloud_account_event_mailbox();
    let listener_commands = command_sender.clone();
    std::thread::Builder::new()
        .name("rspice-cloud-account".to_owned())
        .spawn(move || {
            run(
                configuration,
                shared,
                repaint,
                command_receiver,
                listener_commands,
                event_sender,
            );
        })
        .expect("spawning the cloud account executor thread");
    (command_sender, event_receiver)
}

fn run(
    configuration: CloudAccountConfig,
    shared: Access,
    repaint: Option<egui::Context>,
    commands: Receiver<CloudAccountCommand>,
    listener_commands: SyncSender<CloudAccountCommand>,
    events: CloudAccountEventSender,
) {
    let client_config = match client_config(&configuration) {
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
        shared,
        client_config,
        store::record_path(),
        listener_commands,
        events,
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

struct PendingSignIn {
    state: String,
    verifier: String,
    redirect_uri: String,
    cancel: Arc<AtomicBool>,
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
    /// Where everything that asks the server beside this takes the token.
    shared: Access,
    /// When to ask the server again: in good time before the access token
    /// expires, or once a pause after a failure is over.
    refresh_at: Option<std::time::Instant>,
    pending_sign_in: Option<PendingSignIn>,
    principal_id: Option<uuid::Uuid>,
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
        shared: Access,
        client_config: ClientConfig,
        record_path: Option<std::path::PathBuf>,
        listener_commands: SyncSender<CloudAccountCommand>,
        events: CloudAccountEventSender,
        repaint: Option<egui::Context>,
    ) -> Option<Self> {
        Some(Self {
            http: oidc::identity_http_client(configuration.development)?,
            cloud: CloudClient::new(client_config).ok()?,
            configuration,
            endpoints: None,
            record: record_path.as_deref().and_then(store::load),
            record_path,
            access: None,
            shared,
            refresh_at: None,
            pending_sign_in: None,
            principal_id: None,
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
        self.shared.put(self.principal_id, self.access.as_deref());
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
        self.principal_id = None;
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
        self.principal_id = record.account;
        self.snapshot = CloudSessionSnapshot {
            phase: CloudSessionPhase::Bootstrapping,
            principal: Some(record.principal.clone()),
            features: record.features.clone(),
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
            CloudAccountCommand::ReadAccount => self.read_account_again(),
            CloudAccountCommand::CompleteSignIn { code, state } => {
                self.complete_sign_in(&code, &state);
            }
            CloudAccountCommand::SignInFailed { reason } => {
                if self.pending_sign_in.take().is_some() {
                    self.set_signed_out(Some(reason));
                }
            }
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
            Ok(account) => self.adopt_account(account),
            Err(failure) => self.session_not_confirmed(failure),
        }
    }

    fn adopt_account(&mut self, account: Account) {
        if let Some(record) = self.record.as_mut() {
            record.account = Some(account.principal_id);
            record.principal = account.principal.clone();
            record.features = account.features.clone();
            self.save_record();
        }
        self.principal_id = Some(account.principal_id);
        self.snapshot.show_account(account);
        self.publish();
    }

    /// Read the account with the token at hand. When the server refuses the
    /// token, it may only have run out, so a new one is asked for.
    fn read_account_again(&mut self) {
        let read = (self.access.as_deref())
            .map(|access| self.runtime.block_on(read_account(&self.cloud, access)));
        match read {
            Some(Ok(account)) => self.adopt_account(account),
            Some(Err(SessionFailure::Ended(_))) | None => self.establish_online(),
            Some(Err(failure)) => self.session_not_confirmed(failure),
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

    fn on_deadline(&mut self) {
        self.next_deadline = None;
        if self
            .refresh_at
            .is_some_and(|refresh_at| std::time::Instant::now() >= refresh_at)
        {
            self.establish_online();
        }
        self.arm_deadline();
    }

    /// Wake for the next refresh.
    fn arm_deadline(&mut self) {
        self.next_deadline = self.refresh_at;
    }

    fn sign_out(&mut self) {
        if let Some(pending) = self.pending_sign_in.take() {
            pending.cancel.store(true, Ordering::Relaxed);
        }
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
    const ACCOUNT: uuid::Uuid = uuid::Uuid::from_u128(1);
    const PRINCIPAL: Answer = (
        200,
        "",
        r#"{"id":"00000000-0000-0000-0000-000000000001","email":"engineer@example.com","display_name":"Example Engineer","created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-01T00:00:00Z"}"#,
    );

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
                            _ => (
                                200,
                                "",
                                r#"{"features":["cloud_publishing"],"valid_until":null}"#,
                            ),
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
                pages_origin: String::new(),
                development: true,
            };
            let record_path = std::env::temp_dir()
                .join(format!("rspice-cloud-session-{}", uuid::Uuid::new_v4()))
                .join("cloud-session.dat");
            store::save(
                &record_path,
                &store::CloudSessionRecord {
                    refresh_token: "stored".to_owned(),
                    account: Some(ACCOUNT),
                    principal: super::super::PrincipalSummary {
                        email: None,
                        display_name: Some("Stored Name".to_owned()),
                    },
                    features: vec!["cloud_publishing".to_owned()],
                },
            )
            .expect("stored sign-in");
            let executor = Executor::new(
                configuration.clone(),
                Access::default(),
                client_config(&configuration).expect("loopback endpoints"),
                Some(record_path.clone()),
                std::sync::mpsc::sync_channel(1).0,
                events,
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
        let signed_in = session.executor.shared.now().expect("still signed in");
        assert_eq!(signed_in.account, Some(ACCOUNT));
        assert!(signed_in.token.is_none());

        session.answer(GRANT, PRINCIPAL);
        session.executor.refresh_at = Some(Instant::now());
        session.executor.on_deadline();
        assert_eq!(session.executor.snapshot.phase, CloudSessionPhase::Active);
        let signed_in = session.executor.shared.now().expect("still signed in");
        assert!(signed_in.token.is_some());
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
                assert_eq!(after.features, before.features, "{case}");
                assert!(session.asks_again_after(pause), "{case}");
            } else {
                assert_eq!(session.executor.refresh_at, None, "{case}");
            }
        }
    }
}
