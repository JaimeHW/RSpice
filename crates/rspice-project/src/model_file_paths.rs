//! Where a project file writes the files a linked model library reads, and
//! where it finds them again when it is read.
//!
//! A linked file is written as a library folder is: relative to the folder
//! the project file is in, when it is under that folder or on its drive;
//! under a path variable, as `$NAME/...`, when Preferences names one that
//! holds it; absolute only where neither names it, as a file on another
//! drive. Reading puts each path back as a full path on this computer, so
//! everything after the read sees each file where it is now: a project moved
//! with its files reads them in their new folder, and one opened where
//! `$NAME` names another folder reads them there. A copied file is kept as
//! its bytes, and its paths are written as they are.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rspice_design::library::folder::{
    HostPlatform, LibraryPath, LibraryPathForm, RootTable, choose_library_path,
};
use rspice_model_library::ModelSourceAuthority;

use crate::{ProjectExecutionContext, ProjectModelLibrary};

/// Where a `$NAME/...` path is held until the path variables of this
/// computer are read: a place no file is, which a save writes as
/// `$NAME/...` again.
const PATH_VARIABLE_FOLDER: &str = "/__rspice_path_variable__";

/// Where a file is named that a project for another person reads beside
/// itself: a place no file is, which a save writes as the file's name alone.
pub(crate) const BESIDE_PROJECT_FOLDER: &str = "/__rspice_beside_project__";

impl ProjectModelLibrary {
    /// Whether the library reads its files where they are, rather than from
    /// a copy the project keeps.
    fn is_linked(&self) -> bool {
        self.source_authority == ModelSourceAuthority::External
    }

    /// Every path of a file the library reads, each put through `place`
    /// once.
    pub(crate) fn map_source_paths(&mut self, mut place: impl FnMut(&Path) -> PathBuf) {
        let read = self
            .source_closure
            .iter()
            .map(|source| source.path.clone())
            .collect::<HashSet<_>>();
        let mut placed = HashMap::<PathBuf, PathBuf>::new();
        let mut place = |path: &mut PathBuf| {
            let new = placed
                .entry(path.clone())
                .or_insert_with(|| place(path))
                .clone();
            *path = new;
        };
        if let Some(root) = self.root_path.as_mut() {
            place(root);
        }
        for source in &mut self.source_closure {
            place(&mut source.path);
        }
        for content in &mut self.source_contents {
            place(&mut content.path);
        }
        for edge in &mut self.source_edges {
            place(&mut edge.owner);
            place(&mut edge.target);
        }
        let models = self
            .models
            .values_mut()
            .chain(self.top_level_models.values_mut())
            .chain(
                self.section_models
                    .values_mut()
                    .flat_map(|models| models.values_mut()),
            );
        for model in models {
            if let Some(path) = model.file_path.as_mut() {
                place(path);
            }
        }
        for subcircuit in self.subcircuits.values_mut() {
            if let Some(path) = subcircuit.file_path.as_mut() {
                place(path);
            }
        }
        for skipped in &mut self.skipped_definitions {
            if let Some(path) = skipped
                .file
                .as_mut()
                .filter(|path| read.contains(path.as_path()))
            {
                place(path);
            }
        }
        for corner in self.corners.values_mut() {
            if let Some(path) = corner.file_path.as_mut() {
                place(path);
            }
        }
        self.source_closure
            .sort_by(|left, right| left.path.cmp(&right.path));
        self.source_contents
            .sort_by(|left, right| left.path.cmp(&right.path));
        self.source_edges.sort();
    }
}

impl ProjectExecutionContext {
    /// Whether a library reads a file where it is.
    pub(crate) fn has_linked_files(&self) -> bool {
        self.model_libraries
            .iter()
            .any(|library| library.is_linked() && library.root_path.is_some())
    }

    /// Each linked library's paths as a project file in `folder` writes
    /// them, with `variables` the path variables Preferences defines.
    pub(crate) fn write_linked_files(
        &mut self,
        folder: Option<&Path>,
        variables: &BTreeMap<String, String>,
    ) {
        let roots = RootTable {
            preferences: variables,
            environment: &environment_variable,
        };
        let defined = roots.defined();
        for library in self
            .model_libraries
            .iter_mut()
            .filter(|library| library.is_linked())
        {
            library.map_source_paths(|path| written(path, folder, &defined));
        }
    }

    /// Whether a linked library names a file through a path variable not
    /// yet read on this computer.
    fn holds_path_variables(&self) -> bool {
        self.model_libraries
            .iter()
            .filter(|library| library.is_linked())
            .flat_map(|library| {
                library.root_path.as_deref().into_iter().chain(
                    library
                        .source_closure
                        .iter()
                        .map(|source| source.path.as_path()),
                )
            })
            .any(|path| path.starts_with(PATH_VARIABLE_FOLDER))
    }

