//! A version that arrived on the desktop, on its way from the hidden folder
//! to its place.
//!
//! The project file goes last, so that it never stands beside files it does
//! not belong to. A file that is replaced waits in the hidden folder until
//! the project is open. When anything fails, everything goes back.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rspice_cloud_client::contract::{
    ProjectFile, ProjectFileRole, ProjectVersion, StoredProjectFile,
};

use super::folder::{has_parts, places, trouble};
use super::{Arrived, Place, Plan, Trouble, content, names, size};
use crate::io::durable_file::rename_no_replace;
use crate::services::saves::record::{files_of, path_of};

impl Arrived {
    /// Move the files to their place. When it is not done, a sentence says
    /// why, and everything is as it was.
    pub(crate) fn place(self) -> Result<Placed, String> {
        let files = &self.plan.version.files;
        let project = match &self.order.place {
            Place::Over(project) => project.clone(),
            Place::New { folder, name, .. } => free_place(folder, name, self.plan.stage.own_folder)
                .map_err(|error| says(trouble(folder, &error)))?,
        };
        let targets = places(&project, files);
        for (index, target) in targets.iter().enumerate() {
            if !self.plan.brought[index] && !is_whole(target, &files[index]) {
                return Err(format!(
                    "{} was changed while the project was downloaded.",
                    target.display()
                ));
            }
        }
        let mut moves = Moves {
            plan: Arc::clone(&self.plan),
            moved: Vec::new(),
            folders: Vec::new(),
        };
        if self.plan.stage.own_folder {
            let folder = project.parent().unwrap_or(&project);
            moves.folders.push(folder.to_path_buf());
        }
        let turn = |role| match role {
            ProjectFileRole::Results | ProjectFileRole::Preview => 0,
            ProjectFileRole::Linked => 1,
            ProjectFileRole::Project => 2,
        };
        let mut brought: Vec<usize> = (0..files.len())
            .filter(|index| self.plan.brought[*index])
            .collect();
        brought.sort_by_key(|index| turn(files[*index].role));
        for index in brought {
            if let Err(error) = moves.place(index, &targets[index]) {
                let why = says(trouble(&targets[index], &error));
                return Err(match moves.undo() {
                    Ok(()) => why,
                    Err(left) => format!("{why} {left}"),
                });
            }
        }
        let renamed = (files.iter().zip(&targets))
            .filter(|(file, target)| {
                file.role == ProjectFileRole::Linked
                    && path_of(&project, file.role, &file.name) != **target
            })
            .map(|(file, target)| (file.name.clone(), file_name(target)))
            .collect();
        let missing_results = if self.plan.version.version.with_results {
            Vec::new()
        } else {
            missing_results(&project)
        };
        Ok(Placed {
            missing_results,
            files: files_of(&self.plan.version),
            version: self.plan.version.version.clone(),
            project,
            renamed,
            moves,
        })
    }
}

/// A version at its place, whose replaced files can still come back.
#[must_use = "the replaced files wait until the version is settled or put back"]
pub(crate) struct Placed {
    pub project: PathBuf,
    pub version: ProjectVersion,
    /// The files of the version, as the record of a project file has them.
    pub files: Vec<ProjectFile>,
    /// The files with results that the project names, when the version was
    /// saved without its results and they are not here.
    pub missing_results: Vec<String>,
    /// The linked files that have another name here than in the project, with
    /// that name.
    renamed: Vec<(String, String)>,
    moves: Moves,
}

impl Placed {
    /// Take the version away again, and bring the old files back.
    pub(crate) fn put_back(self) -> Result<(), String> {
        self.moves.undo()
    }

    /// The version stays. `known` are the files that this computer had of the
    /// version before. A replaced file that is none of them is not in the
    /// cloud, so it stays beside the new one. Returns what the person has to
    /// know of that.
    pub(crate) fn settle(self, known: &[ProjectFile]) -> Vec<String> {
        let mut says = Vec::new();
        let files = &self.moves.plan.version.files;
        let mut is_all_safe = true;
        for moved in &self.moves.moved {
            let file = &files[moved.index];
            let Some(replaced) = moved.replaced.as_ref() else {
                continue;
            };
            if file.role != ProjectFileRole::Linked || is_known(replaced, &file.name, known) {
                continue;
            }
            let changed = format!(
                "{} was changed on this computer, and that is not in the cloud.",
                file.name
            );
            match keep_beside(replaced, &moved.target) {
                Ok(kept) => says.push(format!(
                    "{changed} The changed file is now called {}.",
                    file_name(&kept)
                )),
                Err(error) => {
                    is_all_safe = false;
                    log::error!("{} stays where it is: {error}", replaced.display());
                    says.push(format!(
                        "{changed} The changed file is {}.",
                        replaced.display()
                    ));
                }
            }
        }
        if is_all_safe {
            self.moves.plan.stage.forget_replaced();
        }
        for (name, here) in &self.renamed {
            says.push(format!(
                "This computer cannot have a file called {name} beside the others, so it is \
                 called {here} here. The project still looks for {name}."
            ));
        }
        says
    }
}

