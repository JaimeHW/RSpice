//! A version of a project on its way from the cloud to this computer.
//!
//! Its files come in parts, four at once, into a folder that nobody sees. A
//! part that this computer has already is copied from there. Every part is
//! compared with what was saved, and nothing stands under its own name before
//! all of them are here. When the way breaks off, what arrived stays, and the
//! rest comes the next time.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures_util::{StreamExt as _, stream};
use rspice_cloud_client::ArtifactTransferFailure;
use rspice_cloud_client::contract::{ProjectFileRole, ProjectVersionFiles, StoredProjectFile};
use rspice_cloud_live::Uuid;
use tokio::sync::watch;

use crate::services::server::{AT_A_WINDOW, Failure, Patience, Server, beside};

#[cfg(target_arch = "wasm32")]
mod browser;
mod content;
#[cfg(not(target_arch = "wasm32"))]
mod folder;
pub(crate) mod names;
#[cfg(not(target_arch = "wasm32"))]
mod placing;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::Placed;
#[cfg(target_arch = "wasm32")]
use browser::Stage;
#[cfg(not(target_arch = "wasm32"))]
use folder::Stage;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use placing::Placed;

/// How many parts are on their way at once.
const AT_ONCE: usize = 4;

/// Which version is wanted, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Order {
    pub project: Uuid,
    pub number: u32,
    pub place: Place,
    /// The file of the project on this computer. What the version shares with
    /// it does not have to come.
    pub here: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Place {
    /// A file of its own in `folder`, called `name`. As a copy it is another
    /// project from then on, which is not in the cloud. The browser has no
    /// folders.
    New {
        folder: PathBuf,
        name: String,
        copy: bool,
    },
    /// The project file that is there.
    Over(PathBuf),
}

impl Place {
    fn go_to(&mut self, new: PathBuf) {
        if let Self::New { folder, .. } = self {
            *folder = new;
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn folder(&self) -> &std::path::Path {
        match self {
            Self::New { folder, .. } => folder,
            Self::Over(file) => file.parent().unwrap_or(std::path::Path::new(".")),
        }
    }
}

/// A version with all its files on this computer. They are not at their place
/// yet.
pub(crate) struct Arrived {
    order: Order,
    plan: Arc<Plan>,
}

impl Arrived {
    /// Put a project that is new here in its place.
    pub(crate) async fn place_as_new(self) -> Result<Placed, String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.place()
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.place(None).await
        }
    }
}

/// Why a version did not arrive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Trouble {
    Cloud(Failure),
    /// The place where the files go is full: what they need, and what is free
    /// there, in bytes.
    Full {
        needs: u64,
        free: u64,
    },
    /// A part arrived twice as something else than what was saved.
    Damaged,
    /// The files cannot be written, and why.
    Unwritable(String),
}

/// How far a version is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Way {
    /// Bytes that are here, and bytes that have to come. Both are 0 until it
    /// is known what this computer has already.
    Coming { done: u64, of: u64 },
    /// [`Fetching::go`] goes on where it was.
    Stopped {
        done: u64,
        of: u64,
        trouble: Trouble,
    },
    /// Everything is here. [`Fetching::arrived`] has it.
    Here,
}

/// A version on its way. The window and the work hold it together. What
/// arrived goes away with the last of them.
#[derive(Clone)]
pub(crate) struct Fetching(Arc<Shared>);

struct Shared {
    server: Server,
    order: Mutex<Order>,
    /// What there is to fetch, once the server has said it.
    plan: Mutex<Option<Arc<Plan>>>,
    done: AtomicU64,
    of: AtomicU64,
    /// How the last try ended.
    end: Mutex<Option<Result<(), Trouble>>>,
    /// Everything was here and could not go to its place, so what this
    /// computer has is looked at again.
    looks_again: AtomicBool,
    /// The try that is at work. It is none once the version was given up, and
    /// a try that is no longer the one stops at once.
    round: watch::Sender<Option<u64>>,
}

/// What a version consists of, and what of it has to come.
pub(crate) struct Plan {
    pub version: ProjectVersionFiles,
    /// Whether each file is brought here. The others are at their place
    /// already.
    pub brought: Vec<bool>,
    parts: Vec<Part>,
    pub stage: Stage,
}

/// Some bytes that one or more files of the version consist of.
struct Part {
    artifact: Uuid,
    sha256: String,
    size: u64,
    /// The files that have it, and where in them it is.
    places: Vec<(usize, u64)>,
    here: AtomicBool,
    /// It was on this computer already.
    copied: AtomicBool,
}

