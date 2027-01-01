//! One Save on its way to the cloud.
//!
//! The server is told which files the version consists of, and answers which of
//! them it does not have. These go up, and the same question makes the version.
//! What this computer knows of the project is kept before the question and
//! after the answer, so a Save goes on where it was after a lost connection
//! and after RSpice was closed, and nothing is sent twice.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::{StreamExt as _, stream};
use rspice_cloud_client::contract::{
    ArtifactKind, NewerSave, ProjectVersion, ProjectVersionFiles, SaveProjectAnswer,
    SaveProjectRequest,
};
use rspice_cloud_client::{BearerToken, CloudClient, CloudError, CloudResponse, IdempotencyKey};
use rspice_cloud_live::Uuid;

use super::files::{Ready, Source, Trouble};
use super::preview;
use super::record::{
    KnownVersion, Record, Records, Unanswered, files_of, project_file, same_files,
};
use crate::product::ContentDigest;
use crate::services::server::{Failure, Server, beside};
use crate::services::uploads::{AT_ONCE, Flag, Progress, Upload};

/// How often a sending begins again by itself before it says that it failed:
/// when a file changed under it, or the server lost one.
const ATTEMPTS: usize = 3;

/// A Save to send.
#[derive(Debug, Clone)]
pub struct Order {
    pub source: Source,
    pub project: Uuid,
    pub account: Uuid,
    /// The newest version this computer knows, or nothing for a project that
    /// is not in the cloud.
    pub after: Option<u32>,
    /// What a project is called that is not in the cloud.
    pub name: String,
    /// The name of this computer.
    pub computer: String,
    pub with_results: bool,
    /// When the person saved (RFC 3339).
    pub saved_at: String,
    /// What the project file holds apart from its results.
    pub design: Option<ContentDigest>,
    /// Whether nothing is sent before what the project reads from other
    /// folders is copied into its own.
    pub copies: bool,
    /// Whether nothing is sent when the cloud has the files as they are.
    pub only_if_new: bool,
}

/// Where a sending is.
#[derive(Debug, Clone, PartialEq)]
pub enum Stage {
    UnderWay {
        /// The bytes that are up and those that have to be. Nothing is known
        /// of them while RSpice finds out what is new.
        bytes: Option<(u64, u64)>,
        /// Whether RSpice is trying to reach the server again.
        waiting: bool,
    },
    Sent(ProjectVersion),
    /// The cloud had everything already.
    NothingNew,
    /// The project reads files from other folders, which are copied into its
    /// own first. Nothing was sent.
    HasToCopy,
    NotSent(Why),
    /// Somebody stopped it. The Save is not in the cloud.
    Stopped,
}

/// Why a Save is not in the cloud.
#[derive(Debug, Clone, PartialEq)]
pub enum Why {
    /// Another computer saved this version in the meantime.
    SavedElsewhere(ProjectVersion),
    StorageFull {
        needs: u64,
        free: u64,
    },
    NoPlan,
    SignedOut,
    Deleted,
    /// Anything else, as a sentence.
    Failed(String),
}

impl From<Failure> for Why {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::StorageFull { needs, free } => Self::StorageFull { needs, free },
            Failure::NoPlan => Self::NoPlan,
            Failure::SignedOut => Self::SignedOut,
            Failure::NotFound => Self::Deleted,
            Failure::Refused(why) => Self::Failed(why),
            Failure::NoConnection => Self::Failed("RSpice Cloud could not be reached.".to_owned()),
            _ => Self::Failed("RSpice Cloud could not save this version.".to_owned()),
        }
    }
}

/// Why one attempt ended without a version.
enum Ended {
    File(Trouble),
    Why(Why),
    NothingNew,
    HasToCopy,
    /// The cloud is not what it was when this Save was asked for: it follows
    /// this version now.
    Again(Option<u32>),
}

impl From<Failure> for Ended {
    fn from(failure: Failure) -> Self {
        Self::Why(failure.into())
    }
}

/// A Save being sent. The window and the work hold it together.
#[derive(Clone)]
pub struct Sending(Arc<Shared>);

struct Shared {
    server: Server,
    records: Records,
    order: Order,
    state: Mutex<State>,
    progress: Progress,
    stop: Flag,
}

struct State {
    stage: Stage,
    size: u64,
}

impl std::fmt::Debug for Sending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("Sending")
            .field(&self.stage())
            .finish()
    }
}

