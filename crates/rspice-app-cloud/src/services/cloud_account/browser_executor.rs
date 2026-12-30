//! Single-threaded browser Cloud account executor.
//!
//! Commands are serialized through one bounded queue and executed with
//! `spawn_local`; no credential ever crosses into the UI snapshot. Access and
//! refresh tokens remain in WebAssembly memory. Only the short-lived PKCE
//! verifier/state pair survives the full-page authorization redirect, in the
//! current tab's `sessionStorage`, and it is deleted before code exchange.

use std::time::Duration;

use crate::time_compat::Instant;

use futures_util::{FutureExt as _, pin_mut, select};
use rspice_cloud_client::CloudClient;

use super::config::CloudAccountConfig;
use super::contract_mapping::{Account, SESSION_EXPIRED, SessionFailure, read_account};
use super::{
    CloudAccountCommand, CloudAccountEvent, CloudAccountEventReceiver, CloudAccountEventSender,
    CloudSessionPhase, CloudSessionSnapshot, client_config, client_retry_delay,
    cloud_account_event_mailbox, oidc,
};
use crate::services::access::Access;

const COMMAND_CAPACITY: usize = 64;
const TICK_PERIOD: Duration = Duration::from_secs(1);
const PKCE_RECORD_MAX_AGE_SECONDS: i64 = 10 * 60;
const MAX_PKCE_RECORD_BYTES: usize = 8 * 1024;
const PKCE_STORAGE_KEY: &str = "rspice.cloud.oidc.pending.v1";
pub(super) fn spawn(
    configuration: CloudAccountConfig,
    shared: Access,
    repaint: Option<egui::Context>,
) -> (
    tokio::sync::mpsc::Sender<CloudAccountCommand>,
    CloudAccountEventReceiver,
) {
    let (commands, command_receiver) = tokio::sync::mpsc::channel(COMMAND_CAPACITY);
    let (events, event_receiver) = cloud_account_event_mailbox();
    wasm_bindgen_futures::spawn_local(async move {
        let Ok(client_config) = client_config(&configuration) else {
            let _ = events.send(CloudAccountEvent::Snapshot(Box::new(
                CloudSessionSnapshot {
                    phase: CloudSessionPhase::SignedOut {
                        last_error: Some("The browser cloud configuration is invalid.".to_owned()),
                    },
                    ..CloudSessionSnapshot::default()
                },
            )));
            return;
        };
        let Ok(cloud) = CloudClient::new(client_config) else {
            return;
        };
        let mut executor = BrowserExecutor {
            configuration,
            http: oidc::BrowserIdentityTransport,
            cloud,
            endpoints: None,
            access: None,
            shared,
            refresh_token: None,
            refresh_at: None,
            auth_retry_seed: uuid::Uuid::now_v7(),
            auth_retry_attempt: 0,
            principal_id: None,
            snapshot: CloudSessionSnapshot::default(),
            events,
            repaint,
        };
        executor.startup().await;
        executor.run(command_receiver).await;
    });
    (commands, event_receiver)
}

struct BrowserExecutor {
    configuration: CloudAccountConfig,
    http: oidc::IdentityHttpClient,
    cloud: CloudClient,
    endpoints: Option<oidc::ProviderEndpoints>,
    access: Option<String>,
    /// Where everything that asks the server beside this takes the token.
    shared: Access,
    refresh_token: Option<String>,
    /// When to ask the server again: in good time before the access token
    /// expires, or once a pause after a failure is over.
    refresh_at: Option<Instant>,
    auth_retry_seed: uuid::Uuid,
    auth_retry_attempt: u32,
    principal_id: Option<uuid::Uuid>,
    snapshot: CloudSessionSnapshot,
    events: CloudAccountEventSender,
    repaint: Option<egui::Context>,
}

impl BrowserExecutor {
    async fn startup(&mut self) {
        match take_browser_callback(&self.configuration) {
            Ok(Some(callback)) => self.complete_callback(callback).await,
            Ok(None) => self.publish(),
            Err(message) => self.set_signed_out(Some(message)),
        }
    }

    async fn run(&mut self, mut commands: tokio::sync::mpsc::Receiver<CloudAccountCommand>) {
        loop {
            let command = commands.recv().fuse();
            let tick = gloo_timers::future::TimeoutFuture::new(
                u32::try_from(TICK_PERIOD.as_millis()).expect("tick fits u32"),
            )
            .fuse();
            pin_mut!(command, tick);
            select! {
                incoming = command => match incoming {
                    Some(command) => self.handle(command).await,
                    None => return,
                },
                () = tick => self.tick().await,
            }
        }
    }

