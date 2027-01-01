#![forbid(unsafe_code)]

//! Transport- and runtime-independent RSpice Cloud HTTP contract.
//!
//! The API serializes these types and every Rust client deserializes the same
//! types. This crate deliberately contains no HTTP client, database, async
//! runtime, platform bindings, credentials, or secret storage.

mod live;

use std::collections::BTreeMap;

pub use live::{
    DeliveredLiveFrame, LIVE_CLOSE_LEFT, LIVE_SESSION_PROTOCOL,
    LIVE_SESSION_TICKET_PROTOCOL_PREFIX, LiveArrival, LiveFrameClass, LiveRole, SentLiveFrame,
};

pub use rspice_cloud_domain::{CloudFeature, PublicationVisibility};
use serde::{Deserialize, Serialize};
pub use uuid::Uuid;

pub const API_VERSION: &str = "v1";
pub const SERVICE_NAME: &str = "rspice-cloud-api";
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
    /// With [`ProblemCode::NewerSave`]: the newest version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_save: Option<NewerSave>,
    /// With [`ProblemCode::PageTooLarge`] and [`ProblemCode::AccountFull`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<StorageUse>,
    /// With [`ProblemCode::AccountFull`]: how much more the request needs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needed_bytes: Option<u64>,
}

impl ProblemDetails {
    /// The problem, when it is one that an app answers in a way of its own.
    #[must_use]
    pub fn code(&self) -> Option<ProblemCode> {
        ProblemCode::from_name(self.kind.strip_prefix(PROBLEM_TYPE_BASE)?)
    }
}

/// The problems of publishing and saving that an app answers in a way of its
/// own.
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
    /// 413: the account has no room for the file, or for the files of a version
    /// of a project.
    AccountFull,
    /// 403: the person's plan does not include cloud saves. What they saved can
    /// still be opened and deleted.
    PlanWithoutCloudSaves,
    /// 409: the project has a newer version than the one the save follows.
    NewerSave,
}

impl ProblemCode {
    const ALL: [Self; 10] = [
        Self::NewerVersion,
        Self::PlanWithoutPublishing,
        Self::PageTooLarge,
        Self::PageNotValid,
        Self::UploadNotUsable,
        Self::TooManyVersions,
        Self::LastVersion,
        Self::AccountFull,
        Self::PlanWithoutCloudSaves,
        Self::NewerSave,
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
            Self::PlanWithoutCloudSaves => "plan-without-cloud-saves",
            Self::NewerSave => "newer-save",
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

/// The version of a project that was saved in the meantime.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct NewerSave {
    pub number: u32,
    /// The computer that saved it.
    pub computer: String,
    pub saved_at: String,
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

/// Creation request for a live session.
#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct CreateLiveSessionRequest {
    pub policy: LiveSessionPolicy,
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

/// What an uploaded file is for.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    /// The description or a part of a published page.
    PublicationFile,
    /// A file of a saved project, or a part of one.
    ProjectFile,
}

impl ArtifactKind {
    /// Returns the canonical serialized vocabulary value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PublicationFile => "publication_file",
            Self::ProjectFile => "project_file",
        }
    }

    /// Parses one canonical serialized vocabulary value.
    #[must_use]
    pub const fn from_wire_name(value: &str) -> Option<Self> {
        match value.as_bytes() {
            b"publication_file" => Some(Self::PublicationFile),
            b"project_file" => Some(Self::ProjectFile),
            _ => None,
        }
    }
}

/// The most bytes of one uploaded file. The way to the server lets through
/// 100 MB at once, so RSpice cuts a larger file into parts.
pub const MAX_ARTIFACT_BYTES: u64 = 95 * 1024 * 1024;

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
    pub kind: ArtifactKind,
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
/// [`ArtifactKind::PublicationFile`]. A file belongs to one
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

/// Characters of a project's name.
pub const MAX_PROJECT_NAME: usize = 200;
/// Characters of the name of a computer.
pub const MAX_COMPUTER_NAME: usize = 120;
/// Bytes of the picture of a version.
pub const MAX_PREVIEW_BYTES: u64 = 1024 * 1024;
/// The name of the picture of a version among its files.
pub const PREVIEW_NAME: &str = "preview";
/// Bytes of the name of a file.
const MAX_FILE_NAME_BYTES: usize = 255;
/// Bytes of the path of a linked file.
const MAX_LINKED_PATH_BYTES: usize = 1024;