impl Sending {
    /// Start to send `order` in the name of whoever is signed in.
    pub(crate) fn start(server: &Server, records: Records, order: Order) -> Self {
        let shared = Arc::new(Shared {
            server: server.clone().for_this_person(),
            records,
            order,
            state: Mutex::new(State {
                stage: Stage::UnderWay {
                    bytes: None,
                    waiting: false,
                },
                size: 0,
            }),
            progress: Progress::default(),
            stop: Flag::default(),
        });
        let work = Arc::clone(&shared);
        beside(move || async move {
            let end = tokio::select! {
                biased;
                () = work.stop.wait() => Stage::Stopped,
                end = work.send() => end,
            };
            work.enter(end);
        });
        Self(shared)
    }

    /// Give it up. What is up already is used by the next Save.
    pub(crate) fn stop(&self) {
        self.0.stop.set();
    }

    pub fn order(&self) -> &Order {
        &self.0.order
    }

    pub fn stage(&self) -> Stage {
        let stage = self.0.state().stage.clone();
        match stage {
            Stage::UnderWay { bytes, .. } => Stage::UnderWay {
                bytes: bytes.map(|(_, of)| (self.0.progress.sent().min(of), of)),
                waiting: self.0.progress.waiting(),
            },
            stage => stage,
        }
    }

    /// The size of the whole version. 0 until its files were read.
    pub fn size(&self) -> u64 {
        self.0.state().size
    }
}

impl Shared {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn enter(&self, stage: Stage) {
        self.state().stage = stage;
        self.server.draw();
    }

    async fn send(&self) -> Stage {
        let mut after = self.order.after;
        let mut trouble = None;
        for _ in 0..ATTEMPTS {
            self.enter(Stage::UnderWay {
                bytes: None,
                waiting: false,
            });
            match self.attempt(after).await {
                Ok(version) => return Stage::Sent(version),
                Err(Ended::Why(why)) => return Stage::NotSent(why),
                Err(Ended::NothingNew) => return Stage::NothingNew,
                Err(Ended::HasToCopy) => return Stage::HasToCopy,
                Err(Ended::Again(now)) => after = now,
                Err(Ended::File(Trouble::Unreadable(why))) => {
                    return Stage::NotSent(Why::Failed(why));
                }
                // The project is saved once more in the meantime, or its
                // results are being written: what is there now is sent.
                Err(Ended::File(Trouble::Changed(name))) => trouble = Some(name),
            }
        }
        Stage::NotSent(Why::Failed(match trouble {
            Some(name) => format!(
                "“{name}” changed while RSpice sent the project. Save the project once more to \
                 send it."
            ),
            None => "RSpice Cloud could not save this version.".to_owned(),
        }))
    }

    async fn attempt(&self, after: Option<u32>) -> Result<ProjectVersion, Ended> {
        let before = self.record();
        let (known, number, version, unanswered) = match before {
            Some(record) => {
                let version = record.version;
                let number = version.as_ref().map(|version| version.number);
                let files = version.map_or_else(Vec::new, |version| version.files);
                (record.read, number, files, record.unanswered)
            }
            None => Default::default(),
        };
        // The Save before this one can have arrived after all.
        let after = after.max(number);
        let order = &self.order;
        let look = order.source.look(&version, order.with_results).await;
        let contents = look.map_err(|why| Ended::File(Trouble::Unreadable(why)))?;
        if order.copies && !contents.elsewhere.is_empty() {
            return Err(Ended::HasToCopy);
        }
        let without: Vec<String> = (contents.elsewhere.iter())
            .map(|file| file.name.clone())
            .collect();
        if order.only_if_new {
            if (contents.is(&version, &known).await).map_err(Ended::File)? {
                self.change(|record| record.without = without);
                return Err(Ended::NothingNew);
            }
            self.change(|record| {
                record.unsent.get_or_insert_with(|| order.saved_at.clone());
            });
        }
        let mut ready = contents.read(&known).await.map_err(Ended::File)?;
        // What the version is known by. Its preview is not part of that.
        let ours = ready.list();
        if let Some(preview) = preview::of(&ready, &order.source).await {
            ready.add_preview(preview);
        }
        self.state().size = ready.size();
        let request = SaveProjectRequest {
            after_version: after,
            name: after.is_none().then(|| self.order.name.clone()),
            computer: self.order.computer.clone(),
            files: ready.list(),
        };
        // An answer that never comes must not make this version look like that
        // of another computer.
        self.change(|record| {
            record.read.clone_from(&ready.read);
            record.without = without;
            let this = Unanswered {
                project_file: project_file(&ours).to_vec(),
                design: self.order.design,
            };
            if !record.unanswered.contains(&this) {
                record.unanswered.push(this);
            }
        });
        let version = match self.save(&request, &ready).await {
            Ok(version) => version,
            Err(Ended::Why(Why::SavedElsewhere(newer))) => {
                let theirs = self.files_of(newer.number).await?;
                let files = files_of(&theirs);
                let before = (unanswered.iter())
                    .find(|version| version.project_file == project_file(&files));
                if same_files(&files, &ours) {
                    // The answer to the last question was lost.
                    theirs.version
                } else if let Some(before) = before {
                    let number = theirs.version.number;
                    self.change(|record| {
                        record.version = Some(KnownVersion {
                            number,
                            saved_at: theirs.version.saved_at.clone(),
                            files,
                            design: before.design,
                        });
                    });
                    return Err(Ended::Again(Some(number)));
                } else {
                    return Err(Ended::Why(Why::SavedElsewhere(theirs.version)));
                }
            }
            Err(why) => return Err(why),
        };
        self.change(|record| {
            record.version = Some(KnownVersion {
                number: version.number,
                saved_at: version.saved_at.clone(),
                files: ours,
                design: self.order.design,
            });
            record.unanswered.clear();
            // A newer Save is still to be sent.
            if record.unsent.as_ref() == Some(&self.order.saved_at) {
                record.unsent = None;
            }
        });
        Ok(version)
    }

