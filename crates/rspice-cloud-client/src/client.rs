use std::{convert::Infallible, fmt, future::ready, time::Duration};

#[cfg(not(target_arch = "wasm32"))]
use futures_util::StreamExt as _;
use http::{
    HeaderMap, Method, StatusCode,
    header::{ACCEPT, CONTENT_TYPE, LOCATION, RETRY_AFTER},
};
use reqwest::RequestBuilder;
use rspice_cloud_contract::{
    API_VERSION, AnswerPublicationRemovalRequest, Artifact, ArtifactDownload, ArtifactState,
    ArtifactUpload, BuildInfo, CreateArtifactUploadRequest, CreateLiveSessionRequest,
    CreateLiveSessionTicketRequest, CreatePublicationRequest, CreatedLiveSession, CurrentPrincipal,
    Entitlements, JoinLiveSessionRequest, JoinedLiveSession, LiveSession, LiveSessionPolicy,
    LiveSessionTicketProtocol, Page, ProblemDetails, Project, ProjectVersion, ProjectVersionFiles,
    Publication, RenameProjectRequest, RestoreProjectVersionRequest, SaveProjectAnswer,
    SaveProjectRequest, StorageUse, StoredProjectFilePart, UpdateLiveSessionParticipantRequest,
    UpdateLiveSessionPolicyRequest, UpdatePublicationRequest, Uuid,
};
use serde::{Serialize, de::DeserializeOwned};
use url::Url;

#[cfg(not(target_arch = "wasm32"))]
use crate::error::map_transport;
use crate::{
    BearerToken, ClientConfig, CloudError, IdempotencyKey, PageRequest, ProtocolFailure,
    ResponseMetadata, TransportFailure,
    artifacts::{
        valid_artifact, valid_artifact_download, valid_artifact_list, valid_artifact_upload,
    },
    identity::{valid_build_info, valid_current_principal, valid_entitlements},
    live_sessions::{
        joined_session_is_coherent, valid_join_code, valid_live_session, valid_live_session_ticket,
    },
    pagination::valid_page_shape,
    projects::{
        valid_project, valid_project_list, valid_save, valid_version, valid_version_files,
        valid_version_list,
    },
    publications::{
        PublicationSlug, Published, published, valid_publication, valid_publication_list,
    },
};

const ACCEPT_JSON: &str = "application/json, application/problem+json";
const IDEMPOTENCY_KEY: &str = "idempotency-key";
pub(super) const X_REQUEST_ID: &str = "x-request-id";
pub(super) const IDEMPOTENCY_REPLAYED: &str = "idempotency-replayed";
const MAX_REQUEST_ID_BYTES: usize = 128;
const MAX_RETRY_AFTER_SECONDS: u64 = 24 * 60 * 60;
const MAX_LOCATION_BYTES: usize = 512;

/// Native and browser-WebAssembly HTTP client for the RSpice Cloud control plane.
#[derive(Clone)]
pub struct CloudClient {
    pub(crate) config: ClientConfig,
    pub(crate) http: reqwest::Client,
}

impl CloudClient {
    /// Builds a client from already validated settings.
    pub fn new(config: ClientConfig) -> Result<Self, CloudError> {
        let http = build_http_client(&config)?;
        Ok(Self { config, http })
    }

