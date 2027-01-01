//! A small cloud on this computer that has saved projects, for the tests. It
//! answers like the server does, and can lose the connection, damage a file
//! and count what was downloaded.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub use rspice_cloud_client::contract::ProjectFileRole;
use rspice_cloud_client::contract::{
    ArtifactDownload, ArtifactKind, MAX_PREVIEW_BYTES, NewerSave, Page, Project, ProjectVersion,
    ProjectVersionFiles, RenameProjectRequest, RestoreProjectVersionRequest, StoredProjectFile,
    StoredProjectFilePart,
};
use rspice_cloud_live::Uuid;
use sha2::{Digest as _, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::record::hexadecimal;

mod from_disk;
mod uploads;

/// The size of a part. The real one is larger.
const PART: usize = 10_000;

/// A file of a version: its role, its name and what is in it.
pub type TestFile = (ProjectFileRole, String, Vec<u8>);

/// The cloud. It answers until the test ends.
#[derive(Clone)]
pub struct TestCloud {
    address: SocketAddr,
    has: Arc<Mutex<Has>>,
}

#[derive(Default)]
struct Has {
    projects: Vec<Saved>,
    parts: HashMap<Uuid, Vec<u8>>,
    /// Every part that was downloaded whole, by its digest.
    downloaded: Vec<String>,
    /// The parts that arrive as something else.
    damaged: HashSet<String>,
    /// Nobody gets an answer.
    is_down: bool,
    /// How many more parts come before the connection is lost in the middle of
    /// one.
    parts_left: Option<usize>,
    uploads: uploads::Uploads,
}

fn largest_part(role: ProjectFileRole) -> usize {
    match role {
        ProjectFileRole::Preview => MAX_PREVIEW_BYTES as usize,
        _ => PART,
    }
}

/// The part that is the preview of the version with these files.
fn preview_in(files: &[StoredProjectFile]) -> Option<StoredProjectFilePart> {
    let preview = (files.iter()).find(|file| file.role == ProjectFileRole::Preview)?;
    preview.parts.first().cloned()
}

struct Saved {
    id: Uuid,
    name: String,
    /// The oldest first.
    versions: Vec<ProjectVersionFiles>,
}

impl Saved {
    fn seen(&self) -> Project {
        let newest = &self.versions[self.versions.len() - 1].version;
        Project {
            id: self.id,
            name: self.name.clone(),
            created_at: self.versions[0].version.saved_at.clone(),
            newest: newest.clone(),
            versions: self.versions.len() as u32,
            stored_bytes: newest.size_bytes,
            frees_bytes: newest.size_bytes,
        }
    }

    /// The versions as a list has them, newest first.
    fn listed(&self) -> Vec<ProjectVersion> {
        let mut versions: Vec<ProjectVersion> = (self.versions.iter())
            .map(|files| ProjectVersion {
                frees_bytes: Some(0),
                ..files.version.clone()
            })
            .collect();
        versions.reverse();
        versions[0].frees_bytes = None;
        versions
    }
}

/// The digest of `bytes` as the server writes it.
pub fn digest(bytes: &[u8]) -> String {
    hexadecimal(&Sha256::digest(bytes))
}

impl TestCloud {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("this computer has a free port");
        let cloud = Self {
            address: listener.local_addr().expect("the port is known"),
            has: Arc::default(),
        };
        let answers = cloud.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let cloud = answers.clone();
                std::thread::spawn(move || cloud.answer(stream));
            }
        });
        cloud
    }

    /// Where it is.
    pub fn url(&self) -> String {
        format!("http://{}/", self.address)
    }

    fn has(&self) -> MutexGuard<'_, Has> {
        self.has.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Save a version of `project` from the computer `computer`. Returns its
    /// number.
    pub fn save(
        &self,
        project: Uuid,
        name: &str,
        computer: &str,
        saved_at: &str,
        files: &[TestFile],
    ) -> u32 {
        let mut has = self.has();
        let files: Vec<StoredProjectFile> = (files.iter())
            .map(|(role, name, bytes)| StoredProjectFile {
                role: *role,
                name: name.clone(),
                parts: (bytes.chunks(largest_part(*role)))
                    .map(|part| {
                        let id = Uuid::new_v4();
                        has.parts.insert(id, part.to_vec());
                        StoredProjectFilePart {
                            artifact_id: id,
                            sha256: digest(part),
                            size_bytes: part.len() as u64,
                        }
                    })
                    .collect(),
            })
            .collect();
        let at = match has.projects.iter().position(|saved| saved.id == project) {
            Some(at) => at,
            None => {
                has.projects.push(Saved {
                    id: project,
                    name: name.to_owned(),
                    versions: Vec::new(),
                });
                has.projects.len() - 1
            }
        };
        let versions = &mut has.projects[at].versions;
        let number = versions.last().map_or(1, |last| last.version.number + 1);
        versions.push(ProjectVersionFiles {
            version: ProjectVersion {
                number,
                saved_at: saved_at.to_owned(),
                computer: computer.to_owned(),
                same_as: None,
                with_results: (files.iter()).any(|file| file.role == ProjectFileRole::Results),
                size_bytes: (files.iter().flat_map(|file| &file.parts))
                    .map(|part| part.size_bytes)
                    .sum(),
                frees_bytes: None,
                preview: preview_in(&files),
            },
            files,
        });
        number
    }

    /// The numbers of the versions of `project`, oldest first.
    pub fn versions(&self, project: Uuid) -> Vec<u32> {
        (self.has().projects.iter())
            .filter(|saved| saved.id == project)
            .flat_map(|saved| &saved.versions)
            .map(|files| files.version.number)
            .collect()
    }

    /// The preview of the newest version of `project`.
    pub fn preview(&self, project: Uuid) -> Option<StoredProjectFilePart> {
        let has = self.has();
        let saved = has.projects.iter().find(|saved| saved.id == project)?;
        saved.versions.last()?.version.preview.clone()
    }

    /// The name of `project`, when it is there.
    pub fn name(&self, project: Uuid) -> Option<String> {
        (self.has().projects.iter())
            .find(|saved| saved.id == project)
            .map(|saved| saved.name.clone())
    }

    /// Have the connection back, or lose it.
    pub fn set_down(&self, is_down: bool) {
        let mut has = self.has();
        has.is_down = is_down;
        has.parts_left = None;
    }

    /// Lose the connection in the middle of a part, after `parts` whole ones.
    pub fn lose_connection_after(&self, parts: usize) {
        self.has().parts_left = Some(parts);
    }

    /// Have the part of `bytes` that begins the file arrive as something else.
    pub fn damage(&self, bytes: &[u8], is_damaged: bool) {
        let part = digest(&bytes[..bytes.len().min(PART)]);
        let mut has = self.has();
        if is_damaged {
            has.damaged.insert(part);
        } else {
            has.damaged.remove(&part);
        }
    }

    /// The digests of the parts that were downloaded whole, in their order,
    /// and none from now on.
    pub fn take_downloaded(&self) -> Vec<String> {
        std::mem::take(&mut self.has().downloaded)
    }

    fn answer(&self, stream: TcpStream) {
        let mut reader = BufReader::new(stream);
        let mut first = String::new();
        if reader.read_line(&mut first).is_err() {
            return;
        }
        let (mut length, mut who, mut key) = (0, String::new(), String::new());
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) <= 2 {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                let value = value.trim();
                match name.to_ascii_lowercase().as_str() {
                    "content-length" => length = value.parse().unwrap_or(0),
                    "authorization" => value.clone_into(&mut who),
                    "idempotency-key" => value.clone_into(&mut key),
                    _ => {}
                }
            }
        }
        if first.starts_with("PUT")
            && let Some(bytes) = self.breaks_upload(length)
        {
            let _ = reader.read_exact(&mut vec![0; bytes]);
            return;
        }
        let mut body = vec![0; length];
        if reader.read_exact(&mut body).is_err() || self.has().is_down {
            return;
        }
        if first.starts_with("PUT") {
            self.wait_while_held();
        }
        let mut words = first.split_whitespace();
        let method = words.next().unwrap_or_default().to_owned();
        let target = words.next().unwrap_or_default().to_owned();
        let path = target.split('?').next().unwrap_or_default().to_owned();
        let mut stream = reader.into_inner();
        let path: Vec<&str> = path.split('/').skip(1).collect();
        if let ["part", id] = path[..]
            && method == "PUT"
        {
            let taken = self.take_upload(id.parse().unwrap_or_default(), &body);
            let (status, checksum) = taken.map_or((400, String::new()), |checksum| (200, checksum));
            let head = format!(
                "HTTP/1.1 {status} x\r\ncontent-length: 0\r\nx-amz-checksum-sha256: {checksum}\r\n\
                 connection: close\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes());
            return;
        }
        if let ["part", id] = path[..] {
            self.send_part(&mut stream, id.parse().unwrap_or_default());
            return;
        }
        let path = &path[2.min(path.len())..];
        let answer = (self.save_route(&method, path, &who, &key, &body))
            .unwrap_or_else(|| self.api(&method, path, &body));
        if self.has().is_down {
            return;
        }
        let (status, kind, body) = match answer {
            Ok((status, body)) => (status, "application/json", body),
            Err((status, body)) => (status, "application/problem+json", body),
        };
        let head = format!(
            "HTTP/1.1 {status} x\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\
             idempotency-replayed: true\r\nconnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&body);
    }

    fn send_part(&self, stream: &mut TcpStream, id: Uuid) {
        let (mut bytes, is_lost) = {
            let mut has = self.has();
            let bytes = has.parts.get(&id).cloned().unwrap_or_default();
            let is_lost = has.parts_left == Some(0);
            has.is_down |= is_lost;
            has.parts_left = has.parts_left.map(|left| left.saturating_sub(1));
            if !is_lost {
                has.downloaded.push(digest(&bytes));
            }
            (bytes, is_lost)
        };
        if self.has().damaged.contains(&digest(&bytes)) {
            bytes[0] ^= 1;
        }
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\ncontent-length: {}\r\n\
             cache-control: private, no-store\r\ncontent-disposition: attachment\r\n\
             connection: close\r\n\r\n",
            bytes.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let sent = if is_lost {
            bytes.len() / 2
        } else {
            bytes.len()
        };
        let _ = stream.write_all(&bytes[..sent]);
    }

    fn api(
        &self,
        method: &str,
        path: &[&str],
        body: &[u8],
    ) -> Result<(u16, Vec<u8>), (u16, Vec<u8>)> {
        let mut has = self.has();
        let missing = || problem(404, "not-found", serde_json::json!({}));
        let find = |has: &Has, id: &str| {
            let id: Uuid = id.parse().unwrap_or_default();
            (has.projects.iter())
                .position(|saved| saved.id == id)
                .ok_or_else(missing)
        };
        match (method, path) {
            ("GET", ["storage"]) => Ok(json(200, &has.storage())),
            ("GET", ["projects"]) => Ok(json(
                200,
                &Page {
                    items: has.projects.iter().map(Saved::seen).collect(),
                    next_cursor: None,
                },
            )),
            ("GET", ["projects", id]) => {
                let at = find(&has, id)?;
                Ok(json(200, &has.projects[at].seen()))
            }
            ("DELETE", ["projects", id]) => {
                let at = find(&has, id)?;
                has.projects.remove(at);
                has.delete_unused();
                Ok((204, Vec::new()))
            }
            (_, ["projects", id]) => {
                let at = find(&has, id)?;
                let asked: RenameProjectRequest =
                    serde_json::from_slice(body).map_err(|_| missing())?;
                has.projects[at].name = asked.name;
                Ok(json(200, &has.projects[at].seen()))
            }
            ("GET", ["projects", id, "versions"]) => {
                let at = find(&has, id)?;
                Ok(json(
                    200,
                    &Page {
                        items: has.projects[at].listed(),
                        next_cursor: None,
                    },
                ))
            }
            (_, ["projects", id, "versions", number, rest @ ..]) => {
                let at = find(&has, id)?;
                let versions = &mut has.projects[at].versions;
                let number: u32 = number.parse().unwrap_or(0);
                let index = (versions.iter())
                    .position(|files| files.version.number == number)
                    .ok_or_else(missing)?;
                let is_newest = index + 1 == versions.len();
                match (method, rest) {
                    ("GET", []) => Ok(json(200, &versions[index])),
                    ("DELETE", []) if is_newest => {
                        Err(problem(409, "last-version", serde_json::json!({})))
                    }
                    ("DELETE", []) => {
                        versions.remove(index);
                        Ok((204, Vec::new()))
                    }
                    ("POST", ["restore"]) => {
                        let asked: RestoreProjectVersionRequest =
                            serde_json::from_slice(body).map_err(|_| missing())?;
                        let newest = versions[versions.len() - 1].version.clone();
                        if asked.after_version != newest.number {
                            let newer = NewerSave {
                                number: newest.number,
                                computer: newest.computer,
                                saved_at: newest.saved_at,
                            };
                            let newer = serde_json::json!({ "newer_save": newer });
                            return Err(problem(409, "newer-save", newer));
                        }
                        let mut restored = versions[index].clone();
                        restored.version.same_as = Some(restored.version.saved_at);
                        restored.version.saved_at = now().1;
                        restored.version.computer = asked.computer;
                        restored.version.number = newest.number + 1;
                        versions.push(restored.clone());
                        Ok(json(201, &restored.version))
                    }
                    _ => Err(missing()),
                }
            }
            ("GET", ["artifacts", id, "download"]) => {
                let id: Uuid = id.parse().unwrap_or_default();
                let bytes = has.parts.get(&id).ok_or_else(missing)?;
                Ok(json(200, &self.download(id, bytes)))
            }
            _ => Err(missing()),
        }
    }

    fn download(&self, id: Uuid, bytes: &[u8]) -> ArtifactDownload {
        let (download_url, download_expires_at) = signed(
            &format!("{}part/{id}", self.url()),
            "host",
            "&response-cache-control=private%2C%20no-store&\
             response-content-disposition=attachment&\
             response-content-type=application%2Foctet-stream",
        );
        ArtifactDownload {
            artifact_id: id,
            kind: ArtifactKind::ProjectFile,
            file_name: None,
            content_type: "application/octet-stream".to_owned(),
            content_length: bytes.len() as u64,
            content_sha256: digest(bytes),
            download_url,
            download_expires_at,
        }
    }
}

