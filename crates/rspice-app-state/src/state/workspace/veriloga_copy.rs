//! The copy of a Verilog-A file and the files beside it that an import
//! writes into the project folder.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::{ImportClosure, ImportedInclude};

/// What a copy into the project folder takes: the root and each include
/// found beside it, from where each is to where it goes. Headers from
/// include folders and the built-in headers stay where they are.
#[derive(Debug, Clone)]
pub struct VerilogACopy {
    /// The destination as the reader is told it, relative to the project's
    /// parent.
    pub project: String,
    pub destination: PathBuf,
    /// Whether the files go into a folder of their own, made for them.
    pub isolated: bool,
    /// Each file by the path the import names it by, with where it is read
    /// from and where it is written, the root first.
    pub files: Vec<(String, PathBuf, PathBuf)>,
}

impl VerilogACopy {
    /// The copy of the root `file_name` in `folder`, whose includes reach
    /// `closure`, into the project folder `project`: none for a file already
    /// inside it. `from_folders` names the includes found in include
    /// folders.
    pub fn plan(
        file_name: &str,
        folder: &Path,
        closure: &ImportClosure,
        from_folders: &BTreeSet<String>,
        project: &Path,
    ) -> Option<Self> {
        if is_inside(folder, project) {
            return None;
        }
        let names = std::iter::once(file_name.to_owned()).chain(
            closure
                .files
                .iter()
                .filter(|file| {
                    file.include == ImportedInclude::Found && !from_folders.contains(&file.path)
                })
                .map(|file| file.path.clone()),
        );
        // A vendor's own discipline.h must not become the standard header of
        // other models in the project. Also preserve a built-in selected by
        // the survey when an older project already has a header of that name.
        let isolated = closure.files.iter().any(|file| match file.include {
            ImportedInclude::Found => {
                !from_folders.contains(&file.path)
                    && rspice_veriloga::stdlib::builtin_include_document(&file.path).is_some()
            }
            ImportedInclude::BuiltIn => project.join(&file.path).is_file(),
            ImportedInclude::Missing { .. } => false,
        });
        let destination = if isolated {
            let name = Path::new(file_name).file_name()?.to_string_lossy();
            project.join(format!("{name}.sources"))
        } else {
            project.to_path_buf()
        };
        let label = project
            .parent()
            .and_then(|parent| destination.strip_prefix(parent).ok())
            .unwrap_or(&destination);
        Some(Self {
            project: label.display().to_string(),
            files: names
                .map(|name| {
                    let (from, to) = (folder.join(&name), destination.join(&name));
                    (name, from, to)
                })
                .collect(),
            destination,
            isolated,
        })
    }

    /// The first file the copy would have to write over, by its name in the
    /// project folder: one the folder has, or one that `before`, the copies
    /// made ahead of this one, write there. An included file that is there
    /// with the same text is the one it needs, as when two models share a
    /// header.
    pub fn clash(&self, before: &[Self]) -> Option<&str> {
        if self.isolated && self.destination.symlink_metadata().is_ok() {
            return Some(&self.project);
        }
        let taken = |at: &Path| {
            let written = before.iter().flat_map(|copy| &copy.files);
            written
                .filter(|(_, _, to)| to == at)
                .map(|(_, from, _)| from.clone())
                .chain(at.exists().then(|| at.to_path_buf()))
                .next()
        };
        self.files
            .iter()
            .enumerate()
            .find(|(index, (_, from, to))| {
                taken(to).is_some_and(|there| *index == 0 || !same_text(from, &there))
            })
            .map(|(_, (name, _, _))| name.as_str())
    }

    /// The files the copy writes: the root, and each included file the
    /// folder does not have with the same text.
    pub fn files_to_write(&self) -> impl Iterator<Item = &(String, PathBuf, PathBuf)> {
        let root = self.files.iter().take(1);
        let included = self.files.iter().skip(1);
        root.chain(included.filter(|(_, from, to)| !same_text(from, to)))
    }
}

/// Whether the two files hold the same bytes. A file that cannot be read is
/// not the same as another.
fn same_text(one: &Path, other: &Path) -> bool {
    let length = |path: &Path| std::fs::metadata(path).ok().map(|held| held.len());
    length(one).is_some_and(|held| length(other) == Some(held))
        && matches!((std::fs::read(one), std::fs::read(other)), (Ok(one), Ok(other)) if one == other)
}

/// Whether `path` is inside `folder`, compared as the disk resolves both.
fn is_inside(path: &Path, folder: &Path) -> bool {
    let resolved = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    resolved(path).starts_with(resolved(folder))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::state::workspace::ImportClosureFile;

    /// A header the project folder already has is shared by the models that
    /// include it. One with another text is a clash, and so is the root.
    #[test]
    fn a_header_the_project_already_has_with_the_same_text_is_shared() {
        let scratch = std::env::temp_dir().join(format!("rspice_copy_{}", uuid::Uuid::new_v4()));
        let (vendor, project) = (scratch.join("vendor"), scratch.join("project"));
        for folder in [&vendor, &project] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("common.vams"), "`define G 2\n").unwrap();
        }
        std::fs::write(vendor.join("b.va"), "`include \"common.vams\"\n").unwrap();
        let closure = ImportClosure {
            files: vec![ImportClosureFile {
                path: "common.vams".to_owned(),
                include: ImportedInclude::Found,
            }],
            edges: Vec::new(),
            modules: Ok(Vec::new()),
        };
        let plan = || VerilogACopy::plan("b.va", &vendor, &closure, &BTreeSet::new(), &project);
        let clash = || plan().unwrap().clash(&[]).map(str::to_owned);

        assert_eq!(clash(), None);
        std::fs::write(project.join("common.vams"), "`define G 3\n").unwrap();
        assert_eq!(clash().as_deref(), Some("common.vams"));
        std::fs::remove_file(project.join("common.vams")).unwrap();
        std::fs::copy(vendor.join("b.va"), project.join("b.va")).unwrap();
        assert_eq!(clash().as_deref(), Some("b.va"));
        std::fs::remove_file(project.join("b.va")).unwrap();
        // Two files of one name added together would be one file there.
        let first = plan().unwrap();
        assert_eq!(plan().unwrap().clash(&[first]), Some("b.va"));
        std::fs::remove_dir_all(scratch).unwrap();
    }
}
