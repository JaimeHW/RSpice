//! Where a file a deck writes may go.
//!
//! A card such as `.WAVE` or `.SAVEBIAS` names a file the run writes. A deck
//! may come from anywhere, so the file it names lands in the deck's own
//! folder: a relative path is read from there, and a path that is absolute
//! or climbs out of that folder is refused before the run solves anything.
//! LTspice decks write Windows paths, so `\` separates folders as `/` does on
//! every platform.
//!
//! The rule is lexical. A writer that has a real folder still checks where
//! the path resolves there, since a link inside the folder can point out of
//! it; a writer into project storage has no links, and this rule is all of
//! it.

use std::fmt;

/// A file a deck names, as a path under the deck's folder: its folders and
/// file name, each neither empty, `.` nor `..`, joined with `/`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DeckFile(String);

/// Why a deck may not write the file it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeckFileRefusal {
    /// The name is empty, or names only folders.
    NoFile,
    /// The path is absolute, or rooted at a drive.
    Absolute,
    /// The path's `..` climbs out of the deck's folder.
    LeavesFolder,
}

impl fmt::Display for DeckFileRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NoFile => "it names no file",
            Self::Absolute => {
                "it is an absolute path, and a deck writes only inside its own folder"
            }
            Self::LeavesFolder => {
                "it leaves the deck's folder, and a deck writes only inside its own folder"
            }
        })
    }
}

impl DeckFile {
    /// Read `authored` as a path under the deck's folder.
    pub fn new(authored: &str) -> Result<Self, DeckFileRefusal> {
        let path = authored.trim();
        let mut characters = path.chars();
        let rooted = matches!(characters.next(), Some('/' | '\\'));
        let drive = path
            .split_once(':')
            .is_some_and(|(prefix, _)| !prefix.contains(['/', '\\']));
        if rooted || drive {
            return Err(DeckFileRefusal::Absolute);
        }
        let mut parts: Vec<&str> = Vec::new();
        for part in path.split(['/', '\\']) {
            match part {
                "" | "." => {}
                ".." => {
                    if parts.pop().is_none() {
                        return Err(DeckFileRefusal::LeavesFolder);
                    }
                }
                part => parts.push(part),
            }
        }
        let names_a_file = path
            .chars()
            .last()
            .is_some_and(|last| !matches!(last, '/' | '\\'))
            && !path.ends_with("/.")
            && !path.ends_with("\\.")
            && !path.ends_with("..")
            && path != ".";
        if parts.is_empty() || !names_a_file {
            return Err(DeckFileRefusal::NoFile);
        }
        Ok(Self(parts.join("/")))
    }

    /// The path, its folders joined with `/`.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The path's folders, then its file name.
    pub fn parts(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }
}

impl fmt::Display for DeckFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_path_lands_in_the_decks_folder() {
        let file = |path| DeckFile::new(path).map(|file| file.as_str().to_owned());
        assert_eq!(file("ring.wav").as_deref(), Ok("ring.wav"));
        assert_eq!(file(r".\ring.wav").as_deref(), Ok("ring.wav"));
        assert_eq!(file(r"sub\deeper/i.wav").as_deref(), Ok("sub/deeper/i.wav"));
        assert_eq!(file("sub/../i.wav").as_deref(), Ok("i.wav"));
    }

    #[test]
    fn a_path_out_of_the_decks_folder_is_refused() {
        for path in [
            r"C:\output.wav",
            "c:out.wav",
            "/tmp/x.wav",
            r"\x.wav",
            r"\\host\s\x.wav",
        ] {
            assert_eq!(
                DeckFile::new(path),
                Err(DeckFileRefusal::Absolute),
                "{path}"
            );
        }
        for path in ["../x.wav", r"sub\..\..\x.wav", "a/../../x.wav"] {
            assert_eq!(
                DeckFile::new(path),
                Err(DeckFileRefusal::LeavesFolder),
                "{path}"
            );
        }
        for path in ["", " ", ".", "sub/", r"sub\", "sub/.", "sub/..", "./"] {
            assert_eq!(
                DeckFile::new(path),
                Err(DeckFileRefusal::NoFile),
                "{path:?}"
            );
        }
    }
}
