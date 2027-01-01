//! Files on their way to the server.
//!
//! Each file goes under a key of its own. The server answers the same key with
//! the same file, so a file that is up is never sent twice, and one that broke
//! off is not counted twice.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rspice_cloud_client::contract::{ArtifactKind, ArtifactState, CreateArtifactUploadRequest};
use rspice_cloud_client::{BearerToken, CloudClient, CloudError, CloudResponse, IdempotencyKey};
use rspice_cloud_live::Uuid;
use tokio::sync::Notify;

use super::server::{Failure, ON_ITS_WAY, Patience, Server};
use crate::time_compat::Instant;

/// How many files are on their way at once.
pub(crate) const AT_ONCE: usize = 4;

/// Something that happens once and that a task can wait for.
#[derive(Default)]
pub(crate) struct Flag {
    set: AtomicBool,
    notify: Notify,
}

impl Flag {
    pub fn set(&self) {
        self.set.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    pub fn clear(&self) {
        self.set.store(false, Ordering::Release);
    }

    pub async fn wait(&self) {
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

/// How far the files that belong together are. The window reads it while they
/// are on their way.
#[derive(Default)]
pub(crate) struct Progress {
    /// The bytes that are up.
    pub sent: AtomicU64,
    /// Whether RSpice is trying to reach the server again.
    pub waiting: AtomicBool,
}

impl Progress {
    pub fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    pub fn waiting(&self) -> bool {
        self.waiting.load(Ordering::Relaxed)
    }

    /// Ask the server until there is an answer, and say meanwhile that there
    /// is none.
    pub async fn ask<T>(
        &self,
        server: &Server,
        call: impl AsyncFn(&CloudClient, &BearerToken<'_>) -> Result<CloudResponse<T>, CloudError>,
    ) -> Result<T, Failure> {
        let mut patience = Patience::of(Duration::MAX);
        loop {
            let answer = server.ask(&call).await;
            let waiting = matches!(answer, Err(Failure::NoConnection));
            if self.waiting.swap(waiting, Ordering::Relaxed) != waiting {
                server.draw();
            }
            if !(waiting && patience.goes_on().await) {
                return answer;
            }
        }
    }
}

/// A file to bring up.
#[derive(Debug, Clone)]
pub(crate) struct Upload {
    pub kind: ArtifactKind,
    pub size: u64,
    /// 64 lowercase hexadecimal digits.
    pub sha256: String,
}

/// How one attempt to bring a file up went.
#[derive(Default)]
struct Attempt {
    /// The bytes that are up.
    sent: AtomicU64,
    moved: AtomicBool,
    /// The storage answered, and did not take the file.
    refused: AtomicBool,
    /// The upload whose file the storage has.
    arrived: Mutex<Option<Uuid>>,
}

impl Attempt {
    fn arrived(&self) -> MutexGuard<'_, Option<Uuid>> {
        self.arrived.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Upload {
    /// Bring the file up, and go on after a lost connection for `most`. `key`
    /// is told how many keys before it have no file any more, and `bytes`
    /// gives the file whenever it has to be sent.
    pub async fn bring_up<E: From<Failure>>(
        &self,
        server: &Server,
        progress: &Progress,
        most: Duration,
        mut key: impl FnMut(u32) -> String,
        bytes: impl AsyncFn() -> Result<Arc<Vec<u8>>, E>,
    ) -> Result<Uuid, E> {
        let mut used = 0;
        let mut current = key(used);
        let mut patience = Patience::of(most);
        // A slow connection that breaks again and again still gets there. A
        // storage that says no does not, and neither does a server that knows
        // no key.
        let mut refusing: Option<Patience> = None;
        let mut gone: Option<Instant> = None;
        // The file is up, and the server was not told of it yet.
        let mut arrived = None;
        loop {
            let attempt = Attempt {
                arrived: Mutex::new(arrived),
                ..Attempt::default()
            };
            let tried = self
                .attempt(server, progress, &current, &attempt, &bytes)
                .await;
            let failure = match tried {
                Ok(id) => {
                    progress.waiting.store(false, Ordering::Relaxed);
                    return Ok(id);
                }
                Err(Ended::Here(error)) => return Err(error),
                Err(Ended::There(failure)) => failure,
            };
            // What did not arrive is sent again.
            (progress.sent).fetch_sub(attempt.sent.load(Ordering::Relaxed), Ordering::Relaxed);
            let was_refused = attempt.refused.load(Ordering::Relaxed);
            arrived = *attempt.arrived();
            if attempt.moved.load(Ordering::Relaxed) && !was_refused {
                patience = Patience::of(most);
                gone = None;
            }
            match failure {
                Failure::NoConnection => {
                    progress.waiting.store(true, Ordering::Relaxed);
                    server.draw();
                    let goes_on = if was_refused {
                        refusing
                            .get_or_insert_with(|| Patience::of(ON_ITS_WAY))
                            .goes_on()
                            .await
                    } else {
                        refusing = None;
                        patience.goes_on().await
                    };
                    if !goes_on {
                        return Err(E::from(match was_refused {
                            true => Failure::Server,
                            false => Failure::NoConnection,
                        }));
                    }
                }
                Failure::FilesGone => {
                    if gone.get_or_insert_with(Instant::now).elapsed() > ON_ITS_WAY {
                        return Err(E::from(Failure::Server));
                    }
                    used += 1;
                    current = key(used);
                }
                failure => return Err(E::from(failure)),
            }
        }
    }

    async fn attempt<E>(
        &self,
        server: &Server,
        progress: &Progress,
        key: &str,
        attempt: &Attempt,
        bytes: &impl AsyncFn() -> Result<Arc<Vec<u8>>, E>,
    ) -> Result<Uuid, Ended<E>> {
        let request = CreateArtifactUploadRequest {
            kind: self.kind,
            file_name: None,
            content_type: "application/octet-stream".to_owned(),
            content_length: self.size,
            content_sha256: self.sha256.clone(),
        };
        let key = IdempotencyKey::new(key).map_err(|_| Failure::Server)?;
        let made = server
            .ask(async |cloud, token| {
                cloud
                    .create_artifact_upload_idempotent(token, &key, &request)
                    .await
            })
            .await?;
        let count = |sent: u64| {
            let before = attempt.sent.fetch_max(sent, Ordering::Relaxed);
            if sent > before {
                attempt.moved.store(true, Ordering::Relaxed);
                progress.sent.fetch_add(sent - before, Ordering::Relaxed);
                server.draw();
            }
        };
        let id = made.artifact.id;
        match made.artifact.state {
            ArtifactState::Available => {
                count(self.size);
                return Ok(id);
            }
            ArtifactState::Uploading if made.upload_url.is_some() => {}
            _ => return Err(Failure::FilesGone.into()),
        }
        progress.waiting.store(false, Ordering::Relaxed);
        if *attempt.arrived() == Some(id) {
            // Nothing moves, so this alone does not renew the patience.
            attempt.sent.store(self.size, Ordering::Relaxed);
            progress.sent.fetch_add(self.size, Ordering::Relaxed);
        } else {
            let bytes = bytes().await.map_err(Ended::Here)?;
            let (sent, watch) = tokio::sync::watch::channel(0);
            let upload = server.cloud.upload_artifact(&made, bytes, move |bytes| {
                let _ = sent.send(bytes);
            });
            following(upload, watch, &count).await.map_err(|error| {
                log::info!("a file was not uploaded: {error}");
                let is_answer = error.status().is_some();
                attempt.refused.store(is_answer, Ordering::Relaxed);
                Failure::NoConnection
            })?;
            count(self.size);
            *attempt.arrived() = Some(id);
        }
        let completed = server
            .ask(async |cloud, token| cloud.complete_artifact_upload(token, id).await)
            .await;
        match completed {
            Ok(_) => Ok(id),
            Err(Failure::NotFound) => Err(Failure::FilesGone.into()),
            Err(failure) => Err(failure.into()),
        }
    }
}

/// Where an attempt ended.
enum Ended<E> {
    /// The file could not be read.
    Here(E),
    There(Failure),
}

impl<E> From<Failure> for Ended<E> {
    fn from(failure: Failure) -> Self {
        Self::There(failure)
    }
}

/// Wait for `upload` and count what it has sent.
async fn following<T>(
    upload: impl Future<Output = T>,
    mut watch: tokio::sync::watch::Receiver<u64>,
    count: &impl Fn(u64),
) -> T {
    tokio::pin!(upload);
    let mut open = true;
    loop {
        tokio::select! {
            biased;
            end = &mut upload => return end,
            changed = watch.changed(), if open => {
                open = changed.is_ok();
                count(*watch.borrow_and_update());
            }
        }
    }
}
