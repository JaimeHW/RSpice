//! What became of a project in the cloud while it was not open here.

use std::sync::{Arc, Mutex, PoisonError};

use rspice_cloud_client::contract::{ProjectFilePart, ProjectFileRole, ProjectVersion};

use super::files::{Contents, Source, Trouble};
use super::record::{KnownVersion, Record, files_of, project_file};
use crate::product::ContentDigest;
use crate::services::server::{Failure, Server, beside};
use crate::services::uploads::{Flag, Progress};

/// How often the cloud is asked when a version disappears while it is read.
const ATTEMPTS: usize = 3;

/// A project that was opened.
#[derive(Debug, Clone)]
pub struct Opened {
    pub source: Source,
    pub record: Record,
    /// What the project file holds apart from its results.
    pub design: Option<ContentDigest>,
}

/// How the project here stands to the one in the cloud.
#[derive(Debug, Clone, PartialEq)]
pub struct Stands {
    /// Its name in the cloud.
    pub name: String,
    pub how: How,
}

#[derive(Debug, Clone, PartialEq)]
pub enum How {
    /// The file here is this version, the newest one.
    Newest(KnownVersion),
    /// It follows the newest version, and was not sent.
    Unsent(Local),
    /// Another computer saved this version, and nothing changed here.
    Newer {
        cloud: ProjectVersion,
        here: Local,
        download_bytes: u64,
    },
    /// Another computer saved this version, and it changed here too.
    SavedElsewhere { cloud: ProjectVersion, here: Local },
    /// It is not in the cloud any more.
    Deleted,
}

/// The project as it is on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Local {
    pub saved_at: String,
    pub size: u64,
}

/// Why it is not known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unknown {
    Cloud(Failure),
    /// The files here could not be read, and why.
    Here(String),
}

impl From<Failure> for Unknown {
    fn from(failure: Failure) -> Self {
        Self::Cloud(failure)
    }
}

impl From<Trouble> for Unknown {
    fn from(trouble: Trouble) -> Self {
        Self::Here(match trouble {
            Trouble::Changed(name) => format!("“{name}” changed while it was read."),
            Trouble::Unreadable(why) => why,
        })
    }
}

/// A question to the cloud about a project that was opened. It waits for the
/// connection, and is over when this is dropped.
pub struct Checking(Arc<Shared>);

#[derive(Default)]
struct Shared {
    answer: Mutex<Option<Result<Stands, Unknown>>>,
    progress: Progress,
    stop: Flag,
}

impl Drop for Checking {
    fn drop(&mut self) {
        self.0.stop.set();
    }
}

impl Checking {
    pub(crate) fn start(server: &Server, opened: Opened) -> Self {
        let server = server.clone().for_this_person();
        let shared = Arc::new(Shared::default());
        let work = Arc::clone(&shared);
        beside(move || async move {
            let answer = tokio::select! {
                biased;
                () = work.stop.wait() => return,
                answer = stands(&server, &work.progress, &opened) => answer,
            };
            *(work.answer.lock()).unwrap_or_else(PoisonError::into_inner) = Some(answer);
            server.draw();
        });
        Self(shared)
    }

