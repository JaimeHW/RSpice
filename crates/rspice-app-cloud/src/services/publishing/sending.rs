//! One version of a page on its way to the server.
//!
//! The files go first, each under a key of its own, so that a file that is up
//! is never sent twice. Then one last request makes the page from them. When
//! its answer is lost, the same request with the same key says whether the
//! page was made. The project therefore keeps the request before it goes out:
//! see [`PendingVersion`].

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::{StreamExt as _, stream};
use rspice_cloud_client::IdempotencyKey;
use rspice_cloud_client::contract::{
    ArtifactState, ClientUploadArtifactKind, CreateArtifactUploadRequest, CreatePublicationRequest,
    PublicationVisibility,
};
use rspice_project::publication::{PendingVersion, PublishedEntry};
use rspice_publication::pack::Packed;
use sha2::{Digest as _, Sha256};
use tokio::sync::Notify;
use uuid::Uuid;

use super::{Failure, ON_ITS_WAY, Patience, Server, beside};
use crate::services::pause::pause;

/// How many files are on their way at once.
const AT_ONCE: usize = 4;
/// How long the last request waits for the project to keep it. A window that
/// is minimised draws no frame that could answer.
const KEPT: Duration = Duration::from_secs(5);

/// A page to send.
pub struct Order {
    /// The page's address: the part after the host.
    pub slug: String,
    /// The newest version the author knows, or nothing for a new page.
    pub after: Option<u32>,
    pub listed: bool,
    pub what_changed: String,
    pub packed: Arc<Packed>,
    /// What the page's list held, for the next version.
    pub entries: BTreeMap<String, PublishedEntry>,
}

/// Where a sending is.
#[derive(Debug, Clone, PartialEq)]
pub enum Stage {
    Uploading {
        sent: u64,
        total: u64,
        /// Whether RSpice is trying to reach the server again.
        waiting: bool,
    },
    /// Everything is up, and the project should keep this request.
    Keep(PendingVersion),
    /// The last request is on its way.
    LastStep,
    Published(Sent),
    /// The page was not published.
    Failed(Failure),
    /// The answer to the last request is lost.
    Unknown,
    Stopped,
}

/// What was published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub version: u32,
    /// The page's full address.
    pub url: String,
}

/// A page being sent. The window and the work hold it together.
#[derive(Clone)]
pub struct Sending(Arc<Shared>);

impl std::fmt::Debug for Sending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("Sending")
            .field(&self.stage())
            .finish()
    }
}

struct Shared {
    server: Server,
    order: Order,
    files: Mutex<Vec<File>>,
    /// The key of the last request. New files take a new one.
    key: Mutex<String>,
    stage: Mutex<Stage>,
    sent: AtomicU64,
    waiting: AtomicBool,
    stop: Flag,
    kept: Flag,
}

/// A file of the page, and how far it is.
#[derive(Clone)]
struct File {
    /// The description, or a part by its index.
    part: Option<usize>,
    key: String,
    size: u64,
    sha256: String,
    up: Option<Uuid>,
}

/// Something that happens once and that a task can wait for.
#[derive(Default)]
struct Flag {
    set: AtomicBool,
    notify: Notify,
}