    /// Returns deployed service and protocol build identity.
    pub async fn get_build_info(&self) -> Result<CloudResponse<BuildInfo>, CloudError> {
        let url = self.url(["api", API_VERSION, "meta"])?;
        let response: CloudResponse<BuildInfo> =
            self.get_json(url, None, &[StatusCode::OK]).await?;
        if !valid_build_info(&response.body) {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidSuccessResponse,
                status: Some(StatusCode::OK.as_u16()),
                metadata: response.metadata,
            });
        }
        Ok(response)
    }

    /// Bootstraps the current authenticated principal.
    pub async fn get_current_principal(
        &self,
        token: &BearerToken<'_>,
    ) -> Result<CloudResponse<CurrentPrincipal>, CloudError> {
        let url = self.url(["api", API_VERSION, "me"])?;
        let response: CloudResponse<CurrentPrincipal> =
            self.get_json(url, Some(token), &[StatusCode::OK]).await?;
        if !valid_current_principal(&response.body) {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidSuccessResponse,
                status: Some(StatusCode::OK.as_u16()),
                metadata: response.metadata,
            });
        }
        Ok(response)
    }

    /// Gets the cloud features the signed-in account holds right now.
    pub async fn get_entitlements(
        &self,
        token: &BearerToken<'_>,
    ) -> Result<CloudResponse<Entitlements>, CloudError> {
        let url = self.url(["api", API_VERSION, "entitlements"])?;
        let response: CloudResponse<Entitlements> =
            self.get_json(url, Some(token), &[StatusCode::OK]).await?;
        if !valid_entitlements(&response.body) {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidSuccessResponse,
                status: Some(StatusCode::OK.as_u16()),
                metadata: response.metadata,
            });
        }
        Ok(response)
    }

    /// Lists the account's non-deleted artifact metadata.
    pub async fn list_artifacts(
        &self,
        token: &BearerToken<'_>,
        page: PageRequest<'_>,
    ) -> Result<CloudResponse<Page<Artifact>>, CloudError> {
        let mut url = self.url(["api", API_VERSION, "artifacts"])?;
        add_page_query(&mut url, page);
        let response: CloudResponse<Page<Artifact>> =
            self.get_json(url, Some(token), &[StatusCode::OK]).await?;
        if !valid_page_shape(&response.body, page.limit())
            || !valid_artifact_list(&response.body.items)
        {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidSuccessResponse,
                status: Some(StatusCode::OK.as_u16()),
                metadata: response.metadata,
            });
        }
        Ok(response)
    }

    /// Creates or exactly replays one checksum-bound direct-upload session.
    ///
    /// The caller durably owns the complete command and idempotency key and
    /// performs the object PUT separately. This method makes one network
    /// attempt, requires explicit replay metadata, validates the returned
    /// artifact identity and integrity fields, and treats the upload URL and
    /// required headers as one atomic capability bundle.
    pub async fn create_artifact_upload_idempotent(
        &self,
        token: &BearerToken<'_>,
        key: &IdempotencyKey<'_>,
        request: &CreateArtifactUploadRequest,
    ) -> Result<CloudResponse<ArtifactUpload>, CloudError> {
        let url = self.url(["api", API_VERSION, "artifacts"])?;
        let http_request = self
            .request(Method::POST, url.clone(), Some(token))
            .header(IDEMPOTENCY_KEY, key.value())
            .json(request);
        let response: CloudResponse<ArtifactUpload> = self
            .execute_json(http_request, url, &[StatusCode::CREATED])
            .await?;
        let Some(replayed) = response.metadata.idempotency_replayed() else {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidMetadata,
                status: Some(StatusCode::CREATED.as_u16()),
                metadata: response.metadata,
            });
        };
        if !valid_artifact_upload(
            &response.body,
            request,
            replayed,
            self.config.mode,
            &self.config.object_storage_origin,
        ) {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidSuccessResponse,
                status: Some(StatusCode::CREATED.as_u16()),
                metadata: response.metadata,
            });
        }
        Ok(response)
    }

    /// Gets one artifact's integrity and lifecycle metadata.
    pub async fn get_artifact(
        &self,
        token: &BearerToken<'_>,
        artifact_id: Uuid,
    ) -> Result<CloudResponse<Artifact>, CloudError> {
        let artifact_id_path = artifact_id.to_string();
        let url = self.url(["api", API_VERSION, "artifacts", artifact_id_path.as_str()])?;
        let response: CloudResponse<Artifact> =
            self.get_json(url, Some(token), &[StatusCode::OK]).await?;
        require_artifact(response, artifact_id, None, StatusCode::OK)
    }

    /// Finalizes an uploaded object after server-side size and checksum checks.
    ///
    /// This call is server-idempotent but deliberately makes one network
    /// attempt. An ambiguous result is reconciled with [`Self::get_artifact`].
    pub async fn complete_artifact_upload(
        &self,
        token: &BearerToken<'_>,
        artifact_id: Uuid,
    ) -> Result<CloudResponse<Artifact>, CloudError> {
        let artifact_id_path = artifact_id.to_string();
        let url = self.url([
            "api",
            API_VERSION,
            "artifacts",
            artifact_id_path.as_str(),
            "complete",
        ])?;
        let request = self.request(Method::POST, url.clone(), Some(token));
        let response: CloudResponse<Artifact> =
            self.execute_json(request, url, &[StatusCode::OK]).await?;
        require_artifact(
            response,
            artifact_id,
            Some(ArtifactState::Available),
            StatusCode::OK,
        )
    }

    /// Issues a short-lived direct download for one available artifact.
    pub async fn download_artifact(
        &self,
        token: &BearerToken<'_>,
        artifact_id: Uuid,
    ) -> Result<CloudResponse<ArtifactDownload>, CloudError> {
        let artifact_id_path = artifact_id.to_string();
        let url = self.url([
            "api",
            API_VERSION,
            "artifacts",
            artifact_id_path.as_str(),
            "download",
        ])?;
        let response: CloudResponse<ArtifactDownload> =
            self.get_json(url, Some(token), &[StatusCode::OK]).await?;
        require_artifact_download(
            response,
            artifact_id,
            self.config.mode,
            &self.config.object_storage_origin,
            StatusCode::OK,
        )
    }

    /// Queues deletion of one unreferenced artifact without automatic retry.
    pub async fn delete_artifact(
        &self,
        token: &BearerToken<'_>,
        artifact_id: Uuid,
    ) -> Result<CloudResponse<()>, CloudError> {
        let artifact_id_path = artifact_id.to_string();
        let url = self.url(["api", API_VERSION, "artifacts", artifact_id_path.as_str()])?;
        let request = self.request(Method::DELETE, url.clone(), Some(token));
        self.execute_empty(request, url, &[StatusCode::NO_CONTENT])
            .await
    }

    /// Goes live: creates the caller's single live session, or exactly
    /// replays it with a freshly rotated join code under the same key. A
    /// creation under a new key supersedes whatever session the host still
    /// had open. The response carries the once-only join code and a bearer
    /// connect ticket and is therefore redacted from diagnostic formatting.
    pub async fn create_live_session_idempotent(
        &self,
        token: &BearerToken<'_>,
        key: &IdempotencyKey<'_>,
        policy: LiveSessionPolicy,
        client_instance_id: Uuid,
    ) -> Result<CloudResponse<CreatedLiveSession>, CloudError> {
        let url = self.url(["api", API_VERSION, "live-sessions"])?;
        let request = CreateLiveSessionRequest {
            policy,
            client_instance_id: Some(client_instance_id),
        };
        let http_request = self
            .request(Method::POST, url.clone(), Some(token))
            .header(IDEMPOTENCY_KEY, key.value())
            .json(&request);
        let response: CloudResponse<CreatedLiveSession> = self
            .execute_json(http_request, url, &[StatusCode::CREATED])
            .await?;
        let Some(replayed) = response.metadata.idempotency_replayed() else {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidMetadata,
                status: Some(StatusCode::CREATED.as_u16()),
                metadata: response.metadata,
            });
        };
        // A replay may legitimately carry a policy the host has since
        // revised; only a fresh creation must echo the requested policy.
        if !valid_live_session(&response.body.session)
            || (!replayed && response.body.session.policy != policy)
            || !valid_join_code(&response.body.join_code)
        {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidSuccessResponse,
                status: Some(StatusCode::CREATED.as_u16()),
                metadata: response.metadata,
            });
        }
        if !valid_live_session_ticket(
            &response.body.ticket,
            response.body.session.id,
            client_instance_id,
        ) {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidSuccessResponse,
                status: Some(StatusCode::CREATED.as_u16()),
                metadata: response.metadata,
            });
        }
        Ok(response)
    }

    /// Presents a join code. An admitted join carries a validated connect
    /// ticket; a pending join carries none and the caller polls the session
    /// and joins again after the host approves. The response is redacted
    /// from diagnostic formatting.
    pub async fn join_live_session(
        &self,
        token: &BearerToken<'_>,
        join_code: &str,
        client_instance_id: Uuid,
    ) -> Result<CloudResponse<JoinedLiveSession>, CloudError> {
        let url = self.url(["api", API_VERSION, "live-sessions", "join"])?;
        let request = JoinLiveSessionRequest {
            join_code: join_code.to_owned(),
            client_instance_id: Some(client_instance_id),
        };
        let response: CloudResponse<JoinedLiveSession> = self
            .mutation_json(Method::POST, url, token, &request, &[StatusCode::OK])
            .await?;
        if !valid_live_session(&response.body.session)
            || !joined_session_is_coherent(&response.body)
        {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidSuccessResponse,
                status: Some(StatusCode::OK.as_u16()),
                metadata: response.metadata,
            });
        }
        if let Some(ticket) = &response.body.ticket
            && !valid_live_session_ticket(ticket, response.body.session.id, client_instance_id)
        {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidSuccessResponse,
                status: Some(StatusCode::OK.as_u16()),
                metadata: response.metadata,
            });
        }
        Ok(response)
    }

    /// Re-mints one single-use relay ticket for an already-admitted member.
    /// Unlike joining, this operation is session scoped and carries no human
    /// join code, so reconnect remains valid after the host rotates that code.
    pub async fn issue_live_session_ticket(
        &self,
        token: &BearerToken<'_>,
        session_id: Uuid,
        client_instance_id: Uuid,
    ) -> Result<CloudResponse<LiveSessionTicketProtocol>, CloudError> {
        let session_id_path = session_id.to_string();
        let url = self.url([
            "api",
            API_VERSION,
            "live-sessions",
            session_id_path.as_str(),
            "ticket-protocols",
        ])?;
        let request = CreateLiveSessionTicketRequest {
            client_instance_id: Some(client_instance_id),
        };
        let response: CloudResponse<LiveSessionTicketProtocol> = self
            .mutation_json(Method::POST, url, token, &request, &[StatusCode::CREATED])
            .await?;
        if !valid_live_session_ticket(&response.body, session_id, client_instance_id) {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidSuccessResponse,
                status: Some(StatusCode::CREATED.as_u16()),
                metadata: response.metadata,
            });
        }
        Ok(response)
    }

    /// Reads one live session's roster, including pending admissions.
    pub async fn get_live_session(
        &self,
        token: &BearerToken<'_>,
        session_id: Uuid,
    ) -> Result<CloudResponse<LiveSession>, CloudError> {
        let session_id_path = session_id.to_string();
        let url = self.url([
            "api",
            API_VERSION,
            "live-sessions",
            session_id_path.as_str(),
        ])?;
        let response: CloudResponse<LiveSession> =
            self.get_json(url, Some(token), &[StatusCode::OK]).await?;
        if !valid_live_session(&response.body) || response.body.id != session_id {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidSuccessResponse,
                status: Some(StatusCode::OK.as_u16()),
                metadata: response.metadata,
            });
        }
        Ok(response)
    }

    /// Revises the host-controlled session policy for guests who join after
    /// the change.
    pub async fn update_live_session_policy(
        &self,
        token: &BearerToken<'_>,
        session_id: Uuid,
        policy: LiveSessionPolicy,
    ) -> Result<CloudResponse<LiveSession>, CloudError> {
        let session_id_path = session_id.to_string();
        let url = self.url([
            "api",
            API_VERSION,
            "live-sessions",
            session_id_path.as_str(),
        ])?;
        let request = UpdateLiveSessionPolicyRequest { policy };
        let response: CloudResponse<LiveSession> = self
            .mutation_json(Method::PATCH, url, token, &request, &[StatusCode::OK])
            .await?;
        if !valid_live_session(&response.body)
            || response.body.id != session_id
            || response.body.policy != policy
        {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidSuccessResponse,
                status: Some(StatusCode::OK.as_u16()),
                metadata: response.metadata,
            });
        }
        Ok(response)
    }

    /// Admits one pending participant; the guest then joins again to mint
    /// their connect ticket.
    pub async fn approve_live_session_participant(
        &self,
        token: &BearerToken<'_>,
        session_id: Uuid,
        principal_id: Uuid,
    ) -> Result<CloudResponse<()>, CloudError> {
        let session_id_path = session_id.to_string();
        let principal_id_path = principal_id.to_string();
        let url = self.url([
            "api",
            API_VERSION,
            "live-sessions",
            session_id_path.as_str(),
            "participants",
            principal_id_path.as_str(),
            "approve",
        ])?;
        let request = self.request(Method::POST, url.clone(), Some(token));
        self.execute_empty(request, url, &[StatusCode::NO_CONTENT])
            .await
    }

    /// Changes one participant's capability; the relay applies the change
    /// to any connected socket immediately.
    pub async fn update_live_session_participant(
        &self,
        token: &BearerToken<'_>,
        session_id: Uuid,
        principal_id: Uuid,
        request: &UpdateLiveSessionParticipantRequest,
    ) -> Result<CloudResponse<()>, CloudError> {
        let session_id_path = session_id.to_string();
        let principal_id_path = principal_id.to_string();
        let url = self.url([
            "api",
            API_VERSION,
            "live-sessions",
            session_id_path.as_str(),
            "participants",
            principal_id_path.as_str(),
        ])?;
        let http_request = self
            .request(Method::PATCH, url.clone(), Some(token))
            .json(request);
        self.execute_empty(http_request, url, &[StatusCode::NO_CONTENT])
            .await
    }

    /// Removes one participant: the join code never readmits them and the
    /// relay terminates their sockets.
    pub async fn remove_live_session_participant(
        &self,
        token: &BearerToken<'_>,
        session_id: Uuid,
        principal_id: Uuid,
    ) -> Result<CloudResponse<()>, CloudError> {
        let session_id_path = session_id.to_string();
        let principal_id_path = principal_id.to_string();
        let url = self.url([
            "api",
            API_VERSION,
            "live-sessions",
            session_id_path.as_str(),
            "participants",
            principal_id_path.as_str(),
        ])?;
        let request = self.request(Method::DELETE, url.clone(), Some(token));
        self.execute_empty(request, url, &[StatusCode::NO_CONTENT])
            .await
    }

    /// Ends the caller's live session instantly: the code and outstanding
    /// tickets die and the relay terminates every peer.
    pub async fn end_live_session(
        &self,
        token: &BearerToken<'_>,
        session_id: Uuid,
    ) -> Result<CloudResponse<()>, CloudError> {
        let session_id_path = session_id.to_string();
        let url = self.url([
            "api",
            API_VERSION,
            "live-sessions",
            session_id_path.as_str(),
        ])?;
        let request = self.request(Method::DELETE, url.clone(), Some(token));
        self.execute_empty(request, url, &[StatusCode::NO_CONTENT])
            .await
    }

    /// Lists the person's projects in the cloud. The one that was saved last
    /// comes first.
    pub async fn list_projects(
        &self,
        token: &BearerToken<'_>,
        page: PageRequest<'_>,
    ) -> Result<CloudResponse<Page<Project>>, CloudError> {
        let mut url = self.url(["api", API_VERSION, "projects"])?;
        add_page_query(&mut url, page);
        let response = self.get_json(url, Some(token), &[StatusCode::OK]).await?;
        require(response, |projects: &Page<Project>| {
            valid_page_shape(projects, page.limit()) && valid_project_list(&projects.items)
        })
    }

    /// Gets one project of the person, without its versions.
    pub async fn get_project(
        &self,
        token: &BearerToken<'_>,
        project_id: Uuid,
    ) -> Result<CloudResponse<Project>, CloudError> {
        let id = project_id.to_string();
        let url = self.url(["api", API_VERSION, "projects", id.as_str()])?;
        let response = self.get_json(url, Some(token), &[StatusCode::OK]).await?;
        require(response, |project: &Project| {
            project.id == project_id && valid_project(project)
        })
    }

    /// Gives a project another name in the cloud. Its files stay the same.
    pub async fn rename_project(
        &self,
        token: &BearerToken<'_>,
        project_id: Uuid,
        request: &RenameProjectRequest,
    ) -> Result<CloudResponse<Project>, CloudError> {
        let id = project_id.to_string();
        let url = self.url(["api", API_VERSION, "projects", id.as_str()])?;
        let response = self
            .mutation_json(Method::PATCH, url, token, request, &[StatusCode::OK])
            .await?;
        require(response, |project: &Project| {
            project.id == project_id && valid_project(project)
        })
    }

    /// Deletes a project from the cloud with all its versions, for good.
    pub async fn delete_project(
        &self,
        token: &BearerToken<'_>,
        project_id: Uuid,
    ) -> Result<CloudResponse<()>, CloudError> {
        let id = project_id.to_string();
        let url = self.url(["api", API_VERSION, "projects", id.as_str()])?;
        let request = self.request(Method::DELETE, url.clone(), Some(token));
        self.execute_empty(request, url, &[StatusCode::NO_CONTENT])
            .await
    }

    /// Lists the versions of a project, newest first.
    pub async fn list_project_versions(
        &self,
        token: &BearerToken<'_>,
        project_id: Uuid,
        page: PageRequest<'_>,
    ) -> Result<CloudResponse<Page<ProjectVersion>>, CloudError> {
        let id = project_id.to_string();
        let mut url = self.url(["api", API_VERSION, "projects", id.as_str(), "versions"])?;
        add_page_query(&mut url, page);
        let response = self.get_json(url, Some(token), &[StatusCode::OK]).await?;
        require(response, |versions: &Page<ProjectVersion>| {
            valid_page_shape(versions, page.limit()) && valid_version_list(versions)
        })
    }

    /// Saves a version of a project, or answers which parts of its files to
    /// upload first.
    ///
    /// Make a new key for each version, and keep it until the version is saved.
    /// When the connection is lost, send the same request with the same key
    /// again: it tells what the first one did, or does it now.
    pub async fn save_project(
        &self,
        token: &BearerToken<'_>,
        project_id: Uuid,
        key: &IdempotencyKey<'_>,
        request: &SaveProjectRequest,
    ) -> Result<CloudResponse<SaveProjectAnswer>, CloudError> {
        let id = project_id.to_string();
        let url = self.url(["api", API_VERSION, "projects", id.as_str(), "versions"])?;
        let http_request = self
            .request(Method::POST, url.clone(), Some(token))
            .header(IDEMPOTENCY_KEY, key.value())
            .json(request);
        let response = self
            .execute_json(http_request, url, &[StatusCode::OK, StatusCode::CREATED])
            .await?;
        let created = response.status == StatusCode::CREATED;
        require(response, |answer: &SaveProjectAnswer| {
            created == answer.saved.is_some() && valid_save(answer, request)
        })
    }

    /// Gets the files of a version, to open it. A part is downloaded with
    /// [`Self::download_artifact`], or with [`Self::download_small_part`].
    pub async fn get_project_version(
        &self,
        token: &BearerToken<'_>,
        project_id: Uuid,
        version: u32,
    ) -> Result<CloudResponse<ProjectVersionFiles>, CloudError> {
        let (id, number) = (project_id.to_string(), version.to_string());
        let url = self.url([
            "api",
            API_VERSION,
            "projects",
            id.as_str(),
            "versions",
            number.as_str(),
        ])?;
        let response = self.get_json(url, Some(token), &[StatusCode::OK]).await?;
        require(response, |files: &ProjectVersionFiles| {
            valid_version_files(files, version)
        })
    }

    /// Downloads a part of a file of a project into memory. This is for small
    /// files, such as the preview of a version.
    pub async fn download_small_part(
        &self,
        token: &BearerToken<'_>,
        part: &StoredProjectFilePart,
    ) -> Result<CloudResponse<Vec<u8>>, CloudError> {
        let response = self.download_artifact(token, part.artifact_id).await?;
        let CloudResponse {
            body: download,
            status,
            metadata,
        } = require(response, |download: &ArtifactDownload| {
            download.content_sha256 == part.sha256 && download.content_length == part.size_bytes
        })?;
        let mut body = Vec::new();
        self.download_artifact_with(&download, |chunk| {
            body.extend_from_slice(&chunk);
            ready(Ok::<_, Infallible>(()))
        })
        .await?;
        Ok(CloudResponse {
            body,
            status,
            metadata,
        })
    }

    /// Goes back to an earlier version by saving it once more as the newest
    /// one. The key works as in [`Self::save_project`].
    pub async fn restore_project_version(
        &self,
        token: &BearerToken<'_>,
        project_id: Uuid,
        version: u32,
        key: &IdempotencyKey<'_>,
        request: &RestoreProjectVersionRequest,
    ) -> Result<CloudResponse<ProjectVersion>, CloudError> {
        let (id, number) = (project_id.to_string(), version.to_string());
        let url = self.url([
            "api",
            API_VERSION,
            "projects",
            id.as_str(),
            "versions",
            number.as_str(),
            "restore",
        ])?;
        let http_request = self
            .request(Method::POST, url.clone(), Some(token))
            .header(IDEMPOTENCY_KEY, key.value())
            .json(request);
        let response = self
            .execute_json(http_request, url, &[StatusCode::CREATED])
            .await?;
        require(response, |saved: &ProjectVersion| {
            valid_version(saved)
                && saved.number == request.after_version.saturating_add(1)
                && saved.same_as.is_some()
        })
    }

    /// Deletes an earlier version of a project for good. The newest one can
    /// only be deleted with the project.
    pub async fn delete_project_version(
        &self,
        token: &BearerToken<'_>,
        project_id: Uuid,
        version: u32,
    ) -> Result<CloudResponse<()>, CloudError> {
        let (id, number) = (project_id.to_string(), version.to_string());
        let url = self.url([
            "api",
            API_VERSION,
            "projects",
            id.as_str(),
            "versions",
            number.as_str(),
        ])?;
        let request = self.request(Method::DELETE, url.clone(), Some(token));
        self.execute_empty(request, url, &[StatusCode::NO_CONTENT])
            .await
    }

    /// Gets what the account's files take in the cloud, and how much they may.
    pub async fn get_storage_use(
        &self,
        token: &BearerToken<'_>,
    ) -> Result<CloudResponse<StorageUse>, CloudError> {
        let url = self.url(["api", API_VERSION, "storage"])?;
        self.get_json(url, Some(token), &[StatusCode::OK]).await
    }

    /// Lists the person's open and removed pages, newest first, each with its
    /// versions. A page of the list can hold fewer items than its limit.
    pub async fn list_publications(
        &self,
        token: &BearerToken<'_>,
        page: PageRequest<'_>,
    ) -> Result<CloudResponse<Page<Publication>>, CloudError> {
        let mut url = self.url(["api", API_VERSION, "publications"])?;
        add_page_query(&mut url, page);
        let response: CloudResponse<Page<Publication>> =
            self.get_json(url, Some(token), &[StatusCode::OK]).await?;
        if !valid_page_shape(&response.body, page.limit())
            || !valid_publication_list(&response.body.items, self.config.mode)
        {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidSuccessResponse,
                status: Some(StatusCode::OK.as_u16()),
                metadata: response.metadata,
            });
        }
        Ok(response)
    }

    /// Publishes uploaded files as a new page or as a new version of one.
    ///
    /// Make a new key for each version, and keep it until there is an answer.
    /// When the connection is lost, send the same request with the same key
    /// again: it tells what the first one did, or does it now.
    pub async fn publish(
        &self,
        token: &BearerToken<'_>,
        key: &IdempotencyKey<'_>,
        request: &CreatePublicationRequest,
    ) -> Result<CloudResponse<Published>, CloudError> {
        let url = self.url(["api", API_VERSION, "publications"])?;
        let http_request = self
            .request(Method::POST, url.clone(), Some(token))
            .header(IDEMPOTENCY_KEY, key.value())
            .json(request);
        let CloudResponse {
            body,
            status,
            metadata,
        } = self
            .execute_json::<Publication>(http_request, url, &[StatusCode::CREATED])
            .await?;
        let protocol = |failure, metadata| CloudError::Protocol {
            failure,
            status: Some(status.as_u16()),
            metadata,
        };
        let Some(replayed) = metadata.idempotency_replayed() else {
            return Err(protocol(ProtocolFailure::InvalidMetadata, metadata));
        };
        match published(
            body,
            metadata.location(),
            replayed,
            request,
            self.config.mode,
        ) {
            Some(body) => Ok(CloudResponse {
                body,
                status,
                metadata,
            }),
            None => Err(protocol(ProtocolFailure::InvalidSuccessResponse, metadata)),
        }
    }

    /// Gets one of the person's own pages, also after it was taken down.
    pub async fn get_publication(
        &self,
        token: &BearerToken<'_>,
        slug: PublicationSlug<'_>,
    ) -> Result<CloudResponse<Publication>, CloudError> {
        let url = self.url(["api", API_VERSION, "publications", slug.as_str()])?;
        let response = self.get_json(url, Some(token), &[StatusCode::OK]).await?;
        self.require_publication(response, slug)
    }

    /// Changes who can find a page. Its address and content stay the same.
    pub async fn update_publication(
        &self,
        token: &BearerToken<'_>,
        slug: PublicationSlug<'_>,
        request: &UpdatePublicationRequest,
    ) -> Result<CloudResponse<Publication>, CloudError> {
        let url = self.url(["api", API_VERSION, "publications", slug.as_str()])?;
        let response = self
            .mutation_json(Method::PATCH, url, token, request, &[StatusCode::OK])
            .await?;
        self.require_publication(response, slug)
    }

    /// Takes a page and all its versions down for good. Repeating it is safe.
    pub async fn unpublish(
        &self,
        token: &BearerToken<'_>,
        slug: PublicationSlug<'_>,
    ) -> Result<CloudResponse<()>, CloudError> {
        let url = self.url(["api", API_VERSION, "publications", slug.as_str()])?;
        let request = self.request(Method::DELETE, url.clone(), Some(token));
        self.execute_empty(request, url, &[StatusCode::NO_CONTENT])
            .await
    }

    /// Removes one version for good. Repeating it is safe.
    pub async fn remove_publication_version(
        &self,
        token: &BearerToken<'_>,
        slug: PublicationSlug<'_>,
        version: u32,
    ) -> Result<CloudResponse<()>, CloudError> {
        let version = version.to_string();
        let url = self.url([
            "api",
            API_VERSION,
            "publications",
            slug.as_str(),
            "versions",
            version.as_str(),
        ])?;
        let request = self.request(Method::DELETE, url.clone(), Some(token));
        self.execute_empty(request, url, &[StatusCode::NO_CONTENT])
            .await
    }

    /// Answers the removal of a page by RSpice.
    pub async fn answer_publication_removal(
        &self,
        token: &BearerToken<'_>,
        slug: PublicationSlug<'_>,
        request: &AnswerPublicationRemovalRequest,
    ) -> Result<CloudResponse<Publication>, CloudError> {
        let url = self.url(["api", API_VERSION, "publications", slug.as_str(), "answer"])?;
        let response = self
            .mutation_json(Method::POST, url, token, request, &[StatusCode::OK])
            .await?;
        self.require_publication(response, slug)
    }

    fn require_publication(
        &self,
        response: CloudResponse<Publication>,
        slug: PublicationSlug<'_>,
    ) -> Result<CloudResponse<Publication>, CloudError> {
        if response.body.slug != slug.as_str()
            || !valid_publication(&response.body, self.config.mode)
        {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::InvalidSuccessResponse,
                status: Some(response.status.as_u16()),
                metadata: response.metadata,
            });
        }
        Ok(response)
    }

    async fn get_json<T: DeserializeOwned>(
        &self,
        url: Url,
        token: Option<&BearerToken<'_>>,
        expected: &[StatusCode],
    ) -> Result<CloudResponse<T>, CloudError> {
        let request = self.request(Method::GET, url.clone(), token);
        self.execute_json(request, url, expected).await
    }

    async fn mutation_json<B: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        method: Method,
        url: Url,
        token: &BearerToken<'_>,
        body: &B,
        expected: &[StatusCode],
    ) -> Result<CloudResponse<T>, CloudError> {
        let request = self.request(method, url.clone(), Some(token)).json(body);
        self.execute_json(request, url, expected).await
    }

    async fn execute_json<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        requested_url: Url,
        expected: &[StatusCode],
    ) -> Result<CloudResponse<T>, CloudError> {
        let received = self.send(request, &requested_url).await?;
        if !expected.contains(&received.status) {
            return Err(error_response(received));
        }
        if !has_media_type(&received.headers, "application/json") {
            return Err(received.protocol(ProtocolFailure::UnexpectedContentType));
        }
        let body = serde_json::from_slice(&received.body)
            .map_err(|_| received.protocol(ProtocolFailure::InvalidJson))?;
        Ok(CloudResponse {
            body,
            status: received.status,
            metadata: received.metadata,
        })
    }

    async fn execute_empty(
        &self,
        request: RequestBuilder,
        requested_url: Url,
        expected: &[StatusCode],
    ) -> Result<CloudResponse<()>, CloudError> {
        let received = self.send(request, &requested_url).await?;
        if !expected.contains(&received.status) {
            return Err(error_response(received));
        }
        if !received.body.is_empty() {
            return Err(received.protocol(ProtocolFailure::UnexpectedBody));
        }
        Ok(CloudResponse {
            body: (),
            status: received.status,
            metadata: received.metadata,
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    async fn send(
        &self,
        request: RequestBuilder,
        requested_url: &Url,
    ) -> Result<Received, CloudError> {
        let response = request
            .send()
            .await
            .map_err(|error| CloudError::Transport {
                failure: map_transport(&error),
                status: None,
                metadata: None,
            })?;
        let status = response.status();
        if response.url() != requested_url {
            return Err(CloudError::Protocol {
                failure: ProtocolFailure::RedirectedResponse,
                status: Some(status.as_u16()),
                metadata: ResponseMetadata::default(),
            });
        }
        let headers = response.headers().clone();
        let metadata = parse_metadata(&headers, status).map_err(|()| CloudError::Protocol {
            failure: ProtocolFailure::InvalidMetadata,
            status: Some(status.as_u16()),
            metadata: ResponseMetadata::default(),
        })?;

        if response.content_length().is_some_and(|length| {
            length > u64::try_from(self.config.max_response_bytes).expect("usize fits in u64")
        }) {
            return Err(CloudError::ResponseTooLarge {
                limit: self.config.max_response_bytes,
                status: status.as_u16(),
                metadata,
            });
        }

        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| CloudError::Transport {
                failure: map_transport(&error),
                status: Some(status.as_u16()),
                metadata: Some(metadata.clone()),
            })?;
            let next_length =
                body.len()
                    .checked_add(chunk.len())
                    .ok_or(CloudError::ResponseTooLarge {
                        limit: self.config.max_response_bytes,
                        status: status.as_u16(),
                        metadata: metadata.clone(),
                    })?;
            if next_length > self.config.max_response_bytes {
                return Err(CloudError::ResponseTooLarge {
                    limit: self.config.max_response_bytes,
                    status: status.as_u16(),
                    metadata,
                });
            }
            body.extend_from_slice(&chunk);
        }

        Ok(Received {
            status,
            headers,
            metadata,
            body,
        })
    }

    #[cfg(target_arch = "wasm32")]
    async fn send(
        &self,
        request: RequestBuilder,
        requested_url: &Url,
    ) -> Result<Received, CloudError> {
        crate::wasm_transport::send(&self.config, request, requested_url).await
    }
    fn request(&self, method: Method, url: Url, token: Option<&BearerToken<'_>>) -> RequestBuilder {
        let mut request = self
            .http
            .request(method, url)
            .header(ACCEPT, ACCEPT_JSON)
            .timeout(self.config.request_timeout);
        if let Some(token) = token {
            request = request.bearer_auth(token.secret());
        }
        harden_platform_request(request)
    }

    fn url<const N: usize>(&self, segments: [&str; N]) -> Result<Url, CloudError> {
        let mut url = self.config.endpoint.clone();
        url.path_segments_mut()
            .map_err(|()| CloudError::Transport {
                failure: TransportFailure::Request,
                status: None,
                metadata: None,
            })?
            .clear()
            .extend(segments);
        Ok(url)
    }
}

