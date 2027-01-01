//! The preview of a version: what it looks like, for who has to choose one.
//! It is made when the version goes to the cloud, and comes back alone.

#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rspice_app_publish::preview::{Preview, Shows, project_in};
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_state::simulation::files_read::{library_folders, path_in_folder};
use rspice_cloud_client::contract::{MAX_PREVIEW_BYTES, ProjectFileRole, StoredProjectFilePart};
use rspice_design::deck::ProjectDeck;
#[cfg(not(target_arch = "wasm32"))]
use rspice_design::deck::TextEncoding;
use rspice_project::ProjectFile;

use super::files::{Ready, Source};
use crate::services::pause::pause;
use crate::services::server::{AT_A_WINDOW, Failure, Server, let_draw};

/// How long a version is selected before its preview is fetched. Whoever goes
/// through a list with the arrow keys fetches nothing of what they pass.
const SELECTED_FOR: Duration = Duration::from_millis(150);

/// A preview that came from the cloud.
pub(crate) struct Fetched {
    /// The file, to read it again without the cloud.
    pub file: Arc<Vec<u8>>,
    pub preview: Preview,
    /// The picture of a sheet, and the same in smaller sizes.
    pub pictures: Vec<egui::ColorImage>,
}

impl Server {
    /// Read a preview from `file`, or else from the cloud, where it is `part`.
    /// `None` for a file that this version of RSpice cannot read.
    pub(crate) async fn preview(
        &self,
        part: &StoredProjectFilePart,
        file: Option<Arc<Vec<u8>>>,
    ) -> Result<Option<Fetched>, Failure> {
        let file = match file {
            Some(file) => file,
            None => {
                pause(SELECTED_FOR).await;
                let fetch = self.ask_patiently(AT_A_WINDOW, async |cloud, token| {
                    cloud.download_small_part(token, part).await
                });
                Arc::new(fetch.await?)
            }
        };
        let_draw().await;
        let Some(preview) = Preview::read(&file) else {
            return Ok(None);
        };
        let pictures = preview.pixels();
        let is_whole = !pictures.is_empty() || matches!(preview.shows, Shows::Text { .. });
        Ok(is_whole.then_some(Fetched {
            file,
            preview,
            pictures,
        }))
    }
}

/// The preview of the version that consists of `ready`. It is made from the
/// files that are sent, whatever is open by now. `None` when there is nothing
/// to show. A version whose preview cannot be made goes without it.
pub(super) async fn of(ready: &Ready, source: &Source) -> Option<Vec<u8>> {
    let_draw().await;
    match make(ready, source).await {
        Ok(preview) => preview,
        Err(why) => {
            log::warn!("a version goes to the cloud without a preview: {why}");
            None
        }
    }
}

async fn make(ready: &Ready, source: &Source) -> Result<Option<Vec<u8>>, String> {
    let bytes = ready.project_file().ok_or("there is no project file")?;
    let mut project = project_in(bytes)?;
    add_libraries(&mut project, source);
    let_draw().await;
    let text_of = async |deck: &ProjectDeck| text_of(deck, ready, source).await;
    let has_results = |name: &str| ready.has(ProjectFileRole::Results, name);
    let Some(preview) = Preview::of(project, text_of, has_results).await? else {
        return Ok(None);
    };
    let bytes = preview.to_bytes()?;
    match bytes.len() as u64 <= MAX_PREVIEW_BYTES {
        true => Ok(Some(bytes)),
        false => Err(format!("it has {} bytes", bytes.len())),
    }
}

/// Put the symbols of the libraries that `project` keeps in folders of their
/// own where its drawings look for them.
#[cfg(not(target_arch = "wasm32"))]
fn add_libraries(project: &mut ProjectFile, source: &Source) {
    let images: Vec<_> = (library_folders(project, folder_of(source), &source.folders).iter())
        .filter(|(library, _, read)| {
            let found = &read.manifest.record;
            found.id == library.id && found.name == library.name
        })
        .map(|(_, _, read)| read.image())
        .collect();
    for image in images {
        let libraries = &mut project.libraries;
        if let Err(why) = (project.workspace).insert_library_image(libraries, &image, true) {
            log::info!("a preview is made without one of the libraries: {why}");
        }
    }
}

/// The text of a netlist that is a file of its own, as it is sent.
#[cfg(not(target_arch = "wasm32"))]
async fn text_of(deck: &ProjectDeck, ready: &Ready, source: &Source) -> Option<String> {
    let folder = folder_of(source);
    let name = path_in_folder(folder, &deck.file_path(Some(folder))?)?;
    let bytes = ready.small_file(ProjectFileRole::Linked, &name).await?;
    Some(TextEncoding::decode(&bytes).ok()?.0)
}

#[cfg(not(target_arch = "wasm32"))]
fn folder_of(source: &Source) -> &Path {
    source.file.parent().unwrap_or(Path::new("."))
}

// The files that a project reads are not in the browser.

#[cfg(target_arch = "wasm32")]
fn add_libraries(_: &mut ProjectFile, _: &Source) {}

#[cfg(target_arch = "wasm32")]
async fn text_of(_: &ProjectDeck, _: &Ready, _: &Source) -> Option<String> {
    None
}
