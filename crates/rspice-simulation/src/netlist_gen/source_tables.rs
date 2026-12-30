//! The project's source data, and the data files file-backed sources read.
//!
//! What a source drives can depend on two things outside the drawing: the
//! project's stimulus library, which a source following a stimulus reads its
//! drive from, and the project's data folder, against which a data file's
//! project-relative reference resolves. [`NetlistSourceData::project`] binds
//! both, and it is the only way to make the source data a generator reads:
//! the run, every preview, the Netlist workspace and the exported deck all
//! build it from the project, so none of them can write a different line.
//!
//! A `PWL FILE=` line names a table, and three questions about it are asked
//! while a deck is written: which file the line is pointed at, whether that
//! file will load, and whether the run should be told the table came from
//! somewhere other than where the line says. The rule that answers the first
//! belongs to the supplied host, shared with every preview.

use super::*;
use rspice_design::stimulus_library::definition::StoredDataFile;
use rspice_design::stimulus_library::library::StimulusLibrary;
use rspice_design::stimulus_library::test_choice::TestStimuli;
use rspice_design_model::stimulus::StimulusChoice;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Host operations needed to resolve and validate file-backed source tables.
pub trait NetlistSourceHost {
    fn route_retaining(
        &self,
        stored: &str,
        data_root: Option<&Path>,
        table: Option<&StoredDataFile>,
    ) -> (TableRoute, Option<String>);
    fn is_file(&self, path: &str) -> std::io::Result<bool>;
    /// Why the engine cannot load the table at `path`, read as the
    /// channel `wav_channel` of a WAV when a wave file names one.
    fn engine_refusal(&self, path: &str, wav_channel: Option<u16>) -> Option<String>;
    fn named_file_matches(&self, path: &str, table: &StoredDataFile) -> Option<bool>;
    /// The subcircuits an `.include` of the file at `path` brings into the
    /// deck, in lower case; none when it cannot be read, which the run says.
    /// A host that reads files answers with [`included_subcircuits`].
    fn subcircuits_in(&self, path: &str) -> BTreeSet<String>;
    /// Whether this host reads the files lines name. One that reads only the
    /// tables stimuli store (the browser's) has no other route to a table,
    /// so its runs are not told they took the stored copy. Every host
    /// answers: a wrapper that took a default here would tell the browser's
    /// runs they read a copy.
    fn reads_named_files(&self) -> bool;
}

/// The subcircuits the SPICE file at `path` defines outside its sections,
/// with the files it includes, in lower case. What a file defines is kept
/// until it, or a file it includes, changes on the disk.
#[must_use]
pub fn included_subcircuits(path: &str) -> BTreeSet<String> {
    type Stamp = Option<(std::time::SystemTime, u64)>;
    type Read = (Vec<(PathBuf, Stamp)>, BTreeSet<String>);
    static READ: Mutex<BTreeMap<String, Read>> = Mutex::new(BTreeMap::new());

    let stamp = |file: &Path| -> Stamp {
        let metadata = std::fs::metadata(file).ok()?;
        Some((metadata.modified().ok()?, metadata.len()))
    };
    let mut kept = READ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((files, names)) = kept.get(path)
        && files.iter().all(|(file, then)| stamp(file) == *then)
    {
        return names.clone();
    }
    let folder = Path::new(path).parent().unwrap_or(Path::new(""));
    let Ok(parsed) = rspice_core::library::LibParser::new(folder).parse_file(path) else {
        kept.remove(path);
        return BTreeSet::new();
    };
    let names = parsed
        .top_level_subcircuits
        .iter()
        .map(|subcircuit| subcircuit.name.to_ascii_lowercase())
        .collect::<BTreeSet<_>>();
    let files = parsed
        .resolved_sources
        .iter()
        .map(|source| (source.path.clone(), stamp(&source.path)))
        .collect();
    kept.insert(path.to_owned(), (files, names.clone()));
    names
}

