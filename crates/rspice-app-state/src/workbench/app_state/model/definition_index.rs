//! Every definition name an instance could reference, across the loaded
//! model libraries, and which of them more than one library defines.
//!
//! The Models workspace's include page states it, from this one walk of the
//! libraries.

use std::collections::{BTreeMap, BTreeSet};

use rspice_model_library::lookup::DefinitionKind;

use super::Model;

/// One name an instance could reference, and every library that defines it.
pub struct DefinitionRow {
    pub definition: String,
    pub kind: DefinitionKind,
    /// Every library that defines the name, in the order a run looks it up:
    /// the project's own models first, then the files by name. The first is
    /// the one used.
    pub sources: Vec<String>,
    /// The `.lib` sections the libraries declare this name inside.
    ///
    /// A name declared outside any section has none, which is not the same as
    /// a name whose section is unknown: the parser records the section every
    /// definition came from, so an empty list here is positive evidence that
    /// the definition sits in the file's unsectioned body. Where two libraries
    /// declare the same name in different sections both are carried, because
    /// which one is read is a choice each test makes.
    pub sections: Vec<String>,
}

impl DefinitionRow {
    /// Whether more than one library defines the name. Both load; the first
    /// is used.
    pub fn defined_twice(&self) -> bool {
        self.sources.len() > 1
    }

    /// The library whose definition is used.
    pub fn used_source(&self) -> Option<&str> {
        self.sources.first().map(String::as_str)
    }

    /// Every other library that defines the name.
    pub fn other_sources(&self) -> String {
        match self.sources.get(1..) {
            Some(others) if !others.is_empty() => others.join(", "),
            _ => "\u{2014}".to_owned(),
        }
    }

    /// Where the libraries declare it.
    pub fn section_label(&self) -> String {
        if self.sections.is_empty() {
            "\u{2014}".to_owned()
        } else {
            self.sections.join(", ")
        }
    }
}

impl Model {
    /// Every definition name across the loaded libraries, with the libraries
    /// that define it in lookup order.
    pub fn definition_index(&self) -> Vec<DefinitionRow> {
        let mut providers = BTreeMap::<(DefinitionKind, String), Vec<String>>::new();
        // The section a name is declared inside comes out of the same walk rather
        // than a second lookup per row: the parser already recorded it on every
        // model and subcircuit, and asking the catalog again per definition would
        // turn one pass over the corpus into one per name in it.
        let mut sections = BTreeMap::<(DefinitionKind, String), BTreeSet<String>>::new();
        // The run's lookup order: the project's own models, then the files.
        let mut libraries = self.model_library_manager.libraries_sorted();
        libraries.sort_by_key(|library| !library.source_authority.is_project_owned());
        for library in libraries {
            let active_sections = library.active_section_names();
            for model in library.models.values() {
                let key = (DefinitionKind::Model, model.name.to_ascii_lowercase());
                add_source(&mut providers, key.clone(), &library.name);
                if let Some(section) = model.section.as_deref() {
                    sections.entry(key).or_default().insert(section.to_owned());
                }
            }
            // A binned family is a name an instance binds, so a family two
            // libraries share is defined twice here like a card.
            for family in library.bin_families() {
                let key = (DefinitionKind::Model, family.name.to_ascii_lowercase());
                add_source(&mut providers, key.clone(), &library.name);
                for section in family.bins.iter().filter_map(|bin| bin.section.as_deref()) {
                    sections
                        .entry(key.clone())
                        .or_default()
                        .insert(section.to_owned());
                }
            }
            for subcircuit in library.subcircuits.values() {
                if subcircuit.section.as_deref().is_none_or(|section| {
                    active_sections
                        .iter()
                        .any(|active| active.eq_ignore_ascii_case(section))
                }) {
                    let key = (
                        DefinitionKind::Subcircuit,
                        subcircuit.name.to_ascii_lowercase(),
                    );
                    add_source(&mut providers, key.clone(), &library.name);
                    if let Some(section) = subcircuit.section.as_deref() {
                        sections.entry(key).or_default().insert(section.to_owned());
                    }
                }
            }
        }
        providers
            .into_iter()
            .map(|(key, sources)| {
                let (kind, definition) = key.clone();
                DefinitionRow {
                    definition,
                    kind,
                    sources,
                    sections: sections
                        .remove(&key)
                        .map(|sections| sections.into_iter().collect())
                        .unwrap_or_default(),
                }
            })
            .collect()
    }
}

/// Add `library` to the sources of `key` once.
fn add_source(
    sources: &mut BTreeMap<(DefinitionKind, String), Vec<String>>,
    key: (DefinitionKind, String),
    library: &str,
) {
    let sources = sources.entry(key).or_default();
    if !sources.iter().any(|known| known == library) {
        sources.push(library.to_owned());
    }
}
