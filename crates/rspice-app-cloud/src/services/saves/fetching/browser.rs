//! Where a version arrives in the browser: in Blobs, which the browser keeps
//! out of the page's own memory and lets go with the page. From there its
//! results go into the browser's store of results and its project file into
//! the browser's storage. Linked files stay in the cloud, as the browser has
//! no folder for them.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use js_sys::{Array, Reflect, Uint8Array};
use rspice_app_services::services::recent_files::{BrowserRecent, BrowserStore};
use rspice_app_state::browser_store;
use rspice_app_state::state::run_store::browser as results;
use rspice_cloud_client::contract::{ProjectFile, ProjectFileRole, ProjectVersion};
use rspice_cloud_client::contract::{ProjectVersionFiles, StoredProjectFile};
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::JsFuture;
use web_sys::Blob;

use super::{Arrived, Order, Place, Plan, Trouble, content, locked, names, size};
use crate::io::project_io::{BROWSER_FILE_BYTES, BROWSER_FILE_TOO_LARGE};
use crate::services::saves::record::files_of;
use crate::services::server::Failure;
use crate::workbench::lifecycle::project_lifecycle::{
    PersistenceBinding, ReplacedBrowserProject, keep_new_browser_project, replace_browser_project,
};

/// How long the browser may take to say how much room there is.
const ANSWERS_WITHIN_MS: u32 = 5_000;

/// What arrived of a version.
pub(crate) struct Stage {
    order: Order,
    /// The parts, by the file and the place in it that they belong to.
    parts: Mutex<HashMap<(usize, u64), Blob>>,
    /// The project file, once everything is here.
    project: Mutex<Option<Project>>,
}

/// A project file as it goes into the browser's storage.
#[derive(Clone)]
struct Project {
    id: String,
    bytes: Vec<u8>,
    /// The files with results that it names.
    results: Vec<String>,
}

impl Stage {
    pub(super) fn is_for(&self, order: &Order) -> bool {
        self.order == *order
    }

    /// Find out what has to come and whether there is room for it. What is in
    /// `before` does not come again.
    pub(super) async fn plan(
        order: &Order,
        version: ProjectVersionFiles,
        before: Option<&Plan>,
    ) -> Result<Plan, Trouble> {
        let files = &version.files;
        if !files.iter().all(|file| file.role.allows_name(&file.name)) {
            return Err(Trouble::Cloud(Failure::Server));
        }
        let is_too_large = |file: &StoredProjectFile| {
            file.role == ProjectFileRole::Project && size(file) > BROWSER_FILE_BYTES
        };
        if files.iter().any(is_too_large) {
            return Err(Trouble::Unwritable(BROWSER_FILE_TOO_LARGE.to_owned()));
        }
        let brought: Vec<bool> = (files.iter())
            .map(|file| match file.role {
                ProjectFileRole::Project => true,
                ProjectFileRole::Results => !results::keeps_file(&file.name),
                ProjectFileRole::Linked | ProjectFileRole::Preview => false,
            })
            .collect();
        let needs: u64 = (files.iter().zip(&brought))
            .filter(|(_, brought)| **brought)
            .map(|(file, _)| size(file))
            .sum();
        if let Some(free) = free_bytes().await.filter(|free| *free < needs) {
            return Err(Trouble::Full { needs, free });
        }
        let stage = Self {
            order: order.clone(),
            parts: Mutex::default(),
            project: Mutex::default(),
        };
        let plan = Plan::new(version, brought, stage);
        let Some(before) = before else {
            return Ok(plan);
        };
        for part in &plan.parts {
            let same = (before.parts.iter())
                .find(|same| same.sha256 == part.sha256 && same.here.load(Ordering::Relaxed));
            let Some(same) = same else {
                continue;
            };
            let here = locked(&before.stage.parts).get(&same.places[0]).cloned();
            if let Some(here) = here {
                plan.stage.keep(&part.places, &here);
                part.here.store(true, Ordering::Relaxed);
            }
        }
        Ok(plan)
    }

    fn keep(&self, places: &[(usize, u64)], part: &Blob) {
        let mut parts = locked(&self.parts);
        parts.extend(places.iter().map(|place| (*place, part.clone())));
    }

    /// A place to write the bytes that belong to all `places`.
    pub(super) fn writer<'a>(&'a self, places: &'a [(usize, u64)]) -> Result<Writer<'a>, Trouble> {
        Ok(Writer {
            stage: self,
            places,
            bytes: Array::new(),
        })
    }

    /// The file `index` of the version, which is here.
    fn file(&self, plan: &Plan, index: usize) -> Result<Blob, Trouble> {
        let parts = locked(&self.parts);
        let file = Array::new();
        let mut at = 0;
        for part in &plan.version.files[index].parts {
            if let Some(part) = parts.get(&(index, at)) {
                file.push(part);
            }
            at += part.size_bytes;
        }
        Blob::new_with_blob_sequence(&file).map_err(refused)
    }

