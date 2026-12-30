#![forbid(unsafe_code)]

//! Transport- and runtime-independent RSpice Cloud HTTP contract.
//!
//! The API serializes these types and every Rust client deserializes the same
//! types. This crate deliberately contains no HTTP client, database, async
//! runtime, platform bindings, credentials, or secret storage.

use std::collections::BTreeMap;

pub use rspice_cloud_domain::{
    CURRENT_SIMULATION_EXECUTION_MANIFEST_VERSION, CURRENT_SIMULATION_REQUEST_DIGEST_VERSION,
    CloudFeature, LEGACY_SIMULATION_EXECUTION_MANIFEST_VERSION, MAX_SIMULATION_ATTEMPTS,
    MAX_SIMULATION_EXECUTION_ARTIFACT_BYTES, MAX_SIMULATION_EXECUTION_ARTIFACTS,
    MAX_SIMULATION_EXECUTION_MANIFEST_BYTES, PublicationVisibility, SimulationExecutionArtifact,
    SimulationExecutionEngine, SimulationExecutionManifest, SimulationExecutionRequest,
    SimulationExecutionRevision, SimulationExecutionRuntimeMode, SimulationRunStatus,
    VERIFIED_ADAPTER_SIMULATION_EXECUTION_MANIFEST_VERSION, is_valid_simulation_execution_manifest,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub use uuid::Uuid;

pub const API_VERSION: &str = "v1";
pub const SERVICE_NAME: &str = "rspice-cloud-api";
/// Prefix for the client-offered, never-selected live-session ticket protocol.
pub const LIVE_SESSION_TICKET_PROTOCOL_PREFIX: &str = "rspice.ticket.";
/// Selected WebSocket subprotocol for ephemeral live-session relays.
pub const LIVE_SESSION_PROTOCOL: &str = "rspice.live-session.v2";

/// Class byte prefixing every live-session relay frame. The relay enforces
/// participant capability by class alone and never interprets payload bytes:
/// viewers send presence and cursor frames, editors add document and
/// run-request frames, and run-status frames are host-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LiveSessionFrameClass {
    Presence = 0,
    Cursor = 1,
    Document = 2,
    RunRequest = 3,
    RunStatus = 4,
}

impl LiveSessionFrameClass {
    /// Decode a frame's leading class byte.
    #[must_use]
    pub const fn from_byte(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Presence),
            1 => Some(Self::Cursor),
            2 => Some(Self::Document),
            3 => Some(Self::RunRequest),
            4 => Some(Self::RunStatus),
            _ => None,
        }
    }
}
/// Random bytes represented by every RSpice capability token.
pub const CAPABILITY_TOKEN_BYTES: usize = 32;
/// Canonical unpadded base64url length of a 256-bit capability token.
pub const CAPABILITY_TOKEN_LENGTH: usize = 43;
const CAPABILITY_TOKEN_FINAL_CHARACTERS: &[u8; 16] = b"AEIMQUYcgkosw048";

/// Returns whether a value is the exact canonical unpadded base64url
/// representation of a 256-bit RSpice capability token.
#[must_use]
pub fn is_canonical_capability_token(value: &str) -> bool {
    value.len() == CAPABILITY_TOKEN_LENGTH
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        && CAPABILITY_TOKEN_FINAL_CHARACTERS
            .contains(&value.as_bytes()[CAPABILITY_TOKEN_LENGTH - 1])
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct BuildInfo {
    pub service: String,
    pub version: String,
    pub source_sha: String,
    pub api_version: String,
}

impl Default for BuildInfo {
    fn default() -> Self {
        Self {
            service: SERVICE_NAME.to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            source_sha: option_env!("RSPICE_BUILD_SHA")
                .unwrap_or("development")
                .to_owned(),
            api_version: API_VERSION.to_owned(),
        }
    }
}

/// What every problem type begins with.
pub const PROBLEM_TYPE_BASE: &str = "https://rspice.app/problems/";

/// RFC 9457 problem details. `title` and `detail` are plain English that an
/// app may show.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProblemDetails {
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub status: u16,
    pub detail: String,
    pub instance: String,
    /// With [`ProblemCode::NewerVersion`]: the newest version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_version: Option<NewerVersion>,
    /// With [`ProblemCode::PageTooLarge`] and [`ProblemCode::AccountFull`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<StorageUse>,
}