/// Passes on an answer that makes sense for its request.
fn require<T>(
    response: CloudResponse<T>,
    valid: impl FnOnce(&T) -> bool,
) -> Result<CloudResponse<T>, CloudError> {
    if valid(&response.body) {
        return Ok(response);
    }
    Err(CloudError::Protocol {
        failure: ProtocolFailure::InvalidSuccessResponse,
        status: Some(response.status.as_u16()),
        metadata: response.metadata,
    })
}

fn require_artifact(
    response: CloudResponse<Artifact>,
    expected_id: Uuid,
    expected_state: Option<ArtifactState>,
    status: StatusCode,
) -> Result<CloudResponse<Artifact>, CloudError> {
    if !valid_artifact(&response.body, Some(expected_id))
        || expected_state.is_some_and(|state| response.body.state != state)
    {
        return Err(CloudError::Protocol {
            failure: ProtocolFailure::InvalidSuccessResponse,
            status: Some(status.as_u16()),
            metadata: response.metadata,
        });
    }
    Ok(response)
}

fn require_artifact_download(
    response: CloudResponse<ArtifactDownload>,
    expected_artifact_id: Uuid,
    mode: crate::EndpointMode,
    object_storage_origin: &Url,
    status: StatusCode,
) -> Result<CloudResponse<ArtifactDownload>, CloudError> {
    if !valid_artifact_download(
        &response.body,
        expected_artifact_id,
        mode,
        object_storage_origin,
    ) {
        return Err(CloudError::Protocol {
            failure: ProtocolFailure::InvalidSuccessResponse,
            status: Some(status.as_u16()),
            metadata: response.metadata,
        });
    }
    Ok(response)
}

