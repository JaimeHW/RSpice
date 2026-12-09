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

use crate::{ModelCatalog, ModelFileChoice, ModelLibrary, ModelSourceAuthority, ProjectModelFile};
use crate::{chosen_model_file_sections, model_bin_family, reads_model_file};
use rspice_core_base::builtin_lib::{FUNCTIONAL_LIB, GenericDeviceFamily};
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

/// A place a definition can come from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ModelSource {
    /// A library of models stored in the project: one made in RSpice, or an
    /// edited copy.
    ProjectModels(String),
    /// One of the project's model files, by its name.
    File(String),
    /// What ships with RSpice: the generic card a bare part runs, and the
    /// functional parts.
    RSpiceLibrary,
}

impl ModelSource {
    /// The source's name, as a component names it and as the page shows it.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::ProjectModels(name) | Self::File(name) => name,
            Self::RSpiceLibrary => "RSpice library",
        }
    }

    fn is_named(&self, name: &str) -> bool {
        match self {
            Self::ProjectModels(own) | Self::File(own) => own.eq_ignore_ascii_case(name),
            Self::RSpiceLibrary => false,
        }
    }
}

/// The names one source defines, in lower case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceDefinitions {
    source: ModelSource,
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
            .subcircuits
            .values()
            .filter(|subcircuit| subcircuit.section.as_deref().is_none_or(chosen))
            .map(|subcircuit| subcircuit.name.as_str())
            .collect::<Vec<_>>();
        Self::new(source, models, subcircuits)
    }

    /// The RSpice library: the generic card each bare part runs, and the
    /// subcircuits of the functional parts.
    #[must_use]
    pub fn rspice_library() -> Self {
        static LIBRARY: OnceLock<SourceDefinitions> = OnceLock::new();
        LIBRARY
            .get_or_init(|| {
                // The source map reads the first line as a title, as a deck's is.
                let text = format!("RSpice functional parts\n{FUNCTIONAL_LIB}");
                let map = rspice_core_netlist::netlist::source_map_for_editor(&text);
                Self::new(
                    ModelSource::RSpiceLibrary,
                    GenericDeviceFamily::ALL
                        .iter()
                        .map(|family| family.model_name()),
                    map.subckt_defs
                        .iter()
                        .filter(|definition| definition.scope.is_none())
                        .map(|definition| definition.name.clone()),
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

    /// The lookup one test's runs make: the catalogue's project model
    /// libraries by name, then each file of `files` the test reads, in the
    /// project's order, with the sections the test chose. A listed file the
    /// catalogue has not loaded defines nothing.
    #[must_use]
    pub fn for_test(
        catalog: &ModelCatalog,
        files: &[ProjectModelFile],
        choices: &[ModelFileChoice],
    ) -> Self {
        let mut project_models = catalog
            .libraries()
            .filter(|library| {
                matches!(
                    library.source_authority,
                    ModelSourceAuthority::ProjectOwned { .. }
                )
            })
            .collect::<Vec<_>>();
        project_models.sort_by(|left, right| left.name.cmp(&right.name));
        let project_models = project_models
            .into_iter()
            .map(|library| {
                SourceDefinitions::of_library(
                    ModelSource::ProjectModels(library.name.clone()),
                    library,
                    &[],
                )
            })
            .collect();
        let files = files
            .iter()
            .filter(|file| reads_model_file(choices, &file.name))
            .map(|file| {
                let source = ModelSource::File(file.name.clone());
                catalog.get_library(&file.name).map_or_else(
                    || SourceDefinitions::new(source.clone(), [""; 0], [""; 0]),
                    |library| {
                        SourceDefinitions::of_library(
                            source.clone(),
                            library,
                            chosen_model_file_sections(choices, &file.name),
                        )
                    },
                )
            })
            .collect();
        Self::new(project_models, files)
    }

    /// The sources in lookup order; the RSpice library is last.
    #[must_use]
    pub fn sources(&self) -> &[SourceDefinitions] {
        &self.sources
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
    use crate::{DeviceModel, KeptModelFile, KeptModelSource, ModelSubcircuitInterface, ModelType};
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

        let files = vec![kept("kit"), kept("vendor")];
        let choices = vec![ModelFileChoice {
            file: "kit".to_owned(),
            enabled: true,
            sections: vec!["tt".to_owned()],
        }];
        let lookup = ModelLookup::for_test(&catalog, &files, &choices);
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
        let lookup = ModelLookup::for_test(&catalog, &files, &left_out);
        assert!(
            lookup
                .sources()
                .iter()
                .all(|source| source.source() != &file("kit"))
        );
        let missing = ModelLookup::for_test(&catalog, &[kept("gone")], &[]);
        let gone = missing
            .sources()
            .iter()
            .find(|source| source.source() == &file("gone"))
            .expect("a listed file is a source");
        assert!(!gone.defines(DefinitionKind::Model, "nfet"));
    }

    fn kept(name: &str) -> ProjectModelFile {
        ProjectModelFile {
            name: name.to_owned(),
            kept: KeptModelFile::Copied {
                sources: vec![KeptModelSource {
                    path: format!("{name}.lib"),
                    bytes: Vec::new(),
                }],
            },
        }
    }
}