/// The file a line's table is read from, and whose it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TableRoute {
    /// The file the line names, resolved against the project's data folder.
    Named(String),
    /// The stimulus's stored copy, because the named file is not there.
    Retained(String),
}

impl TableRoute {
    /// The path the engine is given.
    #[must_use]
    pub fn path(&self) -> &str {
        match self {
            Self::Named(path) | Self::Retained(path) => path,
        }
    }
}

/// Where a file the design names by a relative path is, its project having no
/// folder.
#[derive(Clone, Copy)]
pub(crate) enum LooseFiles<'a> {
    /// Not this generation's to say: the deck names the file as the design
    /// does, and whoever reads the deck finds it.
    AsNamed,
    /// In this folder, where the root sheet is a file of its own.
    Beside(&'a Path),
    /// Nowhere: the design is not saved.
    Nowhere,
}

/// Where to look for a file before a deck names it.
pub(crate) enum FilePlace {
    At(String),
    /// Not to be looked for: the deck's reader finds it.
    AsNamed,
    /// Nowhere until the project is saved.
    NotYetSaved,
}

/// The project's source data for one generation.
///
/// Built only by [`NetlistSourceData::project`], which requires the project's
/// stimulus library and data folder: a generator that could be handed source
/// data without them would write a deck in which a follower drives nothing
/// and a project-relative file resolves nowhere, and that deck would differ
/// from the run's.
#[derive(Clone, Copy)]
pub struct NetlistSourceData<'a> {
    /// File authority explicitly supplied by the execution or inspection host.
    pub(crate) files: &'a dyn NetlistSourceHost,
    /// Directory against which project-relative data references resolve; an
    /// unsaved project has none.
    pub(crate) data_root: Option<&'a Path>,
    /// Where relative data references are found without that directory.
    pub(crate) loose_files: LooseFiles<'a>,
    /// The stimuli the project's sources follow.
    pub(crate) stimulus_library: &'a StimulusLibrary,
    /// The test a run is of: its testbench, and the stimulus it chooses for
    /// sources drawn there. `None` writes the drawing as drawn.
    pub(crate) test: Option<(&'a CellViewRef, &'a [StimulusChoice])>,
    /// What the model files the test reads define, which says when a
    /// built-in transistor names a subcircuit. `None` writes every model a
    /// transistor names as a card's.
    pub(crate) model_definitions: Option<&'a ModelDefinitions<'a>>,
    /// The project's model files, among them the Touchstone files an
    /// S-parameter block may name. `None` finds a block's file on the disk
    /// alone.
    pub(crate) model_files: Option<&'a rspice_model_library::ModelCatalog>,
}

/// What a test's model files define, as the netlister asks: whether a name
/// a built-in transistor gives as its model is a subcircuit, and that
/// subcircuit's pins and parameters.
///
/// A foundry kit wraps each transistor in a subcircuit around its binned
/// cards (SKY130's `sky130_fd_pr__nfet_01v8`, GF180's `nmos_3p3`), and its
/// documentation instantiates the subcircuit, whose body adds what the bare
/// card lacks, such as the transistor's mismatch. The name is looked up as
/// the run looks it up ([`rspice_model_library::lookup::ModelLookup`]): the
/// source the part names first, then the others in order. A subcircuit
/// found no later than a card of the same name is the one the part names,
/// so a kit defining both, as GF180 does, gives its subcircuit.
pub struct ModelDefinitions<'a> {
    catalog: &'a rspice_model_library::ModelCatalog,
    lookup: rspice_model_library::lookup::ModelLookup,
}

impl<'a> ModelDefinitions<'a> {
    /// What the libraries of `catalog` define for a test making `choices`,
    /// its run set's rows reading `rows` of the files they name.
    #[must_use]
    pub fn for_test(
        catalog: &'a rspice_model_library::ModelCatalog,
        choices: &[rspice_model_library::ModelFileChoice],
        rows: &rspice_vocabulary::product::ModelSections,
    ) -> Self {
        Self {
            catalog,
            lookup: rspice_model_library::lookup::ModelLookup::for_test(catalog, choices, rows),
        }
    }