impl fmt::Debug for CloudClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CloudClient")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// Successful response body and its non-secret operational metadata.
pub struct CloudResponse<T> {
    body: T,
    status: StatusCode,
    metadata: ResponseMetadata,
}

impl<T> CloudResponse<T> {
    /// Borrows the typed response body.
    pub fn body(&self) -> &T {
        &self.body
    }

    /// Consumes the wrapper and returns the typed body.
    pub fn into_body(self) -> T {
        self.body
    }

    /// Returns the successful HTTP status accepted for this operation.
    pub fn status(&self) -> u16 {
        self.status.as_u16()
    }

    /// Returns support and caller-controlled retry metadata.
    pub fn metadata(&self) -> &ResponseMetadata {
        &self.metadata
    }
}

impl<T> fmt::Debug for CloudResponse<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CloudResponse")
            .field("body", &"[REDACTED]")
            .field("status", &self.status)
            .field("metadata", &self.metadata)
            .finish()
    }
}

pub(super) struct Received {
    pub(super) status: StatusCode,
    pub(super) headers: HeaderMap,
    pub(super) metadata: ResponseMetadata,
    pub(super) body: Vec<u8>,
}

impl Received {
    fn protocol(&self, failure: ProtocolFailure) -> CloudError {
        CloudError::Protocol {
            failure,
            status: Some(self.status.as_u16()),
            metadata: self.metadata.clone(),
        }
    }
}