    fn publish(&self) {
        self.shared.put(self.principal_id, self.access.as_deref());
        let _ = self
            .events
            .send(CloudAccountEvent::Snapshot(Box::new(self.snapshot.clone())));
        if let Some(repaint) = &self.repaint {
            repaint.request_repaint();
        }
    }

    fn open_browser(&self, url: String) {
        let _ = self.events.send(CloudAccountEvent::OpenBrowser(url));
        if let Some(repaint) = &self.repaint {
            repaint.request_repaint();
        }
    }

    fn set_signed_out(&mut self, error: Option<String>) {
        self.access = None;
        self.refresh_token = None;
        self.refresh_at = None;
        self.auth_retry_attempt = 0;
        self.principal_id = None;
        self.snapshot = CloudSessionSnapshot {
            phase: CloudSessionPhase::SignedOut { last_error: error },
            ..CloudSessionSnapshot::default()
        };
        self.publish();
    }

    async fn handle(&mut self, command: CloudAccountCommand) {
        match command {
            CloudAccountCommand::SignIn => self.begin_sign_in().await,
            CloudAccountCommand::CancelSignIn => {
                clear_pkce_record();
                self.set_signed_out(None);
            }
            CloudAccountCommand::SignOut => self.sign_out().await,
            CloudAccountCommand::Refresh => self.refresh_online().await,
            CloudAccountCommand::ReadAccount => self.read_account_again().await,
        }
    }

    async fn tick(&mut self) {
        if self
            .refresh_at
            .is_some_and(|refresh_at| Instant::now() >= refresh_at)
        {
            self.refresh_online().await;
        }
    }

    async fn provider_endpoints(&mut self) -> Result<oidc::ProviderEndpoints, oidc::IdentityError> {
        if let Some(endpoints) = &self.endpoints {
            return Ok(endpoints.clone());
        }
        let endpoints = oidc::discover(
            &self.http,
            &self.configuration.oidc_issuer,
            self.configuration.development,
        )
        .await?;
        self.endpoints = Some(endpoints.clone());
        Ok(endpoints)
    }

    async fn begin_sign_in(&mut self) {
        if !matches!(self.snapshot.phase, CloudSessionPhase::SignedOut { .. }) {
            return;
        }
        let endpoints = match self.provider_endpoints().await {
            Ok(endpoints) => endpoints,
            Err(error) => {
                self.set_signed_out(Some(error.to_string()));
                return;
            }
        };
        let (pkce, state) = match (oidc::pkce_pair(), oidc::state_value()) {
            (Ok(pkce), Ok(state)) => (pkce, state),
            _ => {
                self.set_signed_out(Some("No secure entropy source for sign-in.".to_owned()));
                return;
            }
        };
        let url = match oidc::authorization_url(
            &endpoints,
            &self.configuration.oidc_client_id,
            &self.configuration.browser_redirect_uri,
            &state,
            &pkce,
        ) {
            Ok(url) => url,
            Err(error) => {
                self.set_signed_out(Some(error.to_string()));
                return;
            }
        };
        let created_at_unix_seconds = match unix_seconds() {
            Ok(timestamp) => timestamp,
            Err(error) => {
                self.set_signed_out(Some(error));
                return;
            }
        };
        let record = PendingPkceRecord {
            state,
            verifier: pkce.verifier,
            redirect_uri: self.configuration.browser_redirect_uri.clone(),
            created_at_unix_seconds,
        };
        if store_pkce_record(&record).is_err() {
            self.set_signed_out(Some(
                "The browser blocked temporary sign-in storage; allow session storage and retry."
                    .to_owned(),
            ));
            return;
        }
        self.snapshot.phase = CloudSessionPhase::WaitingForBrowser;
        self.snapshot.authorization_url = Some(url.clone());
        self.publish();
        self.open_browser(url);
    }

    async fn complete_callback(&mut self, callback: BrowserCallback) {
        self.snapshot.phase = CloudSessionPhase::ExchangingTokens;
        self.snapshot.authorization_url = None;
        self.publish();
        let endpoints = match self.provider_endpoints().await {
            Ok(endpoints) => endpoints,
            Err(error) => {
                self.set_signed_out(Some(error.to_string()));
                return;
            }
        };
        match oidc::exchange_code(
            &self.http,
            &endpoints,
            &self.configuration.oidc_client_id,
            &callback.redirect_uri,
            &callback.code,
            &callback.verifier,
        )
        .await
        {
            Ok(grant) => {
                self.adopt_grant(grant);
                self.snapshot.phase = CloudSessionPhase::Bootstrapping;
                self.publish();
                self.bootstrap().await;
            }
            Err(error) => self.set_signed_out(Some(error.to_string())),
        }
    }

