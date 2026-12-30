//! Files of the project folder that a step of the project's history wrote
//! over, with what each held before and what it holds since, so that Undo
//! puts the bytes back on disk and Redo writes them again.

use std::path::{Path, PathBuf};
use std::sync::Arc;

/// One file a step wrote over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacedFile {
    path: PathBuf,
    before: Arc<[u8]>,
    after: Arc<[u8]>,
}

impl ReplacedFile {
    /// How many bytes the two texts of the file take.
    pub(crate) fn bytes(&self) -> usize {
        self.before.len() + self.after.len()
    }

    /// The file at `path`, which is to hold what the file `from` holds:
    /// `None` when it does already.
    pub fn by(path: &Path, from: &Path) -> std::io::Result<Option<Self>> {
        let (before, after) = (std::fs::read(path)?, std::fs::read(from)?);
        Ok((before != after).then(|| Self {
            path: path.to_path_buf(),
            before: before.into(),
            after: after.into(),
        }))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What the file is called.
    pub(crate) fn name(&self) -> String {
        let name = self.path.file_name();
        name.map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// What the file holds before and after it is written, `forward` as the
    /// step wrote it and else as Undo does.
    fn sides(&self, forward: bool) -> (&[u8], &[u8]) {
        if forward {
            (&self.before, &self.after)
        } else {
            (&self.after, &self.before)
        }
    }

    /// Whether the file holds what a write would replace, so that no other
    /// change is written over.
    pub(crate) fn stands(&self, forward: bool) -> bool {
        std::fs::read(&self.path).is_ok_and(|held| held == self.sides(forward).0)
    }
}

/// Write every file of `files` as its step wrote it, or as it was before when
/// not `forward`. When one changed on disk since, or cannot be written, every
/// one of them stays as it was.
pub fn write_replaced_files(files: &[ReplacedFile], forward: bool) -> Result<(), String> {
    if let Some(changed) = files.iter().find(|file| !file.stands(forward)) {
        return Err(format!(
            "{} changed on disk, and nothing is written over that change.",
            changed.path.display()
        ));
    }
    for (index, file) in files.iter().enumerate() {
        if let Err(error) = write_through_temporary(&file.path, file.sides(forward).1) {
            for written in &files[..index] {
                let _ = write_through_temporary(&written.path, written.sides(forward).0);
            }
            return Err(format!(
                "{} could not be written: {error}",
                file.path.display()
            ));
        }
    }
    Ok(())
}

/// Write `contents` to a file beside `path` and give it the place of `path`,
/// so a write that stops part way leaves the file there whole.
pub(super) fn write_through_temporary(
    path: &Path,
    contents: impl AsRef<[u8]>,
) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".rspice-saving");
    let temporary = PathBuf::from(temporary);
    std::fs::write(&temporary, contents)
        .and_then(|()| std::fs::rename(&temporary, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&temporary);
        })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// Every file of a step is written, or none is: one that cannot be
    /// written leaves the ones before it as they were, and so does one that
    /// another program changed since.
    #[test]
    fn a_write_that_fails_leaves_every_file_as_it_was() {
        let folder = std::env::temp_dir().join(format!("rspice_replaced_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&folder).unwrap();
        let at = |name: &str| folder.join(name);
        for name in ["amp.va", "common.vams"] {
            std::fs::write(at(name), format!("old {name}")).unwrap();
            std::fs::write(at(&format!("new-{name}")), format!("new {name}")).unwrap();
        }
        let files = ["amp.va", "common.vams"].map(|name| {
            let file = ReplacedFile::by(&at(name), &at(&format!("new-{name}")));
            file.unwrap().expect("the two differ")
        });
        let held = || ["amp.va", "common.vams"].map(|n| std::fs::read_to_string(at(n)).unwrap());
        let (old, new) = (
            ["old amp.va", "old common.vams"],
            ["new amp.va", "new common.vams"],
        );

        // A folder where the second file is written first keeps it from
        // being written.
        let blocked = at("common.vams.rspice-saving");
        std::fs::create_dir(&blocked).unwrap();
        assert!(write_replaced_files(&files, true).is_err());
        assert_eq!(held(), old);
        std::fs::remove_dir(&blocked).unwrap();

        write_replaced_files(&files, true).unwrap();
        assert_eq!(held(), new);
        write_replaced_files(&files, false).unwrap();
        assert_eq!(held(), old);
        std::fs::write(at("common.vams"), "changed outside").unwrap();
        assert!(write_replaced_files(&files, true).is_err());
        assert_eq!(held(), ["old amp.va", "changed outside"]);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