fn error_response(received: Received) -> CloudError {
    if received.status.is_redirection() {
        return received.protocol(ProtocolFailure::RedirectedResponse);
    }
    if !has_media_type(&received.headers, "application/problem+json") {
        return received.protocol(ProtocolFailure::UnexpectedStatus);
    }
    let Ok(problem) = serde_json::from_slice::<ProblemDetails>(&received.body) else {
        return received.protocol(ProtocolFailure::InvalidProblem);
    };
    if problem.status != received.status.as_u16()
        || problem.kind.is_empty()
        || problem.title.is_empty()
    {
        return received.protocol(ProtocolFailure::InvalidProblem);
    }
    CloudError::Problem {
        details: Box::new(problem),
        metadata: received.metadata,
    }
}

fn has_media_type(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<mime::Mime>().ok())
        .is_some_and(|value| value.essence_str().eq_ignore_ascii_case(expected))
}

pub(super) fn parse_metadata(
    headers: &HeaderMap,
    status: StatusCode,
) -> Result<ResponseMetadata, ()> {
    let request_id = single_header(headers, X_REQUEST_ID)?
        .map(|value| value.to_str().map_err(|_| ()))
        .transpose()?
        .map(|value| {
            if value.is_empty()
                || value.len() > MAX_REQUEST_ID_BYTES
                || !value.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':')
                })
            {
                Err(())
            } else {
                Ok(value.to_owned())
            }
        })
        .transpose()?;

    let retry_after = single_header(headers, RETRY_AFTER)?
        .map(|value| {
            let seconds = value
                .to_str()
                .map_err(|_| ())?
                .parse::<u64>()
                .map_err(|_| ())?;
            if seconds > MAX_RETRY_AFTER_SECONDS {
                return Err(());
            }
            Ok(Duration::from_secs(seconds))
        })
        .transpose()?;

    let idempotency_replayed = single_header(headers, IDEMPOTENCY_REPLAYED)?
        .map(|value| match value.as_bytes() {
            b"true" => Ok(true),
            b"false" => Ok(false),
            _ => Err(()),
        })
        .transpose()?;

    let location = if status.is_success() {
        single_header(headers, LOCATION)?
            .map(|value| value.to_str().map_err(|_| ()))
            .transpose()?
            .map(|value| {
                if value.len() > MAX_LOCATION_BYTES
                    || !value.starts_with("/api/")
                    || value.ends_with('/')
                    || value.contains("//")
                    || value
                        .split('/')
                        .skip(1)
                        .any(|segment| matches!(segment, "." | ".."))
                    || !value.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.')
                    })
                {
                    Err(())
                } else {
                    Ok(value.to_owned())
                }
            })
            .transpose()?
    } else {
        None
    };

    Ok(ResponseMetadata {
        request_id,
        retry_after,
        idempotency_replayed,
        location,
    })
}