    fn adopt_grant(&mut self, grant: oidc::TokenGrant) {
        let lifetime = Duration::from_secs(grant.expires_in);
        self.access = Some(grant.access_token);
        self.refresh_at = Some(Instant::now() + lifetime.mul_f32(0.6));
        if let Some(refresh_token) = grant.refresh_token {
            self.refresh_token = Some(refresh_token);
        }
    }

    /// Refresh the tokens and read the account again.
    async fn refresh_online(&mut self) {
        let Some(refresh_token) = self.refresh_token.clone() else {
            // Without a refresh token the session is as long as its access token.
            if self.access.is_some() {
                self.set_signed_out(Some(SESSION_EXPIRED.to_owned()));
            }
            return;
        };
        match self.refresh_tokens(&refresh_token).await {
            Ok(()) => self.bootstrap().await,
            Err(error) => self.session_not_confirmed(error.into()),
        }
    }

    async fn refresh_tokens(&mut self, refresh_token: &str) -> Result<(), oidc::IdentityError> {
        let endpoints = self.provider_endpoints().await?;
        let grant = oidc::refresh_grant(
            &self.http,
            &endpoints,
            &self.configuration.oidc_client_id,
            refresh_token,
        )
        .await?;
        self.adopt_grant(grant);
        Ok(())
    }

    /// Read the account with a fresh access token, and show it.
    async fn bootstrap(&mut self) {
        let Some(access) = self.access.clone() else {
            return;
        };
        match read_account(&self.cloud, &access).await {
            Ok(account) => self.adopt_account(account),
            Err(failure) => self.session_not_confirmed(failure),
        }
    }

    fn adopt_account(&mut self, account: Account) {
        self.auth_retry_attempt = 0;
        self.principal_id = Some(account.principal_id);
        self.snapshot.show_account(account);
        self.publish();
    }