    /// Every subcircuit the files the test reads define, in any of their
    /// sections, in lower case: the names the model files' text takes in the
    /// deck at one point of the run or another.
    #[must_use]
    pub(crate) fn subcircuit_names(&self) -> HashSet<String> {
        self.lookup
            .sources()
            .iter()
            .filter_map(|defined| self.catalog.get_library(defined.source().name()))
            .flat_map(|library| library.subcircuits.values())
            .map(|subcircuit| subcircuit.name.to_ascii_lowercase())
            .collect()
    }

    /// Whether the device `name`, for a functional part that names the source
    /// `named`, is a card the test reads from a model file.
    #[must_use]
    pub(crate) fn has_card(&self, name: &str, named: Option<&str>) -> bool {
        use rspice_model_library::lookup::{DefinitionKind, ModelSource};
        let found = self.lookup.find(DefinitionKind::Model, name, named).found;
        found.is_some_and(|source| source != ModelSource::RSpiceLibrary)
    }

    /// The subcircuit `name` is, for a part that names the source `named`,
    /// as each section the test reads of that source's file defines it: the
    /// one the run's nominal point uses first. Empty when no model file
    /// defines it as one, or the lookup comes to a card of that name first.
    #[must_use]
    pub fn subcircuits(
        &self,
        name: &str,
        named: Option<&str>,
    ) -> Vec<&'a rspice_model_library::ModelSubcircuitInterface> {
        use rspice_model_library::lookup::{DefinitionKind, ModelSource, NamedAs};

        let (kind, lookup) = self.lookup.find_as(NamedAs::Transistor, name, named);
        let Some(source) = lookup.found.filter(|_| kind == DefinitionKind::Subcircuit) else {
            return Vec::new();
        };
        let library = match &source {
            ModelSource::ProjectModels(library) | ModelSource::File(library) => {
                self.catalog.get_library(library)
            }
            ModelSource::RSpiceLibrary => None,
        };
        library.map_or_else(Vec::new, |library| {
            library.subcircuits_named(name, self.lookup.sections_read(&source))
        })
    }
}

impl<'a> NetlistSourceData<'a> {
    /// The source data of one project: its file host, its data folder (none
    /// for an unsaved project) and its stimulus library.
    #[must_use]
    pub const fn project(
        files: &'a dyn NetlistSourceHost,
        data_root: Option<&'a Path>,
        stimulus_library: &'a StimulusLibrary,
    ) -> Self {
        Self {
            files,
            data_root,
            loose_files: LooseFiles::AsNamed,
            stimulus_library,
            test: None,
            model_definitions: None,
            model_files: None,
        }
    }

    /// The same project's data with its model files, so an S-parameter block
    /// finds a Touchstone file the project keeps.
    #[must_use]
    pub const fn with_model_files(self, catalog: &'a rspice_model_library::ModelCatalog) -> Self {
        Self {
            model_files: Some(catalog),
            ..self
        }
    }

    /// The same project's data with what the test's model files define, so
    /// a built-in transistor naming a subcircuit of theirs is written as an
    /// instance of it.
    #[must_use]
    pub const fn with_model_definitions(self, definitions: &'a ModelDefinitions<'a>) -> Self {
        Self {
            model_definitions: Some(definitions),
            ..self
        }
    }

    /// The same project's data for a run of one test: the sources drawn on
    /// `testbench` that the test chooses a stimulus for are written with it.
    #[must_use]
    pub const fn for_test(self, testbench: &'a CellViewRef, choices: &'a [StimulusChoice]) -> Self {
        Self {
            test: Some((testbench, choices)),
            ..self
        }
    }