    /// Each linked library's written paths as full paths here, for a
    /// project file read from `folder`. A `$NAME/...` path is held until
    /// [`Self::read_path_variables`] reads it.
    pub(crate) fn place_linked_files(&mut self, folder: Option<&Path>) {
        for library in self
            .model_libraries
            .iter_mut()
            .filter(|library| library.is_linked())
        {
            library.map_source_paths(|path| placed(path, folder));
        }
    }

    /// Each linked file named through a path variable, as a full path on
    /// this computer: `variables` are the ones Preferences defines, before
    /// the environment's. Returns, for each file whose variable names no
    /// folder here, why its file cannot be read; that file stays named by
    /// its variable, and a save writes it so.
    pub fn read_path_variables(&mut self, variables: &BTreeMap<String, String>) -> Vec<String> {
        if !self.holds_path_variables() {
            return Vec::new();
        }
        let roots = RootTable {
            preferences: variables,
            environment: &environment_variable,
        };
        let mut unread = Vec::new();
        for library in self
            .model_libraries
            .iter_mut()
            .filter(|library| library.is_linked())
        {
            let mut reason = None;
            library.map_source_paths(|path| {
                let Some(written) = variable_path(path) else {
                    return path.to_path_buf();
                };
                match LibraryPath::new(&written)
                    .and_then(|written| written.resolve(None, &roots, HostPlatform::current()))
                {
                    Ok(full) => canonical(full),
                    Err(error) => {
                        reason.get_or_insert(error.to_string());
                        path.to_path_buf()
                    }
                }
            });
            if let Some(reason) = reason {
                unread.push(format!(
                    "The model file {} cannot be read: {reason}. Set it in Preferences > Paths.",
                    library
                        .root_path
                        .as_deref()
                        .and_then(variable_path)
                        .unwrap_or_else(|| library.name.clone())
                ));
            }
        }
        unread
    }
}

fn environment_variable(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// `path`, a file a linked library reads, as a project file in `folder`
/// writes it, with `defined` the path variables Preferences defines.
fn written(path: &Path, folder: Option<&Path>, defined: &[(String, String)]) -> PathBuf {
    if let Some(written) = variable_path(path) {
        return PathBuf::from(written);
    }
    if let Ok(name) = path.strip_prefix(BESIDE_PROJECT_FOLDER) {
        return name.to_path_buf();
    }
    match choose_library_path(path, folder, defined, HostPlatform::current()) {
        Ok(choice) if choice.stored.form() != LibraryPathForm::Absolute => {
            PathBuf::from(choice.stored.as_str())
        }
        // An absolute path is written as it was read, so a file saved before
        // paths were written relative reads the same.
        _ => path.to_path_buf(),
    }
}

/// Where `written` is on this computer, for a project file read from
/// `folder`: a relative path from that folder, on the computer the folder
/// is on; a `$NAME/...` path held until the path variables are read; an
/// absolute path as written.
fn placed(written: &Path, folder: Option<&Path>) -> PathBuf {
    let Some(text) = written.to_str() else {
        return written.to_path_buf();
    };
    let Ok(path) = LibraryPath::new(text) else {
        return written.to_path_buf();
    };
    match path.form() {
        LibraryPathForm::Absolute => written.to_path_buf(),
        LibraryPathForm::Root => PathBuf::from(format!("{PATH_VARIABLE_FOLDER}/{}", &text[1..])),
        LibraryPathForm::Relative => {
            let host = HostPlatform::current();
            let other = match host {
                HostPlatform::Windows => HostPlatform::Unix,
                HostPlatform::Unix => HostPlatform::Windows,
            };
            // A project written on another kind of computer names its files
            // there: the path stays one of that computer's.
            match path.resolve(folder, &NoVariables, host) {
                Ok(full) => canonical(full),
                Err(_) => path
                    .resolve(folder, &NoVariables, other)
                    .unwrap_or_else(|_| written.to_path_buf()),
            }
        }
    }
}

/// The `$NAME/...` path a held path stands for.
fn variable_path(path: &Path) -> Option<String> {
    let rest = path
        .to_str()?
        .strip_prefix(PATH_VARIABLE_FOLDER)?
        .strip_prefix('/')?;
    Some(format!("${rest}"))
}

/// The path as the file reader names a file that is there, so a file read
/// again is the same file; a file that is not there keeps the path.
fn canonical(path: PathBuf) -> PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(canonical) = std::fs::canonicalize(&path) {
        return canonical;
    }
    path
}

struct NoVariables;

impl rspice_design::library::folder::PathRoots for NoVariables {
    fn value(&self, _: &str) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests;
