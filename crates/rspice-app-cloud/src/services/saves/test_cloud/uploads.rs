//! What the small cloud does with a Save: it says what is missing, takes the
//! uploads and makes the version, by the rules of the server.

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use base64::Engine as _;
use rspice_cloud_client::contract::{
    Artifact, ArtifactKind, ArtifactState, ArtifactUpload, CreateArtifactUploadRequest, NewerSave,
    ProjectFileRole, ProjectVersion, ProjectVersionFiles, SaveProjectAnswer, SaveProjectRequest,
    StorageUse, StoredProjectFile, StoredProjectFilePart,
};
use rspice_cloud_live::Uuid;

use super::{Has, Saved, TestCloud, digest, json, now, preview_in, problem};

/// An answer, or a refusal.
type Answer = Result<(u16, Vec<u8>), (u16, Vec<u8>)>;

/// What the cloud knows of uploads.
#[derive(Default)]
pub(super) struct Uploads {
    /// Every upload that was begun, with its key.
    begun: Vec<(String, Artifact)>,
    /// What arrived and is not completed.
    arrived: Vec<(Uuid, Vec<u8>)>,
    /// The digests of all that arrived whole, in their order.
    whole: Vec<String>,
    /// The version that each key made.
    keys: BTreeMap<String, (Uuid, u32)>,
    /// How much there is room for, when it is not the usual.
    room: Option<u64>,
    has_no_plan: bool,
    /// The next upload breaks off after so many bytes, and the connection.
    breaks_after: Option<usize>,
    is_held: bool,
    /// The connection is lost before the answer that a version is made.
    loses_answer: bool,
    /// The people who asked for anything.
    asked: Vec<String>,
}

impl TestCloud {
    /// Lose the connection once the next upload has brought `bytes`.
    pub fn break_upload_after(&self, bytes: usize) {
        self.has().uploads.breaks_after = Some(bytes);
    }

    /// Have uploads take as long as this is set.
    pub fn hold_uploads(&self, is_held: bool) {
        self.has().uploads.is_held = is_held;
    }