fn single_header(
    headers: &HeaderMap,
    name: impl http::header::AsHeaderName,
) -> Result<Option<&http::HeaderValue>, ()> {
    let mut values = headers.get_all(name).iter();
    let value = values.next();
    if values.next().is_some() {
        return Err(());
    }
    Ok(value)
}

fn add_page_query(url: &mut Url, page: PageRequest<'_>) {
    let limit = page.limit().to_string();
    let mut pairs = url.query_pairs_mut();
    pairs.append_pair("limit", &limit);
    if let Some(cursor) = page.cursor() {
        pairs.append_pair("cursor", cursor);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn build_http_client(config: &ClientConfig) -> Result<reqwest::Client, CloudError> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("rspice-cloud-client/", env!("CARGO_PKG_VERSION")));
    if config.mode() == crate::EndpointMode::LoopbackDevelopment {
        // The system's proxy cannot reach a server on this machine.
        builder = builder.no_proxy();
    }
    builder.build().map_err(|_| CloudError::Transport {
        failure: TransportFailure::ClientBuild,
        status: None,
        metadata: None,
    })
}

#[cfg(target_arch = "wasm32")]
fn build_http_client(_config: &ClientConfig) -> Result<reqwest::Client, CloudError> {
    reqwest::Client::builder()
        .build()
        .map_err(|_| CloudError::Transport {
            failure: TransportFailure::ClientBuild,
            status: None,
            metadata: None,
        })
}