impl ProblemDetails {
    /// The problem, when it is one that an app answers in a way of its own.
    #[must_use]
    pub fn code(&self) -> Option<ProblemCode> {
        ProblemCode::from_name(self.kind.strip_prefix(PROBLEM_TYPE_BASE)?)
    }
}

/// The problems of publishing that an app answers in a way of its own.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProblemCode {
    /// 409: someone published a newer version in the meantime.
    NewerVersion,
    /// 403: the person's plan does not include publishing.
    PlanWithoutPublishing,
    /// 413: the page is larger than a page can be.
    PageTooLarge,
    /// 422: the page breaks a rule. `detail` says which one.
    PageNotValid,
    /// 409: an uploaded file is missing, unfinished, expired or used already.
    /// Upload the page again.
    UploadNotUsable,
    /// 429: 100 versions in the last 24 hours. `Retry-After` says when the
    /// next one is possible.
    TooManyVersions,
    /// 409: the only open version. Unpublish the page instead.
    LastVersion,
    /// 413: the account has no room for the file.
    AccountFull,
}

impl ProblemCode {
    const ALL: [Self; 8] = [
        Self::NewerVersion,
        Self::PlanWithoutPublishing,
        Self::PageTooLarge,
        Self::PageNotValid,
        Self::UploadNotUsable,
        Self::TooManyVersions,
        Self::LastVersion,
        Self::AccountFull,
    ];

    /// The last part of the problem's type.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::NewerVersion => "newer-version",
            Self::PlanWithoutPublishing => "plan-without-publishing",
            Self::PageTooLarge => "page-too-large",
            Self::PageNotValid => "page-not-valid",
            Self::UploadNotUsable => "upload-not-usable",
            Self::TooManyVersions => "too-many-versions",
            Self::LastVersion => "last-version",
            Self::AccountFull => "account-full",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|code| code.name() == name)
    }
}

/// The version that another computer published in the meantime.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct NewerVersion {
    pub number: u32,
    pub published_at: String,
}

/// How much is used and how much is allowed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StorageUse {
    /// The size of the page, or what the account's files take now.
    pub used_bytes: u64,
    pub limit_bytes: u64,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct CurrentPrincipal {
    pub id: Uuid,
    pub email: Option<String>,
    pub display_name: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// The paid cloud features the signed-in account holds right now.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Entitlements {
    /// [`CloudFeature`] names. An older client ignores names it does not know.
    pub features: Vec<String>,
    /// When the grant ends; absent for an open-ended grant or no grant.
    pub valid_until: Option<String>,
}

impl Entitlements {
    #[must_use]
    pub fn includes(&self, feature: CloudFeature) -> bool {
        self.features.iter().any(|name| name == feature.as_str())
    }
}

/// Creates a circuit and its initial immutable revision.
#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateCircuitRequest {
    pub title: String,
    pub schema_version: u32,
    pub document: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_ids: Option<Vec<Uuid>>,
}

/// Applies an optimistic-concurrency update to mutable circuit metadata.
#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateCircuitRequest {
    pub expected_row_version: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

/// Creates an immutable successor revision under optimistic concurrency.
#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateCircuitRevisionRequest {
    pub expected_row_version: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_revision_id: Option<Uuid>,
    pub schema_version: u32,
    pub document: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_ids: Option<Vec<Uuid>>,
}

/// Mutable circuit metadata and its current immutable head revision.
#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct Circuit {
    pub id: Uuid,
    pub title: String,
    pub head_revision_id: Option<Uuid>,
    pub row_version: i64,
    pub archived_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// One sealed, content-addressed circuit revision.
#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct CircuitRevision {
    pub id: Uuid,
    pub parent_revision_id: Option<Uuid>,
    pub schema_version: i32,
    pub content_digest_version: i16,
    pub document: Value,
    pub artifact_ids: Vec<Uuid>,
    pub content_sha256: String,
    pub created_at: String,
}

/// A live session's guest capability vocabulary.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveSessionCapability {
    Edit,
    View,
}