/// The files that were moved so far.
struct Moves {
    plan: Arc<Plan>,
    moved: Vec<Moved>,
    /// The folders that were made for them.
    folders: Vec<PathBuf>,
}

struct Moved {
    index: usize,
    target: PathBuf,
    /// Where the file is that stood there before.
    replaced: Option<PathBuf>,
}

impl Moves {
    fn place(&mut self, index: usize, target: &Path) -> std::io::Result<()> {
        let folder = target.parent().unwrap_or(Path::new("."));
        let mut missing: Vec<PathBuf> = (folder.ancestors())
            .take_while(|folder| !folder.as_os_str().is_empty() && !folder.exists())
            .map(Path::to_path_buf)
            .collect();
        while let Some(folder) = missing.pop() {
            std::fs::create_dir(&folder)?;
            self.folders.push(folder);
        }
        let mut replaced = None;
        if target.symlink_metadata().is_ok() {
            let place = self.plan.stage.replaced(index)?;
            std::fs::rename(target, &place)?;
            replaced = Some(place);
        }
        self.moved.push(Moved {
            index,
            target: target.to_path_buf(),
            replaced,
        });
        rename_no_replace(&self.plan.stage.file(index), target)
    }

    /// Bring everything back to where it was. A sentence says what could not
    /// come back, and where it is.
    fn undo(self) -> Result<(), String> {
        let mut left = Vec::new();
        for moved in self.moved.iter().rev() {
            let staged = self.plan.stage.file(moved.index);
            if !staged.exists()
                && let Err(error) = std::fs::rename(&moved.target, &staged)
            {
                log::error!("{} was not taken away: {error}", moved.target.display());
            }
            if let Some(replaced) = &moved.replaced
                && let Err(error) = rename_no_replace(replaced, &moved.target)
            {
                log::error!("{} did not come back: {error}", moved.target.display());
                left.push(format!(
                    "The file {} is now at {}.",
                    moved.target.display(),
                    replaced.display()
                ));
            }
        }
        for folder in self.folders.iter().rev() {
            let _ = std::fs::remove_dir(folder);
        }
        if left.is_empty() {
            self.plan.stage.forget_replaced();
            return Ok(());
        }
        Err(left.join(" "))
    }
}

/// A project file called `name` in `folder` that takes nothing from another
/// project. A number tells it from the ones that are there. With
/// `own_folder`, the folder for it is made.
fn free_place(folder: &Path, name: &str, own_folder: bool) -> std::io::Result<PathBuf> {
    let name = names::file_name(name);
    let mut number = 1;
    loop {
        let name = match number {
            1 => name.clone(),
            number => format!("{name} {number}"),
        };
        number += 1;
        if own_folder {
            let folder = folder.join(&name);
            match std::fs::create_dir(&folder) {
                Ok(()) => return Ok(folder.join(format!("{name}.rspiceproj"))),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        let project = folder.join(format!("{name}.rspiceproj"));
        let results = rspice_formats::project_results::segment_folder(&project);
        let recovery = folder.join(format!("{name}.rspice-recovery"));
        if !project.exists() && !results.exists() && !recovery.exists() {
            return Ok(project);
        }
    }
}

/// The files with results that the project in `file` names and that are not
/// here.
fn missing_results(file: &Path) -> Vec<String> {
    let project = std::fs::read_to_string(file)
        .map_err(|error| content::unread(&error))
        .and_then(|text| content::identity(&text));
    let folder = rspice_formats::project_results::segment_folder(file);
    match project {
        Ok((_, results)) => (results.into_iter())
            .filter(|name| !folder.join(name).is_file())
            .collect(),
        Err(trouble) => {
            log::warn!("the results of a project from the cloud are not known: {trouble:?}");
            Vec::new()
        }
    }
}

/// Move the file `replaced` beside the one at `target`, under a name that
/// says whose it is.
fn keep_beside(replaced: &Path, target: &Path) -> std::io::Result<PathBuf> {
    let name = file_name(target);
    let mut number = 1;
    loop {
        let name = match number {
            1 => names::before_ending(&name, ", this computer"),
            number => names::before_ending(&name, &format!(", this computer {number}")),
        };
        number += 1;
        let kept = target.with_file_name(name);
        match rename_no_replace(replaced, &kept) {
            Ok(()) => return Ok(kept),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

/// Whether the file at `path` is the linked file `name` of `known`.
fn is_known(path: &Path, name: &str, known: &[ProjectFile]) -> bool {
    (known.iter())
        .find(|file| file.role == ProjectFileRole::Linked && file.name == name)
        .is_some_and(|file| has_parts(path, &file.parts))
}

/// Whether the file at `path` is still as long as it was when it was read.
fn is_whole(path: &Path, file: &StoredProjectFile) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.len() == size(file))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

/// A trouble with a file, as a sentence.
fn says(trouble: Trouble) -> String {
    match trouble {
        Trouble::Unwritable(why) => why,
        _ => "The disk is full.".to_owned(),
    }
}