    /// Read the project file, and make it another project for a copy.
    pub(super) async fn finish(&self, plan: &Plan) -> Result<(), Trouble> {
        let file = self.file(plan, plan.project_file()?)?;
        let bytes = JsFuture::from(file.array_buffer()).await.map_err(refused)?;
        let text = String::from_utf8(Uint8Array::new(&bytes).to_vec())
            .map_err(|error| content::unread(&error))?;
        let text = match &self.order.place {
            Place::New {
                name, copy: true, ..
            } => content::as_a_copy(&text, name)?,
            _ => text,
        };
        let (id, results) = content::identity(&text)?;
        *locked(&self.project) = Some(Project {
            id,
            bytes: text.into_bytes(),
            results,
        });
        Ok(())
    }
}

/// The bytes of a part on their way, outside of the page's own memory.
pub(super) struct Writer<'a> {
    stage: &'a Stage,
    places: &'a [(usize, u64)],
    bytes: Array,
}

impl Writer<'_> {
    /// Write what comes next, `at` bytes after the start.
    pub(super) async fn write(&self, _at: u64, bytes: Vec<u8>) -> Result<(), Trouble> {
        self.bytes.push(&Uint8Array::from(bytes.as_slice()));
        Ok(())
    }

    pub(super) async fn close(self) -> Result<(), Trouble> {
        let part = Blob::new_with_u8_array_sequence(&self.bytes).map_err(refused)?;
        self.stage.keep(self.places, &part);
        Ok(())
    }
}

/// The browser did not take something, as the window says it.
fn refused(error: JsValue) -> Trouble {
    Trouble::Unwritable(format!(
        "The browser did not keep the project: {}.",
        browser_store::js_error(error)
    ))
}

/// How much room this browser has for RSpice, if it says so.
async fn free_bytes() -> Option<u64> {
    let storage = browser_store::storage_manager()?;
    let estimate = browser_store::storage_call(&storage, "estimate", ANSWERS_WITHIN_MS).await;
    let estimate = estimate.ok()??;
    let bytes = |name: &str| Reflect::get(&estimate, &name.into()).ok()?.as_f64();
    Some((bytes("quota")? - bytes("usage")?).max(0.0) as u64)
}

impl Arrived {
    /// Put the version into the browser's storage: as a new project, or in the
    /// place of the open one, which is saved as `over`. When it is not done, a
    /// sentence says why, and everything is as it was.
    pub(crate) async fn place(self, over: Option<PersistenceBinding>) -> Result<Placed, String> {
        let Self { order, plan } = self;
        let Some(project) = locked(&plan.stage.project).clone() else {
            return Err("The project is not here yet.".to_owned());
        };
        let files = &plan.version.files;
        let mut kept = Vec::new();
        let mut missing_results = Vec::new();
        for name in project.results {
            let index = (files.iter())
                .position(|file| file.role == ProjectFileRole::Results && file.name == name)
                .filter(|index| plan.brought[*index]);
            if let Some(index) = index {
                let file = plan.stage.file(&plan, index).map_err(says)?;
                kept.push((name, Some(file)));
            } else if results::keeps_file(&name) {
                kept.push((name, None));
            } else {
                missing_results.push(name);
            }
        }
        if plan.version.version.with_results {
            missing_results.clear();
        }
        results::put(&project.id, &kept).await?;
        let mut listed = None;
        let (file, replaced) = match (order.place, over) {
            (Place::New { name, .. }, _) => {
                let name = format!("{}.rspiceproj", names::file_name(&name));
                let id = keep_new_browser_project(&name, project.id, project.bytes).await?;
                listed = Some(BrowserRecent {
                    store: BrowserStore::Storage,
                    binding_id: id,
                    file_name: name,
                });
                (PathBuf::from(id.to_string()), None)
            }
            (Place::Over(file), Some(over)) => {
                let replaced = replace_browser_project(&over, project.bytes).await?;
                (file, Some(replaced))
            }
            (Place::Over(_), None) => {
                return Err("The project is not open any more.".to_owned());
            }
        };
        Ok(Placed {
            project: file,
            files: files_of(&plan.version),
            version: plan.version.version.clone(),
            missing_results,
            listed,
            replaced,
        })
    }
}

/// A trouble as a sentence.
fn says(trouble: Trouble) -> String {
    match trouble {
        Trouble::Unwritable(why) => why,
        _ => "The browser did not keep the project.".to_owned(),
    }
}

/// A version in the browser's storage.
pub(crate) struct Placed {
    /// The id under which the browser keeps the project.
    pub project: PathBuf,
    pub version: ProjectVersion,
    /// The files of the version, as the record of a project file has them.
    pub files: Vec<ProjectFile>,
    /// The files with results that the project names, when the version was
    /// saved without its results and they are not here.
    pub missing_results: Vec<String>,
    /// How a project that is new here is listed among the recent ones.
    pub listed: Option<BrowserRecent>,
    /// The open project's file with this version in it, and the version
    /// before.
    pub replaced: Option<ReplacedBrowserProject>,
}

impl Placed {
    /// The version stays. The version before is in the cloud or a checkpoint,
    /// and nothing of it lies beside the new one.
    pub(crate) fn settle(self, _known: &[ProjectFile]) -> Vec<String> {
        Vec::new()
    }
}