impl Plan {
    /// The parts of the files in `brought`, each once.
    fn new(version: ProjectVersionFiles, brought: Vec<bool>, stage: Stage) -> Self {
        let mut parts: Vec<Part> = Vec::new();
        let mut known: HashMap<String, usize> = HashMap::new();
        for (index, file) in version.files.iter().enumerate() {
            let mut at = 0;
            for part in &file.parts {
                let place = (index, at);
                at += part.size_bytes;
                if !brought[index] || part.size_bytes == 0 {
                    continue;
                }
                if let Some(&same) = known.get(&part.sha256) {
                    parts[same].places.push(place);
                    continue;
                }
                known.insert(part.sha256.clone(), parts.len());
                parts.push(Part {
                    artifact: part.artifact_id,
                    sha256: part.sha256.clone(),
                    size: part.size_bytes,
                    places: vec![place],
                    here: AtomicBool::new(false),
                    copied: AtomicBool::new(false),
                });
            }
        }
        Self {
            version,
            brought,
            parts,
            stage,
        }
    }

    /// Which of the files is the project file.
    fn project_file(&self) -> Result<usize, Trouble> {
        let is_project = |file: &StoredProjectFile| file.role == ProjectFileRole::Project;
        let index = self.version.files.iter().position(is_project);
        index.ok_or_else(|| Trouble::Unwritable("The version has no project file.".to_owned()))
    }

    /// The bytes that have to come, or those of them that are here.
    fn bytes(&self, here: bool) -> u64 {
        (self.parts.iter())
            .filter(|part| !part.copied.load(Ordering::Relaxed))
            .filter(|part| !here || part.here.load(Ordering::Relaxed))
            .map(|part| part.size)
            .sum()
    }
}