/// A participant's admission state in a live session.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveSessionAdmission {
    Pending,
    Admitted,
    Removed,
}

/// Host-declared policy for one live session, set at creation and revisable
/// by the host while the session runs.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LiveSessionPolicy {
    pub default_capability: LiveSessionCapability,
    pub approve_joins: bool,
    pub allow_save_copy: bool,
}

/// Creation request for a live session. The optional circuit reference is
/// provenance only; a session over a local project omits it.
#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct CreateLiveSessionRequest {
    pub policy: LiveSessionPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_instance_id: Option<Uuid>,
}

/// Creation response. `join_code` is returned exactly once and never again;
/// persistence stores only its digest.
#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct CreatedLiveSession {
    pub session: LiveSession,
    pub join_code: String,
    pub ticket: LiveSessionTicketProtocol,
}

/// One participant row as the roster reports it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LiveSessionParticipant {
    pub principal_id: Uuid,
    pub display_name: String,
    pub capability: LiveSessionCapability,
    pub admission: LiveSessionAdmission,
    pub joined_at: String,
}

/// A live session as its host and participants see it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LiveSession {
    pub id: Uuid,
    pub host_principal_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_id: Option<Uuid>,
    pub policy: LiveSessionPolicy,
    pub created_at: String,
    pub participants: Vec<LiveSessionParticipant>,
}

/// Join request: the human-relayable code, exactly as displayed, plus an
/// optional stable client instance identity.
#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct JoinLiveSessionRequest {
    pub join_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_instance_id: Option<Uuid>,
}

/// Re-mints a one-time relay ticket for an already-admitted participant.
/// This session-scoped operation deliberately does not accept a join code:
/// rotating the human code must not strand connected participants or turn
/// that code into a long-lived reconnect credential.
#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateLiveSessionTicketRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_instance_id: Option<Uuid>,
}

/// Join response. A pending admission carries no ticket; the caller polls
/// the session until the host admits them and then joins again.
#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct JoinedLiveSession {
    pub session: LiveSession,
    pub admission: LiveSessionAdmission,
    pub capability: LiveSessionCapability,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<LiveSessionTicketProtocol>,
}

/// Host-applied mid-session policy revision. The new policy governs guests
/// who join after the change; participants already in the roster keep their
/// per-row capability.
#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct UpdateLiveSessionPolicyRequest {
    pub policy: LiveSessionPolicy,
}

/// Host-applied capability change for one participant. The relay applies the
/// change to any connected socket immediately.
#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct UpdateLiveSessionParticipantRequest {
    pub capability: LiveSessionCapability,
}

/// Connect credential for the live-session relay.
///
/// `ticket_protocol` is a short-lived bearer credential for the WebSocket
/// protocol offer. It must never be selected, echoed, persisted, or logged.
#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct LiveSessionTicketProtocol {
    pub protocol: String,
    pub websocket_endpoint: String,
    pub ticket_protocol: String,
    pub client_instance_id: Uuid,
    pub expires_at: String,
}

/// Artifact kinds visible through the customer control plane.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    /// File attached to an immutable circuit revision.
    CircuitAttachment,
    /// Reusable device-model or process-model library.
    ModelLibrary,
    /// Result generated only by a lease-owning simulation worker.
    SimulationResult,
    /// The description or a part of a published page.
    PublicationFile,
}

impl ArtifactKind {
    /// Returns the canonical serialized vocabulary value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CircuitAttachment => "circuit_attachment",
            Self::ModelLibrary => "model_library",
            Self::SimulationResult => "simulation_result",
            Self::PublicationFile => "publication_file",
        }
    }

    /// Parses one canonical serialized vocabulary value.
    #[must_use]
    pub const fn from_wire_name(value: &str) -> Option<Self> {
        match value.as_bytes() {
            b"circuit_attachment" => Some(Self::CircuitAttachment),
            b"model_library" => Some(Self::ModelLibrary),
            b"simulation_result" => Some(Self::SimulationResult),
            b"publication_file" => Some(Self::PublicationFile),
            _ => None,
        }
    }
}

