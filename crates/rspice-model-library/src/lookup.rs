//! The one order a model or subcircuit name is looked up in.
//!
//! A name is found, first, in the source the component names; then in this
//! project's models; then in the project's model files, in their listed
//! order; then in the RSpice library. The first source that defines the name
//! is used. A name more than one source defines is not refused: every other
//! source that defines it is reported beside the one used, so both places can
//! say so.
//!
//! The netlister, the run, the Models page, the model picker and the Design
//! checks all ask this module, so none of them can disagree about which
//! definition a component runs.

use crate::model_bin_family;
use crate::shipped::RSPICE_LIBRARY;
use crate::{ModelCatalog, ModelFileChoice, ModelLibrary, reads_model_file, sections_read};
use rspice_core_base::builtin_lib::GenericDeviceFamily;
use rspice_core_base::builtin_lib::parts::NAMED_PARTS;
use std::collections::BTreeSet;
use std::sync::OnceLock;

/// What kind of definition a name is looked up as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DefinitionKind {
    /// A `.model` card, or a family of binned cards (`nch.1`, `nch.2`, …),
    /// which a device names.
    Model,
    /// A `.subckt`, which an `X` instance names.
    Subcircuit,
}

impl DefinitionKind {
    /// The kind in words, as a page shows it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Subcircuit => "subcircuit",
        }
    }
}

/// What a part names a definition as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NamedAs {
    /// A model card, or a family of binned cards.
    Model,
    /// A subcircuit, which the part is an instance of.
    Subcircuit,
    /// A model card or a subcircuit: what a built-in NMOS or PMOS names. A
    /// foundry kit wraps each transistor in a subcircuit around its binned
    /// cards, and its documentation instantiates the subcircuit.
    Transistor,
}

/// A place a definition can come from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ModelSource {
    /// A library of models stored in the project: one made in RSpice, or an
    /// edited copy.
    ProjectModels(String),
    /// One of the project's model files, by its name.
    File(String),
    /// What ships with RSpice: the generic card a bare part runs, the named
    /// devices and the functional parts.
    RSpiceLibrary,
}

impl ModelSource {
    /// The source's name, as a component names it and as the page shows it.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::ProjectModels(name) | Self::File(name) => name,
            Self::RSpiceLibrary => RSPICE_LIBRARY,
        }
    }

    fn is_named(&self, name: &str) -> bool {
        match self {
            Self::ProjectModels(own) | Self::File(own) => own.eq_ignore_ascii_case(name),
            Self::RSpiceLibrary => RSPICE_LIBRARY.eq_ignore_ascii_case(name),
        }
    }
}

/// The names one source defines, in lower case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceDefinitions {
    source: ModelSource,
    /// The sections of the source's file they were read from.
    sections: Vec<String>,
    models: BTreeSet<String>,
    subcircuits: BTreeSet<String>,
}

impl SourceDefinitions {
    /// A source defining the model cards `models` and the subcircuits
    /// `subcircuits`. A source holding binned cards of a family it has no
    /// card for defines the family's name too, as an instance naming the
    /// family runs one of them.
    pub fn new<M, S>(source: ModelSource, models: M, subcircuits: S) -> Self
    where
        M: IntoIterator,
        M::Item: AsRef<str>,
        S: IntoIterator,
        S::Item: AsRef<str>,
    {
        let mut model_names = BTreeSet::new();
        for name in models {
            let name = name.as_ref().trim().to_ascii_lowercase();
            if let Some(family) = model_bin_family(&name) {
                model_names.insert(family.to_owned());
            }
            model_names.insert(name);
        }
        Self {
            source,
            sections: Vec::new(),
            models: model_names,
            subcircuits: subcircuits
                .into_iter()
                .map(|name| name.as_ref().trim().to_ascii_lowercase())
                .collect(),
        }
    }