    pub(super) fn wait_while_held(&self) {
        while self.has().uploads.is_held {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Make the next version, and lose the connection before the answer.
    pub fn lose_next_answer(&self) {
        self.has().uploads.loses_answer = true;
    }

    /// Delete `project`, as somebody does on another computer.
    pub fn delete(&self, project: Uuid) {
        let mut has = self.has();
        has.projects.retain(|saved| saved.id != project);
        has.delete_unused();
    }

    /// Wait until the connection is lost.
    pub fn wait_until_down(&self) {
        let since = Instant::now();
        while !self.has().is_down {
            assert!(since.elapsed() < Duration::from_secs(60), "it is not lost");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn set_plan(&self, has_plan: bool) {
        self.has().uploads.has_no_plan = !has_plan;
    }

    /// How much the account's files may take.
    pub fn set_room(&self, bytes: u64) {
        self.has().uploads.room = Some(bytes);
    }

    /// What the account's files take, and the uploads that are not finished.
    pub fn used(&self) -> u64 {
        self.has().storage().used_bytes
    }

    /// The digests of the files that arrived whole, in their order, and none
    /// from now on.
    pub fn take_uploaded(&self) -> Vec<String> {
        std::mem::take(&mut self.has().uploads.whole)
    }

    /// Who asked for anything, once for each request, and nobody from now on.
    pub fn take_asked(&self) -> Vec<String> {
        std::mem::take(&mut self.has().uploads.asked)
    }

    /// The files of a version of `project`: the role, the name and what is in
    /// each.
    pub fn files(&self, project: Uuid, number: u32) -> Vec<super::TestFile> {
        let has = self.has();
        let version = (has.projects.iter())
            .filter(|saved| saved.id == project)
            .flat_map(|saved| &saved.versions)
            .find(|files| files.version.number == number)
            .expect("there is such a version");
        (version.files.iter())
            .map(|file| {
                let bytes = (file.parts.iter())
                    .flat_map(|part| has.parts[&part.artifact_id].clone())
                    .collect();
                (file.role, file.name.clone(), bytes)
            })
            .collect()
    }

    /// Take the file of an upload that was begun. Returns its checksum, and
    /// nothing when it is another file.
    pub(super) fn take_upload(&self, id: Uuid, body: &[u8]) -> Option<String> {
        let mut has = self.has();
        let sha256 = digest(body);
        (has.uploads.begun.iter())
            .find(|(_, artifact)| artifact.id == id && artifact.content_sha256 == sha256)?;
        has.uploads.arrived.push((id, body.to_vec()));
        let checksum = checksum(&sha256);
        has.uploads.whole.push(sha256);
        Some(checksum)
    }

    /// How many bytes of an upload of `length` come before the connection is
    /// lost, if it is.
    pub(super) fn breaks_upload(&self, length: usize) -> Option<usize> {
        let mut has = self.has();
        let breaks = has.uploads.breaks_after.take_if(|bytes| *bytes < length)?;
        has.is_down = true;
        Some(breaks)
    }

    pub(super) fn save_route(
        &self,
        method: &str,
        path: &[&str],
        who: &str,
        key: &str,
        body: &[u8],
    ) -> Option<Answer> {
        let mut has = self.has();
        has.uploads.asked.push(who.to_owned());
        match (method, path) {
            ("POST", ["artifacts"]) => Some(has.begin_upload(&self.url(), key, body)),
            ("POST", ["artifacts", id, "complete"]) => {
                Some(has.complete_upload(id.parse().unwrap_or_default()))
            }
            ("POST", ["projects", id, "versions"]) => {
                let answer = has.save_version(id.parse().unwrap_or_default(), key, body);
                if matches!(answer, Ok((201, _))) && std::mem::take(&mut has.uploads.loses_answer) {
                    has.is_down = true;
                }
                Some(answer)
            }
            _ => None,
        }
    }
}

impl Has {
    pub(super) fn storage(&self) -> StorageUse {
        let unfinished = (self.uploads.begun.iter())
            .filter(|(_, artifact)| artifact.state == ArtifactState::Uploading)
            .map(|(_, artifact)| artifact.content_length)
            .sum::<u64>();
        let stored = self.parts.values().map(|part| part.len() as u64);
        StorageUse {
            used_bytes: stored.sum::<u64>() + unfinished,
            limit_bytes: self.uploads.room.unwrap_or(1_000_000_000),
        }
    }

    /// Delete the parts that no version names any more.
    pub(super) fn delete_unused(&mut self) {
        let named: HashSet<Uuid> = (self.projects.iter())
            .flat_map(|saved| &saved.versions)
            .flat_map(|version| &version.files)
            .flat_map(|file| &file.parts)
            .map(|part| part.artifact_id)
            .collect();
        self.parts.retain(|id, _| named.contains(id));
        for (_, artifact) in &mut self.uploads.begun {
            if artifact.state == ArtifactState::Available && !named.contains(&artifact.id) {
                artifact.state = ArtifactState::Deleted;
            }
        }
    }

    fn require_room(&self, needed: u64) -> Result<(), (u16, Vec<u8>)> {
        let storage = self.storage();
        if storage.used_bytes + needed <= storage.limit_bytes {
            return Ok(());
        }
        let more = serde_json::json!({ "storage": storage, "needed_bytes": needed });
        Err(problem(413, "account-full", more))
    }

    fn begin_upload(&mut self, url: &str, key: &str, body: &[u8]) -> Answer {
        let asked: CreateArtifactUploadRequest =
            serde_json::from_slice(body).map_err(|_| problem(422, "x", serde_json::json!({})))?;
        assert_eq!(asked.kind, ArtifactKind::ProjectFile);
        let before = (self.uploads.begun.iter()).find(|(other, _)| other == key);
        let artifact = match before {
            Some((_, artifact)) => {
                assert_eq!(artifact.content_sha256, asked.content_sha256);
                artifact.clone()
            }
            None => {
                self.require_room(asked.content_length)?;
                let (_, now) = now();
                let artifact = Artifact {
                    id: Uuid::new_v4(),
                    kind: asked.kind,
                    state: ArtifactState::Uploading,
                    file_name: asked.file_name,
                    content_type: asked.content_type,
                    content_length: asked.content_length,
                    content_sha256: asked.content_sha256,
                    verified_at: None,
                    created_at: now.clone(),
                    updated_at: now,
                };
                self.uploads.begun.push((key.to_owned(), artifact.clone()));
                artifact
            }
        };
        let goes_up = artifact.state == ArtifactState::Uploading;
        let (address, until) = super::signed(
            &format!("{url}part/{}", artifact.id),
            "content-type%3Bhost%3Bx-amz-checksum-sha256",
            "",
        );
        let checksum = checksum(&artifact.content_sha256);
        let headers = BTreeMap::from([
            ("content-type".to_owned(), artifact.content_type.clone()),
            ("x-amz-checksum-sha256".to_owned(), checksum),
        ]);
        Ok(json(
            201,
            &ArtifactUpload {
                artifact,
                upload_url: goes_up.then_some(address),
                upload_headers: goes_up.then_some(headers),
                upload_expires_at: goes_up.then_some(until),
            },
        ))
    }

    fn complete_upload(&mut self, id: Uuid) -> Answer {
        let missing = || problem(404, "not-found", serde_json::json!({}));
        let arrived = (self.uploads.arrived.iter())
            .position(|(other, _)| *other == id)
            .ok_or_else(missing)?;
        let (_, bytes) = self.uploads.arrived.swap_remove(arrived);
        self.parts.insert(id, bytes);
        let (_, artifact) = (self.uploads.begun.iter_mut())
            .find(|(_, artifact)| artifact.id == id)
            .ok_or_else(missing)?;
        artifact.state = ArtifactState::Available;
        artifact.verified_at = Some(now().1);
        artifact.updated_at = now().1;
        Ok(json(200, artifact))
    }

    fn save_version(&mut self, project: Uuid, key: &str, body: &[u8]) -> Answer {
        let asked: SaveProjectRequest =
            serde_json::from_slice(body).map_err(|_| problem(422, "x", serde_json::json!({})))?;
        assert_ne!(asked.name.is_some(), asked.after_version.is_some());
        let at = self.projects.iter().position(|saved| saved.id == project);
        if let Some((_, number)) = self.uploads.keys.get(key) {
            let versions = at.map(|at| &self.projects[at].versions);
            let made = (versions.into_iter().flatten())
                .find(|files| files.version.number == *number)
                .ok_or_else(|| problem(404, "not-found", serde_json::json!({})))?;
            return Ok(saved(&made.version));
        }
        if self.uploads.has_no_plan {
            return Err(problem(
                403,
                "plan-without-cloud-saves",
                serde_json::json!({}),
            ));
        }
        let newest = at.and_then(|at| self.projects[at].versions.last());
        let newest = newest.map(|files| files.version.clone());
        match newest {
            None if asked.after_version.is_some() => {
                return Err(problem(404, "not-found", serde_json::json!({})));
            }
            Some(newest) if asked.after_version != Some(newest.number) => {
                let newer = NewerSave {
                    number: newest.number,
                    computer: newest.computer,
                    saved_at: newest.saved_at,
                };
                let newer = serde_json::json!({ "newer_save": newer });
                return Err(problem(409, "newer-save", newer));
            }
            _ => {}
        }
        let stored: BTreeMap<String, Uuid> = (self.parts.iter())
            .map(|(id, bytes)| (digest(bytes), *id))
            .collect();
        let mut missing: Vec<String> = Vec::new();
        let mut needed = 0;
        for file in &asked.files {
            assert!(file.role.allows_name(&file.name), "{}", file.name);
            let count = file.parts.len();
            assert!(file.role.allows_part_count(count), "{}", file.name);
            for part in &file.parts {
                if !stored.contains_key(&part.sha256) && !missing.contains(&part.sha256) {
                    missing.push(part.sha256.clone());
                    needed += part.size_bytes;
                }
            }
        }
        if !missing.is_empty() {
            self.require_room(needed)?;
            return Ok(json(
                200,
                &SaveProjectAnswer {
                    saved: None,
                    missing,
                },
            ));
        }
        let files: Vec<StoredProjectFile> = (asked.files.into_iter())
            .map(|file| StoredProjectFile {
                role: file.role,
                name: file.name,
                parts: (file.parts.into_iter())
                    .map(|part| StoredProjectFilePart {
                        artifact_id: stored[&part.sha256],
                        sha256: part.sha256,
                        size_bytes: part.size_bytes,
                    })
                    .collect(),
            })
            .collect();
        let version = ProjectVersion {
            number: asked.after_version.unwrap_or(0) + 1,
            saved_at: now().1,
            computer: asked.computer,
            same_as: None,
            with_results: (files.iter()).any(|file| file.role == ProjectFileRole::Results),
            size_bytes: (files.iter().flat_map(|file| &file.parts))
                .map(|part| part.size_bytes)
                .sum(),
            frees_bytes: None,
            preview: preview_in(&files),
        };
        let at = at.unwrap_or_else(|| {
            self.projects.push(Saved {
                id: project,
                name: asked.name.unwrap_or_default(),
                versions: Vec::new(),
            });
            self.projects.len() - 1
        });
        self.projects[at].versions.push(ProjectVersionFiles {
            version: version.clone(),
            files,
        });
        (self.uploads.keys).insert(key.to_owned(), (project, version.number));
        Ok(saved(&version))
    }
}

/// A digest as the storage writes it.
fn checksum(sha256: &str) -> String {
    let bytes: Vec<u8> = (0..32)
        .map(|at| u8::from_str_radix(&sha256[2 * at..2 * at + 2], 16).expect("it is a digest"))
        .collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn saved(version: &ProjectVersion) -> (u16, Vec<u8>) {
    json(
        201,
        &SaveProjectAnswer {
            saved: Some(version.clone()),
            missing: Vec::new(),
        },
    )
}
