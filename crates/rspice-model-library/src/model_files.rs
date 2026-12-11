//! What each test does with the project's model files.
//!
//! The project's model files are its model libraries, in the project's order
//! ([`crate::ModelCatalog`]); the order is the lookup order
//! ([`crate::lookup`]). Every file serves every test. A test stores only its
//! choices on the list: whether it reads a file, and which of the file's
//! sections it reads. A file a test holds no choice for is read under its
//! typical section, as adding the file chooses it for every test; a file
//! with none is read under no section, and a run asks for one.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// What one test does with one of the project's model files.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelFileChoice {
    /// The project file this choice is about, by its name.
    pub file: String,
    /// Whether the test reads the file.
    pub enabled: bool,
    /// The file's sections the test reads, as the file spells them. A
    /// section is chosen at most once.
    pub sections: Vec<String>,
}

impl ModelFileChoice {
    /// The choice a test makes for a file it says nothing about: read it,
    /// with no section chosen.
    #[must_use]
    pub fn unchosen(file: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            enabled: true,
            sections: Vec::new(),
        }
    }
}

/// The choice `choices` makes for the file `file`, or the default one.
#[must_use]
pub fn model_file_choice<'a>(
    choices: &'a [ModelFileChoice],
    file: &str,
) -> Option<&'a ModelFileChoice> {
    choices
        .iter()
        .find(|choice| choice.file.eq_ignore_ascii_case(file))
}

/// Whether a test making `choices` reads the file `file`.
#[must_use]
pub fn reads_model_file(choices: &[ModelFileChoice], file: &str) -> bool {
    model_file_choice(choices, file).is_none_or(|choice| choice.enabled)
}

/// The sections a test making `choices` reads from the file `file`.
#[must_use]
pub fn chosen_model_file_sections<'a>(choices: &'a [ModelFileChoice], file: &str) -> &'a [String] {
    model_file_choice(choices, file).map_or(&[], |choice| choice.sections.as_slice())
}

fn is_plain_name(value: &str) -> bool {
    !value.is_empty() && value == value.trim() && !value.chars().any(char::is_control)
}

/// Check one test's choices: each about one file, once, and each section
/// a plain name chosen once.
pub fn validate_model_file_choices(choices: &[ModelFileChoice]) -> Result<(), String> {
    let mut files = HashSet::with_capacity(choices.len());
    for choice in choices {
        if !is_plain_name(&choice.file) {
            return Err(format!(
                "A model file choice names the unreadable file '{}'.",
                choice.file
            ));
        }
        if !files.insert(choice.file.to_ascii_lowercase()) {
            return Err(format!(
                "The test makes two choices for the model file '{}'.",
                choice.file
            ));
        }
        let mut sections = HashSet::with_capacity(choice.sections.len());
        for section in &choice.sections {
            if !is_plain_name(section) {
                return Err(format!(
                    "The test chooses an unreadable section '{section}' of '{}'.",
                    choice.file
                ));
            }
            if !sections.insert(section.to_ascii_lowercase()) {
                return Err(format!(
                    "The test chooses the section '{section}' of '{}' twice.",
                    choice.file
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test that says nothing about a file reads it with no section; a
    /// choice is found ignoring case, and can leave the file out.
    #[test]
    fn a_file_without_a_choice_is_read() {
        let choices = vec![
            ModelFileChoice {
                file: "Kit".to_owned(),
                enabled: true,
                sections: vec!["typical".to_owned(), "bjt_typical".to_owned()],
            },
            ModelFileChoice {
                file: "vendor".to_owned(),
                enabled: false,
                sections: Vec::new(),
            },
        ];
        validate_model_file_choices(&choices).expect("valid");
        assert!(reads_model_file(&choices, "other"));
        assert!(chosen_model_file_sections(&choices, "other").is_empty());
        assert!(reads_model_file(&choices, "kit"));
        assert_eq!(
            chosen_model_file_sections(&choices, "KIT"),
            ["typical", "bjt_typical"]
        );
        assert!(!reads_model_file(&choices, "Vendor"));

        let text = serde_json::to_string(&choices).expect("written");
        assert_eq!(
            serde_json::from_str::<Vec<ModelFileChoice>>(&text).expect("read"),
            choices
        );
    }

    /// One choice per file and one mention per section.
    #[test]
    fn a_test_chooses_once_per_file_and_section() {
        let twice = vec![
            ModelFileChoice::unchosen("kit"),
            ModelFileChoice::unchosen("KIT"),
        ];
        assert!(validate_model_file_choices(&twice).is_err());
        let section_twice = vec![ModelFileChoice {
            file: "kit".to_owned(),
            enabled: true,
            sections: vec!["tt".to_owned(), "TT".to_owned()],
        }];
        assert!(validate_model_file_choices(&section_twice).is_err());
    }
}
