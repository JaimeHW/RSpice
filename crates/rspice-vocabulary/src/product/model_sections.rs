//! The sections of the model files one point of a run reads.
//!
//! A model file names its sections itself: a foundry calls them `typical`,
//! `ff` and `ss`, another kit `tt_mm` or `mc`. A run reads, from each file,
//! the sections its test chooses on the Models card, and a point of a run
//! set may read other sections of some files: the ones its section rows and
//! corners give it. This is that difference, file by file, kept as the files
//! spell their sections, so a point is told apart by names and never by a
//! place in a list.

use serde::{Deserialize, Serialize};

/// The sections one point reads from the files it names, in place of the
/// ones the test chooses. A file it does not name is read as the test
/// chooses, so the empty value is the test's own choice for every file: what
/// a run with no section row reads.
///
/// Files are kept in one order, by name ignoring case, and each file's
/// sections in the order they were given, each once, so two values that
/// read the same sections are equal and hash alike.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ModelSections {
    files: Vec<FileSections>,
}

/// The sections a point reads from one model file.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FileSections {
    /// The model file, by the name the project gives it.
    pub file: String,
    /// Its sections, as the file spells them.
    pub sections: Vec<String>,
}

impl ModelSections {
    /// The test's own choice for every file.
    #[must_use]
    pub const fn chosen() -> Self {
        Self { files: Vec::new() }
    }

    /// These sections, with `file` read at `sections` in place of whatever
    /// was given for it before. A section given twice, ignoring case, is
    /// kept once.
    #[must_use]
    pub fn with(mut self, file: &str, sections: &[String]) -> Self {
        let mut kept: Vec<String> = Vec::with_capacity(sections.len());
        for section in sections {
            if !kept.iter().any(|held| held.eq_ignore_ascii_case(section)) {
                kept.push(section.clone());
            }
        }
        self.files
            .retain(|held| !held.file.eq_ignore_ascii_case(file));
        let at = self
            .files
            .partition_point(|held| held.file.to_ascii_lowercase() < file.to_ascii_lowercase());
        self.files.insert(
            at,
            FileSections {
                file: file.to_owned(),
                sections: kept,
            },
        );
        self
    }

    /// Whether every file is read as the test chooses.
    #[must_use]
    pub fn is_chosen(&self) -> bool {
        self.files.is_empty()
    }

    /// Each file given sections, by name.
    #[must_use]
    pub fn files(&self) -> &[FileSections] {
        &self.files
    }

    /// The sections given for `file`, found ignoring case; `None` where the
    /// file is read as the test chooses.
    #[must_use]
    pub fn of(&self, file: &str) -> Option<&[String]> {
        self.files
            .iter()
            .find(|held| held.file.eq_ignore_ascii_case(file))
            .map(|held| held.sections.as_slice())
    }

    /// The sections in a few words: each file's sections joined by `+`,
    /// files by `, ` (`typical + bjt_typical, slow`). Empty for the test's
    /// own choice.
    #[must_use]
    pub fn words(&self) -> String {
        self.files
            .iter()
            .map(FileSections::words)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl FileSections {
    /// The file's sections joined by `+`: `typical + bjt_typical`.
    #[must_use]
    pub fn words(&self) -> String {
        self.sections.join(" + ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(sections: &[&str]) -> Vec<String> {
        sections
            .iter()
            .map(|section| (*section).to_owned())
            .collect()
    }

    /// Two values naming the same sections are one value however they were
    /// built, and a file given again is given the later sections.
    #[test]
    fn sections_are_kept_by_file_name_and_once_each() {
        let one = ModelSections::chosen()
            .with("kit", &names(&["typical", "bjt_typical", "TYPICAL"]))
            .with("design", &names(&["slow"]));
        let other = ModelSections::chosen()
            .with("Design", &names(&["fast"]))
            .with("kit", &names(&["typical", "bjt_typical"]))
            .with("design", &names(&["slow"]));
        assert_eq!(one, other);
        assert_eq!(
            one.of("KIT"),
            Some(names(&["typical", "bjt_typical"]).as_slice())
        );
        assert_eq!(one.of("vendor"), None);
        assert_eq!(one.words(), "slow, typical + bjt_typical");
        assert!(ModelSections::chosen().is_chosen());
        assert!(!one.is_chosen());
    }
}