    /// Read the account with the token at hand. When the server refuses the
    /// token, it may only have run out, so a new one is asked for.
    async fn read_account_again(&mut self) {
        let Some(access) = self.access.clone() else {
            return self.refresh_online().await;
        };
        match read_account(&self.cloud, &access).await {
            Ok(account) => self.adopt_account(account),
            Err(SessionFailure::Ended(_)) => self.refresh_online().await,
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
        let backoff = client_retry_delay(self.auth_retry_attempt, self.auth_retry_seed);
        self.auth_retry_attempt = self.auth_retry_attempt.saturating_add(1);
        self.refresh_at = Some(Instant::now() + pause.unwrap_or(backoff));
        self.publish();
    }

    async fn sign_out(&mut self) {
        clear_pkce_record();
        if let (Some(endpoints), Some(refresh_token)) =
            (self.endpoints.clone(), self.refresh_token.clone())
        {
            oidc::revoke_refresh_token(
                &self.http,
                &endpoints,
                &self.configuration.oidc_client_id,
                &refresh_token,
            )
            .await;
        }
        self.set_signed_out(None);
    }
}

fn unix_seconds() -> Result<i64, String> {
    crate::time_compat::checked_unix_epoch()
        .map_err(|error| format!("Cannot timestamp browser sign-in: {error}."))?
        .as_secs()
        .try_into()
        .map_err(|_| "The browser clock exceeds the supported timestamp range.".to_owned())
}

#[derive(serde::Deserialize, serde::Serialize)]
struct PendingPkceRecord {
    state: String,
    verifier: String,
    redirect_uri: String,
    created_at_unix_seconds: i64,
}

struct BrowserCallback {
    code: String,
    verifier: String,
    redirect_uri: String,
}

fn store_pkce_record(record: &PendingPkceRecord) -> Result<(), ()> {
    let storage = session_storage()?;
    let serialized = serde_json::to_string(record).map_err(|_| ())?;
    if serialized.len() > MAX_PKCE_RECORD_BYTES {
        return Err(());
    }
    storage
        .set_item(PKCE_STORAGE_KEY, &serialized)
        .map_err(|_| ())?;
    let reread = storage.get_item(PKCE_STORAGE_KEY).map_err(|_| ())?;
    if reread.as_deref() == Some(serialized.as_str()) {
        Ok(())
    } else {
        Err(())
    }
}

fn clear_pkce_record() {
    if let Ok(storage) = session_storage() {
        let _ = storage.remove_item(PKCE_STORAGE_KEY);
    }
}

fn session_storage() -> Result<web_sys::Storage, ()> {
    web_sys::window()
        .ok_or(())?
        .session_storage()
        .map_err(|_| ())?
        .ok_or(())
}

fn take_browser_callback(
    configuration: &CloudAccountConfig,
) -> Result<Option<BrowserCallback>, String> {
    let window =
        web_sys::window().ok_or_else(|| "The browser window is unavailable.".to_owned())?;
    let current = url::Url::parse(
        &window
            .location()
            .href()
            .map_err(|_| "The browser address is unavailable.".to_owned())?,
    )
    .map_err(|_| "The browser callback address is invalid.".to_owned())?;
    let redirect = url::Url::parse(&configuration.browser_redirect_uri)
        .map_err(|_| "The browser callback configuration is invalid.".to_owned())?;
    if current.origin() != redirect.origin() {
        clear_pkce_record();
        return Err("The browser callback origin does not match this RSpice build.".to_owned());
    }
    if !oidc::is_exact_browser_callback_route(&current, &redirect) {
        return Ok(None);
    }
    let query = oidc::parse_authorization_callback_parameters(current.query());
    let fragment = oidc::parse_authorization_callback_parameters(current.fragment());
    let query_is_oauth = query
        .as_ref()
        .is_ok_and(|parameters| parameters.has_oauth_parameter);
    let fragment_is_oauth = fragment
        .as_ref()
        .is_ok_and(|parameters| parameters.has_oauth_parameter);
    // RSpice navigation also uses query parameters and fragments. A normal
    // route on the registered callback path must remain untouched.
    if query.is_ok() && fragment.is_ok() && !query_is_oauth && !fragment_is_oauth {
        return Ok(None);
    }

    // Once a callback is OAuth-shaped (or too large to classify safely),
    // remove every query/fragment byte before validating it. Duplicate,
    // fragment-delivered, and malformed responses must not survive in browser
    // history merely because they are rejected.
    window
        .history()
        .map_err(|_| "The browser history API is unavailable.".to_owned())?
        .replace_state_with_url(
            &wasm_bindgen::JsValue::NULL,
            "",
            Some(configuration.browser_redirect_uri.as_str()),
        )
        .map_err(|_| {
            "The sign-in callback could not be cleared from browser history.".to_owned()
        })?;
    let (Ok(parameters), Ok(fragment)) = (query, fragment) else {
        clear_pkce_record();
        return Err("The sign-in callback parameters are invalid.".to_owned());
    };
    if fragment.has_oauth_parameter {
        clear_pkce_record();
        return Err("The sign-in callback used an unsupported response transport.".to_owned());
    }
    if parameters.has_duplicate {
        clear_pkce_record();
        return Err("The sign-in callback contained duplicate parameters.".to_owned());
    }

    let storage = session_storage()
        .map_err(|_| "The browser blocked temporary sign-in storage.".to_owned())?;
    let raw = storage
        .get_item(PKCE_STORAGE_KEY)
        .map_err(|_| "The browser blocked temporary sign-in storage.".to_owned())?
        .ok_or_else(|| "This sign-in callback has no matching request.".to_owned())?;
    let _ = storage.remove_item(PKCE_STORAGE_KEY);
    if raw.len() > MAX_PKCE_RECORD_BYTES {
        return Err("The pending sign-in record is invalid.".to_owned());
    }
    let pending: PendingPkceRecord = serde_json::from_str(&raw)
        .map_err(|_| "The pending sign-in record is invalid.".to_owned())?;
    let age = unix_seconds()?.saturating_sub(pending.created_at_unix_seconds);
    let base64url = |value: &str| {
        value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    };
    if !(0..=PKCE_RECORD_MAX_AGE_SECONDS).contains(&age)
        || pending.redirect_uri != configuration.browser_redirect_uri
        || pending.state.len() != 43
        || !base64url(&pending.state)
        || pending.verifier.len() != 64
        || !base64url(&pending.verifier)
    {
        return Err("The pending sign-in request expired or does not match this build.".to_owned());
    }
    let returned_state = parameters
        .state
        .ok_or_else(|| "The sign-in callback omitted its state.".to_owned())?;
    if returned_state.len() > 256 || returned_state != pending.state {
        return Err("The sign-in response did not match this browser tab.".to_owned());
    }
    if parameters.has_error {
        return Err("Sign-in was cancelled in the browser.".to_owned());
    }
    let code = parameters
        .code
        .ok_or_else(|| "The sign-in callback omitted its authorization code.".to_owned())?;
    if code.is_empty() || code.len() > 4096 {
        return Err("The sign-in authorization code is invalid.".to_owned());
    }
    Ok(Some(BrowserCallback {
        code,
        verifier: pending.verifier,
        redirect_uri: pending.redirect_uri,
    }))
}