    /// What a loaded library defines when `sections` of it are read: its
    /// top-level definitions and those of each section named.
    #[must_use]
    pub fn of_library(source: ModelSource, library: &ModelLibrary, sections: &[String]) -> Self {
        let chosen = |section: &str| {
            sections
                .iter()
                .any(|chosen| chosen.eq_ignore_ascii_case(section))
        };
        let mut models = Vec::new();
        if library.top_level_models.is_empty() && library.section_models.is_empty() {
            models.extend(library.models.values().map(|model| model.name.as_str()));
        } else {
            models.extend(
                library
                    .top_level_models
                    .values()
                    .map(|model| model.name.as_str()),
            );
            for (section, section_models) in &library.section_models {
                if chosen(section) {
                    models.extend(section_models.values().map(|model| model.name.as_str()));
                }
            }
        }
        let subcircuits = library
            .subcircuits_reading(sections)
            .into_iter()
            .map(|subcircuit| subcircuit.name.as_str());
        Self {
            sections: sections.to_vec(),
            ..Self::new(source, models, subcircuits)
        }
    }

    /// The RSpice library: the generic card each bare part runs, the named
    /// devices, and the functional parts, which are the subcircuits of the one parse the
    /// engine runs them from and its Verilog-A modules.
    #[must_use]
    pub fn rspice_library() -> Self {
        static LIBRARY: OnceLock<SourceDefinitions> = OnceLock::new();
        LIBRARY
            .get_or_init(|| {
                Self::new(
                    ModelSource::RSpiceLibrary,
                    GenericDeviceFamily::ALL
                        .iter()
                        .map(|family| family.model_name())
                        .chain(NAMED_PARTS.iter().map(|part| part.name)),
                    rspice_core_netlist::netlist::functional_library()
                        .iter()
                        .map(|part| part.name.as_str())
                        .chain(
                            rspice_core_base::builtin_lib::LIBRARY_MODULES
                                .iter()
                                .map(|module| module.name),
                        ),
                )
            })
            .clone()
    }

    #[must_use]
    pub const fn source(&self) -> &ModelSource {
        &self.source
    }

    /// Whether this source defines `name` as a `kind`, ignoring case.
    #[must_use]
    pub fn defines(&self, kind: DefinitionKind, name: &str) -> bool {
        let name = name.trim().to_ascii_lowercase();
        match kind {
            DefinitionKind::Model => self.models.contains(&name),
            DefinitionKind::Subcircuit => self.subcircuits.contains(&name),
        }
    }

    /// The names this source defines as a `kind`, in lower case.
    #[must_use]
    pub fn names(&self, kind: DefinitionKind) -> &BTreeSet<String> {
        match kind {
            DefinitionKind::Model => &self.models,
            DefinitionKind::Subcircuit => &self.subcircuits,
        }
    }
}

/// Where a name was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lookup {
    /// The source whose definition is used, if any source defines the name.
    pub found: Option<ModelSource>,
    /// Every other source that defines the name, in lookup order.
    pub also_defined_in: Vec<ModelSource>,
}

impl Lookup {
    /// Whether more than one source defines the name.
    #[must_use]
    pub fn is_defined_twice(&self) -> bool {
        self.found.is_some() && !self.also_defined_in.is_empty()
    }
}

/// One name more than one source defines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinedTwice {
    pub kind: DefinitionKind,
    /// The name, in lower case.
    pub name: String,
    /// Every source that defines it, in lookup order: the first is used.
    pub sources: Vec<ModelSource>,
}

/// The sources a name is looked up in, in order: the project's models, the
/// project's model files and the RSpice library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelLookup {
    sources: Vec<SourceDefinitions>,
}

impl ModelLookup {
    /// A lookup over the project model libraries `project_models` and the
    /// model files `files`, each in the order given, then the RSpice library.
    #[must_use]
    pub fn new(project_models: Vec<SourceDefinitions>, files: Vec<SourceDefinitions>) -> Self {
        let mut sources = project_models;
        sources.extend(files);
        sources.push(SourceDefinitions::rspice_library());
        Self { sources }
    }