    /// The answer, once.
    pub fn take(&self) -> Option<Result<Stands, Unknown>> {
        (self.0.answer.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Whether RSpice is trying to reach the server again.
    pub fn waiting(&self) -> bool {
        self.0.progress.waiting()
    }
}

async fn stands(server: &Server, progress: &Progress, opened: &Opened) -> Result<Stands, Unknown> {
    let record = &opened.record;
    let id = record.project;
    for _ in 0..ATTEMPTS {
        let project = progress
            .ask(server, async |cloud, token| {
                cloud.get_project(token, id).await
            })
            .await;
        let project = match project {
            Err(Failure::NotFound) => {
                return Ok(Stands {
                    name: record.name.clone(),
                    how: How::Deleted,
                });
            }
            project => project?,
        };
        let newest = project.newest;
        let known = (record.version.as_ref()).filter(|version| version.number == newest.number);
        let how = match known {
            Some(known) => unchanged_there(opened, known).await?,
            None => {
                let files = progress
                    .ask(server, async |cloud, token| {
                        cloud.get_project_version(token, id, newest.number).await
                    })
                    .await;
                match files {
                    // A newer one was saved, and this one deleted.
                    Err(Failure::NotFound) => continue,
                    files => changed_there(opened, newest, files_of(&files?)).await?,
                }
            }
        };
        return Ok(Stands {
            name: project.name,
            how,
        });
    }
    Err(Failure::NotFound.into())
}

/// The newest version is the one that this computer knows.
async fn unchanged_there(opened: &Opened, known: &KnownVersion) -> Result<How, Unknown> {
    if known.design.is_some() && known.design == opened.design {
        return Ok(How::Newest(known.clone()));
    }
    let contents = look(opened, known).await?;
    if contents.has_project_file(&known.files).await? {
        return Ok(How::Newest(KnownVersion {
            design: opened.design,
            ..known.clone()
        }));
    }
    Ok(How::Unsent(local(opened, &contents)))
}

/// Another version is the newest one.
async fn changed_there(
    opened: &Opened,
    newest: ProjectVersion,
    files: Vec<rspice_cloud_client::contract::ProjectFile>,
) -> Result<How, Unknown> {
    let record = &opened.record;
    let theirs = |design| {
        How::Newest(KnownVersion {
            number: newest.number,
            saved_at: newest.saved_at.clone(),
            files: files.clone(),
            design,
        })
    };
    let ours =
        (record.unanswered.iter()).find(|version| version.project_file == project_file(&files));
    if let Some(ours) = ours {
        return Ok(theirs(ours.design));
    }
    let before = record.version.as_ref();
    let here = (opened.source)
        .look(before.map_or(&[], |version| &version.files), true)
        .await
        .map_err(Unknown::Here)?;
    if here.is(&files, &record.read).await? {
        return Ok(theirs(opened.design));
    }
    let changed = match before.filter(|version| version.number > 0) {
        None => true,
        Some(_) if record.unsent.is_some() => true,
        Some(version) => {
            let same_design = match (version.design, opened.design) {
                (Some(then), Some(now)) => then == now,
                _ => here.has_project_file(&version.files).await?,
            };
            !same_design
                || !(here.has(ProjectFileRole::Linked, &version.files, &record.read)).await?
        }
    };
    let local = local(opened, &here);
    if changed {
        return Ok(How::SavedElsewhere {
            cloud: newest,
            here: local,
        });
    }
    let parts = |files: &[rspice_cloud_client::contract::ProjectFile]| -> Vec<ProjectFilePart> {
        files.iter().flat_map(|file| file.parts.clone()).collect()
    };
    let have = before.map_or_else(Vec::new, |version| parts(&version.files));
    let mut wanted = parts(&files);
    wanted.sort_by(|one, other| one.sha256.cmp(&other.sha256));
    wanted.dedup();
    wanted.retain(|part| !have.contains(part));
    Ok(How::Newer {
        cloud: newest,
        here: local,
        download_bytes: wanted.iter().map(|part| part.size_bytes).sum(),
    })
}

async fn look(opened: &Opened, version: &KnownVersion) -> Result<Contents, Unknown> {
    let look = opened.source.look(&version.files, true).await;
    look.map_err(Unknown::Here)
}

fn local(opened: &Opened, here: &Contents) -> Local {
    let record = &opened.record;
    let (with_results, without_results) = here.sizes();
    let before = || record.version.as_ref().map(|version| &version.saved_at);
    Local {
        saved_at: (record.unsent.clone())
            .or_else(|| opened.source.written_at())
            .or_else(|| before().cloned())
            .unwrap_or_default(),
        size: match record.each_save {
            super::EachSave::WithoutResults => without_results,
            _ => with_results,
        },
    }
}