/// What a file of a saved project is.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectFileRole {
    /// The project itself. Every version has exactly one.
    Project,
    /// Results of a run.
    Results,
    /// A file beside the project file, or in a folder there, that the project
    /// reads: a model, a library or data.
    Linked,
    /// A picture of the version, to show what it is without opening it. A
    /// version has one at most.
    Preview,
}

impl ProjectFileRole {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Results => "results",
            Self::Linked => "linked",
            Self::Preview => "preview",
        }
    }

    #[must_use]
    pub fn from_wire_name(value: &str) -> Option<Self> {
        match value {
            "project" => Some(Self::Project),
            "results" => Some(Self::Results),
            "linked" => Some(Self::Linked),
            "preview" => Some(Self::Preview),
            _ => None,
        }
    }

    /// Whether a file of this role can have this name. The name of a linked
    /// file is its path from the folder of the project file, with `/` between
    /// the folders. No name leads out of the folder it belongs to.
    #[must_use]
    pub fn allows_name(self, name: &str) -> bool {
        let one = |name: &str| {
            !matches!(name, "" | "." | "..")
                && name.len() <= MAX_FILE_NAME_BYTES
                && name.trim() == name
                // A colon leads to another place on Windows.
                && !name.contains(['/', '\\', ':'])
                && !name.chars().any(char::is_control)
        };
        match self {
            Self::Project | Self::Results => one(name),
            Self::Linked => name.len() <= MAX_LINKED_PATH_BYTES && name.split('/').all(one),
            Self::Preview => name == PREVIEW_NAME,
        }
    }

    /// The role that stands for the folder of a file of this role. Linked files
    /// lie with the project file, all others apart. Two files of one folder
    /// cannot have the same name.
    #[must_use]
    pub const fn folder(self) -> Self {
        match self {
            Self::Linked => Self::Project,
            other => other,
        }
    }

    /// Whether a file of this role can have this many parts. An empty file has
    /// none, and only a linked file can be empty.
    #[must_use]
    pub const fn allows_part_count(self, count: usize) -> bool {
        match self {
            Self::Project | Self::Results => count > 0,
            Self::Linked => true,
            Self::Preview => count == 1,
        }
    }

    /// The most bytes of a part of a file of this role.
    #[must_use]
    pub const fn max_part_bytes(self) -> u64 {
        match self {
            Self::Preview => MAX_PREVIEW_BYTES,
            Self::Project | Self::Results | Self::Linked => MAX_ARTIFACT_BYTES,
        }
    }
}

/// Saves a version of a project.
///
/// RSpice sends this first. When the server does not have all the files, it
/// saves nothing and answers which ones are missing. RSpice uploads these, each
/// as a [`ArtifactKind::ProjectFile`], and sends the same request again.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SaveProjectRequest {
    /// The newest version this computer knows, or nothing for a project that is
    /// not in the cloud. When there is a newer one, the server answers
    /// [`ProblemCode::NewerSave`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_version: Option<u32>,
    /// The name of a project that is not in the cloud, and nothing otherwise.
    /// [`RenameProjectRequest`] changes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The name of this computer.
    pub computer: String,
    pub files: Vec<ProjectFile>,
}

/// A file of a project. The server does not open it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectFile {
    pub role: ProjectFileRole,
    /// See [`ProjectFileRole::allows_name`] and [`ProjectFileRole::folder`].
    pub name: String,
    /// The file, cut into parts of at most
    /// [`ProjectFileRole::max_part_bytes`]. An empty linked file has none.
    pub parts: Vec<ProjectFilePart>,
}

/// A part of a file of a project.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectFilePart {
    /// 64 lowercase hexadecimal digits.
    pub sha256: String,
    pub size_bytes: u64,
}

/// The answer to [`SaveProjectRequest`]: the new version, or what to upload
/// first.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SaveProjectAnswer {
    pub saved: Option<ProjectVersion>,
    /// The digests of the parts that the server does not have. Empty when the
    /// version is saved.
    pub missing: Vec<String>,
}

/// Goes back to an earlier version by saving its files once more as the newest
/// version. Nothing is lost.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreProjectVersionRequest {
    /// The newest version this computer knows.
    pub after_version: u32,
    /// The name of this computer.
    pub computer: String,
}

/// Gives a project another name.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RenameProjectRequest {
    pub name: String,
}

