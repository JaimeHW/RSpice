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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProblemDetails {
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub status: u16,
    pub detail: String,
    pub instance: String,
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
    /// Sealed publication-snapshot document rendered into a public page.
    PublicationSnapshot,
}

impl ArtifactKind {
    /// Returns the canonical serialized vocabulary value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CircuitAttachment => "circuit_attachment",
            Self::ModelLibrary => "model_library",
            Self::SimulationResult => "simulation_result",
            Self::PublicationSnapshot => "publication_snapshot",
        }
    }

    /// Parses one canonical serialized vocabulary value.
    #[must_use]
    pub const fn from_wire_name(value: &str) -> Option<Self> {
        match value.as_bytes() {
            b"circuit_attachment" => Some(Self::CircuitAttachment),
            b"model_library" => Some(Self::ModelLibrary),
            b"simulation_result" => Some(Self::SimulationResult),
            b"publication_snapshot" => Some(Self::PublicationSnapshot),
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
    /// Sealed publication-snapshot document rendered into a public page.
    PublicationSnapshot,
}

impl From<ClientUploadArtifactKind> for ArtifactKind {
    fn from(value: ClientUploadArtifactKind) -> Self {
        match value {
            ClientUploadArtifactKind::CircuitAttachment => Self::CircuitAttachment,
            ClientUploadArtifactKind::ModelLibrary => Self::ModelLibrary,
            ClientUploadArtifactKind::PublicationSnapshot => Self::PublicationSnapshot,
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

/// Creates one immutable public circuit and optional simulation snapshot.
#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreatePublicationRequest {
    /// Verified `publication_snapshot` artifact the public page renders from.
    pub snapshot_artifact_id: Uuid,
    /// Omit to pin the circuit's sealed head at first acceptance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision_id: Option<Uuid>,
    /// Optional succeeded simulation for the selected revision.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simulation_run_id: Option<Uuid>,
    /// Omit to snapshot the circuit title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Omit for an unlisted page: reachable by its address, kept out of search
    /// engines.
    #[serde(default)]
    pub visibility: PublicationVisibility,
    /// Revision inputs explicitly authorized for unauthenticated download.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_artifact_ids: Vec<Uuid>,
}

/// Lists or unlists a published page without changing its address or content.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdatePublicationRequest {
    pub visibility: PublicationVisibility,
}

/// Lifecycle of one publication's rendered public page.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationPageStatus {
    /// The render task is queued or running; the page URL shows a placeholder.
    Preparing,
    /// The immutable page bundle is rendered and served at the page URL.
    Live,
    /// Rendering dead-lettered; the page URL answers not-found until an
    /// operator requeues the render.
    Failed,
}

/// Authenticated management projection for one immutable publication.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct Publication {
    pub id: Uuid,
    pub slug: String,
    pub url_path: String,
    pub circuit_id: Uuid,
    pub revision_id: Uuid,
    pub simulation_run_id: Option<Uuid>,
    pub snapshot_artifact_id: Uuid,
    pub input_artifact_ids: Vec<Uuid>,
    pub title: String,
    pub description: Option<String>,
    pub visibility: PublicationVisibility,
    pub page_status: PublicationPageStatus,
    pub published_at: String,
    pub sealed_at: String,
    pub unpublished_at: Option<String>,
}

/// Immutable succeeded-simulation snapshot disclosed by a publication.
#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct PublishedSimulation {
    pub id: Uuid,
    pub request_digest_version: i16,
    pub request_sha256: String,
    pub execution_manifest: Value,
    pub result_manifest: Value,
    pub artifact_ids: Vec<Uuid>,
}

/// Provenance category for one downloadable publication artifact.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationArtifactCategory {
    Input,
    Result,
}

/// Immutable integrity metadata for a publicly downloadable artifact.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct PublishedArtifact {
    pub id: Uuid,
    pub category: PublicationArtifactCategory,
    pub kind: ArtifactKind,
    pub file_name: Option<String>,
    pub content_type: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Unauthenticated immutable circuit, simulation, and artifact publication.