/// `address` as the storage hands it out, with the names of the signed headers
/// and more to ask for, and until when it is good.
fn signed(address: &str, headers: &str, more: &str) -> (String, String) {
    let now = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap();
    let (date, _) = written(now);
    let url = format!(
        "{address}?X-Amz-Algorithm=AWS4-HMAC-SHA256&\
         X-Amz-Credential=TESTACCESS%2F{}%2Fauto%2Fs3%2Faws4_request&X-Amz-Date={date}&\
         X-Amz-Expires=300&X-Amz-SignedHeaders={headers}{more}&X-Amz-Signature={}",
        &date[..8],
        "a".repeat(64),
    );
    let until = now + time::Duration::seconds(300);
    (
        url,
        until.format(&Rfc3339).expect("the time can be written"),
    )
}

/// The time as an address has it, and as the server writes it.
fn now() -> (String, String) {
    written(OffsetDateTime::now_utc().replace_nanosecond(0).unwrap())
}

fn written(now: OffsetDateTime) -> (String, String) {
    let date = format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );
    (date, now.format(&Rfc3339).expect("the time can be written"))
}

fn json(status: u16, answer: &impl serde::Serialize) -> (u16, Vec<u8>) {
    let answer = serde_json::to_vec(answer).expect("the answer can be written");
    (status, answer)
}

fn problem(status: u16, name: &str, more: serde_json::Value) -> (u16, Vec<u8>) {
    let mut problem = serde_json::json!({
        "type": format!("https://rspice.app/problems/{name}"),
        "title": name,
        "status": status,
        "detail": name,
        "instance": "",
    });
    if let (Some(problem), Some(more)) = (problem.as_object_mut(), more.as_object()) {
        problem.extend(more.clone());
    }
    json(status, &problem)
}