/// Artifact kinds a customer client may upload directly.
///
/// Simulation results are intentionally absent because only a simulation
/// worker may create them after engine output verification.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientUploadArtifactKind {
    /// File attached to an immutable circuit revision.
    CircuitAttachment,
    /// Reusable device-model or process-model library.
    ModelLibrary,
    /// The description or a part of a published page.
    PublicationFile,
}

impl From<ClientUploadArtifactKind> for ArtifactKind {
    fn from(value: ClientUploadArtifactKind) -> Self {
        match value {
            ClientUploadArtifactKind::CircuitAttachment => Self::CircuitAttachment,
            ClientUploadArtifactKind::ModelLibrary => Self::ModelLibrary,
            ClientUploadArtifactKind::PublicationFile => Self::PublicationFile,
        }
    }
}

/// Durable artifact lifecycle state.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactState {
    /// Metadata exists and the checksum-bound object upload may be pending.
    Uploading,
    /// Object size and checksum have been independently verified.
    Available,
    /// Verification permanently rejected the uploaded object.
    Rejected,
    /// Metadata is unavailable and object deletion has been durably queued.
    Deleted,
}

impl ArtifactState {
    /// Parses one canonical serialized vocabulary value.
    #[must_use]
    pub const fn from_wire_name(value: &str) -> Option<Self> {
        match value.as_bytes() {
            b"uploading" => Some(Self::Uploading),
            b"available" => Some(Self::Available),
            b"rejected" => Some(Self::Rejected),
            b"deleted" => Some(Self::Deleted),
            _ => None,
        }
    }
}

/// Checksum-bound request to create a direct object-storage upload session.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateArtifactUploadRequest {
    pub kind: ClientUploadArtifactKind,
    pub file_name: Option<String>,
    pub content_type: String,
    pub content_length: u64,
    pub content_sha256: String,
}

/// Immutable artifact integrity and lifecycle metadata.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct Artifact {
    pub id: Uuid,
    pub kind: ArtifactKind,
    pub state: ArtifactState,
    pub file_name: Option<String>,
    pub content_type: String,
    pub content_length: u64,
    pub content_sha256: String,
    pub verified_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Artifact metadata plus an optional short-lived direct-upload capability.
///
/// The three upload fields are either all populated or all null. They may be
/// null on an exact replay after the immutable upload session has expired, the
/// artifact became terminal, or the caller lost upload authority.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct ArtifactUpload {
    pub artifact: Artifact,
    pub upload_url: Option<String>,
    pub upload_headers: Option<BTreeMap<String, String>>,
    pub upload_expires_at: Option<String>,
}

/// Queues one immutable-revision simulation request.
#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSimulationRunRequest {
    /// Omit to resolve the circuit's sealed head revision transactionally.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision_id: Option<Uuid>,
    /// Versioned solver analysis configuration interpreted by the engine.
    pub analysis: Value,
}

/// Durable customer-visible state and provenance for one remote simulation.
#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct SimulationRun {
    pub id: Uuid,
    pub circuit_id: Uuid,
    pub revision_id: Uuid,
    pub status: SimulationRunStatus,
    pub analysis: Value,
    pub request_digest_version: i16,
    pub request_sha256: String,
    pub queued_at: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub cancellation_requested_at: Option<String>,
    pub execution_manifest: Option<Value>,
    pub result_manifest: Option<Value>,
    pub result_artifact_ids: Vec<Uuid>,
    pub failure_code: Option<String>,
    pub failure_detail: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Characters of [`CreatePublicationRequest::what_changed`].
pub const MAX_WHAT_CHANGED: usize = 200;
/// Characters of [`AnswerPublicationRemovalRequest::text`].
pub const MAX_REMOVAL_ANSWER: usize = 4_000;

/// Characters of a page's address.
pub const PUBLICATION_SLUG_LENGTH: usize = 12;
/// The letters and digits of a page's address, without the ones that are
/// easily taken for another.
pub const PUBLICATION_SLUG_LETTERS: &[u8] = b"23456789abcdefghjkmnpqrstuvwxyz";

/// Whether this can be the part of a page's address after the host.
#[must_use]
pub fn is_publication_slug(value: &str) -> bool {
    value.len() == PUBLICATION_SLUG_LENGTH
        && value
            .bytes()
            .all(|byte| PUBLICATION_SLUG_LETTERS.contains(&byte))
}

