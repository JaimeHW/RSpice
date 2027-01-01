//! What a project file holds that matters on its way from the cloud: who it is,
//! and which results belong to it.

use rspice_results_store::kept_segment_name;

use super::Trouble;
use crate::io::ProjectSnapshot;
use crate::io::project_io::{load_project_text, serialize_project_file};

/// Why a project file is not taken, as the window says it.
pub(super) fn unread(error: &dyn std::fmt::Display) -> Trouble {
    Trouble::Unwritable(format!("The project cannot be read: {error}"))
}

fn read(text: &str) -> Result<ProjectSnapshot, Trouble> {
    load_project_text(text, None).map_err(|error| unread(&error))
}

/// The project file `text` as another project, called `name`, that belongs to
/// nothing in the cloud and to no published page.
pub(super) fn as_a_copy(text: &str, name: &str) -> Result<String, Trouble> {
    let mut project = read(text)?;
    if project.file.version.is_newer() {
        return Err(Trouble::Unwritable(
            "A newer version of RSpice saved this version, so this one cannot make a copy of it."
                .to_owned(),
        ));
    }
    let workspace = &mut project.file.workspace;
    workspace.leave_file();
    workspace.project = workspace.project.fork_copy();
    if let Err(error) = workspace.project.rename(name.to_owned()) {
        log::info!("the copy keeps the name of its project: {error}");
    }
    serialize_project_file(&project).map_err(|error| unread(&error))
}

/// The id of the project in the project file `text`, and the files with
/// results that it names.
pub(super) fn identity(text: &str) -> Result<(String, Vec<String>), Trouble> {
    let project = read(text)?;
    let id = project.file.workspace.project.id().to_string();
    let results = (project
        .file
        .simulation_results
        .stored_segments()
        .into_iter())
    .map(|segment| kept_segment_name(&segment.digest))
    .collect();
    Ok((id, results))
}