/// A project in the cloud, as its owner sees it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Project {
    /// RSpice makes it. It is written in the project file.
    pub id: Uuid,
    pub name: String,
    pub created_at: String,
    pub newest: ProjectVersion,
    /// How many versions there are.
    pub versions: u32,
    /// What all versions take together. A file that several of them share
    /// counts once.
    pub stored_bytes: u64,
    /// What deleting the project frees. It is less than `stored_bytes` when
    /// another project has some of the same files.
    pub frees_bytes: u64,
}

/// One version of a project in the cloud.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProjectVersion {
    /// 1 for the first version, and one more for each after it.
    pub number: u32,
    pub saved_at: String,
    /// The computer that saved it.
    pub computer: String,
    /// When the version that this one repeats was saved, if someone went back
    /// to that one.
    pub same_as: Option<String>,
    pub with_results: bool,
    /// The size of its files.
    pub size_bytes: u64,
    /// What deleting it frees. Nothing for the newest version, which can only
    /// be deleted with the project.
    pub frees_bytes: Option<u64>,
    /// Its picture, if it was saved with one.
    pub preview: Option<StoredProjectFilePart>,
}

/// A version of a project with its files, to open it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProjectVersionFiles {
    pub version: ProjectVersion,
    pub files: Vec<StoredProjectFile>,
}

/// A file of a version of a project.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StoredProjectFile {
    pub role: ProjectFileRole,
    pub name: String,
    /// The parts, in their order. An empty file has none.
    pub parts: Vec<StoredProjectFilePart>,
}

/// A part of a file, as it is stored.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StoredProjectFilePart {
    /// The uploaded file to download.
    pub artifact_id: Uuid,
    pub sha256: String,
    pub size_bytes: u64,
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
            instance: "/api/v1/publications".to_owned(),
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
        let unknown_artifact = serde_json::from_value::<CreateArtifactUploadRequest>(json!({
            "kind": "publication_file",
            "file_name": "part-1.bin",
            "content_type": "application/octet-stream",
            "content_length": 128,
            "content_sha256": "00".repeat(32),
            "unexpected": true
        }));
        assert!(unknown_artifact.is_err());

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
            kind: ArtifactKind::PublicationFile,
            file_name: Some("part-1.bin".to_owned()),
            content_type: "application/octet-stream".to_owned(),
            content_length: 128,
            content_sha256: "00".repeat(32),
        };
        assert_eq!(
            serde_json::to_value(artifact).expect("serialize artifact command"),
            json!({
                "kind": "publication_file",
                "file_name": "part-1.bin",
                "content_type": "application/octet-stream",
                "content_length": 128,
                "content_sha256": "00".repeat(32)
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
                "kind": "publication_file",
                "state": "uploading",
                "file_name": "part-1.bin",
                "content_type": "application/octet-stream",
                "content_length": 128,
                "content_sha256": "00".repeat(32),
                "verified_at": null,
                "created_at": "2026-07-19T00:00:00Z",
                "updated_at": "2026-07-19T00:00:00Z",
                "future_scanner_state": "pending"
            },
            "upload_url": "https://objects.rspice.test/presigned",
            "upload_headers": {
                "content-type": "application/octet-stream",
                "x-amz-checksum-sha256": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
            },
            "upload_expires_at": "2026-07-19T00:05:00Z",
            "future_transport": "s3"
        }))
        .expect("additive artifact-upload response fields remain compatible");
        assert_eq!(artifact.artifact.id, Uuid::from_u128(12));
        assert_eq!(artifact.artifact.kind, ArtifactKind::PublicationFile);
        assert_eq!(artifact.artifact.state, ArtifactState::Uploading);
        assert!(artifact.upload_url.is_some());

        assert_eq!(
            ArtifactKind::from_wire_name(ArtifactKind::PublicationFile.as_str()),
            Some(ArtifactKind::PublicationFile)
        );
        assert_eq!(ArtifactKind::from_wire_name("future_kind"), None);
        assert_eq!(
            ArtifactState::from_wire_name("available"),
            Some(ArtifactState::Available)
        );
        assert_eq!(ArtifactState::from_wire_name("future_state"), None);

        let download = serde_json::from_value::<ArtifactDownload>(json!({
            "artifact_id": Uuid::from_u128(12),
            "kind": "publication_file",
            "file_name": "part-1.bin",
            "content_type": "application/octet-stream",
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