    /// The lookup one test's runs make: the project's own models, then each
    /// model file the test reads, in the project's order, with the sections
    /// it reads, its run set's rows reading `rows`.
    #[must_use]
    pub fn for_test(
        catalog: &ModelCatalog,
        choices: &[ModelFileChoice],
        rows: &rspice_vocabulary::product::ModelSections,
    ) -> Self {
        let mut project_models = Vec::new();
        let mut files = Vec::new();
        for library in catalog.lookup_order() {
            if !reads_model_file(choices, &library.name) {
                continue;
            }
            let sections = sections_read(library, choices, rows);
            if library.source_authority.is_project_owned() {
                project_models.push(SourceDefinitions::of_library(
                    ModelSource::ProjectModels(library.name.clone()),
                    library,
                    &sections,
                ));
            } else {
                files.push(SourceDefinitions::of_library(
                    ModelSource::File(library.name.clone()),
                    library,
                    &sections,
                ));
            }
        }
        let mut lookup = Self::new(project_models, files);
        // A device this build no longer ships is found in the text the
        // project keeps of it.
        if let Some(library) = lookup.sources.last_mut() {
            let kept = catalog.devices().kept();
            library
                .models
                .extend(kept.iter().map(|device| device.name.to_ascii_lowercase()));
        }
        lookup
    }

    /// The sources in lookup order; the RSpice library is last.
    #[must_use]
    pub fn sources(&self) -> &[SourceDefinitions] {
        &self.sources
    }

    /// The sections of `source`'s file the lookup reads its definitions from.
    #[must_use]
    pub fn sections_read(&self, source: &ModelSource) -> &[String] {
        self.sources
            .iter()
            .find(|defined| defined.source == *source)
            .map_or(&[], |defined| defined.sections.as_slice())
    }