#[cfg(not(target_arch = "wasm32"))]
fn harden_platform_request(request: RequestBuilder) -> RequestBuilder {
    request
}

#[cfg(target_arch = "wasm32")]
fn harden_platform_request(request: RequestBuilder) -> RequestBuilder {
    request.fetch_credentials_omit().fetch_cache_no_store()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use http::{HeaderValue, header::AUTHORIZATION};

    use super::*;

    #[test]
    fn native_authorization_headers_are_marked_sensitive() {
        let cloud = CloudClient::new(
            ClientConfig::loopback_development("http://127.0.0.1:8080", "http://127.0.0.1:9000")
                .expect("loopback client configuration"),
        )
        .expect("native HTTP client");
        let raw = "header.payload.signature";
        let token = BearerToken::new(raw).expect("valid bearer token");
        let request = cloud
            .request(
                Method::GET,
                Url::parse("http://127.0.0.1:8080/api/v1/me").expect("valid request URL"),
                Some(&token),
            )
            .build()
            .expect("build request");
        let authorization = request
            .headers()
            .get(AUTHORIZATION)
            .expect("authorization header");

        assert_eq!(authorization, "Bearer header.payload.signature");
        assert!(authorization.is_sensitive());
        assert!(!format!("{request:?}").contains(raw));
    }

    #[test]
    fn request_paths_fail_closed_if_endpoint_authority_drifts() {
        let mut config =
            ClientConfig::loopback_development("http://127.0.0.1:8080", "http://127.0.0.1:9000")
                .expect("loopback client configuration");
        config.endpoint = Url::parse("mailto:invalid@example.test").expect("opaque URL fixture");
        let cloud = CloudClient::new(config).expect("native HTTP client");

        let error = cloud
            .url(["api", API_VERSION, "me"])
            .expect_err("opaque endpoint cannot accept hierarchical API paths");

        assert!(matches!(
            error,
            CloudError::Transport {
                failure: TransportFailure::Request,
                status: None,
                metadata: None,
            }
        ));
    }

    #[test]
    fn response_locations_are_strict_single_values_and_debug_redacted() {
        let location = "/api/v1/publications/k7q2m9xdab3c/versions/2";
        let mut headers = HeaderMap::new();
        headers.insert(LOCATION, HeaderValue::from_static(location));
        let metadata =
            parse_metadata(&headers, StatusCode::CREATED).expect("safe resource location");
        assert_eq!(metadata.location(), Some(location));
        assert!(!format!("{metadata:?}").contains(location));

        headers.append(LOCATION, HeaderValue::from_static("/api/v1/duplicate"));
        assert!(parse_metadata(&headers, StatusCode::CREATED).is_err());

        let mut unsafe_headers = HeaderMap::new();
        unsafe_headers.insert(
            LOCATION,
            HeaderValue::from_static("/api/v1/resource?token=secret"),
        );
        assert!(parse_metadata(&unsafe_headers, StatusCode::CREATED).is_err());

        unsafe_headers.insert(
            LOCATION,
            HeaderValue::from_static("/api/v1/publications/../secrets"),
        );
        assert!(parse_metadata(&unsafe_headers, StatusCode::CREATED).is_err());

        let redirect = parse_metadata(&unsafe_headers, StatusCode::TEMPORARY_REDIRECT)
            .expect("redirect targets are not success metadata");
        assert!(redirect.location().is_none());
    }
}
