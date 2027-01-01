//! The copy of a Verilog-A file and the files beside it that an import
//! writes into the project folder.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::{ImportClosure, ImportedInclude};

/// What becomes of a file whose copy would meet another file of its name in
/// the project folder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WhenTaken {
    /// It is not brought in.
    #[default]
    Skip,
    /// It takes the place of the one there, as each file it includes does.
    Replace,
    /// It is kept beside the one there, under a name that is free.
    KeepBoth,
}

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
        Some(Self {
            project: told(project, &destination),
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
        self.first_clash(before, in_folder)
    }

    /// The first file the copy would have to write over that `before`, the
    /// copies made ahead of this one, write: one that no choice about the
    /// folder's own files settles.
    pub fn clash_with_copies(&self, before: &[Self]) -> Option<&str> {
        self.first_clash(before, |_| None)
    }

    fn first_clash(
        &self,
        before: &[Self],
        there: impl Fn(&Path) -> Option<PathBuf>,
    ) -> Option<&str> {
        let same_folder = |copy: &Self| copy.isolated && copy.destination == self.destination;
        if self.isolated && before.iter().any(same_folder) {
            return Some(&self.project);
        }
        let first = self.clashes(before, there).next()?;
        Some(&self.files[first].0)
    }

    /// Which files go where another is, by index: where `before` write one,
    /// else where `there` finds one. An included file with the same text as
    /// that one does not count.
    fn clashes(
        &self,
        before: &[Self],
        there: impl Fn(&Path) -> Option<PathBuf>,
    ) -> impl Iterator<Item = usize> {
        let taken = move |at: &Path| {
            let mut written = before.iter().flat_map(|copy| &copy.files);
            written
                .find(|(_, _, to)| to == at)
                .map(|(_, from, _)| from.clone())
                .or_else(|| there(at))
        };
        self.files
            .iter()
            .enumerate()
            .filter(move |(index, (_, from, to))| {
                taken(to).is_some_and(|there| *index == 0 || !same_text(from, &there))
            })
            .map(|(index, _)| index)
    }

    /// The files of the project folder the copy takes the places of: the
    /// root's, and each that an included file with another text goes to.
    pub fn written_over(&self) -> impl Iterator<Item = &(String, PathBuf, PathBuf)> {
        self.files_to_write().filter(|(_, _, to)| to.exists())
    }

    /// This copy under names that neither the project folder nor `before`,
    /// the copies made ahead of this one, have: the root's own with the first
    /// free number after it, or, where a file it includes is there too with
    /// another text, all of them in a folder of their own, so that each
    /// include is found by the name the source writes.
    #[must_use]
    pub fn kept_beside(mut self, before: &[Self]) -> Self {
        let project = match self.destination.parent() {
            Some(project) if self.isolated => project.to_path_buf(),
            _ => self.destination.clone(),
        };
        let free = |at: &Path| {
            let mut written = before.iter().flat_map(|copy| &copy.files);
            at.symlink_metadata().is_err() && !written.any(|(_, _, to)| to.starts_with(at))
        };
        let name = self
            .files
            .first()
            .and_then(|(_, _, to)| to.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (stem, extension) = match name.rsplit_once('.') {
            Some((stem, extension)) => (stem, format!(".{extension}")),
            None => (name.as_str(), String::new()),
        };
        let first_free = |folder: &Path, suffix: &str| {
            std::iter::once(folder.join(format!("{name}{suffix}")))
                .chain((2_u32..).map(|n| folder.join(format!("{stem}_{n}{extension}{suffix}"))))
                .find(|at| free(at))
        };
        if self.files.is_empty() || self.clash(before).is_none() {
            return self;
        }
        let root_alone = self.clashes(before, in_folder).all(|index| index == 0);
        if !self.isolated && root_alone {
            let folder = self.files[0].2.parent().map(Path::to_path_buf);
            if let Some(at) = folder.and_then(|folder| first_free(&folder, "")) {
                self.files[0].2 = at;
            }
            return self;
        }
        if let Some(folder) = first_free(&project, ".sources") {
            self.isolated = true;
            self.project = told(&project, &folder);
            for (name, _, to) in &mut self.files {
                *to = folder.join(name);
            }
            self.destination = folder;
        }
        self
    }

    /// The files the copy writes: the root, and each included file the
    /// folder does not have with the same text.
    pub fn files_to_write(&self) -> impl Iterator<Item = &(String, PathBuf, PathBuf)> {
        let root = self.files.iter().take(1);
        let included = self.files.iter().skip(1);
        root.chain(included.filter(|(_, from, to)| !same_text(from, to)))
    }
}

/// The file at `at`, when there is one.
fn in_folder(at: &Path) -> Option<PathBuf> {
    at.exists().then(|| at.to_path_buf())
}

/// The folder `destination` as the reader is told it, from the folder the
/// project's own is in.
fn told(project: &Path, destination: &Path) -> String {
    project
        .parent()
        .and_then(|parent| destination.strip_prefix(parent).ok())
        .unwrap_or(destination)
        .display()
        .to_string()
}

/// Whether the two files hold the same bytes. A file that cannot be read is
/// not the same as another.
pub(crate) fn same_text(one: &Path, other: &Path) -> bool {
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

    /// A copy kept beside a file of its name takes the first free number.
    /// Where a header it includes is taken too, the copy has a folder of its
    /// own, so that the source still finds the header by its name.
    #[test]
    fn a_copy_kept_beside_another_file_takes_a_free_name() {
        let scratch = std::env::temp_dir().join(format!("rspice_beside_{}", uuid::Uuid::new_v4()));
        let (vendor, project) = (scratch.join("vendor"), scratch.join("project"));
        for folder in [&vendor, &project] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("b.va"), "module b; endmodule\n").unwrap();
        }
        std::fs::write(vendor.join("common.vams"), "`define G 2\n").unwrap();
        let closure = ImportClosure {
            files: vec![ImportClosureFile {
                path: "common.vams".to_owned(),
                include: ImportedInclude::Found,
            }],
            edges: Vec::new(),
            modules: Ok(Vec::new()),
        };
        let plan =
            || VerilogACopy::plan("b.va", &vendor, &closure, &BTreeSet::new(), &project).unwrap();
        let written = |copy: &VerilogACopy| {
            let files = copy.files.iter().map(|(_, _, to)| {
                let within = to.strip_prefix(&project).unwrap();
                within.display().to_string().replace('\\', "/")
            });
            files.collect::<Vec<_>>()
        };

        let first = plan().kept_beside(&[]);
        assert_eq!(written(&first), ["b_2.va", "common.vams"]);
        let second = plan().kept_beside(std::slice::from_ref(&first));
        assert_eq!(written(&second), ["b_3.va", "common.vams"]);
        assert_eq!(plan().written_over().count(), 1);

        std::fs::write(project.join("common.vams"), "`define G 3\n").unwrap();
        assert_eq!(plan().written_over().count(), 2);
        let own = plan().kept_beside(&[]);
        assert_eq!(
            written(&own),
            ["b.va.sources/b.va", "b.va.sources/common.vams"]
        );
        assert_eq!(own.clash(&[]), None);
        std::fs::create_dir(project.join("b.va.sources")).unwrap();
        assert_eq!(written(&plan().kept_beside(&[]))[0], "b_2.va.sources/b.va");
        std::fs::remove_dir_all(scratch).unwrap();
    }
}