    /// The same project's data for a run of the design whose root sheet is
    /// the file `sheet`, where it is one. A run of a project with no folder
    /// reads a relative file from beside that sheet, and from nowhere when
    /// there is none, so a part naming such a file is refused as it is
    /// written.
    #[must_use]
    pub fn for_run_of_sheet(self, sheet: Option<&'a Path>) -> Self {
        let loose_files = match (self.data_root, sheet.and_then(Path::parent)) {
            (Some(_), _) => LooseFiles::AsNamed,
            (None, Some(folder)) => LooseFiles::Beside(folder),
            (None, None) => LooseFiles::Nowhere,
        };
        Self {
            loose_files,
            ..self
        }
    }

    /// Where to look for the file a deck names by `path`.
    pub(crate) fn place_of(&self, path: &str) -> FilePlace {
        if !Path::new(path).is_relative() {
            return FilePlace::At(path.to_owned());
        }
        match self.loose_files {
            LooseFiles::AsNamed => FilePlace::AsNamed,
            // A host that reads no file by its name says so itself.
            _ if !self.files.reads_named_files() => FilePlace::At(path.to_owned()),
            LooseFiles::Beside(folder) => {
                FilePlace::At(folder.join(path).to_string_lossy().into_owned())
            }
            LooseFiles::Nowhere => FilePlace::NotYetSaved,
        }
    }

    /// What drives each source: the drawing, with the test's choices in
    /// force when the data is a test's.
    #[must_use]
    pub fn stimuli(&self) -> TestStimuli<'a> {
        match self.test {
            Some((testbench, choices)) => TestStimuli::of_test(
                self.stimulus_library,
                std::borrow::Cow::Borrowed(testbench),
                choices,
            ),
            None => TestStimuli::drawn(self.stimulus_library),
        }
    }

    /// The same project's data read through another file host: a run records
    /// every answer its files gave.
    #[must_use]
    pub const fn with_files(self, files: &'a dyn NetlistSourceHost) -> Self {
        Self { files, ..self }
    }

    /// The stimuli the project's sources follow.
    #[must_use]
    pub const fn stimulus_library(&self) -> &'a StimulusLibrary {
        self.stimulus_library
    }

    /// The folder project-relative data references resolve against.
    #[must_use]
    pub const fn data_root(&self) -> Option<&'a Path> {
        self.data_root
    }

    fn stored_data_file(&self, component: &Component) -> Option<&'a StoredDataFile> {
        self.stimulus_library.stored_data_file(component)
    }
}

impl<'a> NetlistGenerator<'a> {
    /// The data-file reference a file-backed source stores.
    fn stored_data_file(
        component: &Component,
        params: &std::collections::HashMap<String, String>,
    ) -> String {
        params
            .get("file")
            .map_or(component.value.as_str(), String::as_str)
            .trim()
            .to_owned()
    }

    /// The file a source's stored data-file reference is read from.
    ///
    /// Project files record the path relative to the project folder so a design
    /// survives being moved or handed to someone else; the engine opens what it
    /// is given and does not resolve against the deck, so the reference is made
    /// absolute against the bound data root. When the file it names is not
    /// there and the source's stimulus stores the table under that name, the
    /// route is that stored copy instead.
    ///
    /// The second half is why a stored copy could not stand in, when it
    /// could not.
    pub(super) fn source_table_route(
        &self,
        component: &Component,
        stored: &str,
    ) -> (TableRoute, Option<String>) {
        self.source_data.files.route_retaining(
            stored,
            self.source_data.data_root,
            self.source_data.stored_data_file(component),
        )
    }

