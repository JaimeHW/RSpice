//! The project's model files, and what each test does with them.
//!
//! The project owns one ordered list of model files; the order is the lookup
//! order ([`crate::lookup`]). A file is kept either as its bytes, copied into
//! the project, or as a path it is read from at each run. Nothing parsed from
//! a file is stored: its models and sections are read again whenever the
//! project opens or the file is read for a run.
//!
//! Every file serves every test. A test stores only its choices on the list:
//! whether it reads a file, and which of the file's sections it reads. A file
//! a test holds no choice for is read, with no section chosen.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// One model file of the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectModelFile {
    /// The file's name in the project, unique ignoring case. A component
    /// that names where its model comes from, and a test's choices, name the
    /// file by it.
    pub name: String,
    /// How the project keeps the file.
    pub kept: KeptModelFile,
}

/// How the project keeps one model file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum KeptModelFile {
    /// Copied into the project: the file, then every file it includes, as
    /// bytes. The project travels with them.
    Copied { sources: Vec<KeptModelSource> },
    /// Linked by path and read from disk for each run. The path is relative
    /// to the project folder, a path variable and a path below it
    /// (`$NAME/…`), or absolute, in that order of preference.
    Linked { path: String },
}

/// One file of a copied model file: the file itself first, then each file
/// it includes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeptModelSource {
    /// Where the file sits relative to the copied file's own folder, with `/`
    /// between folders: the copied file's own name for the first.
    pub path: String,
    pub bytes: Vec<u8>,
}

/// What one test does with one of the project's model files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// Check the project's list of model files: every file named once, ignoring
/// case, and each kept in a form that can be read.
pub fn validate_model_files(files: &[ProjectModelFile]) -> Result<(), String> {
    let mut names = HashSet::with_capacity(files.len());
    for file in files {
        if !is_plain_name(&file.name) {
            return Err(format!(
                "The model file name '{}' is empty, starts or ends with a space, or holds a control character.",
                file.name
            ));
        }
        if !names.insert(file.name.to_ascii_lowercase()) {
            return Err(format!(
                "The project lists the model file '{}' more than once.",
                file.name
            ));
        }
        match &file.kept {
            KeptModelFile::Copied { sources } => {
                if sources.is_empty() {
                    return Err(format!(
                        "The copied model file '{}' holds no file.",
                        file.name
                    ));
                }
                let mut paths = HashSet::with_capacity(sources.len());
                for source in sources {
                    if !is_plain_name(&source.path) || source.path.contains('\\') {
                        return Err(format!(
                            "The copied model file '{}' holds a file with the unreadable path '{}'.",
                            file.name, source.path
                        ));
                    }
                    if !paths.insert(source.path.as_str()) {
                        return Err(format!(
                            "The copied model file '{}' holds '{}' twice.",
                            file.name, source.path
                        ));
                    }
                }
            }
            KeptModelFile::Linked { path } => {
                if !is_plain_name(path) {
                    return Err(format!(
                        "The linked model file '{}' has an empty or unreadable path.",
                        file.name
                    ));
                }
            }
        }
    }
    Ok(())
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

    fn copied(name: &str) -> ProjectModelFile {
        ProjectModelFile {
            name: name.to_owned(),
            kept: KeptModelFile::Copied {
                sources: vec![KeptModelSource {
                    path: format!("{name}.lib"),
                    bytes: b".model D1 D(IS=1e-14)\n".to_vec(),
                }],
            },
        }
    }

    fn linked(name: &str, path: &str) -> ProjectModelFile {
        ProjectModelFile {
            name: name.to_owned(),
            kept: KeptModelFile::Linked {
                path: path.to_owned(),
            },
        }
    }

    /// Both ways of keeping a file are written and read back as they were,
    /// and a stored form with an unknown field is refused.
    #[test]
    fn a_kept_file_reads_back_as_written() {
        let files = vec![
            copied("vendor"),
            linked("kit", "$PDK/models/sm141064.ngspice"),
        ];
        let text = serde_json::to_string(&files).expect("written");
        let back: Vec<ProjectModelFile> = serde_json::from_str(&text).expect("read");
        assert_eq!(back, files);
        validate_model_files(&back).expect("valid");

        let mut value = serde_json::to_value(&files[1]).expect("value");
        value["kept"]["digest"] = serde_json::json!("abc");
        assert!(serde_json::from_value::<ProjectModelFile>(value).is_err());
    }

    /// A file is named once in the project, ignoring case, and a copied file
    /// holds at least one file.
    #[test]
    fn the_file_list_names_each_file_once() {
        let refusal = validate_model_files(&[copied("Vendor"), linked("vendor", "a.lib")])
            .expect_err("a repeated name is refused");
        assert!(refusal.contains("more than once"), "{refusal}");

        let empty = ProjectModelFile {
            name: "empty".to_owned(),
            kept: KeptModelFile::Copied {
                sources: Vec::new(),
            },
        };
        assert!(validate_model_files(&[empty]).is_err());
        assert!(validate_model_files(&[linked("kit", " ")]).is_err());
    }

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