/// The size of a file of a version.
pub(crate) fn size(file: &StoredProjectFile) -> u64 {
    file.parts.iter().map(|part| part.size_bytes).sum()
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Fetching {
    pub(crate) fn start(server: Server, order: Order) -> Self {
        let fetching = Self(Arc::new(Shared {
            server: server.for_this_person(),
            order: Mutex::new(order),
            plan: Mutex::default(),
            done: AtomicU64::new(0),
            of: AtomicU64::new(0),
            end: Mutex::default(),
            looks_again: AtomicBool::new(false),
            round: watch::Sender::new(Some(0)),
        }));
        fetching.go(None);
        fetching
    }

    /// Go on where it was, into `folder` if the project is new here and there
    /// is one.
    pub(crate) fn go(&self, folder: Option<PathBuf>) {
        if let Some(folder) = folder {
            locked(&self.0.order).place.go_to(folder);
        }
        if let Some(Ok(())) = locked(&self.0.end).take() {
            self.0.looks_again.store(true, Ordering::Relaxed);
        }
        let mut round = self.0.round.subscribe();
        self.0
            .round
            .send_modify(|round| *round = round.map(|round| round + 1));
        let this = *round.borrow_and_update();
        let shared = Arc::clone(&self.0);
        beside(move || async move {
            tokio::select! {
                biased;
                _ = round.wait_for(|round| *round != this || round.is_none()) => {}
                end = shared.fetch() => {
                    *locked(&shared.end) = Some(end);
                    shared.draw();
                }
            }
        });
    }

    /// Give it up. What arrived goes away.
    pub(crate) fn stop(&self) {
        self.0.round.send_replace(None);
        *locked(&self.0.plan) = None;
    }

    pub(crate) fn way(&self) -> Way {
        let done = self.0.done.load(Ordering::Relaxed);
        let of = self.0.of.load(Ordering::Relaxed);
        let done = done.min(of);
        match &*locked(&self.0.end) {
            None => Way::Coming { done, of },
            Some(Ok(())) => Way::Here,
            Some(Err(trouble)) => Way::Stopped {
                done,
                of,
                trouble: trouble.clone(),
            },
        }
    }

    /// Everything that arrived.
    pub(crate) fn arrived(&self) -> Option<Arrived> {
        if self.way() != Way::Here {
            return None;
        }
        let plan = locked(&self.0.plan).clone()?;
        let order = locked(&self.0.order).clone();
        Some(Arrived { order, plan })
    }
}

impl Shared {
    fn draw(&self) {
        if let Some(ctx) = &self.server.repaint {
            ctx.request_repaint();
        }
    }

    async fn fetch(&self) -> Result<(), Trouble> {
        let order = locked(&self.order).clone();
        let known = locked(&self.plan).clone();
        let plan = match known {
            Some(plan)
                if plan.stage.is_for(&order)
                    && !self.looks_again.swap(false, Ordering::Relaxed) =>
            {
                plan
            }
            known => {
                let mut version = match &known {
                    Some(plan) => plan.version.clone(),
                    None => {
                        let (project, number) = (order.project, order.number);
                        (self.server)
                            .ask_patiently(AT_A_WINDOW, async |cloud, token| {
                                cloud.get_project_version(token, project, number).await
                            })
                            .await
                            .map_err(Trouble::Cloud)?
                    }
                };
                // Its preview is for the lists.
                (version.files).retain(|file| file.role != ProjectFileRole::Preview);
                let plan = Stage::plan(&order, version, known.as_deref()).await;
                let plan = plan.inspect_err(|trouble| {
                    if let Trouble::Full { needs, .. } = trouble {
                        self.done.store(0, Ordering::Relaxed);
                        self.of.store(*needs, Ordering::Relaxed);
                    }
                })?;
                let plan = Arc::new(plan);
                *locked(&self.plan) = Some(Arc::clone(&plan));
                plan
            }
        };
        self.done.store(plan.bytes(true), Ordering::Relaxed);
        self.of.store(plan.bytes(false), Ordering::Relaxed);
        self.draw();
        let missing = (plan.parts.iter())
            .filter(|part| !part.here.load(Ordering::Relaxed))
            .map(|part| self.part(&plan, part));
        let mut under_way = stream::iter(missing).buffer_unordered(AT_ONCE);
        while let Some(end) = under_way.next().await {
            if let Err(trouble) = end {
                drop(under_way);
                // What came of the other parts is not whole, and comes again.
                self.done.store(plan.bytes(true), Ordering::Relaxed);
                return Err(trouble);
            }
        }
        drop(under_way);
        plan.stage.finish(&plan).await
    }

    /// Bring one part here, and go on after a lost connection.
    async fn part(&self, plan: &Plan, part: &Part) -> Result<(), Trouble> {
        let mut patience = Patience::of(AT_A_WINDOW);
        let mut damaged = false;
        let mut furthest = 0;
        loop {
            let came = Cell::new(0);
            let trouble = match self.try_part(plan, part, &came).await {
                Ok(()) => {
                    part.here.store(true, Ordering::Relaxed);
                    return Ok(());
                }
                Err(trouble) => trouble,
            };
            self.done.fetch_sub(came.get(), Ordering::Relaxed);
            match trouble {
                Trouble::Cloud(Failure::NoConnection) => {
                    // A slow connection that breaks again and again still gets
                    // there, as long as it gets further.
                    if came.get() > furthest {
                        furthest = came.get();
                        patience = Patience::of(AT_A_WINDOW);
                    }
                }
                Trouble::Damaged if !damaged => {
                    damaged = true;
                    continue;
                }
                trouble => return Err(trouble),
            }
            if !patience.goes_on().await {
                return Err(Trouble::Cloud(Failure::NoConnection));
            }
        }
    }

    async fn try_part(&self, plan: &Plan, part: &Part, came: &Cell<u64>) -> Result<(), Trouble> {
        let download = (self.server)
            .ask(async |cloud, token| cloud.download_artifact(token, part.artifact).await)
            .await
            .map_err(Trouble::Cloud)?;
        if download.content_sha256 != part.sha256 || download.content_length != part.size {
            return Err(Trouble::Damaged);
        }
        let writer = plan.stage.writer(&part.places)?;
        let refused = RefCell::new(None);
        let brought = (self.server.cloud)
            .download_artifact_with(&download, |bytes| {
                let at = came.get();
                let (writer, refused) = (&writer, &refused);
                async move {
                    let length = bytes.len() as u64;
                    if let Err(trouble) = writer.write(at, bytes).await {
                        *refused.borrow_mut() = Some(trouble);
                        return Err(());
                    }
                    came.set(at + length);
                    self.done.fetch_add(length, Ordering::Relaxed);
                    self.draw();
                    Ok(())
                }
            })
            .await;
        if let Some(trouble) = refused.take() {
            return Err(trouble);
        }
        match brought {
            Ok(_) => writer.close().await,
            Err(error) => {
                log::info!("a part of a project did not arrive: {error}");
                Err(match error.failure() {
                    ArtifactTransferFailure::ResponseLengthMismatch
                    | ArtifactTransferFailure::ResponseDigestMismatch => Trouble::Damaged,
                    _ => Trouble::Cloud(Failure::NoConnection),
                })
            }
        }
    }
}