    /// Reason a file-backed PWL source cannot run, or `None` when its table is
    /// present — as the file the line names, or as the copy its stimulus
    /// stores — and is one the engine's loader reads.
    ///
    /// The engine already refuses to build a circuit whose PWL file will not
    /// load, but that happens after a run has been dispatched and reports a
    /// resolved absolute path the user never typed. Catching it here names the
    /// component and blocks the run before it starts.
    pub(super) fn pwl_data_file_defect(
        &self,
        component: &Component,
        params: &std::collections::HashMap<String, String>,
    ) -> Option<String> {
        let stored = Self::stored_data_file(component, params);
        if stored.is_empty() {
            return Some(format!(
                "{} '{}' has no data file selected",
                component.kind.display_name(),
                component.name
            ));
        }

        let (route, retained_failure) = self.source_table_route(component, &stored);
        let wav_channel = params
            .get("chan")
            .and_then(|channel| channel.trim().parse::<u16>().ok());
        let unloadable = |path: &str| {
            self.source_data
                .files
                .engine_refusal(path, wav_channel)
                .map(|refusal| {
                    format!(
                        "{} '{}' data file '{}' is not a table the engine reads: {}",
                        component.kind.display_name(),
                        component.name,
                        stored,
                        refusal
                    )
                })
        };
        // A stimulus's stored copy standing in for the file is a run that can
        // happen, and `pwl_table_notice` says that it did.
        let resolved = match route {
            TableRoute::Named(resolved) => resolved,
            TableRoute::Retained(retained) => return unloadable(&retained),
        };
        let retained_failure = retained_failure
            .map(|failure| format!("; {failure}"))
            .unwrap_or_default();
        let named = match self.source_data.place_of(&resolved) {
            FilePlace::At(path) => path,
            // The engine resolves it against its own working directory, which
            // is not this process's to test.
            FilePlace::AsNamed => return None,
            FilePlace::NotYetSaved => {
                return Some(format!(
                    "{} '{}' cannot read data file '{}'{retained_failure}. Save the project to \
                     use a file next to it.",
                    component.kind.display_name(),
                    component.name,
                    stored
                ));
            }
        };
        match self.source_data.files.is_file(&named) {
            Ok(true) => unloadable(&named),
            Ok(false) => Some(format!(
                "{} '{}' data file '{}' is a directory{retained_failure}",
                component.kind.display_name(),
                component.name,
                stored
            )),
            Err(error) => Some(format!(
                "{} '{}' cannot read data file '{}': {}{retained_failure}",
                component.kind.display_name(),
                component.name,
                stored,
                error
            )),
        }
    }

    /// What a run should be told about where a file-backed source's table came
    /// from, or `None` when it is simply the file the line names.
    ///
    /// Two things are worth a line in the log. The run read the stimulus's
    /// stored copy because the named file is not reachable: the deck then
    /// carries a cache path nobody typed, and this is what explains it. Or the
    /// named file is there and no longer holds the bytes the stimulus stores:
    /// the run reads the file, as the line says. A host that reads no named
    /// file has nothing to explain: the stored copy is its only route.
    pub(super) fn pwl_table_notice(
        &self,
        component: &Component,
        params: &std::collections::HashMap<String, String>,
    ) -> Option<String> {
        let table = self.source_data.stored_data_file(component)?;
        let stimulus = self
            .source_data
            .stimulus_library
            .drive_of(component)
            .stimulus()?
            .name();
        let stored = Self::stored_data_file(component, params);
        match self.source_table_route(component, &stored).0 {
            TableRoute::Retained(_) if !self.source_data.files.reads_named_files() => None,
            TableRoute::Retained(_) => Some(format!(
                "{} '{}' reads the copy of '{}' that stimulus '{stimulus}' stores in the \
                 project: the file the line names, '{stored}', is not reachable here",
                component.kind.display_name(),
                component.name,
                table.file_name(),
            )),
            TableRoute::Named(named) => (self.source_data.files.named_file_matches(&named, table)
                == Some(false))
            .then(|| {
                format!(
                    "{} '{}' reads '{stored}', which no longer holds the bytes stimulus \
                     '{stimulus}' stores; the run uses the file",
                    component.kind.display_name(),
                    component.name,
                )
            }),
        }
    }
}
