//! The cloud contract as both account executors use it.
//!
//! The native and browser executors differ in how they run (a background
//! thread against `spawn_local`), not in what they ask the service or what
//! they make of its answers. The account reads and what a failure says about
//! the session live here once, so the two runtimes cannot drift apart.

use std::time::Duration;

use rspice_cloud_client::{BearerToken, CloudClient, CloudError, ResponseMetadata};

use super::oidc::{IdentityError, is_no_answer};
use super::{CloudSessionPhase, CloudSessionSnapshot, PrincipalSummary};

/// Why a session ended that the identity provider no longer refreshes.
pub(super) const SESSION_EXPIRED: &str = "Your session has expired; sign in again to reconnect.";

/// What a request that failed says about the session it was made in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum SessionFailure {
    /// The server was not reached, or could not serve the request just now.
    /// `retry_after` is how long it asked to be left alone.
    NoAnswer { retry_after: Option<Duration> },
    /// The session is over, and why.
    Ended(&'static str),
    /// An answer that says nothing about the session, in words for the log.
    Unusable(String),
}

impl From<IdentityError> for SessionFailure {
    fn from(error: IdentityError) -> Self {
        match error {
            IdentityError::NoAnswer { retry_after } => Self::NoAnswer { retry_after },
            IdentityError::InvalidGrant => Self::Ended(SESSION_EXPIRED),
            IdentityError::Contract(_) | IdentityError::Rejected => {
                Self::Unusable(error.to_string())
            }
        }
    }
}

/// What the API's answer to a request made with a fresh access token says.
impl From<CloudError> for SessionFailure {
    fn from(error: CloudError) -> Self {
        match error.status() {
            Some(401) => {
                Self::Ended("The cloud service no longer accepts this session; sign in again.")
            }
            Some(status) if !is_no_answer(status) => Self::Unusable(error.to_string()),
            None if !matches!(error, CloudError::Transport { .. }) => {
                Self::Unusable(error.to_string())
            }
            _ => Self::NoAnswer {
                retry_after: error.metadata().and_then(ResponseMetadata::retry_after),
            },
        }
    }
}

impl SessionFailure {
    /// The phase of a session in `phase` that this failure did not end.
    pub(super) fn held_phase(&self, phase: &CloudSessionPhase) -> CloudSessionPhase {
        match self {
            Self::Unusable(_) if *phase == CloudSessionPhase::Active => CloudSessionPhase::Active,
            _ => CloudSessionPhase::Offline,
        }
    }
}

/// The signed-in account as the server states it.
pub(super) struct Account {
    pub principal_id: uuid::Uuid,
    pub principal: PrincipalSummary,
    pub features: Vec<String>,
}

/// Read the signed-in account with a fresh access token.
pub(super) async fn read_account(
    cloud: &CloudClient,
    access: &str,
) -> Result<Account, SessionFailure> {
    let token =
        BearerToken::new(access).map_err(|error| SessionFailure::Unusable(error.to_string()))?;
    let principal = cloud.get_current_principal(&token).await?.into_body();
    let features = cloud.get_entitlements(&token).await?.into_body().features;
    Ok(Account {
        principal_id: principal.id,
        principal: PrincipalSummary {
            email: principal.email,
            display_name: principal.display_name,
        },
        features,
    })
}

impl CloudSessionSnapshot {
    /// Show `account`, which the server stated just now. What is shown of
    /// publications stays.
    pub(super) fn show_account(&mut self, account: Account) {
        self.phase = CloudSessionPhase::Active;
        self.principal = Some(account.principal);
        self.features = account.features;
        self.verified_at = now_rfc3339();
    }
}

fn now_rfc3339() -> Option<String> {
    let since_epoch = crate::time_compat::checked_unix_epoch().ok()?;
    (time::OffsetDateTime::UNIX_EPOCH + since_epoch)
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}