impl Flag {
    fn set(&self) {
        self.set.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    fn clear(&self) {
        self.set.store(false, Ordering::Release);
    }

    async fn wait(&self) {
        loop {
            let next = self.notify.notified();
            tokio::pin!(next);
            next.as_mut().enable();
            if self.set.load(Ordering::Acquire) {
                return;
            }
            next.await;
        }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Sending {
    /// Start to send `order`.
    pub(crate) fn start(server: Server, order: Order) -> Self {
        let total = order.packed.size();
        let sending = Self(Arc::new(Shared {
            server: server.for_this_person(),
            files: Mutex::default(),
            key: Mutex::new(Uuid::new_v4().to_string()),
            stage: Mutex::new(Stage::Uploading {
                sent: 0,
                total,
                waiting: false,
            }),
            order,
            sent: AtomicU64::new(0),
            waiting: AtomicBool::new(false),
            stop: Flag::default(),
            kept: Flag::default(),
        }));
        sending.go();
        sending
    }

    /// Go on after a failure, from where it was.
    pub(crate) fn go(&self) {
        let shared = Arc::clone(&self.0);
        shared.stop.clear();
        beside(move || async move {
            let end = tokio::select! {
                biased;
                () = shared.stop.wait() => Stage::Stopped,
                end = shared.send() => end,
            };
            shared.enter(end);
        });
    }

    /// Whether the person who began it is signed in.
    pub(crate) fn goes_on(&self) -> bool {
        self.0.server.signed_in().is_some()
    }

    /// Stop the upload. The files that are up are never published, and the
    /// server deletes them within a day.
    pub(crate) fn stop(&self) {
        self.0.stop.set();
    }

    /// The project holds the request of [`Stage::Keep`].
    pub(crate) fn kept(&self) {
        self.0.kept.set();
    }

    pub fn order(&self) -> &Order {
        &self.0.order
    }

    pub fn stage(&self) -> Stage {
        let stage = locked(&self.0.stage).clone();
        match stage {
            Stage::Uploading { total, .. } => Stage::Uploading {
                sent: self.0.sent.load(Ordering::Relaxed).min(total),
                total,
                waiting: self.0.waiting.load(Ordering::Relaxed),
            },
            stage => stage,
        }
    }
}

impl Shared {
    fn enter(&self, stage: Stage) {
        *locked(&self.stage) = stage;
        self.draw();
    }

    fn draw(&self) {
        if let Some(ctx) = &self.server.repaint {
            ctx.request_repaint();
        }
    }

    async fn send(&self) -> Stage {
        // Files that the server lost are uploaded once more.
        for _ in 0..2 {
            if let Err(failure) = self.upload().await {
                return Stage::Failed(failure);
            }
            match self.publish().await {
                Ok(sent) => return Stage::Published(sent),
                Err(Failure::NoConnection) => return Stage::Unknown,
                Err(Failure::FilesGone) => self.start_over(),
                Err(failure) => return Stage::Failed(failure),
            }
        }
        Stage::Failed(Failure::Server)
    }

    /// Forget what is up: the server has it no longer.
    fn start_over(&self) {
        locked(&self.files).clear();
        *locked(&self.key) = Uuid::new_v4().to_string();
        self.sent.store(0, Ordering::Relaxed);
        self.kept.clear();
    }

    fn bytes(&self, file: &File) -> &Vec<u8> {
        match file.part {
            None => &self.order.packed.description,
            Some(part) => &self.order.packed.parts[part],
        }
    }

    /// The page's files. The first call names each.
    fn files(&self) -> Vec<File> {
        let mut files = locked(&self.files);
        if files.is_empty() {
            let packed = &self.order.packed;
            let parts = (0..packed.parts.len()).map(Some);
            files.extend(std::iter::once(None).chain(parts).map(|part| {
                let bytes = part.map_or(&packed.description, |part| &packed.parts[part]);
                let sha256 = match part {
                    Some(part) => packed.page.parts[part].sha256.clone(),
                    None => hexadecimal(&Sha256::digest(bytes)),
                };
                File {
                    part,
                    key: Uuid::new_v4().to_string(),
                    size: bytes.len() as u64,
                    sha256,
                    up: None,
                }
            }));
        }
        files.clone()
    }

    async fn upload(&self) -> Result<(), Failure> {
        self.enter(Stage::Uploading {
            sent: 0,
            total: self.order.packed.size(),
            waiting: false,
        });
        let files = self.files();
        let up = files
            .iter()
            .filter(|file| file.up.is_some())
            .map(|file| file.size)
            .sum();
        self.sent.store(up, Ordering::Relaxed);
        let missing = (files.iter().enumerate())
            .filter(|(_, file)| file.up.is_none())
            .map(|(index, file)| async move { (index, self.upload_file(index, file).await) });
        let mut under_way = stream::iter(missing).buffer_unordered(AT_ONCE);
        while let Some((index, up)) = under_way.next().await {
            let up = up?;
            locked(&self.files)[index].up = Some(up);
        }
        Ok(())
    }

    /// Bring one file up, and go on after a lost connection.
    async fn upload_file(&self, index: usize, file: &File) -> Result<Uuid, Failure> {
        let mut key = file.key.clone();
        let mut patience = Patience::of(ON_ITS_WAY);
        loop {
            let counted = Arc::new(Counted::default());
            let failure = match self.try_file(&key, file, &counted).await {
                Ok(id) => {
                    self.waiting.store(false, Ordering::Relaxed);
                    return Ok(id);
                }
                Err(failure) => failure,
            };
            // What did not arrive is sent again.
            self.sent
                .fetch_sub(counted.sent.swap(0, Ordering::Relaxed), Ordering::Relaxed);
            let was_refused = counted.refused.load(Ordering::Relaxed);
            match failure {
                Failure::NoConnection => {
                    self.waiting.store(true, Ordering::Relaxed);
                    self.draw();
                    // A slow connection that breaks again and again still gets
                    // there. A storage that says no does not.
                    if counted.moved.load(Ordering::Relaxed) && !was_refused {
                        patience = Patience::of(ON_ITS_WAY);
                    }
                }
                Failure::FilesGone => {
                    key = Uuid::new_v4().to_string();
                    locked(&self.files)[index].key.clone_from(&key);
                }
                failure => return Err(failure),
            }
            if !patience.goes_on().await {
                return Err(match was_refused {
                    true => Failure::Server,
                    false => Failure::NoConnection,
                });
            }
        }
    }

    async fn try_file(
        &self,
        key: &str,
        file: &File,
        counted: &Arc<Counted>,
    ) -> Result<Uuid, Failure> {
        let request = CreateArtifactUploadRequest {
            kind: ClientUploadArtifactKind::PublicationFile,
            file_name: None,
            content_type: "application/octet-stream".to_owned(),
            content_length: file.size,
            content_sha256: file.sha256.clone(),
        };
        let key = IdempotencyKey::new(key).map_err(|_| Failure::Server)?;
        let made = (self.server)
            .ask(async |cloud, token| {
                cloud
                    .create_artifact_upload_idempotent(token, &key, &request)
                    .await
            })
            .await?;
        let id = made.artifact.id;
        match made.artifact.state {
            ArtifactState::Available => {
                self.count(counted, file.size);
                return Ok(id);
            }
            ArtifactState::Uploading if made.upload_url.is_some() => {}
            _ => return Err(Failure::FilesGone),
        }
        self.waiting.store(false, Ordering::Relaxed);
        let bytes = Arc::new(self.bytes(file).clone());
        let (sent, watch) = tokio::sync::watch::channel(0);
        let upload = self
            .server
            .cloud
            .upload_artifact(&made, bytes, move |bytes| {
                let _ = sent.send(bytes);
            });
        self.counting(upload, watch, counted)
            .await
            .map_err(|error| {
                log::info!("a file of a page was not uploaded: {error}");
                let is_answer = error.status().is_some();
                counted.refused.store(is_answer, Ordering::Relaxed);
                Failure::NoConnection
            })?;
        self.count(counted, file.size);
        (self.server)
            .ask(async |cloud, token| cloud.complete_artifact_upload(token, id).await)
            .await?;
        Ok(id)
    }

    /// Wait for `upload` and count what it has sent.
    async fn counting<T>(
        &self,
        upload: impl Future<Output = T>,
        mut watch: tokio::sync::watch::Receiver<u64>,
        counted: &Counted,
    ) -> T {
        tokio::pin!(upload);
        let mut open = true;
        loop {
            tokio::select! {
                biased;
                end = &mut upload => return end,
                changed = watch.changed(), if open => {
                    open = changed.is_ok();
                    let sent = *watch.borrow_and_update();
                    self.count(counted, sent);
                }
            }
        }
    }

    /// `sent` bytes of the file `counted` counts are up.
    fn count(&self, counted: &Counted, sent: u64) {
        let before = counted.sent.fetch_max(sent, Ordering::Relaxed);
        if sent > before {
            counted.moved.store(true, Ordering::Relaxed);
            self.sent.fetch_add(sent - before, Ordering::Relaxed);
            self.draw();
        }
    }

    /// Make the page from the files.
    async fn publish(&self) -> Result<Sent, Failure> {
        let ids = (self.files().iter())
            .map(|file| file.up)
            .collect::<Option<Vec<_>>>()
            .ok_or(Failure::Server)?;
        let [description, parts @ ..] = ids.as_slice() else {
            return Err(Failure::Server);
        };
        let key = locked(&self.key).clone();
        let pending = PendingVersion {
            key,
            after: self.order.after,
            listed: self.order.listed,
            what_changed: self.order.what_changed.clone(),
            description: *description,
            parts: parts.to_vec(),
            entries: self.order.entries.clone(),
        };
        self.enter(Stage::Keep(pending.clone()));
        tokio::select! {
            () = self.kept.wait() => {}
            () = pause(KEPT) => log::warn!("the project did not keep the last request"),
        }
        self.enter(Stage::LastStep);
        ask_for(&self.server, &self.order.slug, &pending).await
    }
}

/// How one attempt to bring a file up went.
#[derive(Default)]
struct Counted {
    /// The bytes that are up.
    sent: AtomicU64,
    moved: AtomicBool,
    /// The storage answered, and did not take the file.
    refused: AtomicBool,
}

/// Ask the server to make the version `pending`, or what it made of it.
pub(super) async fn ask_for(
    server: &Server,
    slug: &str,
    pending: &PendingVersion,
) -> Result<Sent, Failure> {
    let request = CreatePublicationRequest {
        slug: slug.to_owned(),
        after_version: pending.after,
        visibility: visibility(pending.listed),
        what_changed: (!pending.what_changed.is_empty()).then(|| pending.what_changed.clone()),
        description: pending.description,
        parts: pending.parts.clone(),
    };
    let key = IdempotencyKey::new(&pending.key).map_err(|_| Failure::Server)?;
    let published = server
        .ask_patiently(ON_ITS_WAY, async |cloud, token| {
            cloud.publish(token, &key, &request).await
        })
        .await?;
    Ok(Sent {
        version: published.version,
        url: published.publication.url,
    })
}

pub(super) fn visibility(listed: bool) -> PublicationVisibility {
    if listed {
        PublicationVisibility::Public
    } else {
        PublicationVisibility::Unlisted
    }
}

fn hexadecimal(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(2 * bytes.len()), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}
