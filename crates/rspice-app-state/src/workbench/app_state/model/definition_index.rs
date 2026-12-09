//! Every definition name an instance could reference, across the loaded
//! model libraries, and which of them more than one library defines.
//!
//! The Models workspace's include page states it, from this one walk of the
//! libraries, as a run of the open test finds each name: in the files the
//! test reads, the one a part names first.

use std::collections::{BTreeMap, BTreeSet};

use rspice_model_library::lookup::DefinitionKind;
use rspice_model_library::reads_model_file;

use super::Model;

/// One name an instance could reference, and every library that defines it.
pub struct DefinitionRow {
    pub definition: String,
    pub kind: DefinitionKind,
    /// Every library the open test reads that defines the name, in the order
    /// a run looks it up: the library a part names, then the project's own
    /// models, then the files in the project's order. The first is the one
    /// used.
    pub sources: Vec<String>,
    /// Every library that defines the name and the open test leaves out. A
    /// run reads none of them, the one a part names included.
    pub left_out: Vec<String>,
    /// The part that names the library used, where another library the test
    /// reads defines the name too.
    pub named_by: Option<String>,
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
    /// Whether more than one library the test reads defines the name. Both
    /// load; the first is used.
    pub fn defined_twice(&self) -> bool {
        self.sources.len() > 1
    }

    /// The library whose definition is used.
    pub fn used_source(&self) -> Option<&str> {
        self.sources.first().map(String::as_str)
    }

    /// Every other library that defines the name, those the test leaves out
    /// last and said to be.
    pub fn other_sources(&self) -> String {
        let others = self
            .sources
            .iter()
            .skip(1)
            .cloned()
            .chain(
                self.left_out
                    .iter()
                    .map(|library| format!("{library} (left out)")),
            )
            .collect::<Vec<_>>();
        if others.is_empty() {
            "\u{2014}".to_owned()
        } else {
            others.join(", ")
        }
    }

    /// How a run settles the name: by the part that names its library, by
    /// the lookup order, or not at all when the test reads no library that
    /// defines it.
    pub fn resolution(&self) -> String {
        if let Some(part) = &self.named_by {
            format!("named by {part}")
        } else if self.sources.is_empty() {
            "left out".to_owned()
        } else if self.defined_twice() {
            "defined twice".to_owned()
        } else {
            "unique".to_owned()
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
    /// that define it in the order a run of the open test looks it up.
    pub fn definition_index(&self) -> Vec<DefinitionRow> {
        let mut providers = BTreeMap::<(DefinitionKind, String), Vec<String>>::new();
        // The section a name is declared inside comes out of the same walk rather
        // than a second lookup per row: the parser already recorded it on every
        // model and subcircuit, and asking the catalog again per definition would
        // turn one pass over the corpus into one per name in it.
        let mut sections = BTreeMap::<(DefinitionKind, String), BTreeSet<String>>::new();
        // The run's lookup order: the project's own models, then the files.
        for library in self.model_library_manager.lookup_order() {
            let active_sections = self.sections_read(library);
            for model in library.models_reading(&active_sections) {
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
        // The test reads only the files it ticks, and a part naming one of
        // them takes the name from it, as the run's lookup does.
        let choices = &self.sim_setup.model_file_choices;
        let named = self.named_model_sources();
        providers
            .into_iter()
            .map(|(key, sources)| {
                let (kind, definition) = key.clone();
                let (mut sources, left_out): (Vec<_>, Vec<_>) = sources
                    .into_iter()
                    .partition(|library| reads_model_file(choices, library));
                let mut named_by = None;
                if let Some(at) = named.sources.get(&key).and_then(|source| {
                    sources
                        .iter()
                        .position(|library| library.eq_ignore_ascii_case(source))
                }) {
                    let library = sources.remove(at);
                    sources.insert(0, library);
                    if sources.len() > 1 {
                        named_by = named.parts.get(&key).cloned();
                    }
                }
                DefinitionRow {
                    definition,
                    kind,
                    sources,
                    left_out,
                    named_by,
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