/// Makes the address of a new page from a random (version 4) UUID.
///
/// Nobody can guess the address of an unlisted page, so it has to be random.
#[must_use]
pub fn new_publication_slug(random: Uuid) -> String {
    let count = PUBLICATION_SLUG_LETTERS.len() as u128;
    let mut rest = random.as_u128();
    (0..PUBLICATION_SLUG_LENGTH)
        .map(|_| {
            let letter = PUBLICATION_SLUG_LETTERS[(rest % count) as usize];
            rest /= count;
            char::from(letter)
        })
        .collect()
}

/// Publishes a page, or a new version of one.
///
/// RSpice uploads the description and the parts first, each as a
/// [`ClientUploadArtifactKind::PublicationFile`]. A file belongs to one
/// version only.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreatePublicationRequest {
    /// The address of the page. RSpice makes the one of a new page with
    /// [`new_publication_slug`], so that the files of the page can name it.
    pub slug: String,
    /// The newest version the author has seen, or nothing for a new page. When
    /// a newer one is open, the server answers [`ProblemCode::NewerVersion`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_version: Option<u32>,
    pub visibility: PublicationVisibility,
    /// What is new in this version, in the author's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what_changed: Option<String>,
    /// The uploaded description of the page.
    pub description: Uuid,
    /// The uploaded parts, in the order in which the description lists them.
    pub parts: Vec<Uuid>,
}

/// Changes who can find a page.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdatePublicationRequest {
    pub visibility: PublicationVisibility,
}

/// The author's answer to the removal of a page by RSpice.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerPublicationRemovalRequest {
    pub text: String,
}

/// A published page, as its author sees it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Publication {
    /// Twelve letters and digits. They are never used for another page.
    pub slug: String,
    /// The full address of the newest version. `/v2` after it is version 2.
    pub url: String,
    pub visibility: PublicationVisibility,
    pub created_at: String,
    /// When the author took the page down. It cannot come back.
    pub unpublished_at: Option<String>,
    /// Set while RSpice keeps the page down.
    pub removal: Option<PublicationRemoval>,
    /// Every version, newest first, removed ones included.
    pub versions: Vec<PublicationVersion>,
}

impl Publication {
    /// Whether people can open the page.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.unpublished_at.is_none() && self.removal.is_none()
    }

    /// The version that the address without a number shows.
    #[must_use]
    pub fn newest_open_version(&self) -> Option<&PublicationVersion> {
        self.versions
            .iter()
            .find(|version| version.removed_at.is_none())
    }
}

/// Why RSpice took a page down, and whether the author answered.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PublicationRemoval {
    pub removed_at: String,
    /// It continues the sentence "RSpice removed this page, because ...".
    pub reason: String,
    pub answered_at: Option<String>,
}

/// One version of a published page.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PublicationVersion {
    /// 1 for the first version, and one more for each after it.
    pub number: u32,
    pub title: String,
    pub author: String,
    pub summary: Option<String>,
    pub what_changed: Option<String>,
    /// Stored bytes of the description and the parts.
    pub size_bytes: u64,
    pub published_at: String,
    /// When the author removed this version. Its number is not used again.
    pub removed_at: Option<String>,
}