#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct PublicPublication {
    pub id: Uuid,
    pub slug: String,
    pub url_path: String,
    pub title: String,
    pub description: Option<String>,
    pub circuit_id: Uuid,
    pub revision: PublishedRevision,
    pub simulation: Option<PublishedSimulation>,
    pub downloadable_artifacts: Vec<PublishedArtifact>,
    pub published_at: String,
    pub sealed_at: String,
}

/// Immutable revision projection disclosed by a publication.
#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct PublishedRevision {
    pub id: Uuid,
    pub schema_version: i32,
    pub content_digest_version: i16,
    pub document: Value,
    pub artifact_ids: Vec<Uuid>,
    pub content_sha256: String,
    pub created_at: String,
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
    fn problem_details_uses_the_rfc_type_field() {
        let problem = ProblemDetails {
            kind: "https://rspice.app/problems/conflict".to_owned(),
            title: "Conflicting change".to_owned(),
            status: 409,
            detail: "The request conflicts with durable state.".to_owned(),
            instance: "/api/v1/circuits".to_owned(),
        };
        let value = serde_json::to_value(problem).expect("serialize problem");
        assert_eq!(value["type"], "https://rspice.app/problems/conflict");
        assert!(value.get("kind").is_none());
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

        let unknown_publication = serde_json::from_value::<CreatePublicationRequest>(json!({
            "revision_id": Uuid::from_u128(10),
            "unexpected": true
        }));
        assert!(unknown_publication.is_err());
        assert_eq!(
            serde_json::to_value(CreatePublicationRequest {
                snapshot_artifact_id: Uuid::from_u128(11),
                revision_id: None,
                simulation_run_id: None,
                title: None,
                description: None,
                visibility: PublicationVisibility::Unlisted,
                input_artifact_ids: Vec::new(),
            })
            .expect("serialize publication command"),
            json!({
                "snapshot_artifact_id": Uuid::from_u128(11),
                "visibility": "unlisted"
            })
        );

        assert_eq!(
            serde_json::from_value::<CreatePublicationRequest>(json!({
                "snapshot_artifact_id": Uuid::from_u128(11),
            }))
            .expect("a publication without a visibility")
            .visibility,
            PublicationVisibility::Unlisted
        );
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
            "id": Uuid::from_u128(16),
            "slug": "23456789abcdefghjkmn",
            "url_path": "/c/23456789abcdefghjkmn",
            "circuit_id": Uuid::from_u128(8),
            "revision_id": Uuid::from_u128(10),
            "simulation_run_id": Uuid::from_u128(14),
            "snapshot_artifact_id": Uuid::from_u128(17),
            "input_artifact_ids": [],
            "title": "Precision amplifier",
            "description": "Verified response",
            "visibility": "public",
            "page_status": "live",
            "published_at": "2026-07-19T00:00:00Z",
            "sealed_at": "2026-07-19T00:00:01Z",
            "unpublished_at": null,
            "future_moderation_state": "clear",
        }))
        .expect("additive publication management fields remain compatible");
        assert_eq!(publication.id, Uuid::from_u128(16));
        assert_eq!(publication.page_status, PublicationPageStatus::Live);
        assert_eq!(publication.visibility, PublicationVisibility::Public);

        let public_publication = serde_json::from_value::<PublicPublication>(json!({
            "id": Uuid::from_u128(16),
            "slug": "23456789abcdefghjkmn",
            "url_path": "/c/23456789abcdefghjkmn",
            "title": "Precision amplifier",
            "description": null,
            "circuit_id": Uuid::from_u128(8),
            "revision": {
                "id": Uuid::from_u128(10),
                "schema_version": 1,
                "content_digest_version": 2,
                "document": {"components": [], "future_schema_hint": 2},
                "artifact_ids": [],
                "content_sha256": "00".repeat(32),
                "created_at": "2026-07-19T00:00:00Z",
                "future_revision_field": true
            },
            "simulation": null,
            "downloadable_artifacts": [],
            "published_at": "2026-07-19T00:00:00Z",
            "sealed_at": "2026-07-19T00:00:01Z",
            "future_publication_field": {"ignored": true},
        }))
        .expect("additive public-publication fields remain compatible");
        assert_eq!(public_publication.revision.id, Uuid::from_u128(10));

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