    /// Look `name` up as a `kind` for a component that names the source
    /// `named`, or none. The named source is asked first; when it does not
    /// define the name, the lookup goes on in order.
    #[must_use]
    pub fn find(&self, kind: DefinitionKind, name: &str, named: Option<&str>) -> Lookup {
        let defining = self
            .sources
            .iter()
            .filter(|source| source.defines(kind, name))
            .map(|source| &source.source)
            .collect::<Vec<_>>();
        let first = named
            .and_then(|named| defining.iter().position(|source| source.is_named(named)))
            .unwrap_or(0);
        let found = defining.get(first).map(|source| (*source).clone());
        let also_defined_in = defining
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != first)
            .map(|(_, source)| (*source).clone())
            .collect();
        Lookup {
            found,
            also_defined_in,
        }
    }

    /// Look `name` up for a part that names it as `named_as` from the source
    /// `named`, or none: the kind it is, and where it was found. A
    /// transistor's name is whichever kind the lookup comes to first, and
    /// the subcircuit where one source defines both, as a kit does that
    /// names a subcircuit and the cards inside it alike; a name nothing
    /// defines is a card's.
    #[must_use]
    pub fn find_as(
        &self,
        named_as: NamedAs,
        name: &str,
        named: Option<&str>,
    ) -> (DefinitionKind, Lookup) {
        let card = || self.find(DefinitionKind::Model, name, named);
        let subcircuit = || self.find(DefinitionKind::Subcircuit, name, named);
        match named_as {
            NamedAs::Model => (DefinitionKind::Model, card()),
            NamedAs::Subcircuit => (DefinitionKind::Subcircuit, subcircuit()),
            NamedAs::Transistor => {
                let (card, subcircuit) = (card(), subcircuit());
                // The subcircuits that ship with RSpice are the functional
                // parts', which no transistor is.
                let kits = subcircuit
                    .found
                    .as_ref()
                    .is_some_and(|source| *source != ModelSource::RSpiceLibrary);
                let comes_first =
                    || match (self.place(&subcircuit, named), self.place(&card, named)) {
                        (Some(subcircuit), Some(card)) => subcircuit <= card,
                        (subcircuit, _) => subcircuit.is_some(),
                    };
                if kits && comes_first() {
                    (DefinitionKind::Subcircuit, subcircuit)
                } else {
                    (DefinitionKind::Model, card)
                }
            }
        }
    }

    /// How many sources are asked before the one `lookup` found its
    /// definition in: none before the source `named`.
    fn place(&self, lookup: &Lookup, named: Option<&str>) -> Option<usize> {
        let found = lookup.found.as_ref()?;
        if named.is_some_and(|named| found.is_named(named)) {
            return Some(0);
        }
        self.sources
            .iter()
            .position(|defined| defined.source == *found)
            .map(|place| place + 1)
    }

    /// Every name more than one source defines, by kind and name.
    #[must_use]
    pub fn defined_twice(&self) -> Vec<DefinedTwice> {
        let mut names = BTreeSet::new();
        for source in &self.sources {
            for kind in [DefinitionKind::Model, DefinitionKind::Subcircuit] {
                names.extend(source.names(kind).iter().map(|name| (kind, name.as_str())));
            }
        }
        names
            .into_iter()
            .filter_map(|(kind, name)| {
                let sources = self
                    .sources
                    .iter()
                    .filter(|source| source.names(kind).contains(name))
                    .map(|source| source.source.clone())
                    .collect::<Vec<_>>();
                (sources.len() > 1).then(|| DefinedTwice {
                    kind,
                    name: name.to_owned(),
                    sources,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeviceModel, ModelSourceAuthority, ModelSubcircuitInterface, ModelType};
    use rspice_vocabulary::product::{ContentDigest, ModelSourceId, ObjectRevision};

    fn file(name: &str) -> ModelSource {
        ModelSource::File(name.to_owned())
    }

    fn source(source: ModelSource, models: &[&str], subcircuits: &[&str]) -> SourceDefinitions {
        SourceDefinitions::new(source, models, subcircuits)
    }

    /// The first file in the list that defines a name is used, and every
    /// other file that defines it is reported beside it.
    #[test]
    fn the_first_file_that_defines_a_name_is_used() {
        let lookup = ModelLookup::new(
            Vec::new(),
            vec![
                source(file("vendor_a"), &["Q2N2222"], &[]),
                source(file("vendor_b"), &["q2n2222", "Q2N3904"], &["LM358"]),
            ],
        );
        let found = lookup.find(DefinitionKind::Model, "q2n2222", None);
        assert_eq!(found.found, Some(file("vendor_a")));
        assert_eq!(found.also_defined_in, [file("vendor_b")]);
        assert!(found.is_defined_twice());

        let single = lookup.find(DefinitionKind::Model, "Q2N3904", None);
        assert_eq!(single.found, Some(file("vendor_b")));
        assert!(!single.is_defined_twice());

        assert_eq!(
            lookup.find(DefinitionKind::Subcircuit, "lm358", None).found,
            Some(file("vendor_b"))
        );
        assert_eq!(
            lookup.find(DefinitionKind::Model, "LM358", None).found,
            None
        );
    }

    /// The source a component names wins; one that does not define the
    /// name is passed over, and the lookup goes on in order.
    #[test]
    fn the_source_a_component_names_comes_first() {
        let lookup = ModelLookup::new(
            vec![source(
                ModelSource::ProjectModels("project".to_owned()),
                &["Q2N2222"],
                &[],
            )],
            vec![source(file("vendor"), &["Q2N2222"], &[])],
        );
        let named = lookup.find(DefinitionKind::Model, "Q2N2222", Some("VENDOR"));
        assert_eq!(named.found, Some(file("vendor")));
        assert_eq!(
            named.also_defined_in,
            [ModelSource::ProjectModels("project".to_owned())]
        );
        let elsewhere = lookup.find(DefinitionKind::Model, "Q2N2222", Some("missing"));
        assert_eq!(
            elsewhere.found,
            Some(ModelSource::ProjectModels("project".to_owned()))
        );
    }

    /// A transistor's name is the kind found first, and the subcircuit where
    /// one source defines both; a subcircuit that ships with RSpice is no
    /// transistor, and any other part's name is the kind it names alone.
    #[test]
    fn a_transistors_name_is_a_kits_subcircuit_or_a_card() {
        let lookup = ModelLookup::new(
            Vec::new(),
            vec![
                source(file("cards"), &["nch", "both"], &[]),
                source(file("kit"), &["nfet", "both"], &["nfet", "both", "nch"]),
            ],
        );
        let as_transistor = |name: &str, named: Option<&str>| {
            let (kind, lookup) = lookup.find_as(NamedAs::Transistor, name, named);
            (kind, lookup.found)
        };
        assert_eq!(
            as_transistor("NFET", None),
            (DefinitionKind::Subcircuit, Some(file("kit"))),
            "the kit's subcircuit, though its cards have the name too"
        );
        assert_eq!(
            as_transistor("both", None),
            (DefinitionKind::Model, Some(file("cards"))),
            "an earlier file's card"
        );
        assert_eq!(
            as_transistor("both", Some("kit")),
            (DefinitionKind::Subcircuit, Some(file("kit"))),
            "the file the part names comes first"
        );
        assert_eq!(
            as_transistor("NMOS", None),
            (DefinitionKind::Model, Some(ModelSource::RSpiceLibrary))
        );
        let shipped = rspice_core_netlist::netlist::functional_library()
            .first()
            .expect("RSpice ships functional parts")
            .name
            .clone();
        assert_eq!(
            as_transistor(&shipped, None),
            (DefinitionKind::Model, None),
            "a functional part is no transistor"
        );
        assert_eq!(as_transistor("ghost", None), (DefinitionKind::Model, None));
        assert_eq!(
            lookup.find_as(NamedAs::Model, "nfet", None).0,
            DefinitionKind::Model
        );
        assert_eq!(
            lookup.find_as(NamedAs::Subcircuit, "nch", None).1.found,
            Some(file("kit"))
        );
    }

    /// A project model named like a file's model is used in its place, and
    /// a file defining a generic name is used for every bare part of that
    /// kind, the RSpice library's card being reported as defined twice.
    #[test]
    fn the_project_comes_before_files_and_files_before_the_rspice_library() {
        let lookup = ModelLookup::new(
            vec![source(
                ModelSource::ProjectModels("project".to_owned()),
                &["BC547"],
                &[],
            )],
            vec![source(file("vendor"), &["BC547", "NPN"], &[])],
        );
        assert_eq!(
            lookup.find(DefinitionKind::Model, "bc547", None).found,
            Some(ModelSource::ProjectModels("project".to_owned()))
        );
        let generic = lookup.find(DefinitionKind::Model, "npn", None);
        assert_eq!(generic.found, Some(file("vendor")));
        assert_eq!(generic.also_defined_in, [ModelSource::RSpiceLibrary]);
        assert_eq!(
            lookup.find(DefinitionKind::Model, "PNP", None).found,
            Some(ModelSource::RSpiceLibrary)
        );
        assert_eq!(
            lookup.sources().last().map(SourceDefinitions::source),
            Some(&ModelSource::RSpiceLibrary)
        );
    }

    /// The RSpice library defines every generic card and the functional
    /// parts' subcircuits, and nothing else.
    #[test]
    fn the_rspice_library_defines_generic_cards_and_functional_parts() {
        let library = SourceDefinitions::rspice_library();
        for family in GenericDeviceFamily::ALL {
            assert!(
                library.defines(DefinitionKind::Model, family.model_name()),
                "{}",
                family.model_name()
            );
        }
        let subcircuits = library.names(DefinitionKind::Subcircuit);
        assert!(!subcircuits.is_empty());
        assert!(!library.defines(DefinitionKind::Model, "Q2N2222"));
    }

    /// A file holding binned cards of a family defines the family's name.
    #[test]
    fn binned_cards_define_their_family() {
        let lookup = ModelLookup::new(
            Vec::new(),
            vec![source(file("kit"), &["nch.1", "NCH.2"], &[])],
        );
        assert_eq!(
            lookup.find(DefinitionKind::Model, "NCH", None).found,
            Some(file("kit"))
        );
        assert_eq!(
            lookup.find(DefinitionKind::Model, "nch.2", None).found,
            Some(file("kit"))
        );
    }

    /// Every name two sources define is listed, with its sources in order.
    #[test]
    fn names_defined_twice_are_listed_in_order() {
        let lookup = ModelLookup::new(
            Vec::new(),
            vec![
                source(file("a"), &["M1"], &["AMP"]),
                source(file("b"), &["m1"], &["amp", "other"]),
            ],
        );
        let twice = lookup.defined_twice();
        assert_eq!(
            twice,
            [
                DefinedTwice {
                    kind: DefinitionKind::Model,
                    name: "m1".to_owned(),
                    sources: vec![file("a"), file("b")],
                },
                DefinedTwice {
                    kind: DefinitionKind::Subcircuit,
                    name: "amp".to_owned(),
                    sources: vec![file("a"), file("b")],
                },
            ]
        );
    }

    fn library_with_sections() -> ModelLibrary {
        let mut library = ModelLibrary::new("kit");
        let card = |name: &str| DeviceModel::new(name, ModelType::Nmos);
        library
            .top_level_models
            .insert("base".to_owned(), card("base"));
        library.section_models.insert(
            "tt".to_owned(),
            [("nfet".to_owned(), card("nfet"))].into_iter().collect(),
        );
        library.section_models.insert(
            "ff".to_owned(),
            [("nfet_ff".to_owned(), card("nfet_ff"))]
                .into_iter()
                .collect(),
        );
        library.subcircuits.insert(
            crate::subcircuit_interface_key(Some("tt"), "cell"),
            ModelSubcircuitInterface {
                name: "cell".to_owned(),
                ports: vec!["a".to_owned()],
                parameter_defaults: Default::default(),
                description: None,
                file_path: None,
                source_line: None,
                section: Some("tt".to_owned()),
                calls: Vec::new(),
                power_mosfet: None,
            },
        );
        library
    }

    /// A file with sections defines its top-level names and those of the
    /// sections chosen, and no other section's.
    #[test]
    fn a_file_defines_only_the_sections_chosen() {
        let library = library_with_sections();
        let none = SourceDefinitions::of_library(file("kit"), &library, &[]);
        assert!(none.defines(DefinitionKind::Model, "base"));
        assert!(!none.defines(DefinitionKind::Model, "nfet"));
        assert!(!none.defines(DefinitionKind::Subcircuit, "cell"));

        let typical = SourceDefinitions::of_library(file("kit"), &library, &["TT".to_owned()]);
        assert!(typical.defines(DefinitionKind::Model, "nfet"));
        assert!(!typical.defines(DefinitionKind::Model, "nfet_ff"));
        assert!(typical.defines(DefinitionKind::Subcircuit, "cell"));
    }

    /// A test's lookup reads the project's models first, then the files it
    /// reads in the project's order with the sections it chose; a file it
    /// leaves out defines nothing for it.
    #[test]
    fn a_tests_lookup_follows_the_project_list_and_its_choices() {
        let mut catalog = ModelCatalog::default();
        catalog.add_library(library_with_sections());
        let mut vendor = ModelLibrary::new("vendor");
        vendor.add_model(DeviceModel::new("nfet", ModelType::Nmos));
        catalog.add_library(vendor);
        let mut project = ModelLibrary::new("mine");
        project.add_model(DeviceModel::new("nfet", ModelType::Nmos));
        project.source_authority = ModelSourceAuthority::ProjectOwned {
            source_id: ModelSourceId::new(),
            revision: ObjectRevision::INITIAL,
            digest: ContentDigest::from_bytes([7; 32]),
        };
        catalog.add_library(project);

        let choices = vec![ModelFileChoice {
            file: "kit".to_owned(),
            enabled: true,
            sections: vec!["tt".to_owned()],
        }];
        let lookup = ModelLookup::for_test(
            &catalog,
            &choices,
            &rspice_vocabulary::product::ModelSections::chosen(),
        );
        let names = lookup
            .sources()
            .iter()
            .map(|source| source.source().clone())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                ModelSource::ProjectModels("mine".to_owned()),
                file("kit"),
                file("vendor"),
                ModelSource::RSpiceLibrary,
            ]
        );
        let nfet = lookup.find(DefinitionKind::Model, "nfet", None);
        assert_eq!(
            nfet.found,
            Some(ModelSource::ProjectModels("mine".to_owned()))
        );
        assert_eq!(nfet.also_defined_in, [file("kit"), file("vendor")]);

        let left_out = vec![ModelFileChoice {
            file: "KIT".to_owned(),
            enabled: false,
            sections: vec!["tt".to_owned()],
        }];
        let lookup = ModelLookup::for_test(
            &catalog,
            &left_out,
            &rspice_vocabulary::product::ModelSections::chosen(),
        );
        assert!(
            lookup
                .sources()
                .iter()
                .all(|source| source.source() != &file("kit"))
        );
    }
}