    /// Have the version made, and bring up what the server does not have.
    async fn save(
        &self,
        request: &SaveProjectRequest,
        ready: &Ready,
    ) -> Result<ProjectVersion, Ended> {
        let key = Uuid::new_v4().to_string();
        let key = IdempotencyKey::new(&key).map_err(|_| Failure::Server)?;
        let project = self.order.project;
        // A file that the server loses in the meantime goes up again.
        for _ in 0..ATTEMPTS {
            let answer: SaveProjectAnswer = self
                .ask(async |cloud, token| cloud.save_project(token, project, &key, request).await)
                .await
                .map_err(|failure| match failure {
                    Failure::NewerSave(newer) => Ended::Why(Why::SavedElsewhere(unread(&newer))),
                    failure => failure.into(),
                })?;
            match answer.saved {
                Some(version) => return Ok(version),
                None => self.bring_up(ready, &answer.missing).await?,
            }
        }
        Err(Failure::Server.into())
    }

    async fn bring_up(&self, ready: &Ready, missing: &[String]) -> Result<(), Ended> {
        let sizes: Vec<u64> = (missing.iter())
            .map(|sha256| ready.size_of(sha256).unwrap_or(0))
            .collect();
        self.progress.sent.store(0, Ordering::Relaxed);
        self.enter(Stage::UnderWay {
            bytes: Some((0, sizes.iter().sum())),
            waiting: false,
        });
        let uploads = missing.iter().zip(sizes).map(|(sha256, size)| async move {
            let upload = Upload {
                kind: ArtifactKind::ProjectFile,
                size,
                sha256: sha256.clone(),
            };
            // The same file has the same key on each attempt and after RSpice
            // was closed. So an upload that broke off goes on as itself, and
            // does not take the room of another one.
            let key = |used| format!("project-file-{sha256}-{used}");
            let bytes = async || ready.bytes(sha256).await.map_err(Ended::File);
            upload
                .bring_up(&self.server, &self.progress, Duration::MAX, key, bytes)
                .await
        });
        let mut under_way = stream::iter(uploads).buffer_unordered(AT_ONCE);
        while let Some(up) = under_way.next().await {
            up?;
        }
        Ok(())
    }

    /// The files of the version `number`, which another computer saved.
    async fn files_of(&self, number: u32) -> Result<ProjectVersionFiles, Ended> {
        let project = self.order.project;
        let files = self
            .ask(async |cloud, token| cloud.get_project_version(token, project, number).await)
            .await;
        files.map_err(|failure| match failure {
            // It is not the newest one any more, and was deleted.
            Failure::NotFound => Ended::Again(self.order.after),
            failure => failure.into(),
        })
    }

    async fn ask<T>(
        &self,
        call: impl AsyncFn(&CloudClient, &BearerToken<'_>) -> Result<CloudResponse<T>, CloudError>,
    ) -> Result<T, Failure> {
        self.progress.ask(&self.server, call).await
    }

    fn record(&self) -> Option<Record> {
        let Order {
            source,
            project,
            account,
            ..
        } = &self.order;
        self.records.read(&source.file, *project, *account)
    }

    /// Change what is known of the project, unless it is forgotten by now.
    fn change(&self, change: impl FnOnce(&mut Record)) {
        let Order {
            source,
            project,
            account,
            ..
        } = &self.order;
        (self.records).change(&source.file, *project, *account, change);
    }
}

/// The version that another computer made, as long as its files are not read.
fn unread(newer: &NewerSave) -> ProjectVersion {
    ProjectVersion {
        number: newer.number,
        saved_at: newer.saved_at.clone(),
        computer: newer.computer.clone(),
        same_as: None,
        with_results: false,
        size_bytes: 0,
        frees_bytes: None,
        preview: None,
    }
}