/// Short-lived, self-verifying object-storage download handoff.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct ArtifactDownload {
    /// Immutable artifact identifier bound to the download route.
    pub artifact_id: Uuid,
    /// Immutable artifact classification.
    pub kind: ArtifactKind,
    /// Original optional file name supplied for the artifact.
    pub file_name: Option<String>,
    /// Verified media type recorded for the artifact.
    pub content_type: String,
    /// Exact verified byte length expected from object storage.
    pub content_length: u64,
    /// Lowercase hexadecimal SHA-256 of the exact expected bytes.
    pub content_sha256: String,
    pub download_url: String,
    pub download_expires_at: String,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn new_page_addresses_are_valid_and_differ() {
        let slugs = (0..1000_u128)
            .map(|number| new_publication_slug(Uuid::from_u128(number)))
            .chain([new_publication_slug(Uuid::max())])
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(slugs.len(), 1001);
        assert!(slugs.iter().all(|slug| is_publication_slug(slug)));
    }

    #[test]
    fn problem_details_uses_the_rfc_type_field() {
        let problem = ProblemDetails {
            kind: "https://rspice.app/problems/conflict".to_owned(),
            title: "Conflicting change".to_owned(),
            status: 409,
            detail: "The request conflicts with durable state.".to_owned(),
            instance: "/api/v1/circuits".to_owned(),
            ..ProblemDetails::default()
        };
        assert_eq!(problem.code(), None);
        let value = serde_json::to_value(problem).expect("serialize problem");
        assert_eq!(value["type"], "https://rspice.app/problems/conflict");
        assert!(value.get("kind").is_none());
        assert!(value.get("storage").is_none());

        let full = serde_json::from_value::<ProblemDetails>(json!({
            "type": "https://rspice.app/problems/account-full",
            "title": "Your account is full",
            "status": 413,
            "detail": "",
            "instance": "/api/v1/artifacts",
            "storage": {"used_bytes": 20, "limit_bytes": 20}
        }))
        .expect("problem with an extension member");
        assert_eq!(full.code(), Some(ProblemCode::AccountFull));
        assert_eq!(full.storage.map(|storage| storage.limit_bytes), Some(20));
    }

    #[test]
    fn mutation_requests_reject_unknown_fields() {
        let unknown_circuit = serde_json::from_value::<CreateCircuitRequest>(json!({
            "title": "Precision amplifier",
            "schema_version": 1,
            "document": {},
            "unexpected": true
        }));
        assert!(unknown_circuit.is_err());

        let unknown_artifact = serde_json::from_value::<CreateArtifactUploadRequest>(json!({
            "kind": "model_library",
            "file_name": "models.lib",
            "content_type": "text/plain",
            "content_length": 128,
            "content_sha256": "00".repeat(32),
            "unexpected": true
        }));
        assert!(unknown_artifact.is_err());

        let unknown_simulation = serde_json::from_value::<CreateSimulationRunRequest>(json!({
            "revision_id": Uuid::from_u128(10),
            "analysis": {"kind": "transient", "stop": "1ms"},
            "unexpected": true
        }));
        assert!(unknown_simulation.is_err());
        assert_eq!(
            serde_json::to_value(CreateSimulationRunRequest {
                revision_id: None,
                analysis: json!({"kind": "operating_point"}),
            })
            .expect("serialize simulation command"),
            json!({"analysis": {"kind": "operating_point"}})
        );

        let publish = CreatePublicationRequest {
            slug: "k7q2m9xdab3c".to_owned(),
            after_version: None,
            visibility: PublicationVisibility::Unlisted,
            what_changed: None,
            description: Uuid::from_u128(11),
            parts: vec![Uuid::from_u128(12)],
        };
        let mut publish = serde_json::to_value(publish).expect("serialize publication command");
        assert_eq!(
            publish,
            json!({
                "slug": "k7q2m9xdab3c",
                "visibility": "unlisted",
                "description": Uuid::from_u128(11),
                "parts": [Uuid::from_u128(12)]
            })
        );
        publish["unexpected"] = json!(true);
        assert!(serde_json::from_value::<CreatePublicationRequest>(publish).is_err());

        let unknown_visibility = serde_json::from_value::<UpdatePublicationRequest>(json!({
            "visibility": "private"
        }));
        assert!(unknown_visibility.is_err());

        let artifact = CreateArtifactUploadRequest {
            kind: ClientUploadArtifactKind::ModelLibrary,
            file_name: Some("models.lib".to_owned()),
            content_type: "text/plain".to_owned(),
            content_length: 128,
            content_sha256: "00".repeat(32),
        };
        assert_eq!(
            serde_json::to_value(artifact).expect("serialize artifact command"),
            json!({
                "kind": "model_library",
                "file_name": "models.lib",
                "content_type": "text/plain",
                "content_length": 128,
                "content_sha256": "00".repeat(32)
            })
        );

        let circuit = CreateCircuitRequest {
            title: "Precision amplifier".to_owned(),
            schema_version: 1,
            document: json!({"components": []}),
            artifact_ids: None,
        };
        assert_eq!(
            serde_json::to_value(circuit).expect("serialize circuit command"),
            json!({
                "title": "Precision amplifier",
                "schema_version": 1,
                "document": {"components": []}
            })
        );

        let revision = CreateCircuitRevisionRequest {
            expected_row_version: 2,
            parent_revision_id: None,
            schema_version: 1,
            document: json!({"components": []}),
            artifact_ids: None,
        };
        assert_eq!(
            serde_json::to_value(revision).expect("serialize revision command"),
            json!({
                "expected_row_version": 2,
                "schema_version": 1,
                "document": {"components": []}
            })
        );

        let update = UpdateCircuitRequest {
            expected_row_version: 3,
            title: None,
            archived: Some(true),
        };
        assert_eq!(
            serde_json::to_value(update).expect("serialize circuit update"),
            json!({
                "expected_row_version": 3,
                "archived": true
            })
        );
    }

    #[test]
    fn response_types_tolerate_additive_v1_fields() {
        let principal = serde_json::from_value::<CurrentPrincipal>(json!({
            "id": Uuid::from_u128(5),
            "email": "engineer@rspice.test",
            "display_name": "Engineer",
            "created_at": "2026-07-18T00:00:00Z",
            "updated_at": "2026-07-18T00:00:00Z",
            "future_additive_field": {"ignored": true}
        }))
        .expect("additive response field remains compatible");
        assert_eq!(principal.id, Uuid::from_u128(5));

        let circuit = serde_json::from_value::<Circuit>(json!({
            "id": Uuid::from_u128(8),
            "title": "Precision amplifier",
            "head_revision_id": Uuid::from_u128(10),
            "row_version": 3,
            "archived_at": null,
            "created_at": "2026-07-19T00:00:00Z",
            "updated_at": "2026-07-19T00:01:00Z",
            "future_lock_owner": null
        }))
        .expect("additive circuit response field remains compatible");
        assert_eq!(circuit.id, Uuid::from_u128(8));

        let revision = serde_json::from_value::<CircuitRevision>(json!({
            "id": Uuid::from_u128(10),
            "parent_revision_id": null,
            "schema_version": 1,
            "content_digest_version": 2,
            "document": {"components": []},
            "artifact_ids": [],
            "content_sha256": "00".repeat(32),
            "created_at": "2026-07-19T00:00:00Z",
            "future_solver_compatibility": ["v2"]
        }))
        .expect("additive circuit-revision response field remains compatible");
        assert_eq!(revision.id, Uuid::from_u128(10));
        assert_eq!(revision.content_digest_version, 2);

        let simulation = serde_json::from_value::<SimulationRun>(json!({
            "id": Uuid::from_u128(14),
            "circuit_id": Uuid::from_u128(8),
            "revision_id": Uuid::from_u128(10),
            "status": "succeeded",
            "analysis": {"kind": "transient", "future_tolerance": "default"},
            "request_digest_version": CURRENT_SIMULATION_REQUEST_DIGEST_VERSION,
            "request_sha256": "0a".repeat(32),
            "queued_at": "2026-07-19T00:00:00Z",
            "started_at": "2026-07-19T00:00:01Z",
            "completed_at": "2026-07-19T00:00:02Z",
            "cancellation_requested_at": null,
            "execution_manifest": {
                "protocol_version": 3,
                "engine_protocol_version": 3,
                "attempt": 1,
                "worker_class": "shared",
                "engine": {
                    "name": "rspice-engine",
                    "build": "2026.07.20",
                    "runtime_mode": "self_contained",
                    "adapter_sha256": "ab".repeat(32),
                    "solver_sha256": null,
                    "model_library_sha256": null,
                },
                "revision": {"content_digest_version": 2},
                "request": {"digest_version": 1},
                "artifacts": [],
                "future_host": "isolated",
            },
            "result_manifest": {"format": "rspice-result-v1", "future_index": []},
            "result_artifact_ids": [Uuid::from_u128(15)],
            "failure_code": null,
            "failure_detail": null,
            "created_at": "2026-07-19T00:00:00Z",
            "updated_at": "2026-07-19T00:00:02Z",
            "future_queue_class": "precision",
        }))
        .expect("additive simulation response fields remain compatible");
        assert_eq!(simulation.id, Uuid::from_u128(14));
        assert_eq!(simulation.status, SimulationRunStatus::Succeeded);

        let publication = serde_json::from_value::<Publication>(json!({
            "slug": "k7q2m9xdab3c",
            "url": "https://share.rspice.test/k7q2m9xdab3c",
            "visibility": "public",
            "created_at": "2026-07-19T00:00:00Z",
            "unpublished_at": null,
            "removal": null,
            "versions": [
                {
                    "number": 2,
                    "title": "Precision amplifier",
                    "author": "Ada Moreau",
                    "summary": null,
                    "what_changed": "A faster op-amp",
                    "size_bytes": 128,
                    "published_at": "2026-07-20T00:00:00Z",
                    "removed_at": "2026-07-21T00:00:00Z",
                    "future_version_field": 1,
                },
                {
                    "number": 1,
                    "title": "Precision amplifier",
                    "author": "Ada Moreau",
                    "summary": null,
                    "what_changed": null,
                    "size_bytes": 128,
                    "published_at": "2026-07-19T00:00:00Z",
                    "removed_at": null,
                },
            ],
            "future_page_field": "clear",
        }))
        .expect("additive publication fields remain compatible");
        assert!(is_publication_slug(&publication.slug) && publication.is_open());
        assert_eq!(
            publication
                .newest_open_version()
                .map(|version| version.number),
            Some(1)
        );

        let artifact = serde_json::from_value::<ArtifactUpload>(json!({
            "artifact": {
                "id": Uuid::from_u128(12),
                "kind": "model_library",
                "state": "uploading",
                "file_name": "models.lib",
                "content_type": "text/plain",
                "content_length": 128,
                "content_sha256": "00".repeat(32),
                "verified_at": null,
                "created_at": "2026-07-19T00:00:00Z",
                "updated_at": "2026-07-19T00:00:00Z",
                "future_scanner_state": "pending"
            },
            "upload_url": "https://objects.rspice.test/presigned",
            "upload_headers": {
                "content-type": "text/plain",
                "x-amz-checksum-sha256": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
            },
            "upload_expires_at": "2026-07-19T00:05:00Z",
            "future_transport": "s3"
        }))
        .expect("additive artifact-upload response fields remain compatible");
        assert_eq!(artifact.artifact.id, Uuid::from_u128(12));
        assert_eq!(artifact.artifact.kind, ArtifactKind::ModelLibrary);
        assert_eq!(artifact.artifact.state, ArtifactState::Uploading);
        assert!(artifact.upload_url.is_some());

        assert_eq!(
            ArtifactKind::from_wire_name(ArtifactKind::SimulationResult.as_str()),
            Some(ArtifactKind::SimulationResult)
        );
        assert_eq!(ArtifactKind::from_wire_name("future_kind"), None);
        assert_eq!(
            ArtifactState::from_wire_name("available"),
            Some(ArtifactState::Available)
        );
        assert_eq!(ArtifactState::from_wire_name("future_state"), None);

        let download = serde_json::from_value::<ArtifactDownload>(json!({
            "artifact_id": Uuid::from_u128(12),
            "kind": "model_library",
            "file_name": "models.lib",
            "content_type": "text/plain",
            "content_length": 128,
            "content_sha256": "01".repeat(32),
            "download_url": "https://objects.rspice.test/presigned",
            "download_expires_at": "2026-07-19T00:05:00Z",
            "future_checksum": "ignored"
        }))
        .expect("additive artifact-download response field remains compatible");
        assert_eq!(download.artifact_id, Uuid::from_u128(12));
        assert_eq!(download.download_expires_at, "2026-07-19T00:05:00Z");
    }

    #[test]
    fn capability_tokens_require_canonical_256_bit_base64url() {
        assert!(is_canonical_capability_token(
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
        ));
        assert!(!is_canonical_capability_token("short"));
        assert!(!is_canonical_capability_token(
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA/"
        ));
        assert!(!is_canonical_capability_token(
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAB"
        ));

        for final_character in CAPABILITY_TOKEN_FINAL_CHARACTERS {
            let token = format!(
                "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA{}",
                char::from(*final_character)
            );
            assert!(is_canonical_capability_token(&token));
        }
    }
}
