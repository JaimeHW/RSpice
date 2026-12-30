//! The parts index: every part the project can use and where each comes
//! from, in the order a run looks a name up: the project's own models, its
//! model files in the order it lists them, then the RSpice library; and
//! after them, outside that order, the parts of the library folders, which a
//! run reads once they are copied into the project. Built when the sources
//! change, never per frame.
//!
//! The Models page, the Design shelf and Choose model… list their parts from
//! it, and find them with the one search, [`Catalog::find`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rspice_core::library::definition_lines;
use rspice_design::schematic::component_palette::device_class_keywords;
use rspice_model_library::lookup::{ModelLookup, ModelSource, NamedAs};
use rspice_model_library::shipped::{DeviceRecord, RSPICE_LIBRARY, device_record};
use rspice_model_library::{DatasheetCurve, ModelSourceContent, SkippedDefinition};

use crate::state::model_library::{
    DeviceModel, ModelLevel, ModelLibrary, ModelLibraryManager, ModelSourceAuthority,
    ModelSubcircuitInterface, ModelType, SUBCIRCUIT_CLASS, card_device, type_device,
    validate_component_model_compatibility,
};
use crate::state::part_placement::{PartPlacement, plan_library_placement};
use crate::state::{CellViewRef, ComponentType, FunctionalPartDescriptor};

use super::cell_usage::{Drawing, DrawingStamps};
use super::model::Model;

mod described;
mod draft;
mod folders;
mod search;
mod users;
mod veriloga;

pub use draft::DraftPart;
pub use folders::{
    FolderFile, FolderFileRead, FolderModelFile, FolderParts, FolderState, LibraryFolder,
    LibraryFolderReading, ListedElsewhere,
};
pub use search::{Found, MatchRank, MatchTier, PartQuery, SearchTerms};
pub use users::{DrawnIn, PartUser, by_drawing};

/// Where parts come from, as the navigator lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub enum SourceKey {
    /// Every part, from every source.
    #[default]
    All,
    /// The parts the design's components name, and the names nothing has.
    UsedInDesign,
    /// A model file of the project, by the library it was read into.
    File(String),
    /// The parts that ship with RSpice.
    RSpiceLibrary,
    /// A folder of Preferences > Libraries, by its path.
    Folder(PathBuf),
}

/// How the project keeps a model file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    /// Written in the project: a model edited here.
    Project,
    /// Copied into the project folder.
    Copied,
    /// Read from where it is, by its path.
    Linked,
    /// Ships with RSpice.
    Library,
    /// In a library folder, and not in the project.
    Folder,
}

/// One row of the navigator.
#[derive(Debug, Clone)]
pub struct SourceRow {
    pub key: SourceKey,
    pub name: String,
    /// Its place in the lookup order, from one.
    pub order: Option<usize>,
    pub parts: usize,
    pub kept: Kept,
    pub path: Option<PathBuf>,
    /// The file's `.lib` sections.
    pub sections: Vec<Section>,
    /// What the file says of itself in the comment it opens with.
    pub about: String,
    /// The other files it includes.
    pub includes: Vec<String>,
    /// The definitions in it that a run passes over, each with why.
    pub skipped: Vec<SkippedDefinition>,
    /// How many of the design's parts read a model from it.
    pub used: usize,
}

/// What kind of thing a part is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartForm {
    Card,
    Subcircuit,
    /// A bare device: SPICE's defaults, no file.
    Generic,
    /// A device compiled from its Verilog-A source: no card and no block.
    VerilogA,
}

/// The device classes the type filter offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceClass {
    Diode,
    Bipolar,
    Mosfet,
    Jfet,
    OpAmp,
    Subcircuit,
    VerilogA,
    Other,
}

impl DeviceClass {
    pub const FILTER: [Option<Self>; 9] = [
        None,
        Some(Self::Diode),
        Some(Self::Bipolar),
        Some(Self::Mosfet),
        Some(Self::Jfet),
        Some(Self::OpAmp),
        Some(Self::Subcircuit),
        Some(Self::VerilogA),
        Some(Self::Other),
    ];

    pub const fn plural(class: Option<Self>) -> &'static str {
        match class {
            None => "All types",
            Some(Self::Diode) => "Diodes",
            Some(Self::Bipolar) => "Bipolar transistors",
            Some(Self::Mosfet) => "MOSFETs",
            Some(Self::Jfet) => "JFETs and MESFETs",
            Some(Self::OpAmp) => "Op-amps",
            Some(Self::Subcircuit) => "Other subcircuits",
            Some(Self::VerilogA) => "Verilog-A models",
            Some(Self::Other) => "Passives and other",
        }
    }
}

/// One part.
#[derive(Debug, Clone)]
pub struct PartRow {
    /// Unique: the source's library and the part's name.
    pub key: String,
    pub name: String,
    /// The card a run reads for it: its own name, or for a part a foundry
    /// writes as size bins, its first bin's. For a Verilog-A model, the name
    /// its device is compiled under.
    pub card: String,
    /// How many size bins the part is written as; one for most parts.
    pub bins: usize,
    pub library: Option<String>,
    pub source: SourceKey,
    pub source_name: String,
    pub form: PartForm,
    pub class: DeviceClass,
    pub kind: String,
    pub description: String,
    pub section: Option<String>,
    pub path: Option<PathBuf>,
    /// The part's first line in its file, from zero.
    pub line: Option<usize>,
    pub site: Option<rspice_model_library::ModelEditSite>,
    /// The part's text: its card or its block.
    pub text: Option<String>,
    /// The comment lines straight above that text in its file, as the file
    /// has them.
    pub comments: String,
    /// Every other source that defines the same name, in lookup order.
    pub also_in: Vec<String>,
    /// A run of the open test reads this copy, or no other source defines
    /// the name.
    pub runs: bool,
    /// A run of the open test reads the section that holds it; a part
    /// outside every section is always read.
    pub read: bool,
    /// The components that name it, in every drawing of the project.
    pub used_by: Vec<PartUser>,
    /// The points the project keeps of the part's datasheet.
    pub datasheet: std::sync::Arc<[DatasheetCurve]>,
    /// The ratings its card states.
    pub ratings: Vec<Rating>,
    /// The words parts of its kind are found by, beside what it is.
    pub keywords: &'static [&'static str],
    /// The functional part the row is, for a part of the RSpice library
    /// placed from the Component shelf.
    pub functional: Option<&'static FunctionalPartDescriptor>,
    /// The project's placements of a functional part or of a named device
    /// that run older text than this build's library writes: a newer model
    /// is available.
    pub older: Vec<OlderKeptPlacement>,
    /// What is on record of a named device of the RSpice library: its maker,
    /// the codes it is ordered by and its data sheet.
    pub record: Option<&'static DeviceRecord>,
    /// The file of a library folder the part is in, which the project does
    /// not have: placing the part, or choosing it, copies the file in.
    pub in_folder: Option<Arc<FolderModelFile>>,
    /// A subcircuit another subcircuit of its file calls, which the vendor
    /// wrote for the part that calls it: no list shows it unless the design
    /// uses it, and it stays in its file's text.
    pub helper: bool,
}

/// A unit a rating is stated in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Volt,
    Ampere,
    Ohm,
    Coulomb,
}

impl Unit {
    #[must_use]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Volt => "V",
            Self::Ampere => "A",
            Self::Ohm => "\u{03a9}",
            Self::Coulomb => "C",
        }
    }

    /// The unit whose symbol is `symbol`.
    fn written(symbol: &str) -> Option<Self> {
        [Self::Volt, Self::Ampere, Self::Ohm, Self::Coulomb]
            .into_iter()
            .find(|unit| unit.symbol() == symbol)
    }
}

/// One rating a card states.
#[derive(Debug, Clone, PartialEq)]
pub struct Rating {
    /// The column it is listed under.
    pub head: &'static str,
    pub value: f64,
    pub unit: Unit,
}

impl Rating {
    /// The value as it is listed, `100 V`, `200 mA`: as the curves beside
    /// it read their values.
    #[must_use]
    pub fn shown(&self) -> String {
        rspice_results::number_format::fmt_reading(self.value, self.unit.symbol(), 4)
    }
}

impl PartRow {
    /// Why the part's text can be neither edited nor copied, when the project
    /// keeps none of it.
    #[must_use]
    pub fn text_refusal(&self) -> Option<&'static str> {
        (self.text.is_none() && self.built_in_veriloga().is_none())
            .then_some("The project keeps no text of this part.")
    }

    /// The part's text as its file has it: the comment lines above it, then
    /// the card or block, which is all that a copy or a placement takes.
    #[must_use]
    pub fn text_in_its_file(&self) -> String {
        let text = self.text.as_deref().unwrap_or_default();
        if self.comments.is_empty() {
            return text.to_owned();
        }
        format!("{}\n{text}", self.comments)
    }

    /// What the part states for the rating column `head`, if it does.
    #[must_use]
    pub fn rating(&self, head: &str) -> Option<&Rating> {
        self.ratings.iter().find(|rating| rating.head == head)
    }

    /// The key ratings the part states, in its type's column order, each
    /// under its column's name: `Vceo 40 V`, `Ic 200 mA`. Empty when it
    /// states none. A type with no columns shows every rating it states.
    #[must_use]
    pub fn key_ratings(&self) -> Vec<String> {
        let heads = rating_heads(Some(self.class));
        if heads.is_empty() {
            return (self.ratings.iter())
                .map(|rating| format!("{} {}", rating.head, rating.shown()))
                .collect();
        }
        heads
            .iter()
            .filter_map(|head| self.rating(head))
            .map(|rating| format!("{} {}", rating.head, rating.shown()))
            .collect()
    }

    /// Whether its name is the Component shelf's, in words, and not one a
    /// deck could give.
    #[must_use]
    pub fn named_in_words(&self) -> bool {
        self.functional.is_some() || self.form == PartForm::VerilogA
    }

    /// The name a run looks the part up by: its subcircuit for a
    /// functional part, which the table calls by its own name.
    fn looked_up_as(&self) -> &str {
        if self.functional.is_some() {
            &self.card
        } else {
            &self.name
        }
    }
}

/// The rating columns the table shows for a class.
pub fn rating_heads(class: Option<DeviceClass>) -> &'static [&'static str] {
    match class {
        Some(DeviceClass::Diode) => &["Vr"],
        Some(DeviceClass::Bipolar) => &["Vceo", "Ic"],
        Some(DeviceClass::Mosfet) => &["Vds", "Rds(on)", "Qg"],
        _ => &[],
    }
}

/// The project's sources and parts.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    /// Where a run looks a name up, first to last.
    pub sources: Vec<SourceRow>,
    /// The parts of those sources.
    pub parts: Arc<Vec<PartRow>>,
    /// The names the design's components give that no source defines, one
    /// row each, as the design spells them: listed first under Used in this
    /// design.
    pub undefined: Vec<PartRow>,
    /// The folder the project file is in, which a file inside it is named
    /// from.
    pub project_folder: Option<PathBuf>,
    /// Each part's place, by its key: the undefined names first, then the
    /// parts in lookup order.
    places: Arc<HashMap<String, usize>>,
    /// What a search reads of each part, in order of place.
    search: Arc<search::PartsSearch>,
    /// How many parts the design uses, the undefined names among them.
    in_design: usize,
    /// The places of the helpers no list shows.
    unlisted: Vec<usize>,
    /// The key of the first part of each name the project's model files
    /// define, by the name in upper case: the copy a run reads.
    read_first: Arc<BTreeMap<String, String>>,
    /// The library folders, whose parts stand after the rest.
    folders: folders::Folders,
    /// The model not saved yet, in the index the Models page lists.
    draft: Option<draft::ListedDraft>,
}

impl Catalog {
    /// Which of the design's parts of the RSpice library run older text than
    /// this build ships, as the log says it once when a project opens. None
    /// when none does.
    #[must_use]
    pub fn older_models_line(&self) -> Option<String> {
        let names = (self.parts.iter())
            .filter(|part| !part.older.is_empty())
            .map(|part| part.name.as_str())
            .collect::<Vec<_>>();
        let version = rspice_core::library::LIBRARY_VERSION;
        let (last, rest) = names.split_last()?;
        Some(if rest.is_empty() {
            format!(
                "The library model {last} in this project is older than the one RSpice {version} \
                 ships. The project keeps its own."
            )
        } else {
            format!(
                "{} library models in this project are older than the ones RSpice {version} \
                 ships: {} and {last}. The project keeps its own.",
                names.len(),
                rest.join(", ")
            )
        })
    }

    /// Note every part's place and what a search reads of it, once the parts
    /// are listed.
    ///
    /// `held`, an index built on the same listing, lends its search and
    /// places when its rows are these: what a search reads of a row is the
    /// same for the same key, and so is an undefined name's for the same
    /// spelling.
    fn place_parts(&mut self, held: Option<&Self>) {
        let same_rows = |held: &&Self| {
            held.undefined.len() == self.undefined.len()
                && held.parts.len() == self.parts.len()
                && (held.undefined.iter().zip(&self.undefined))
                    .all(|(held, row)| held.key == row.key && held.name == row.name)
                && (held.parts.iter().zip(self.parts.iter())).all(|(held, row)| held.key == row.key)
        };
        if let Some(held) = held.filter(same_rows) {
            self.search = Arc::clone(&held.search);
            self.places = Arc::clone(&held.places);
        } else {
            let rows = || self.undefined.iter().chain(&*self.parts);
            self.search = Arc::new(search::PartsSearch::of(rows()));
            let mut places = HashMap::with_capacity(self.undefined.len() + self.parts.len());
            for (place, part) in rows().enumerate() {
                places.entry(part.key.clone()).or_insert(place);
            }
            self.places = Arc::new(places);
        }
        self.in_design = self.in_scope(&SourceKey::UsedInDesign).count();
        self.unlisted = (self.parts.iter().enumerate())
            .filter(|(_, part)| !part.listed())
            .map(|(place, _)| self.undefined.len() + place)
            .collect();
    }

    /// The place of the part `key` names, which orders it among the others
    /// and reads it back through [`Self::at`].
    pub fn place(&self, key: &str) -> Option<usize> {
        let draft = self.draft.as_ref();
        if draft.is_some_and(|draft| draft.part.row().key == key) {
            return Some(draft::DRAFT);
        }
        self.places.get(key).copied().or_else(|| {
            let place = self.folders.place(key)?;
            Some(self.undefined.len() + self.parts.len() + place)
        })
    }

    /// The part at `place`.
    pub fn at(&self, place: usize) -> Option<&PartRow> {
        if place == draft::DRAFT {
            return self.draft.as_ref().map(|draft| draft.part.row());
        }
        match place.checked_sub(self.undefined.len()) {
            Some(place) => match place.checked_sub(self.parts.len()) {
                Some(place) => self.folders.at(place),
                None => self.parts.get(place),
            },
            None => self.undefined.get(place),
        }
    }

    /// How many parts there are, from every source.
    pub fn every_part(&self) -> usize {
        let in_folders = self.folders.sources.iter().map(|folder| folder.parts);
        self.parts.len() - self.unlisted.len()
            + in_folders.sum::<usize>()
            + usize::from(self.draft.is_some())
    }

    /// Whether `other` lists the same parts in the same places, outside
    /// what the design uses: built on the same listing, with the same
    /// library folders, so that only the parts' users can differ.
    pub fn lists_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.places, &other.places)
            && Arc::ptr_eq(&self.folders.parts, &other.folders.parts)
            && self.unlisted == other.unlisted
            && match (&self.draft, &other.draft) {
                (Some(draft), Some(other)) => draft.is(other),
                (draft, other) => draft.is_none() && other.is_none(),
            }
    }

    /// How many parts the design uses, with the names it gives that no
    /// source defines.
    pub const fn parts_in_design(&self) -> usize {
        self.in_design
    }

    /// Whether the project has model files of its own.
    pub fn has_files(&self) -> bool {
        self.sources
            .iter()
            .any(|source| source.key != SourceKey::RSpiceLibrary)
    }

    pub fn source(&self, key: &SourceKey) -> Option<&SourceRow> {
        let sources = self.sources.iter().chain(&self.folders.sources);
        sources.into_iter().find(|source| &source.key == key)
    }

    /// The library folders, as the sources they are.
    pub fn folder_sources(&self) -> &[SourceRow] {
        &self.folders.sources
    }

    pub fn part(&self, key: &str) -> Option<&PartRow> {
        self.at(self.place(key)?)
    }

    /// The part of the project's model files that a run finds by `name`:
    /// the first, where several files define it.
    pub fn part_read(&self, name: &str) -> Option<&PartRow> {
        self.part(self.read_first.get(&name.to_ascii_uppercase())?)
    }

    /// The part of the model file `library` that `model` names, in any
    /// case: by its own name, or, for one size bin of a family, by the
    /// family's.
    pub fn part_named(&self, library: &str, model: &str) -> Option<&PartRow> {
        let of_file = || {
            self.parts
                .iter()
                .filter(move |part| part.library.as_deref() == Some(library))
        };
        of_file()
            .find(|part| part.name.eq_ignore_ascii_case(model))
            .or_else(|| {
                let family = bin_base(model)?;
                of_file().find(|part| part.name.eq_ignore_ascii_case(family))
            })
    }

    /// The parts `scope` holds, each with its place, in order of place: the
    /// names nothing defines lead what the design uses, and the parts of the
    /// library folders come after every part a run can read. A draft comes
    /// where it will stand once it is saved.
    pub fn in_scope<'a>(
        &'a self,
        scope: &'a SourceKey,
    ) -> impl Iterator<Item = (usize, &'a PartRow)> + 'a {
        let first = self.undefined.len() + self.parts.len();
        let in_folders = self
            .folders
            .listed()
            .map(move |(place, part)| (first + place, part));
        let read = || self.undefined.iter().chain(&*self.parts).enumerate();
        let draft = self.draft.as_ref();
        let before = draft.map_or(0, |draft| draft.before);
        let draft = draft.map(|draft| (draft::DRAFT, draft.part.row()));
        (read().take(before))
            .chain(draft)
            .chain(read().skip(before))
            .chain(in_folders)
            .filter(move |(place, part)| match scope {
                SourceKey::All => *place >= self.undefined.len(),
                SourceKey::UsedInDesign => {
                    *place < self.undefined.len() || !part.used_by.is_empty()
                }
                key => &part.source == key,
            })
            .filter(|(_, part)| part.listed())
    }
}

impl PartRow {
    /// A name the design's parts `used_by` give that no source defines.
    fn undefined(name: String, used_by: Vec<PartUser>) -> Self {
        Self {
            key: format!("\u{1f}undefined\u{1f}{}", name.to_ascii_uppercase()),
            card: name.clone(),
            name,
            bins: 1,
            library: None,
            source: SourceKey::UsedInDesign,
            source_name: "Not in any model file".to_owned(),
            form: PartForm::Card,
            class: DeviceClass::Other,
            kind: "No model file defines it".to_owned(),
            description: String::new(),
            section: None,
            path: None,
            site: None,
            line: None,
            text: None,
            comments: String::new(),
            also_in: Vec::new(),
            runs: true,
            read: true,
            used_by,
            ratings: Vec::new(),
            datasheet: Default::default(),
            keywords: &[],
            functional: None,
            older: Vec::new(),
            in_folder: None,
            record: None,
            helper: false,
        }
    }

    /// Whether a list shows the part: any but a helper the design does not
    /// use.
    pub fn listed(&self) -> bool {
        !self.helper || !self.used_by.is_empty()
    }

    /// Whether the row is a name the design gives that no source defines.
    pub fn is_undefined(&self) -> bool {
        self.source == SourceKey::UsedInDesign
    }

    /// The model file that defines the part: one of the project's, which
    /// `manager` holds, or one of a library folder. None for a part that
    /// ships with RSpice.
    pub fn file<'a>(&'a self, manager: &'a ModelLibraryManager) -> Option<&'a ModelLibrary> {
        match &self.in_folder {
            Some(file) => Some(&file.library),
            None => manager.get_library(self.library.as_deref()?),
        }
    }

    /// Whether a component of `kind` can take the part as its model: a card,
    /// or every bin of a family of size bins, of a device family `kind`
    /// accepts; for an NMOS or a PMOS, a subcircuit that is a transistor of
    /// its channel, as a foundry kit's are; and for the ideal op-amp, an
    /// op-amp subcircuit, which takes its place. Any other subcircuit, and a
    /// bare device of the RSpice library, is no model a component binds.
    pub fn fits(&self, kind: ComponentType, manager: &ModelLibraryManager) -> bool {
        let Some(library) = self.file(manager) else {
            return false;
        };
        let accepts =
            |card: &DeviceModel| validate_component_model_compatibility(kind, card).is_ok();
        match self.form {
            PartForm::Card => match library.get_model(&self.name) {
                Some(card) => accepts(card),
                None => library
                    .bin_family(&self.name)
                    .is_some_and(|family| family.bins.into_iter().all(accepts)),
            },
            PartForm::Subcircuit => self.interface(library).is_some_and(|interface| {
                is_transistor_of(interface, kind) || replaces_op_amp(interface, kind)
            }),
            PartForm::Generic | PartForm::VerilogA => false,
        }
    }

    /// Whether the part is a model card of the functional part `descriptor`,
    /// which a placement of it can be.
    #[must_use]
    pub fn runs_on(
        &self,
        descriptor: &FunctionalPartDescriptor,
        manager: &ModelLibraryManager,
    ) -> bool {
        self.form == PartForm::Card
            && (self.file(manager))
                .and_then(|library| library.get_model(&self.name))
                .and_then(|card| card.spice_type.as_deref())
                .is_some_and(|written| written.eq_ignore_ascii_case(descriptor.subcircuit))
    }

    /// Whether the part is a named device of the RSpice library.
    #[must_use]
    pub fn is_library_device(&self) -> bool {
        self.source == SourceKey::RSpiceLibrary && self.library.is_some()
    }

    /// The subcircuit the part is, in the model file it comes from: the one
    /// of its name in its section.
    fn interface<'a>(&self, library: &'a ModelLibrary) -> Option<&'a ModelSubcircuitInterface> {
        library
            .subcircuits
            .get(&rspice_model_library::subcircuit_interface_key(
                self.section.as_deref(),
                &self.card,
            ))
    }

    /// What placing the part puts on the sheet, or why it cannot be
    /// placed; `None` for a bare device of the RSpice library, which has no
    /// file. A family of size bins is placed as its first bin's device
    /// under the family's name, which a run reads as the bin the part's
    /// size falls in. A device whose card another source defines too names
    /// its own source, as a part placed from a model file always does, so
    /// it runs the copy that was picked. A functional part is placed as the
    /// Component shelf places it.
    pub fn placement(
        &self,
        manager: &ModelLibraryManager,
    ) -> Option<Result<PartPlacement, String>> {
        if let Some(descriptor) = self.functional {
            return Some(Ok(PartPlacement::CellInstance(Box::new(
                crate::state::functional_library_binding(descriptor),
            ))));
        }
        if let Some(model) = self.built_in_veriloga() {
            return Some(veriloga::placement(model));
        }
        if let Some(placed) = self.placement_on_a_part() {
            return Some(placed);
        }
        let library = self.file(manager)?;
        // A subcircuit written inside a `.lib` section is kept under its
        // section, and placed by its own name, which the section read
        // defines for a run.
        if self.form == PartForm::Subcircuit
            && !library.subcircuits.contains_key(&self.card)
            && let Some(interface) = self.interface(library)
        {
            return Some(
                crate::state::part_placement::instance_of_subcircuit(library, interface)
                    .map(|binding| PartPlacement::CellInstance(Box::new(binding))),
            );
        }
        Some(
            plan_library_placement(library, &self.card).map(|placement| match placement {
                PartPlacement::NativeDevice {
                    component_type,
                    variant,
                    ..
                } => PartPlacement::NativeDevice {
                    component_type,
                    variant,
                    model: self.name.clone(),
                    library: (self.library.clone()).filter(|_| !self.also_in.is_empty()),
                },
                other => other,
            }),
        )
    }
}

impl PartRow {
    /// The functional part a card of one is placed as; None for any other
    /// part.
    fn placement_on_a_part(&self) -> Option<Result<PartPlacement, String>> {
        use rspice_design::schematic::functional_catalog::{
            placed_device, project_card, shipped_card,
        };
        let text = (self.text.as_deref()).filter(|_| self.form == PartForm::Card)?;
        let descriptor = crate::state::part_of_card(text)?;
        if let Some(other) = self.also_in.first().filter(|_| !self.runs) {
            return Some(Err(format!(
                "A run reads the {name} of {other}. Place that one, then choose this one as its \
                 model.",
                name = self.name
            )));
        }
        let card = (self.is_library_device())
            .then(|| shipped_card(descriptor, &self.name))
            .flatten()
            .unwrap_or_else(|| project_card(text));
        Some(
            placed_device(descriptor, &self.name, card)
                .map(|binding| PartPlacement::CellInstance(Box::new(binding))),
        )
    }
}

/// Whether `interface` can take the place of an ideal op-amp of `kind`: an
/// op-amp of five pins, read as placing it reads them, whose inputs and
/// output take the ideal op-amp's three connections.
fn replaces_op_amp(interface: &ModelSubcircuitInterface, kind: ComponentType) -> bool {
    kind == ComponentType::OpAmp
        && interface.ports.len() == 5
        && is_op_amp(&interface.ports, interface.description.as_deref())
}

/// Whether `interface` is a transistor a built-in NMOS or PMOS of `kind` can
/// be an instance of: its pins are a drain, a gate, a source and a bulk, and
/// its name states `kind`'s channel or none.
fn is_transistor_of(interface: &ModelSubcircuitInterface, kind: ComponentType) -> bool {
    use rspice_design::symbol_generation::Channel;
    let channel = match kind {
        ComponentType::Nmos => Channel::N,
        ComponentType::Pmos => Channel::P,
        _ => return false,
    };
    let roles = rspice_design::pin_roles::infer_pin_roles(&interface.ports, None);
    rspice_design::symbol_generation::is_transistor_pin_set(&roles)
        && rspice_design::pin_roles::stated_channel(&interface.name)
            .is_none_or(|stated| stated == channel)
}

/// The parts index a model last built, kept beside it so that every list of
/// parts drawn in a frame reads one build. A copy of the model starts with
/// none and builds its own.
#[derive(Default)]
pub struct PartsIndexMemo {
    /// The index, with the keys of what it was built from.
    index: std::cell::RefCell<Option<HeldIndex>>,
    /// What the model files list, by the key of what it was read from.
    listing: std::cell::RefCell<Option<(u64, Arc<Listing>)>>,
    /// What it read of the drawings.
    drawings: std::cell::RefCell<DrawingsRead>,
}

/// An index the memo holds, by the keys of what it was built from.
struct HeldIndex {
    /// The key of what it was built from.
    made: u64,
    /// The key of the library folders' snapshot beside it.
    beside: u64,
    /// The key of the listing it was built on.
    listed: u64,
    index: Arc<Catalog>,
}

/// What the index lists of the project's model files, and the names the
/// RSpice library defines, which no drawing changes: an edit to a drawing
/// gives the parts their users again and lists nothing again.
struct Listing {
    /// The model files, in lookup order, each with no users yet.
    sources: Vec<SourceRow>,
    /// Their parts, in lookup order, each with no users yet.
    parts: Vec<PartRow>,
    /// The key of the first part of each name, by the name in upper case.
    first_source: Arc<BTreeMap<String, String>>,
    /// The names more than one source defines, in upper case.
    contested: BTreeSet<String>,
    /// The sources that define each name, by the name in upper case, in
    /// lookup order: the model files, then the RSpice library.
    definitions: BTreeMap<String, Vec<String>>,
    /// The places among `parts` of each name's copies, in lookup order, by
    /// the name in upper case.
    copies: HashMap<String, Vec<usize>>,
}

/// What the index reads of the project's drawings.
#[derive(Default)]
struct DrawingsRead {
    /// The stamps of the drawings it was read from.
    stamps: DrawingStamps,
    /// Each drawing's own reading, kept while the drawing stands, so that an
    /// edit reads one drawing again.
    each: HashMap<CellViewRef, DrawingRead>,
    /// A key that moves only when what the index reads does.
    key: u64,
    /// The placements keeping older functional text, in every drawing.
    older: Arc<[OlderKeptPlacement]>,
}

/// What the index reads of one drawing.
struct DrawingRead {
    /// The drawing's stamp when it was read.
    stamp: u64,
    /// A key that moves only when what is read does.
    key: u64,
    older: Vec<OlderKeptPlacement>,
}

/// A placement of a functional part or of a named device that runs older text
/// than this build's library writes for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OlderKeptPlacement {
    /// The part, by the subcircuit its library writes, or the device, by its
    /// name.
    pub definition: String,
    /// The placement's name in its drawing, `X3`.
    pub instance: String,
    /// The text it keeps.
    pub kept: rspice_design::schematic::component::KeptPartText,
}

impl Clone for PartsIndexMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Model {
    /// The parts index of the project as it stands, built again only when
    /// something it reads has changed. The library folders, which are read a
    /// file at a time, stand beside what is built from the project and are
    /// taken in without building that again.
    pub fn parts_index(&self) -> Arc<Catalog> {
        // The model files and what each says, a card edited in place as much
        // as a file added, and which of them, and which sections, the open
        // test reads.
        let listed = self.model_lookup_key();
        let made = revision(self, listed);
        let folders = self.library_folder_reading.published();
        let snapshot = LibraryFolderReading::key(&folders);
        let mut memo = self.parts_index_memo.index.borrow_mut();
        let mut index = match memo.take() {
            Some(held) if held.made == made => {
                if held.beside == snapshot {
                    let index = Arc::clone(&held.index);
                    *memo = Some(held);
                    return index;
                }
                Arc::unwrap_or_clone(held.index)
            }
            held => {
                // An index built on the same listing lends its search to
                // one whose rows are the same.
                let held = held.filter(|held| held.listed == listed);
                let held = held.as_ref().map(|held| &*held.index);
                catalog_of(self, &self.listing(listed), held)
            }
        };
        index.folders = folders::Folders::of(folders, &self.model_library_manager);
        let index = Arc::new(index);
        *memo = Some(HeldIndex {
            made,
            beside: snapshot,
            listed,
            index: Arc::clone(&index),
        });
        index
    }

    /// What the model files list, read again only when `key`, the key of
    /// what it reads, has moved.
    fn listing(&self, key: u64) -> Arc<Listing> {
        let mut memo = self.parts_index_memo.listing.borrow_mut();
        match memo.as_ref() {
            Some((held, listing)) if *held == key => Arc::clone(listing),
            _ => {
                let listing = Arc::new(listing(self));
                *memo = Some((key, Arc::clone(&listing)));
                listing
            }
        }
    }

    /// Read the folders of Preferences > Libraries that have not been read,
    /// and, as a list of parts opens (`again`), look at every one once more
    /// for what changed in it. Nothing here waits for a folder: `wake` is
    /// called from a worker when there is more to list.
    pub fn read_library_folders(&self, again: bool, wake: impl Fn() + Clone + Send + 'static) {
        // A browser reads no folder of the computer it runs on.
        if cfg!(not(target_arch = "wasm32")) {
            self.library_folder_reading
                .read(self.library_folders(), again, wake);
        }
    }
}

/// A key that moves whenever anything the catalog reads changes, over
/// `listed`, the key of the listing it is built on.
fn revision(model: &Model, listed: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    listed.hash(&mut hasher);
    model.workspace.content.project.path.hash(&mut hasher);
    // The cells, which say whether a part is an instance of one or was
    // placed from a model file, and what its symbol was made from.
    model.library_manager.content_stamp().hash(&mut hasher);
    drawings_read(model).key.hash(&mut hasher);
    // The top drawings, whose directives define models for every drawing
    // under them.
    model.simulated_cells().hash(&mut hasher);
    hasher.finish()
}

/// What the index reads of the project's drawings as they stand. They are
/// walked again only once one of them has moved, and the ones that have not
/// are not read again.
fn drawings_read(model: &Model) -> std::cell::Ref<'_, DrawingsRead> {
    use std::hash::{Hash, Hasher};
    let memo = &model.parts_index_memo.drawings;
    if memo.borrow().stamps.stand(model) {
        return memo.borrow();
    }
    let mut held = memo.take().each;
    let mut key = std::collections::hash_map::DefaultHasher::new();
    let mut each = HashMap::new();
    let mut older = Vec::new();
    for drawing in model.drawings() {
        let read = held
            .remove(&drawing.cell_view)
            .filter(|read| read.stamp == drawing.stamp)
            .unwrap_or_else(|| DrawingRead::of(&drawing));
        // Which drawing is in the editor, and which cells the others are,
        // are how the index names a part's users.
        (&drawing.cell_view, drawing.in_editor, read.key).hash(&mut key);
        older.extend(read.older.iter().cloned());
        each.insert(drawing.cell_view, read);
    }
    memo.replace(DrawingsRead {
        stamps: DrawingStamps::of(model),
        each,
        key: key.finish(),
        older: older.into(),
    });
    memo.borrow()
}

impl DrawingRead {
    fn of(drawing: &Drawing<'_>) -> Self {
        use std::hash::{Hash, Hasher};
        let components = &drawing.document.components;
        let mut key = std::collections::hash_map::DefaultHasher::new();
        components.len().hash(&mut key);
        for component in components {
            (component.id, component.kind).hash(&mut key);
            component.name.hash(&mut key);
            component.params.hash(&mut key);
            component.value.hash(&mut key);
            if let Some(binding) = component.library_cell.as_ref() {
                binding
                    .builtin_functional
                    .as_ref()
                    .map(|contract| &contract.subcircuit)
                    .hash(&mut key);
                binding
                    .generated_veriloga
                    .as_ref()
                    .map(|contract| &contract.model_name)
                    .hash(&mut key);
                binding.device_card().map(|card| &card.text).hash(&mut key);
                (&binding.library, &binding.cell, &binding.view).hash(&mut key);
                (&binding.module_name, &binding.model_card).hash(&mut key);
            }
        }
        super::model::definitions_on_sheet(drawing.document).hash(&mut key);
        use rspice_design::schematic::functional_catalog::{older_card, older_kept_text};
        let older = components
            .iter()
            .filter_map(|component| Some((component, component.library_cell.as_ref()?)))
            .flat_map(|(component, binding)| {
                let contract = binding.builtin_functional.as_ref();
                let part = contract.map(|contract| contract.subcircuit.as_str());
                let circuit = part.zip(older_kept_text(binding));
                let card = binding.functional_device().zip(older_card(binding));
                (circuit.into_iter().chain(card)).map(|(definition, kept)| OlderKeptPlacement {
                    definition: definition.to_owned(),
                    instance: component.name.clone(),
                    kept: kept.clone(),
                })
            })
            .collect::<Vec<_>>();
        for placement in &older {
            (&placement.kept.version, &placement.kept.text).hash(&mut key);
        }
        Self {
            stamp: drawing.stamp,
            key: key.finish(),
            older,
        }
    }
}

/// Build the catalog from the project.
pub fn build(model: &Model) -> Catalog {
    catalog_of(model, &listing(model), None)
}

/// The catalog over `listing`, the project's drawings giving its parts their
/// users. `held`, an index built on the same listing, lends its search when
/// the rows are the same.
fn catalog_of(model: &Model, listing: &Listing, held: Option<&Catalog>) -> Catalog {
    let drawings = model.drawings();
    let mut used: BTreeMap<String, Vec<NamingPart>> = BTreeMap::new();
    // The first spelling the design gives each name a run can only look up
    // among these files. A cell of the project brings its own file or text,
    // so no name it gives is listed as undefined.
    let mut looked_up: BTreeMap<String, String> = BTreeMap::new();
    // The file the first part naming one for each name names, which a run
    // reads for the parts that name none.
    let mut named: BTreeMap<String, String> = BTreeMap::new();
    // The file each cell placed came from, read once for each cell.
    let mut symbols: BTreeMap<[&str; 3], Option<String>> = BTreeMap::new();
    // What the directives of each drawing define. A part that names no file
    // runs what its own sheet defines, or a top one a test simulates, and
    // uses no file's.
    let on_sheets = drawings
        .iter()
        .map(|drawing| super::model::definitions_on_sheet(drawing.document))
        .collect::<Vec<_>>();
    let tops = model.simulated_cells();
    let on_top = drawings
        .iter()
        .zip(&on_sheets)
        .filter(|(drawing, _)| tops.contains(&drawing.cell_view))
        .map(|(_, defined)| defined)
        .collect::<Vec<_>>();
    for (drawn_in, component) in users::components(&drawings) {
        let Some(definition) = component.named_definition() else {
            continue;
        };
        let upper = definition.name.to_ascii_uppercase();
        let library = super::model::model_library_chosen(component).or_else(|| {
            let binding = component.library_cell.as_ref()?;
            symbols
                .entry([&binding.library, &binding.cell, &binding.view])
                .or_insert_with(|| model.model_file_of_cell(binding))
                .clone()
        });
        if let Some(library) = &library {
            named
                .entry(upper.clone())
                .or_insert_with(|| library.clone());
        } else if on_sheets[drawn_in.place].contains(&upper)
            || on_top.iter().any(|defined| defined.contains(&upper))
        {
            continue;
        }
        used.entry(upper.clone()).or_default().push(NamingPart {
            user: PartUser::of(&drawn_in, component),
            named_as: definition.named_as,
            file: library,
        });
        if component.library_cell.as_ref().is_none_or(|binding| {
            binding.model_card.is_some() || model.placed_from_a_model_file(binding)
        }) {
            looked_up.entry(upper).or_insert(definition.name);
        }
    }
    let mut catalog = Catalog {
        sources: listing.sources.clone(),
        parts: Arc::new(listing.parts.clone()),
        project_folder: model
            .workspace
            .content
            .project
            .path
            .as_deref()
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_path_buf),
        read_first: Arc::clone(&listing.first_source),
        ..Catalog::default()
    };
    let lookup = model.model_lookup();
    let left = give_users(&mut catalog, &listing.copies, &used, &named, &lookup);
    mark_copies_read(&mut catalog, listing, &named, &lookup);
    // The RSpice library: the named devices, the functional parts, each bare
    // device, run at SPICE's defaults, then the Verilog-A models. A run reads
    // one of them by a name no file of the project defines for the test.
    let runs = |named_as: NamedAs, name: &str| {
        let upper = name.to_ascii_uppercase();
        !listing.contested.contains(&upper)
            || left.contains_key(&upper)
            || lookup
                .find_as(named_as, name, named.get(&upper).map(String::as_str))
                .1
                .found
                == Some(ModelSource::RSpiceLibrary)
    };
    let placed = users::BuiltInPlacements::of(&drawings);
    let mut library = named_devices(model, &left, &runs);
    library.extend(functional_parts(model, &placed.functional, &runs));
    let generic = rspice_core::library::GenericDeviceFamily::ALL
        .iter()
        .map(|family| {
            let name = family.model_name().to_owned();
            let upper = name.to_ascii_uppercase();
            PartRow {
                runs: runs(NamedAs::Model, &name),
                key: format!("rspice\u{1f}{name}"),
                card: name.clone(),
                bins: 1,
                name: name.clone(),
                library: None,
                source: SourceKey::RSpiceLibrary,
                source_name: RSPICE_LIBRARY.to_owned(),
                form: PartForm::Generic,
                class: class_of_type(family.model_type()),
                kind: generic_kind(family.model_type(), family.level()),
                description: "SPICE defaults: every parameter at the engine's default.".to_owned(),
                section: None,
                path: None,
                site: None,
                line: None,
                text: Some(family.card_source().trim().to_owned()),
                comments: String::new(),
                also_in: Vec::new(),
                read: true,
                used_by: left.get(&upper).cloned().unwrap_or_default(),
                ratings: Vec::new(),
                datasheet: Default::default(),
                keywords: device_class_keywords(&type_device(
                    &family.model_type().to_ascii_lowercase(),
                )),
                functional: None,
                older: Vec::new(),
                in_folder: None,
                record: None,
                helper: false,
            }
        })
        .collect::<Vec<_>>();
    library.extend(generic);
    library.extend(veriloga::parts(&placed, &runs));
    catalog.sources.push(SourceRow {
        key: SourceKey::RSpiceLibrary,
        name: RSPICE_LIBRARY.to_owned(),
        order: Some(listing.sources.len() + 1),
        parts: library.len(),
        kept: Kept::Library,
        path: None,
        sections: Vec::new(),
        includes: Vec::new(),
        skipped: Vec::new(),
        about: "Named devices, each fitted to its maker's data sheet; the functional parts \
                placed from the Component shelf; the devices SPICE defines, each at the engine's \
                defaults, for a part no model file defines; and the compact models RSpice \
                compiles from their Verilog-A source."
            .to_owned(),
        used: library.iter().map(|part| part.used_by.len()).sum(),
    });
    // No run looks a compact Verilog-A model up by name, so no file defines
    // it too.
    for part in (library.iter_mut())
        .filter(|part| part.form != PartForm::VerilogA || part.functional.is_some())
    {
        part.also_in = also_in(&listing.definitions, part);
    }
    Arc::make_mut(&mut catalog.parts).extend(library);
    // A size bin of a family a source defines is defined with it.
    let definitions = &listing.definitions;
    catalog.undefined = used
        .into_iter()
        .filter(|(name, _)| {
            !definitions.contains_key(name)
                && !bin_base(name).is_some_and(|family| definitions.contains_key(family))
        })
        .filter_map(|(name, naming)| {
            let used_by = naming.into_iter().map(|part| part.user).collect();
            Some(PartRow::undefined(looked_up.remove(&name)?, used_by))
        })
        .collect();
    users::in_order(&mut catalog);
    catalog.place_parts(held);
    catalog
}

/// Every other source that defines `part`'s name, in lookup order.
fn also_in(definitions: &BTreeMap<String, Vec<String>>, part: &PartRow) -> Vec<String> {
    let upper = part.looked_up_as().to_ascii_uppercase();
    definitions
        .get(&upper)
        .map(|sources| {
            sources
                .iter()
                .filter(|source| **source != part.source_name)
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// What the project's model files list, in lookup order, and the names the
/// RSpice library defines after them.
fn listing(model: &Model) -> Listing {
    let mut sources = Vec::new();
    let mut listed = Vec::new();
    let mut first_source: BTreeMap<String, String> = BTreeMap::new();
    let mut definitions: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let libraries = model.model_library_manager.lookup_order();
    let names = shown_names(&libraries);
    for (index, (library, name)) in libraries.iter().zip(names).enumerate() {
        let key = SourceKey::File(library.name.clone());
        // The sections the open test reads of the file, as a run reads them.
        let read = model.sections_read(library);
        let parts = library_parts(library, &key, &name, &read);
        for part in &parts {
            let upper = part.name.to_ascii_uppercase();
            definitions
                .entry(upper.clone())
                .or_default()
                .push(name.clone());
            first_source
                .entry(upper)
                .or_insert_with(|| part.key.clone());
        }
        let root_text = library
            .source_contents
            .iter()
            .find(|content| Some(&content.path) == library.root_path.as_ref())
            .map(ModelSourceContent::text)
            .unwrap_or_default();
        let sections = sections_of(root_text, &read);
        let about = header_of(root_text);
        // A file that reads its own sections through `.lib` includes nothing.
        let root_name = library.root_path.as_ref().and_then(|path| path.file_name());
        let includes = library
            .source_contents
            .iter()
            .filter_map(|content| content.path.file_name())
            .filter(|name| Some(*name) != root_name)
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        sources.push(SourceRow {
            key,
            name,
            order: Some(index + 1),
            parts: parts.iter().filter(|part| !part.helper).count(),
            kept: kept(library),
            path: library.root_path.clone(),
            sections,
            includes,
            about,
            skipped: library.skipped_definitions.clone(),
            used: 0,
        });
        listed.extend(parts);
    }
    // The RSpice library's names: the named devices, the functional parts,
    // then each bare device.
    for device in model
        .model_library_manager
        .devices()
        .library()
        .models
        .values()
    {
        definitions
            .entry(device.name.to_ascii_uppercase())
            .or_default()
            .push(RSPICE_LIBRARY.to_owned());
    }
    for part in crate::state::functional_parts() {
        definitions
            .entry(part.subcircuit.to_ascii_uppercase())
            .or_default()
            .push(RSPICE_LIBRARY.to_owned());
    }
    for family in rspice_core::library::GenericDeviceFamily::ALL {
        definitions
            .entry(family.model_name().to_ascii_uppercase())
            .or_default()
            .push(RSPICE_LIBRARY.to_owned());
    }
    for part in &mut listed {
        part.also_in = also_in(&definitions, part);
    }
    // The copies of each name in the model files, in lookup order.
    let mut copies: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, part) in listed.iter().enumerate() {
        copies
            .entry(part.name.to_ascii_uppercase())
            .or_default()
            .push(index);
    }
    let contested = definitions
        .iter()
        .filter(|(_, sources)| sources.len() > 1)
        .map(|(name, _)| name.clone())
        .collect();
    Listing {
        sources,
        parts: listed,
        first_source: Arc::new(first_source),
        contested,
        definitions,
        copies,
    }
}

/// A part of the design by the definition it names, and the file it names it
/// from, where it names one.
struct NamingPart {
    user: PartUser,
    named_as: NamedAs,
    file: Option<String>,
}

/// Each part given to the copy of its definition a run reads: the one the
/// open test's lookup finds from the file the part names, or, for a part
/// that names none, from the file the first part naming one names. Where the
/// test reads no copy, the named copy, else the first, so the parts still
/// show where they point. Each file's count follows. Returns the parts, by
/// name, that run what the RSpice library defines.
fn give_users(
    catalog: &mut Catalog,
    defined: &HashMap<String, Vec<usize>>,
    used: &BTreeMap<String, Vec<NamingPart>>,
    named: &BTreeMap<String, String>,
    lookup: &ModelLookup,
) -> BTreeMap<String, Vec<PartUser>> {
    let mut left = BTreeMap::<String, Vec<PartUser>>::new();
    let copies_of = |name: &str| {
        let copies = defined.get(&name.to_ascii_uppercase());
        copies.into_iter().flatten().copied()
    };
    for (name, naming) in used {
        // A family of size bins is used by its name and by its bins'.
        let bins = bin_base(name).into_iter().flat_map(copies_of);
        let mut copies = copies_of(name)
            .chain(bins.filter(|index| catalog.parts[*index].card != catalog.parts[*index].name))
            .collect::<Vec<_>>();
        copies.sort_unstable();
        copies.dedup();
        let mut found = BTreeMap::new();
        for part in naming {
            let file = part.file.as_ref().or_else(|| named.get(name));
            let source = found.entry((part.named_as, file)).or_insert_with(|| {
                lookup
                    .find_as(part.named_as, name, file.map(String::as_str))
                    .1
                    .found
            });
            if *source == Some(ModelSource::RSpiceLibrary) {
                left.entry(name.clone())
                    .or_default()
                    .push(part.user.clone());
                continue;
            }
            // Of a file's sections, the one the test reads.
            let held_by = |file: &str| {
                let held = |index: &usize| {
                    (catalog.parts[*index].library.as_deref())
                        .is_some_and(|library| library.eq_ignore_ascii_case(file))
                };
                let mut held = copies.iter().copied().filter(held).peekable();
                let first = held.peek().copied();
                held.find(|index| catalog.parts[*index].read).or(first)
            };
            let copy = source
                .as_ref()
                .and_then(|source| held_by(source.name()))
                .or_else(|| held_by(file?))
                .or_else(|| copies.first().copied());
            if let Some(index) = copy {
                Arc::make_mut(&mut catalog.parts)[index]
                    .used_by
                    .push(part.user.clone());
            }
        }
    }
    let mut counts: HashMap<&SourceKey, usize> = HashMap::new();
    for part in catalog.parts.iter().filter(|part| !part.used_by.is_empty()) {
        *counts.entry(&part.source).or_default() += part.used_by.len();
    }
    for source in &mut catalog.sources {
        source.used = counts.get(&source.key).copied().unwrap_or_default();
    }
    left
}

/// Of each name several sources define, the copies a run of the open test
/// reads: those its parts use, and the one a part that names no file would
/// get. Where the test reads none of them, the first.
fn mark_copies_read(
    catalog: &mut Catalog,
    listing: &Listing,
    named: &BTreeMap<String, String>,
    lookup: &ModelLookup,
) {
    for name in &listing.contested {
        let Some(copies) = listing.copies.get(name) else {
            continue;
        };
        let file = named.get(name).map(String::as_str);
        let mut first = None;
        for (place, &index) in copies.iter().enumerate() {
            let part = &catalog.parts[index];
            let named_as = match part.form {
                PartForm::Subcircuit => NamedAs::Subcircuit,
                _ => NamedAs::Model,
            };
            let another_section_read = || {
                copies.iter().any(|other| {
                    let other = &catalog.parts[*other];
                    other.read && other.library == part.library
                })
            };
            let runs = !part.used_by.is_empty()
                || match lookup.find_as(named_as, &part.name, file).1.found {
                    Some(source) => {
                        part.library.as_deref() == Some(source.name())
                            && (part.read || !another_section_read())
                    }
                    None => place == 0,
                };
            if runs && first.is_none() {
                first = Some(part.key.clone());
            }
            if part.runs != runs {
                Arc::make_mut(&mut catalog.parts)[index].runs = runs;
            }
        }
        if catalog.read_first.get(name) != first.as_ref() {
            let read_first = Arc::make_mut(&mut catalog.read_first);
            match first {
                Some(key) => read_first.insert(name.clone(), key),
                None => read_first.remove(name),
            };
        }
    }
}

/// The named devices of the RSpice library as the project has them, in name
/// order. A device whose name is in `left` has those parts as its users, and
/// says when they run older text than this build ships.
fn named_devices(
    model: &Model,
    left: &BTreeMap<String, Vec<PartUser>>,
    runs: &dyn Fn(NamedAs, &str) -> bool,
) -> Vec<PartRow> {
    let older = Arc::clone(&drawings_read(model).older);
    let devices = model.model_library_manager.devices();
    let mut parts = library_parts(
        devices.library(),
        &SourceKey::RSpiceLibrary,
        RSPICE_LIBRARY,
        &[],
    );
    for part in &mut parts {
        part.runs = runs(NamedAs::Model, &part.name);
        // The text is compiled in: no file of the computer holds it.
        (part.path, part.site, part.line) = (None, None, None);
        part.record = device_record(&part.name);
        // The device's own line says what it is, then its ratings, which have
        // columns of their own.
        let (is, _) = (part.description.split_once(", ")).unwrap_or((&part.description, ""));
        if !is.is_empty() {
            part.kind = is.trim_end_matches('.').to_owned();
        }
        if let Some(users) = left.get(&part.name.to_ascii_uppercase()) {
            part.used_by.clone_from(users);
        }
        if let Some(descriptor) = part.text.as_deref().and_then(crate::state::part_of_card) {
            part.keywords = descriptor.keywords;
            // Its card gives settings, so its ratings are the data sheet's.
            let rated = part.record.map_or(&[][..], |record| &record.ratings);
            part.ratings = (rated.iter())
                .filter_map(|rating| {
                    Some(Rating {
                        head: &rating.name,
                        value: rating.value,
                        unit: Unit::written(&rating.unit)?,
                    })
                })
                .collect();
            // Each placement keeps the card it was made with.
            part.older = (older.iter())
                .filter(|placement| placement.definition.eq_ignore_ascii_case(&part.name))
                .cloned()
                .collect();
            continue;
        }
        if let Some(kept) = devices
            .kept_text(&part.name)
            .filter(|kept| kept.has_newer())
        {
            part.older = (part.used_by.iter())
                .map(|user| OlderKeptPlacement {
                    definition: part.name.clone(),
                    instance: user.name.clone(),
                    kept: rspice_design::schematic::component::KeptPartText {
                        text: kept.text.clone(),
                        version: kept.version.clone(),
                    },
                })
                .collect();
        }
    }
    parts.sort_by(|left, right| {
        rspice_vocabulary::natural_order::natural_cmp(&left.name, &right.name)
    });
    parts
}

/// The functional parts of the RSpice library, read from the one parse of
/// it the engine runs them from, each with the design's placements of it
/// and those anywhere in the project that keep older text than it.
fn functional_parts(
    model: &Model,
    placed: &BTreeMap<String, Vec<PartUser>>,
    runs: &dyn Fn(NamedAs, &str) -> bool,
) -> Vec<PartRow> {
    let older = Arc::clone(&drawings_read(model).older);
    functional_library_parts()
        .map(|(part, descriptor)| {
            let upper = part.name.to_ascii_uppercase();
            let op_amp = functional_op_amp(part);
            let used_by = placed.get(&upper).cloned().unwrap_or_default();
            PartRow {
                key: format!("rspice\u{1f}{}", part.name),
                name: descriptor.display_name.to_owned(),
                card: part.name.clone(),
                bins: 1,
                library: None,
                source: SourceKey::RSpiceLibrary,
                source_name: RSPICE_LIBRARY.to_owned(),
                form: PartForm::Subcircuit,
                class: if op_amp {
                    DeviceClass::OpAmp
                } else {
                    DeviceClass::Subcircuit
                },
                kind: format!("Functional part, {} pins", part.ports.len()),
                description: functional_description(&part.about),
                section: None,
                path: None,
                site: None,
                line: None,
                text: rspice_design::schematic::functional_catalog::library_text(descriptor)
                    .map(|library| library.text),
                comments: (functional_comments().get(part.name.as_str()))
                    .cloned()
                    .unwrap_or_default(),
                also_in: Vec::new(),
                runs: runs(NamedAs::Subcircuit, &part.name),
                read: true,
                used_by,
                ratings: Vec::new(),
                datasheet: Default::default(),
                keywords: descriptor.keywords,
                functional: Some(descriptor),
                older: older
                    .iter()
                    .filter(|placement| placement.definition.eq_ignore_ascii_case(&part.name))
                    .cloned()
                    .collect(),
                in_folder: None,
                record: None,
                helper: false,
            }
        })
        .collect()
}

/// The comment lines above each part of the functional library, by the name
/// of its subcircuit.
fn functional_comments() -> &'static HashMap<&'static str, String> {
    static COMMENTS: std::sync::OnceLock<HashMap<&'static str, String>> =
        std::sync::OnceLock::new();
    COMMENTS.get_or_init(|| {
        let lines = (rspice_core::builtin_lib::FUNCTIONAL_LIB.lines()).collect::<Vec<_>>();
        (rspice_core::netlist::functional_library().iter())
            .filter_map(|part| {
                let text = part_text_at(&lines, &part.name, true, None)?;
                Some((part.name.as_str(), text.comments))
            })
            .collect()
    })
}

/// The parts of the RSpice library's functional library that the
/// Component shelf places, each with its descriptor, in the library's order.
fn functional_library_parts() -> impl Iterator<
    Item = (
        &'static rspice_core::netlist::FunctionalLibraryPart,
        &'static FunctionalPartDescriptor,
    ),
> {
    rspice_core::netlist::functional_library()
        .iter()
        .filter_map(|part| {
            let descriptor = crate::state::functional_parts()
                .iter()
                .find(|descriptor| descriptor.subcircuit.eq_ignore_ascii_case(&part.name))?;
            Some((part, descriptor))
        })
}

/// Whether a functional part is an op-amp, measured on the op-amp's bench.
/// A comparator's and a transconductance amplifier's pins name an op-amp's
/// too, but neither is one.
fn functional_op_amp(part: &rspice_core::netlist::FunctionalLibraryPart) -> bool {
    part.about.starts_with("Op-amp.") && is_op_amp(&part.ports, pin_sentence(&part.about))
}

/// The sentence of a functional part's heading that lists its pins in
/// order, `Pins: IN+ IN- V+ V- OUT`, which its pins' roles are read from:
/// the rest of the heading names pins in passing.
pub fn pin_sentence(about: &str) -> Option<&str> {
    let listed = &about[about.find("Pins:")?..];
    Some(
        listed
            .split_once(". ")
            .map_or(listed, |(sentence, _)| sentence)
            .trim_end_matches('.'),
    )
}

/// What a functional part does, from the comment heading it in the
/// library: the first sentence after the ones naming it and its pins.
fn functional_description(about: &str) -> String {
    about
        .split_inclusive(". ")
        .map(str::trim)
        .skip_while(|sentence| {
            sentence.starts_with("Pins:") || sentence.split_whitespace().count() <= 3
        })
        .find(|sentence| !sentence.starts_with("Pins:"))
        .unwrap_or_default()
        .to_owned()
}

/// The name a file goes by: its file name, or the library's for one with
/// no file, as the project's own models are kept.
fn file_name(library: &ModelLibrary) -> String {
    library
        .root_path
        .as_ref()
        .filter(|_| !library.source_authority.is_project_owned())
        .and_then(|path| path.file_name())
        .map_or_else(
            || library.name.clone(),
            |name| name.to_string_lossy().into_owned(),
        )
}

/// The name each of `libraries` is listed by: its file's, and where another
/// is called the same, what tells it apart after it: the folder a linked
/// file is in, or for a copy, which has no folder, the project's own name of
/// it.
fn shown_names(libraries: &[&ModelLibrary]) -> Vec<String> {
    let files = libraries.iter().map(|library| file_name(library));
    let files = files.collect::<Vec<_>>();
    let mut times = HashMap::<String, usize>::new();
    for file in &files {
        *times.entry(file.to_ascii_lowercase()).or_default() += 1;
    }
    let mut given = HashSet::new();
    files
        .into_iter()
        .zip(libraries)
        .map(|(file, library)| {
            if times[&file.to_ascii_lowercase()] == 1 {
                return file;
            }
            let own = &library.name;
            let root = library.root_path.as_deref();
            let folder = root
                .filter(|_| kept(library) == Kept::Linked)
                .and_then(|root| root.parent()?.file_name());
            let apart = match folder {
                Some(folder) => format!("{file} ({})", folder.to_string_lossy()),
                None if own.len() > file.len()
                    && own.is_char_boundary(file.len())
                    && own[..file.len()].eq_ignore_ascii_case(&file) =>
                {
                    own.clone()
                }
                None => file.clone(),
            };
            // Two folders of one name, or two copies neither of which is
            // named for its file.
            if given.insert(apart.to_ascii_lowercase()) {
                apart
            } else {
                format!("{file} ({own})")
            }
        })
        .collect()
}

fn kept(library: &ModelLibrary) -> Kept {
    match library.source_authority {
        ModelSourceAuthority::ProjectOwned { .. } => Kept::Project,
        ModelSourceAuthority::RetainedImport { .. } => Kept::Copied,
        ModelSourceAuthority::External => Kept::Linked,
    }
}

/// The text of each file of `library` that `wanted` names.
fn file_texts(library: &ModelLibrary, wanted: impl Fn(&Path) -> bool) -> BTreeMap<PathBuf, String> {
    let wanted = library
        .source_contents
        .iter()
        .filter(|content| wanted(&content.path));
    wanted
        .map(|content| (content.path.clone(), content.text().to_owned()))
        .collect()
}

/// A file's lines, and by the line each starts on the sections written in
/// it: none from where one ends.
type FileLines<'a> = (Vec<&'a str>, BTreeMap<usize, Option<String>>);

/// The lines of each of `texts`. The section a line stands in is the one
/// that writes it, not a corner that reads that section.
fn file_lines(texts: &BTreeMap<PathBuf, String>) -> BTreeMap<&PathBuf, FileLines<'_>> {
    texts
        .iter()
        .map(|(path, source)| {
            let lines = source.lines().collect::<Vec<_>>();
            let mut sections = BTreeMap::new();
            for (i, line) in lines.iter().enumerate() {
                let mut words = line.split_whitespace();
                if let Some(first) = words.next() {
                    if first.eq_ignore_ascii_case(".lib") {
                        if let (Some(section), None) = (words.next(), words.next()) {
                            sections.insert(i, Some(section.to_owned()));
                        }
                    } else if first.eq_ignore_ascii_case(".endl") {
                        sections.insert(i, None);
                    }
                }
            }
            (path, (lines, sections))
        })
        .collect()
}

/// The text of the definition `name` of `library` that starts at
/// `source_line` of the file `path`, and where it stands.
fn text_in_file(
    library: &ModelLibrary,
    files: &BTreeMap<&PathBuf, FileLines<'_>>,
    path: Option<&PathBuf>,
    name: &str,
    subcircuit: bool,
    source_line: Option<usize>,
) -> Option<(PartText, Option<rspice_model_library::ModelEditSite>)> {
    let path = path.or(library.root_path.as_ref())?;
    let (lines, sections) = files.get(path)?;
    let text = part_text_at(lines, name, subcircuit, source_line)?;
    let site = library
        .source_closure
        .iter()
        .find(|pin| pin.path == *path)
        .map(|member| rspice_model_library::ModelEditSite {
            member: member.clone(),
            section: sections
                .range(..text.first_line)
                .next_back()
                .and_then(|(_, v)| v.clone()),
            first_line: text.first_line,
        });
    Some((text, site))
}

/// The text of `card` of `library`, and where it stands: for a card the
/// project wrote, as it was typed.
fn card_in_file(
    library: &ModelLibrary,
    files: &BTreeMap<&PathBuf, FileLines<'_>>,
    card: &DeviceModel,
) -> Option<(PartText, Option<rspice_model_library::ModelEditSite>)> {
    let path = card.file_path.as_ref();
    let (mut text, site) = text_in_file(library, files, path, &card.name, false, card.source_line)?;
    if library.source_authority.is_project_owned()
        && let Some(typed) = library
            .model_definition_metadata
            .get(&card.name)
            .and_then(|metadata| metadata.source_text.as_ref())
    {
        text.text.clone_from(typed);
    }
    Some((text, site))
}

/// One size bin of a transistor, as its file writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeBin {
    /// The bin's own name, as `nmos_3p3.4`.
    pub card: String,
    pub text: String,
    pub site: Option<rspice_model_library::ModelEditSite>,
}

/// The size bins `part` is written as in `library`, by their numbers;
/// nothing for a part written as one card.
#[must_use]
pub fn size_bins(library: &ModelLibrary, part: &PartRow) -> Vec<SizeBin> {
    if part.form != PartForm::Card || part.card == part.name {
        return Vec::new();
    }
    let held = match &part.section {
        Some(section) => library.section_models.get(section),
        None => Some(&library.top_level_models),
    };
    let number = |card: &DeviceModel| {
        let (base, number) = card.name.rsplit_once('.')?;
        (bin_base(&card.name).is_some() && base.eq_ignore_ascii_case(&part.name))
            .then(|| number.parse::<u64>().unwrap_or(u64::MAX))
    };
    let mut cards = held
        .filter(|cards| !cards.is_empty())
        .unwrap_or(&library.models)
        .values()
        .filter_map(|card| Some((number(card)?, card)))
        .collect::<Vec<_>>();
    cards.sort_by(|(left, a), (right, b)| left.cmp(right).then_with(|| a.name.cmp(&b.name)));
    let root = library.root_path.as_ref();
    let texts = file_texts(library, |path| {
        let mut files = cards
            .iter()
            .filter_map(|(_, card)| card.file_path.as_ref().or(root));
        files.any(|file| file == path)
    });
    let files = file_lines(&texts);
    let bins = cards.into_iter().filter_map(|(_, card)| {
        let (text, site) = card_in_file(library, &files, card)?;
        Some(SizeBin {
            card: card.name.clone(),
            text: text.text,
            site,
        })
    });
    bins.collect()
}

/// Every card and subcircuit a library holds, top-level cards first, then
/// each section's, then its subcircuits.
fn library_parts(
    library: &ModelLibrary,
    key: &SourceKey,
    source_name: &str,
    read: &[String],
) -> Vec<PartRow> {
    let texts = file_texts(library, |_| true);
    let files = file_lines(&texts);
    let mut parts = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut cards = library
        .top_level_models
        .values()
        .map(|card| (card, None))
        .chain(library.section_models.iter().flat_map(|(section, cards)| {
            cards
                .values()
                .map(move |card| (card, Some(section.clone())))
        }))
        .collect::<Vec<_>>();
    if cards.is_empty() {
        cards = library
            .models
            .values()
            .map(|card| (card, card.section.clone()))
            .collect();
    }
    // A card outside every section first, then one in a section a run
    // reads, so a part shows the copy the project's corner reads.
    let run = sections_run(library, read);
    let reads = |section: &Option<String>| {
        section
            .as_deref()
            .is_none_or(|name| run.iter().any(|known| known.eq_ignore_ascii_case(name)))
    };
    let order = |section: &Option<String>| match section {
        None => 0,
        Some(name) if run.iter().any(|known| known.eq_ignore_ascii_case(name)) => 1,
        Some(_) => 2,
    };
    // A corner that reads a section holds its parts too; the section whose
    // text writes a part comes before the corners that read it.
    let mut writers = BTreeMap::<String, Vec<String>>::new();
    for content in &library.source_contents {
        for held in held_by_section(content.text()) {
            if let Some(section) = held.section {
                for name in held.names {
                    writers
                        .entry(name.to_ascii_uppercase())
                        .or_default()
                        .push(section.clone());
                }
            }
        }
    }
    let elsewhere = |name: &str, section: &Option<String>| {
        section.as_deref().is_some_and(|section| {
            !writers
                .get(&name.to_ascii_uppercase())
                .is_some_and(|sections| {
                    sections
                        .iter()
                        .any(|known| known.eq_ignore_ascii_case(section))
                })
        })
    };
    cards.sort_by_cached_key(|(card, section)| {
        (
            order(section),
            elsewhere(&card.name, section),
            section.clone(),
            card.name.to_ascii_lowercase(),
        )
    });
    // A foundry writes one device as size bins, `nmos_3p3.0` to `.15`: the
    // bins are one part, under the name a design gives it, which a run
    // resolves to a bin by size even when there is only `.0`.
    let mut bins = BTreeMap::<(Option<String>, String), usize>::new();
    for (card, section) in &cards {
        if let Some(base) = bin_base(&card.name) {
            *bins
                .entry((section.clone(), base.to_ascii_uppercase()))
                .or_default() += 1;
        }
    }
    let binned = |name: &str, section: &Option<String>| {
        bin_base(name).and_then(|base| {
            let count = bins
                .get(&(section.clone(), base.to_ascii_uppercase()))
                .copied()?;
            Some((base.to_owned(), count))
        })
    };
    for (card, section) in cards {
        let (name, count) = binned(&card.name, &section).unwrap_or_else(|| (card.name.clone(), 1));
        if !seen.insert(name.to_ascii_uppercase()) {
            continue;
        }
        let (text, site) = card_in_file(library, &files, card).unzip();
        let site = site.flatten();
        let read = reads(&section);
        let datasheet = library.datasheet(&name).into();
        parts.push(PartRow {
            key: format!("{}\u{1f}{name}", library.name),
            card: card.name.clone(),
            bins: count,
            name,
            library: Some(library.name.clone()),
            source: key.clone(),
            source_name: source_name.to_owned(),
            form: PartForm::Card,
            class: card_class(card),
            kind: card_kind(card),
            description: described_by(text.as_ref(), &card.description),
            section,
            path: card.file_path.clone().or_else(|| library.root_path.clone()),
            line: text.as_ref().map(|text| text.first_line),
            site,
            comments: (text.as_ref()).map_or_else(String::new, |text| text.comments.clone()),
            text: text.map(|text| text.text),
            also_in: Vec::new(),
            runs: true,
            read,
            used_by: Vec::new(),
            ratings: ratings(card),
            datasheet,
            keywords: device_class_keywords(&card_device(card)),
            functional: None,
            older: Vec::new(),
            in_folder: None,
            record: None,
            helper: false,
        });
    }
    let helpers = helpers(library);
    let mut subcircuits = library.subcircuits.values().collect::<Vec<_>>();
    subcircuits.sort_by_cached_key(|interface| {
        (
            interface.name.to_ascii_lowercase(),
            order(&interface.section),
            elsewhere(&interface.name, &interface.section),
            interface.section.clone(),
        )
    });
    for interface in subcircuits {
        if !seen.insert(interface.name.to_ascii_uppercase()) {
            continue;
        }
        let op_amp = is_op_amp(&interface.ports, interface.description.as_deref());
        // One MOSFET, its leads on the pins: a vendor's power MOSFET, or a
        // kit's transistor with its bulk on a pin of its own.
        let mosfet = interface.power_mosfet.as_ref().filter(|_| !op_amp);
        let (text, site) = text_in_file(
            library,
            &files,
            interface.file_path.as_ref(),
            &interface.name,
            true,
            interface.source_line,
        )
        .unzip();
        let site = site.flatten();
        parts.push(PartRow {
            key: format!("{}\u{1f}{}", library.name, interface.name),
            card: interface.name.clone(),
            bins: 1,
            name: interface.name.clone(),
            library: Some(library.name.clone()),
            source: key.clone(),
            source_name: source_name.to_owned(),
            form: PartForm::Subcircuit,
            class: if op_amp {
                DeviceClass::OpAmp
            } else if mosfet.is_some() {
                DeviceClass::Mosfet
            } else {
                DeviceClass::Subcircuit
            },
            kind: match mosfet {
                _ if op_amp => "Op-amp subcircuit".to_owned(),
                Some(mosfet) => format!(
                    "{}-channel {}MOSFET",
                    if mosfet.p_channel { 'P' } else { 'N' },
                    if mosfet.is_power() { "power " } else { "" }
                ),
                None => format!("Subcircuit, {} pins", interface.ports.len()),
            },
            description: described_by(
                text.as_ref(),
                interface.description.as_deref().unwrap_or_default(),
            ),
            section: interface.section.clone(),
            path: interface
                .file_path
                .clone()
                .or_else(|| library.root_path.clone()),
            line: text
                .as_ref()
                .map(|text| text.first_line)
                .or(interface.source_line),
            site,
            comments: (text.as_ref()).map_or_else(String::new, |text| text.comments.clone()),
            text: text.map(|text| text.text),
            also_in: Vec::new(),
            runs: true,
            read: reads(&interface.section),
            used_by: Vec::new(),
            ratings: Vec::new(),
            datasheet: library.datasheet(&interface.name).into(),
            keywords: device_class_keywords(match mosfet {
                _ if op_amp => "opamp",
                Some(_) => "mosfet-vdmos",
                None => SUBCIRCUIT_CLASS,
            }),
            functional: None,
            older: Vec::new(),
            in_folder: None,
            record: None,
            helper: helpers.contains(&interface.name.to_ascii_uppercase()),
        });
    }
    parts
}

/// The subcircuits of `library` another of its subcircuits calls, by name
/// in upper case: the helpers a vendor writes for the part that calls them,
/// as TI's op-amp models call twenty-five. Subcircuits that call one another
/// in a ring are not helpers of one another, so a file whose every
/// subcircuit is called still has its top ones, and one with no calls has
/// no helper; a ring any subcircuit outside it calls is helpers as a whole.
/// What a part says it is: the line its file's text gives it, which leaves
/// out a vendor's licence and history, or, where no text of the file is to
/// hand, the first line of the description its card was read with.
fn described_by(text: Option<&PartText>, read: &str) -> String {
    match text {
        Some(text) => text.said.clone(),
        None => read
            .lines()
            .map(|line| line.trim().trim_start_matches('*').trim())
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .to_owned(),
    }
}

fn helpers(library: &ModelLibrary) -> std::collections::BTreeSet<String> {
    let mut names = Vec::<String>::new();
    let mut at = HashMap::<String, usize>::new();
    for interface in library.subcircuits.values() {
        let upper = interface.name.to_ascii_uppercase();
        if !at.contains_key(&upper) {
            at.insert(upper.clone(), names.len());
            names.push(upper);
        }
    }
    let mut calls = vec![Vec::new(); names.len()];
    let mut called_by = vec![Vec::new(); names.len()];
    for interface in library.subcircuits.values() {
        let from = at[&interface.name.to_ascii_uppercase()];
        for callee in &interface.calls {
            if let Some(&to) = at.get(&callee.to_ascii_uppercase())
                && to != from
            {
                calls[from].push(to);
                called_by[to].push(from);
            }
        }
    }
    if called_by.iter().all(Vec::is_empty) {
        return std::collections::BTreeSet::new();
    }
    let ring = rings(&calls, &called_by);
    let mut called = std::collections::BTreeSet::new();
    for (node, callers) in called_by.iter().enumerate() {
        if callers.iter().any(|caller| ring[*caller] != ring[node]) {
            called.insert(ring[node]);
        }
    }
    names
        .into_iter()
        .enumerate()
        .filter(|(node, _)| called.contains(&ring[*node]))
        .map(|(_, name)| name)
        .collect()
}

/// The ring each subcircuit is in, a number shared by those that reach one
/// another through their calls (Kosaraju's two passes).
fn rings(calls: &[Vec<usize>], called_by: &[Vec<usize>]) -> Vec<usize> {
    let count = calls.len();
    let mut finished = Vec::with_capacity(count);
    let mut seen = vec![false; count];
    for start in 0..count {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        let mut stack = vec![(start, 0usize)];
        while let Some(top) = stack.last_mut() {
            let (node, next) = *top;
            if let Some(&to) = calls[node].get(next) {
                top.1 += 1;
                if !seen[to] {
                    seen[to] = true;
                    stack.push((to, 0));
                }
            } else {
                finished.push(node);
                stack.pop();
            }
        }
    }
    let mut ring = vec![usize::MAX; count];
    for (number, &start) in finished.iter().rev().enumerate() {
        if ring[start] != usize::MAX {
            continue;
        }
        ring[start] = number;
        let mut stack = vec![start];
        while let Some(node) = stack.pop() {
            for &from in &called_by[node] {
                if ring[from] == usize::MAX {
                    ring[from] = number;
                    stack.push(from);
                }
            }
        }
    }
    ring
}

fn class_of_type(spice_type: &str) -> DeviceClass {
    match spice_type.to_ascii_uppercase().as_str() {
        "D" => DeviceClass::Diode,
        "NPN" | "PNP" | "LPNP" => DeviceClass::Bipolar,
        "NMOS" | "PMOS" | "NVDMOS" | "PVDMOS" | "VDMOS" => DeviceClass::Mosfet,
        "NJF" | "PJF" | "NMF" | "PMF" => DeviceClass::Jfet,
        _ => DeviceClass::Other,
    }
}

fn card_class(card: &DeviceModel) -> DeviceClass {
    match card.model_type {
        ModelType::Other if part_run_on(card).is_some() => DeviceClass::Subcircuit,
        ModelType::Diode | ModelType::Varactor | ModelType::Esd => DeviceClass::Diode,
        ModelType::Npn | ModelType::Pnp => DeviceClass::Bipolar,
        ModelType::Nmos | ModelType::Pmos | ModelType::NVdmos | ModelType::PVdmos => {
            DeviceClass::Mosfet
        }
        ModelType::Other if card.level == ModelLevel::Vdmos => DeviceClass::Mosfet,
        ModelType::Njfet | ModelType::Pjfet | ModelType::Nmesfet | ModelType::Pmesfet => {
            DeviceClass::Jfet
        }
        _ => DeviceClass::Other,
    }
}

/// The functional part `card` is one of; None for a card of a device.
fn part_run_on(card: &DeviceModel) -> Option<&'static FunctionalPartDescriptor> {
    let written = card.spice_type.as_deref()?;
    (crate::state::functional_parts().iter())
        .find(|part| part.subcircuit.eq_ignore_ascii_case(written))
}

/// What a card is, in a reader's words: the functional part it is one of, or
/// the engine's own name for its type and level, with a power MOSFET's channel
/// as its flag states it.
fn card_kind(card: &DeviceModel) -> String {
    if let Some(part) = part_run_on(card) {
        return part.display_name.to_owned();
    }
    let spice_type = card
        .spice_type
        .clone()
        .unwrap_or_else(|| format!("{:?}", card.model_type));
    let upper = spice_type.to_ascii_uppercase();
    if upper.contains("VDMOS") {
        let p = upper.starts_with('P')
            || upper.ends_with('P')
            || card.parameters.iter().any(|(name, value)| {
                *value != 0.0
                    && ["pchan", "pchannel", "pmos"].contains(&name.to_ascii_lowercase().as_str())
            })
            || card.string_parameters.keys().any(|name| {
                ["pchan", "pchannel", "pmos"].contains(&name.to_ascii_lowercase().as_str())
            });
        return if p {
            "P-channel power MOSFET".to_owned()
        } else {
            "N-channel power MOSFET".to_owned()
        };
    }
    rspice_core::library::card_defaults(&spice_type, card.spice_level)
        .map(|defaults| defaults.label.to_owned())
        .unwrap_or_else(|| match card.spice_level {
            Some(level) => format!("{spice_type} card, level {level}"),
            None => format!("{spice_type} card"),
        })
}

fn generic_kind(spice_type: &str, level: Option<u32>) -> String {
    // The reference names one power MOSFET for both channels; the two
    // built-in parts are told apart as a vendor's cards are.
    match spice_type.to_ascii_uppercase().as_str() {
        "NVDMOS" | "VDMOSN" => return "N-channel power MOSFET".to_owned(),
        "PVDMOS" | "VDMOSP" => return "P-channel power MOSFET".to_owned(),
        _ => {}
    }
    rspice_core::library::card_defaults(spice_type, level).map_or_else(
        || spice_type.to_owned(),
        |defaults| defaults.label.to_owned(),
    )
}

/// The ratings a card states, by the column they head.
fn ratings(card: &DeviceModel) -> Vec<Rating> {
    let value = |names: &[&str]| {
        names.iter().find_map(|wanted| {
            (card.parameters.iter())
                .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
                .map(|(_, value)| *value)
        })
    };
    let mut ratings = Vec::new();
    let mut put = |head: &'static str, names: &[&str], unit: Unit| {
        if let Some(value) = value(names) {
            ratings.push(Rating { head, value, unit });
        }
    };
    match card_class(card) {
        DeviceClass::Diode => {
            // The rating, where the card states one, and else its breakdown
            // voltage.
            put("Vr", &["vpk", "bv"], Unit::Volt);
        }
        DeviceClass::Bipolar => {
            put("Vceo", &["vceo"], Unit::Volt);
            put("Ic", &["icrating"], Unit::Ampere);
        }
        DeviceClass::Mosfet => {
            put("Vds", &["vds"], Unit::Volt);
            put("Rds(on)", &["ron"], Unit::Ohm);
            put("Qg", &["qg"], Unit::Coulomb);
        }
        _ => {}
    }
    ratings
}

/// The device a size bin's card is one bin of: `nmos_3p3` for `nmos_3p3.4`.
fn bin_base(name: &str) -> Option<&str> {
    let (base, bin) = name.rsplit_once('.')?;
    (!base.is_empty() && !bin.is_empty() && bin.chars().all(|c| c.is_ascii_digit())).then_some(base)
}

/// One `.lib` section of a model file.
#[derive(Debug, Clone)]
pub struct Section {
    pub name: String,
    /// The cards and subcircuits written in it.
    pub parts: usize,
    /// The other sections it reads, by name.
    pub reads: Vec<String>,
    /// The section the project's runs read.
    pub read: bool,
}

/// What one `.lib` section of a file holds, or, with no section, what sits
/// outside every section, which a run always reads.
#[derive(Debug, Clone, Default)]
struct Held {
    pub section: Option<String>,
    /// The names of the cards and subcircuits written in it.
    pub names: Vec<String>,
    /// The sections it reads in turn.
    pub reads: Vec<String>,
}

/// `text`'s parts, section by section, the parts outside every section first.
fn held_by_section(text: &str) -> Vec<Held> {
    let mut held = vec![Held::default()];
    let mut open = 0;
    for line in text.lines() {
        let words = line.split_whitespace().collect::<Vec<_>>();
        let Some(first) = words.first().map(|word| word.to_ascii_lowercase()) else {
            continue;
        };
        match (first.as_str(), words.len()) {
            (".model" | ".subckt", 2..) => held[open].names.push(words[1].to_owned()),
            (".lib", 2) => {
                held.push(Held {
                    section: Some(words[1].to_owned()),
                    ..Held::default()
                });
                open = held.len() - 1;
            }
            (".lib", 3) if open > 0 => held[open].reads.push(words[2].to_owned()),
            (".endl", _) => open = 0,
            _ => {}
        }
    }
    held
}

/// `section` and every section it reads in turn, by name.
fn reach(held: &[Held], section: Option<&str>) -> Vec<String> {
    let mut reached: Vec<String> = Vec::new();
    let mut queue = section.map(str::to_owned).into_iter().collect::<Vec<_>>();
    while let Some(next) = queue.pop() {
        if reached
            .iter()
            .any(|known| known.eq_ignore_ascii_case(&next))
        {
            continue;
        }
        for found in held.iter().filter(|held| {
            held.section
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(&next))
        }) {
            queue.extend(found.reads.iter().cloned());
        }
        reached.push(next);
    }
    reached
}

/// The sections a run reads from `library` when it reads `read` of it: each
/// of those and every section they read in turn, by name, from the file's
/// own text.
pub fn sections_run(library: &ModelLibrary, read: &[String]) -> Vec<String> {
    let held = library
        .source_contents
        .iter()
        .flat_map(|content| held_by_section(content.text()))
        .collect::<Vec<_>>();
    let mut run: Vec<String> = Vec::new();
    for section in read {
        for reached in reach(&held, Some(section)) {
            if !run.iter().any(|known| known.eq_ignore_ascii_case(&reached)) {
                run.push(reached);
            }
        }
    }
    run
}

/// `names` with each device's size bins counted once, by the device.
fn distinct_parts(names: &[String]) -> Vec<String> {
    let mut parts = names
        .iter()
        .map(|name| bin_base(name).unwrap_or(name).to_owned())
        .collect::<Vec<_>>();
    parts.sort_by_key(|name| name.to_ascii_uppercase());
    parts.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    parts
}

/// The `.lib` sections `text` defines: the one runs read first, then those
/// that read others (a foundry's corners), then the rest, each by name.
fn sections_of(text: &str, read: &[String]) -> Vec<Section> {
    let mut sections = held_by_section(text)
        .into_iter()
        .filter_map(|held| {
            let name = held.section?;
            Some(Section {
                read: read.iter().any(|read| read.eq_ignore_ascii_case(&name)),
                parts: distinct_parts(&held.names).len(),
                reads: held.reads,
                name,
            })
        })
        .collect::<Vec<_>>();
    sections.sort_by_key(|section| {
        (
            !section.read,
            section.reads.is_empty(),
            section.name.to_ascii_lowercase(),
        )
    });
    sections
}

/// What a file says of itself: the first line of the comment it opens with
/// that has words, so not the rule drawn over a title.
fn header_of(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .take_while(|line| line.is_empty() || line.starts_with('*'))
        .map(|line| line.trim_start_matches('*').trim())
        .find(|line| line.contains(char::is_alphanumeric))
        .unwrap_or_default()
        .to_owned()
}

/// The text of one part in its file: its first line, counted from zero, and
/// every line of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartText {
    pub first_line: usize,
    pub text: String,
    /// The comment lines straight above it, as the file has them.
    pub comments: String,
    /// What they say the part is, in one line.
    pub said: String,
}

/// The `.model` card or `.subckt … .ends` block named `name` in `source`.
pub fn part_text(source: &str, name: &str, subcircuit: bool) -> Option<PartText> {
    let lines = source.lines().collect::<Vec<_>>();
    part_text_at(&lines, name, subcircuit, None)
}

fn part_text_at(
    lines: &[&str],
    name: &str,
    subcircuit: bool,
    source_line: Option<usize>,
) -> Option<PartText> {
    let opener = if subcircuit { ".subckt" } else { ".model" };
    let starts_with_word = |line: &str, word: &str| {
        line.split_whitespace()
            .next()
            .is_some_and(|first| first.eq_ignore_ascii_case(word))
    };
    let opens = |line: &str| {
        starts_with_word(line, opener)
            && line
                .split_whitespace()
                .nth(1)
                .is_some_and(|word| word.eq_ignore_ascii_case(name))
    };
    let first = if let Some(line) = source_line {
        let index = line.checked_sub(1)?;
        opens(lines.get(index)?).then_some(index)?
    } else {
        // What a subcircuit defines inside itself is no part of the file.
        let mut found = None;
        let mut at = 0;
        while at < lines.len() {
            if opens(lines[at]) && found.replace(at).is_some() {
                return None;
            }
            at = if starts_with_word(lines[at], ".subckt") {
                definition_lines(lines, at).lines.end
            } else {
                at + 1
            };
        }
        found?
    };
    let range = definition_lines(lines, first).lines;
    // The comment paragraph above it, as the reader takes a description.
    let above = lines[..first]
        .iter()
        .rev()
        .take_while(|line| line.trim_start().starts_with('*'))
        .count();
    Some(PartText {
        first_line: first,
        text: lines[range].join("\n"),
        comments: lines[first - above..first].join("\n"),
        said: described::own_line(&lines[first - above..first], name),
    })
}

/// A number written out as an engineer writes it on a card: plain figures
/// from a tenth up to ten thousand, else the SPICE scale letter (`10f`,
/// `2.2meg`), with up to six significant figures and no trailing zeros.
pub fn card_number(value: f64) -> String {
    if value == 0.0 || !value.is_finite() {
        return if value.is_finite() {
            "0".to_owned()
        } else {
            value.to_string()
        };
    }
    let magnitude = value.abs();
    if (0.1..10_000.0).contains(&magnitude) {
        return figures(value);
    }
    const SCALES: [(i32, &str); 9] = [
        (12, "t"),
        (9, "g"),
        (6, "meg"),
        (3, "k"),
        (-3, "m"),
        (-6, "u"),
        (-9, "n"),
        (-12, "p"),
        (-15, "f"),
    ];
    let mut exponent = (magnitude.log10().floor() as i32).div_euclid(3) * 3;
    // A mantissa that rounds up to a thousand is the next scale's one.
    if (magnitude / 10f64.powi(exponent) * 1e5).round() / 1e5 >= 1000.0 {
        exponent += 3;
    }
    match SCALES.iter().find(|(scale, _)| *scale == exponent) {
        Some((scale, letter)) => format!("{}{letter}", figures(value / 10f64.powi(*scale))),
        None => format!("{value:e}"),
    }
}

/// `value` to six significant figures, trailing zeros dropped.
fn figures(value: f64) -> String {
    let whole = value.abs().log10().floor() as i32;
    let decimals = (5 - whole).clamp(0, 12) as usize;
    let text = format!("{value:.decimals$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

/// Whether a subcircuit's pins are an op-amp's: each of the two inputs,
/// the two supplies and the output named once, by its pin name or the
/// vendor's pin-order comment.
pub fn is_op_amp(ports: &[String], description: Option<&str>) -> bool {
    use rspice_design_model::port::PinRole;
    let roles = rspice_design::pin_roles::infer_pin_roles(ports, description);
    [
        PinRole::NonInvertingInput,
        PinRole::InvertingInput,
        PinRole::PositiveSupply,
        PinRole::NegativeSupply,
        PinRole::Output,
    ]
    .into_iter()
    .all(|wanted| roles.iter().filter(|role| **role == wanted).count() == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn used_by(catalog: &Catalog, library: &str, name: &str) -> Vec<String> {
        catalog
            .parts
            .iter()
            .find(|part| part.library.as_deref() == Some(library) && part.name == name)
            .map(|part| part.used_by.iter().map(PartUser::spoken).collect())
            .unwrap_or_else(|| panic!("{library} holds {name}"))
    }

    /// Model files called the same are listed with what tells them apart: a
    /// linked one with its folder, a copy by the name the project gives it.
    #[test]
    fn model_files_called_the_same_are_listed_apart() {
        let mut model = Model::session_start();
        let manager = &mut model.model_library_manager;
        manager.clear();
        for (name, path) in [
            ("one", "/vendor-a/models.lib"),
            ("two", "/vendor-b/Models.lib"),
        ] {
            let mut linked = ModelLibrary::new(name);
            linked.root_path = Some(PathBuf::from(path));
            linked.source_authority = ModelSourceAuthority::External;
            manager.add_library(linked);
        }
        for _ in 0..2 {
            let text = b".model d1 D(IS=1n)\n".to_vec();
            manager
                .load_library_bytes("models.lib", text, None)
                .expect("the file reads");
        }
        let catalog = model.parts_index();
        let files = catalog
            .sources
            .iter()
            .filter(|source| source.path.is_some());
        let names = files.map(|source| source.name.as_str());
        assert_eq!(
            names.collect::<Vec<_>>(),
            [
                "models.lib (vendor-a)",
                "Models.lib (vendor-b)",
                "models.lib",
                "models.lib-2",
            ]
        );
        let copy = catalog.part_named("models", "d1").expect("the first copy");
        assert_eq!(copy.also_in, ["models.lib-2"], "the other is named apart");
    }

    /// A file is described by its title, not by the rule over it, and each of
    /// its sections holds the cards written in it, a resistor's too, though
    /// the parts list shows one of a name.
    #[test]
    fn a_files_page_says_its_title_and_what_each_section_holds() {
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        let text = "* ==========\n* Process kit 1.2\n* ==========\n\
                    .lib res_typ\n.model rpoly R(RSH=100)\n.endl\n\
                    .lib res_max\n.model rpoly R(RSH=120)\n.model nch NMOS(LEVEL=1)\n.endl\n";
        model
            .model_library_manager
            .load_library_bytes("kit.lib", text.as_bytes().to_vec(), None)
            .expect("the file reads");
        let catalog = model.parts_index();
        let file = catalog.source(&SourceKey::File("kit".to_owned()));
        let file = file.expect("the file is listed");
        assert_eq!(file.about, "Process kit 1.2");
        let held = file.sections.iter();
        assert_eq!(
            held.map(|section| (section.name.as_str(), section.parts))
                .collect::<Vec<_>>(),
            [("res_typ", 1), ("res_max", 2)]
        );
    }

    /// A transistor's size bins are read by their numbers from the section
    /// the part is of, each with its place in the file.
    #[test]
    fn a_transistors_size_bins_are_read_by_their_numbers() {
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        let text = ".lib tt\n.model nch.10 NMOS(VTO=0.1)\n.model nch.2 NMOS(\n+ VTO=0.2)\n\
                    .model nch_25.1 NMOS(VTO=0.3)\n.endl tt\n\
                    .lib ff\n.model nch.2 NMOS(VTO=0.4)\n.endl ff\n";
        model
            .model_library_manager
            .load_library_bytes("kit.lib", text.as_bytes().to_vec(), None)
            .expect("the kit reads");
        let catalog = model.parts_index();
        let part = catalog.part_named("kit", "nch").expect("the family");
        let library = model
            .model_library_manager
            .get_library("kit")
            .expect("the kit");
        let bins = size_bins(library, part)
            .into_iter()
            .map(|bin| {
                let site = bin.site.expect("the project keeps the file");
                (bin.card, bin.text, site.section, site.first_line)
            })
            .collect::<Vec<_>>();
        let tt = Some("tt".to_owned());
        assert_eq!(
            bins,
            [
                (
                    "nch.2".to_owned(),
                    ".model nch.2 NMOS(\n+ VTO=0.2)".to_owned(),
                    tt.clone(),
                    2
                ),
                (
                    "nch.10".to_owned(),
                    ".model nch.10 NMOS(VTO=0.1)".to_owned(),
                    tt,
                    1
                ),
            ]
        );
    }

    /// A part's users go on the copy of its model a run reads: the copy in
    /// the file a part names, when the test reads it, for every part that
    /// uses the name; else the first copy the test reads.
    #[test]
    fn a_parts_users_go_on_the_copy_a_run_reads() {
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        for (file, text) in [
            ("early.lib", ".model fast D(Is=1n)\n"),
            (
                "late.lib",
                ".model fast D(Is=2n)\n.lib dio\n.model slow D(Is=3n)\n.endl dio\n\
                 .lib tt\n.model spare D(Is=5n)\n.endl tt\n",
            ),
            ("last.lib", ".model slow D(Is=4n)\n"),
        ] {
            model
                .model_library_manager
                .load_library_bytes(file, text.as_bytes().to_vec(), None)
                .expect("the fixture source parses");
        }
        model
            .sim_setup
            .model_file_choices
            .push(crate::state::model_library::ModelFileChoice {
                file: "late".to_owned(),
                enabled: true,
                sections: vec!["tt".to_owned()],
            });
        let diode = |id: u64, name: &str, card: &str, params: &str| {
            let mut diode = crate::state::Component::new(
                id,
                ComponentType::Diode,
                crate::state::Point::new(40 * id as i32, 0),
            )
            .with_name_value(name, card);
            diode.params = params.to_owned();
            diode
        };
        model.schematic.document_mut_for_test().components = vec![
            diode(1, "D1", "fast", "model_library=late"),
            diode(2, "D2", "fast", ""),
            diode(3, "D3", "slow", "model_library=late"),
        ];

        let catalog = build(&model);

        assert_eq!(used_by(&catalog, "late", "fast"), ["D1", "D2"]);
        assert!(used_by(&catalog, "early", "fast").is_empty());
        assert!(
            used_by(&catalog, "late", "slow").is_empty(),
            "the test does not read section dio"
        );
        assert_eq!(used_by(&catalog, "last", "slow"), ["D3"]);
    }

    /// A project whose drawing in the editor has a diode `D1`, and whose
    /// cells `bias` and `core`, the second in two libraries, have others,
    /// all of them the model `fast` of a model file.
    fn several_drawings() -> Model {
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        model
            .model_library_manager
            .load_library_bytes("diodes.lib", b".model fast D(Is=1n)\n".to_vec(), None)
            .expect("the model file parses");
        model.schematic.document_mut_for_test().components = vec![diode(1, "D1")];
        // The buffer of the drawing in the editor is as old as its opening.
        let in_editor = model.workspace.content.active_view.key();
        for (key, names) in [
            (in_editor.as_str(), &["D9"][..]),
            ("user/core/schematic", &["D12", "D3"]),
            ("user/bias/schematic", &["D1", "D2"]),
            ("ip/core/schematic", &["D4"]),
        ] {
            let mut drawing = rspice_design::schematic::owned::Schematic::default();
            drawing.document_mut_for_test().components = names
                .iter()
                .zip(1..)
                .map(|(name, id)| diode(id, name))
                .collect();
            model
                .workspace
                .content
                .schematic_buffers
                .insert(key.to_owned(), drawing);
        }
        model
    }

    fn diode(id: u64, name: &str) -> crate::state::Component {
        crate::state::Component::new(
            id,
            ComponentType::Diode,
            crate::state::Point::new(40 * id as i32, 0),
        )
        .with_name_value(name, "fast")
    }

    /// A part's users are found in every drawing, each once: those of the
    /// drawing in the editor by their names alone, then the others with the
    /// cell they are drawn in, told apart where two cells share a name.
    #[test]
    fn a_parts_users_are_found_in_every_drawing() {
        let model = several_drawings();
        assert_eq!(
            used_by(&model.parts_index(), "diodes", "fast"),
            [
                "D1",
                "D4 in ip/core/schematic",
                "D1 in bias",
                "D2 in bias",
                "D3 in user/core/schematic",
                "D12 in user/core/schematic",
            ]
        );
    }

    /// The drawings are walked only once one of them moves, whichever it
    /// is, and the index is built again only when what it reads of them
    /// changed: a component given another model, not one moved.
    #[test]
    fn the_index_is_built_again_only_when_what_it_reads_changes() {
        use crate::workbench::app_state::cell_usage::DRAWING_WALKS;
        let mut model = several_drawings();
        let first = model.parts_index();
        DRAWING_WALKS.with(|walks| walks.set(0));
        assert!(Arc::ptr_eq(&first, &model.parts_index()));
        assert_eq!(DRAWING_WALKS.with(std::cell::Cell::get), 0);

        let edit = |model: &mut Model, edit: fn(&mut crate::state::Component)| {
            let drawing = model
                .workspace
                .content
                .schematic_buffers
                .get_mut("user/bias/schematic")
                .expect("the fixture draws bias");
            edit(&mut drawing.document_mut_for_test().components[1]);
        };
        edit(&mut model, |component| component.pos.x += 10);
        assert!(Arc::ptr_eq(&first, &model.parts_index()));

        edit(&mut model, |component| component.value = "slow".to_owned());
        let second = model.parts_index();
        assert!(!used_by(&second, "diodes", "fast").contains(&"D2 in bias".to_owned()));
        assert_eq!(second.undefined.len(), 1);
        assert_eq!(second.undefined[0].used_by[0].spoken(), "D2 in bias");
    }

    /// A kit's transistors, each a subcircuit around its card, with two
    /// subcircuits that are not MOS transistors.
    const KIT: &str = "\
.subckt nfet_01v8 d g s b w=1u l=0.15u
m0 d g s b nfet_core w={w} l={l}
.model nfet_core nmos level=1
.ends
.subckt pfet_01v8 D G S B w=1u l=0.15u
m0 D G S B pfet_core w={w} l={l}
.model pfet_core pmos level=1
.ends
.subckt quad s b d g
m0 d g s b nmos
.ends
.subckt bipolar c b e s
q0 c b e npn
.ends
.subckt buffer in out vdd vss
e1 out vss in vss 1
.ends
";

    fn kit_project() -> Model {
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        model
            .model_library_manager
            .load_library_bytes("kit.lib", KIT.as_bytes().to_vec(), None)
            .expect("the kit parses");
        model
    }

    /// An NMOS or a PMOS can be given a kit's transistor of its channel, or
    /// one whose name states none, whatever order its pins are in; no other
    /// part can, and no other subcircuit fits one.
    #[test]
    fn a_built_in_mosfet_can_take_a_kits_transistor_of_its_channel() {
        let model = kit_project();
        let catalog = build(&model);
        let taken = |kind| {
            let mut names = catalog
                .parts
                .iter()
                .filter(|part| part.form == PartForm::Subcircuit)
                .filter(|part| part.fits(kind, &model.model_library_manager))
                .map(|part| part.name.as_str())
                .collect::<Vec<_>>();
            names.sort_unstable();
            names
        };
        assert_eq!(taken(ComponentType::Nmos), ["nfet_01v8", "quad"]);
        assert_eq!(taken(ComponentType::Pmos), ["pfet_01v8", "quad"]);
        assert!(taken(ComponentType::NVdmos).is_empty());
        assert!(taken(ComponentType::NpnBjt).is_empty());
    }

    /// A part shows its file's text in the characters the run reads, in every
    /// encoding a run can read.
    #[test]
    fn a_part_shows_its_text_as_the_run_reads_it() {
        let text = ".model fast D(Is=1n) ; 5\u{b5}s\n";
        let wide = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let latin = text.chars().map(|letter| letter as u8).collect();
        for (encoding, bytes) in [("UTF-16", wide), ("Latin-1", latin)] {
            let mut model = Model::session_start();
            model
                .model_library_manager
                .load_library_bytes("diodes.lib", bytes, None)
                .unwrap_or_else(|error| panic!("{encoding}: {error}"));
            let catalog = build(&model);
            let part = catalog.part_named("diodes", "fast").expect("the part");
            assert_eq!(part.text.as_deref(), Some(text.trim_end()), "{encoding}");
            assert_eq!(part.line, Some(0), "{encoding}");
        }
    }

    /// A model file's subcircuit is used by the built-in transistors that
    /// name it and by the parts placed as instances of it, whose names are
    /// defined, so neither is listed as a name nothing defines.
    #[test]
    fn a_subcircuits_users_are_the_parts_that_are_instances_of_it() {
        let mut model = kit_project();
        let transistor =
            crate::state::Component::new(1, ComponentType::Nmos, crate::state::Point::new(40, 0))
                .with_name_value("M1", "NFET_01V8");
        let buffer = {
            let catalog = build(&model);
            let part = catalog
                .parts
                .iter()
                .find(|part| part.name == "buffer")
                .expect("the kit lists its buffer");
            let Some(Ok(PartPlacement::CellInstance(binding))) =
                part.placement(&model.model_library_manager)
            else {
                panic!("a subcircuit is placed as an instance");
            };
            crate::state::Component::new(
                2,
                ComponentType::CellInstance,
                crate::state::Point::new(80, 0),
            )
            .with_library_cell(*binding)
            .with_name_value("X1", "buffer")
        };
        model.schematic.document_mut_for_test().components = vec![transistor, buffer];

        let catalog = build(&model);

        assert_eq!(used_by(&catalog, "kit", "nfet_01v8"), ["M1"]);
        assert_eq!(used_by(&catalog, "kit", "buffer"), ["X1"]);
        assert!(catalog.undefined.is_empty(), "{:?}", catalog.undefined);
        assert_eq!(catalog.sources[0].used, 2);

        model.model_library_manager.clear();
        let undefined = |model: &Model| {
            let mut names = Vec::new();
            for part in &model.parts_index().undefined {
                let users = part
                    .used_by
                    .iter()
                    .map(PartUser::spoken)
                    .collect::<Vec<_>>();
                names.push((part.name.clone(), users));
            }
            names
        };
        let transistor = ("NFET_01V8".to_owned(), vec!["M1".to_owned()]);
        assert_eq!(
            undefined(&model),
            [
                ("buffer".to_owned(), vec!["X1".to_owned()]),
                transistor.clone(),
            ],
            "with the file gone, a run finds neither"
        );

        // A directive on the sheet defines the transistor's model, so no
        // file is missing it. One inside a subcircuit defines it for that
        // alone, and the buffer names the file it was placed from.
        let mut define = |text: &str| {
            let note = crate::state::DesignNote::new(
                90,
                rspice_design_model::Point::default(),
                crate::state::DesignNoteKind::SpiceDirective,
                text,
            )
            .expect("a directive");
            model.schematic.document_mut_for_test().design_notes = vec![note];
            undefined(&model)
        };
        let buffer = ("buffer".to_owned(), vec!["X1".to_owned()]);
        assert_eq!(
            define(".subckt Buffer a b c d e\n.model nfet_01v8 nmos\n.ends"),
            [buffer.clone(), transistor.clone()]
        );
        assert_eq!(define(".model nfet_01v8 nmos\n+ level=1"), [buffer]);
        model.schematic.document_mut_for_test().design_notes.clear();

        let mut cells = crate::state::Library::new("kit");
        cells.add_cell(crate::state::Cell::new("buffer"));
        model.library_manager.add_library(cells);
        assert_eq!(
            undefined(&model),
            [transistor],
            "a cell of the part's name is added to the project, and the part is an instance of it"
        );
    }

    /// A subcircuit another of its file calls is the vendor's helper for
    /// the part that calls it: no list has it, and its file's text still
    /// does. A file whose subcircuits call one another in a ring has them
    /// all; one with no calls lists every subcircuit.
    #[test]
    fn a_subcircuit_another_of_its_file_calls_is_listed_nowhere() {
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        for (file, text) in [
            (
                "amp.lib",
                ".subckt AMP in+ in- vcc vee out\nx1 in+ n1 ESD\nx2 n1 out VNSE PARAMS: FLW=10\n\
                 .ends AMP\n.subckt ESD a b\nr1 a b 1k\n.ends ESD\n\
                 .subckt VNSE a b\nx1 a b ESD\n.ends VNSE\n",
            ),
            (
                "ring.lib",
                ".subckt ping a b\nx1 a b pong\n.ends ping\n.subckt pong a b\nx1 a b ping\n.ends pong\n",
            ),
            (
                "called_ring.lib",
                ".subckt top a b\nx1 a b tick\n.ends top\n.subckt tick a b\nx1 a b tock\n\
                 .ends tick\n.subckt tock a b\nx1 a b tick\n.ends tock\n",
            ),
            (
                "blocks.lib",
                ".subckt one a b\nr1 a b 1k\n.ends one\n.subckt two a b\nr1 a b 2k\n.ends two\n",
            ),
        ] {
            model
                .model_library_manager
                .load_library_bytes(file, text.as_bytes().to_vec(), None)
                .expect("the fixture source parses");
        }

        let catalog = build(&model);
        let listed = |scope: &SourceKey| {
            catalog
                .in_scope(scope)
                .map(|(_, part)| part.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(listed(&SourceKey::File("amp".to_owned())), ["AMP"]);
        assert_eq!(
            listed(&SourceKey::File("ring".to_owned())),
            ["ping", "pong"]
        );
        // A ring that `top` calls into is its helpers, both of them.
        assert_eq!(listed(&SourceKey::File("called_ring".to_owned())), ["top"]);
        assert_eq!(
            listed(&SourceKey::File("blocks".to_owned())),
            ["one", "two"]
        );
        let amp = catalog.source(&SourceKey::File("amp".to_owned()));
        assert_eq!(amp.map(|source| source.parts), Some(1));
        let helper = catalog
            .parts
            .iter()
            .find(|part| part.name == "ESD")
            .expect("the helper keeps its row");
        assert!(
            helper
                .text
                .as_deref()
                .is_some_and(|text| text.contains("r1 a b 1k"))
        );
        let found = catalog.find(&SourceKey::All, &PartQuery::new("ESD"), |_| true);
        assert!(
            found
                .iter()
                .all(|found| catalog.at(found.place).is_none_or(|part| !part.helper)),
            "a search does not find a helper"
        );
    }

    /// A vendor's power MOSFET written as a subcircuit is a MOSFET part of
    /// the channel its card states, inside the body or outside it and named
    /// in any case: its pins are the drain, the gate and the source its
    /// MOSFET's leads reach, and it is placed as the MOSFET.
    #[test]
    fn a_power_mosfet_subcircuit_is_a_mosfet_part() {
        use crate::state::part_placement::PinRole;
        use rspice_design::symbol_generation::{Channel, GeneratedBody};
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        let text = ".subckt NFET 2 1 3\nLdrain 2 5 1n\nRdrain 5 16 4m\nRgate 1 6 1\n\
                    Rsource 7 3 1m\nM1 16 6 7 7 inner W=1 L=1u\n.model inner NMOS(VTO=2)\n\
                    .ends NFET\n.subckt PFET D G S\nM1 D G S SI_VD\n\
                    .model SI_VD VDMOS(pchan Vto=-1)\n.ends PFET\n\
                    .model SI2301_VD VDMOS(pchan Vto=-1)\n\
                    .subckt OUTER D G S\nM1 D G S si2301_vd\n.ends OUTER\n";
        model
            .model_library_manager
            .load_library_bytes("fets.lib", text.as_bytes().to_vec(), None)
            .expect("the fixture source parses");

        let catalog = build(&model);
        for (name, kind, channel) in [
            ("NFET", "N-channel power MOSFET", Channel::N),
            ("PFET", "P-channel power MOSFET", Channel::P),
            ("OUTER", "P-channel power MOSFET", Channel::P),
        ] {
            let part = catalog
                .parts
                .iter()
                .find(|part| part.name == name)
                .expect("the file lists its MOSFETs");
            assert_eq!(
                (part.class, part.kind.as_str()),
                (DeviceClass::Mosfet, kind)
            );
            let Some(Ok(PartPlacement::CellInstance(binding))) =
                part.placement(&model.model_library_manager)
            else {
                panic!("a subcircuit is placed as an instance");
            };
            assert_eq!(
                binding.terminal_roles,
                [PinRole::Drain, PinRole::Gate, PinRole::Source]
            );
            let ports = binding.interface().expect("the interface is bound");
            let symbol = binding.generated_block(&ports);
            assert_eq!(symbol.body, GeneratedBody::Mosfet(channel), "{name}");
        }
    }

    /// A kit's transistor, a subcircuit around one MOSFET whose bulk has a
    /// pin of its own, is an ordinary MOSFET part of its card's channel: it
    /// is placed as the four-terminal MOSFET, its bulk on the bulk pin.
    #[test]
    fn a_kits_transistor_is_a_four_terminal_mosfet_part() {
        use crate::state::part_placement::PinRole;
        use rspice_design::symbol_generation::{Channel, GeneratedBody};
        let model = kit_project();
        let catalog = build(&model);
        for (name, kind, channel, roles) in [
            (
                "nfet_01v8",
                "N-channel MOSFET",
                Channel::N,
                [
                    PinRole::Drain,
                    PinRole::Gate,
                    PinRole::Source,
                    PinRole::Bulk,
                ],
            ),
            (
                "pfet_01v8",
                "P-channel MOSFET",
                Channel::P,
                [
                    PinRole::Drain,
                    PinRole::Gate,
                    PinRole::Source,
                    PinRole::Bulk,
                ],
            ),
            (
                "quad",
                "N-channel MOSFET",
                Channel::N,
                [
                    PinRole::Source,
                    PinRole::Bulk,
                    PinRole::Drain,
                    PinRole::Gate,
                ],
            ),
        ] {
            let part = catalog
                .parts
                .iter()
                .find(|part| part.name == name)
                .expect("the kit lists its transistors");
            assert_eq!(
                (part.class, part.kind.as_str()),
                (DeviceClass::Mosfet, kind),
                "{name}"
            );
            let Some(Ok(PartPlacement::CellInstance(binding))) =
                part.placement(&model.model_library_manager)
            else {
                panic!("a subcircuit is placed as an instance");
            };
            assert_eq!(binding.terminal_roles, roles, "{name}");
            let ports = binding.interface().expect("the interface is bound");
            let symbol = binding.generated_block(&ports);
            assert_eq!(symbol.body, GeneratedBody::Mosfet(channel), "{name}");
        }
    }

    #[test]
    fn of_the_functional_parts_only_the_op_amp_is_measured_as_one() {
        let op_amps = rspice_core::netlist::functional_library()
            .iter()
            .filter(|part| functional_op_amp(part))
            .map(|part| part.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(op_amps, ["RSPICE_FN_OPAMP"]);
    }

    /// A named device's row has the parts that name it, says when the project
    /// keeps older text of it than this build ships, and stops saying it once
    /// the project takes the newer one, which is a step Undo can take back.
    #[test]
    fn a_named_devices_row_says_who_uses_it_and_whether_its_text_is_older() {
        use rspice_model_library::shipped::{KeptDevice, ProjectDevices};
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        model.schematic.document_mut_for_test().components = ["2N7002", "2n7002", "BSS138"]
            .iter()
            .zip(1u64..)
            .map(|(card, id)| {
                crate::state::Component::new(
                    id,
                    ComponentType::Nmos,
                    crate::state::Point::new(40 * id as i32, 0),
                )
                .with_name_value(format!("M{id}"), *card)
            })
            .collect();
        let row = |model: &Model| {
            let index = model.parts_index();
            let row = (index.parts.iter())
                .find(|part| part.name == "2N7002" && part.is_library_device())
                .expect("the 2N7002 is listed");
            (row.clone(), index.older_models_line())
        };

        let (part, line) = row(&model);
        assert_eq!(part.kind, "N-channel MOSFET");
        let users = part
            .used_by
            .iter()
            .map(PartUser::spoken)
            .collect::<Vec<_>>();
        assert_eq!(users, ["M1", "M2"]);
        assert!(part.runs && part.older.is_empty());
        assert_eq!(line, None);
        assert_eq!(part.key_ratings(), ["Vds 60 V", "Rds(on) 1.2 \u{03a9}"]);
        assert!(matches!(
            part.placement(&model.model_library_manager),
            Some(Ok(PartPlacement::NativeDevice {
                component_type: ComponentType::NVdmos,
                ..
            }))
        ));

        let older = KeptDevice {
            name: "2N7002".to_owned(),
            text: "* An older text.\n.model 2N7002 VDMOS(VTO=1.75 KP=0.3)\n".to_owned(),
            version: "0.0.9".to_owned(),
        };
        let devices = ProjectDevices::keeping([older]).expect("the older text reads");
        model.model_library_manager.set_devices(devices);
        let (part, line) = row(&model);
        assert_eq!(part.older.len(), 2);
        assert!(part.text.is_some_and(|text| text.contains("VTO=1.75")));
        assert_eq!(
            line.as_deref(),
            Some(
                format!(
                    "The library model 2N7002 in this project is older than the one RSpice {} \
                     ships. The project keeps its own.",
                    rspice_core::library::LIBRARY_VERSION
                )
                .as_str()
            )
        );

        model
            .update_library_device("2n7002")
            .expect("the update applies");
        assert!(row(&model).0.older.is_empty());
        assert!(model.update_library_device("2N7002").is_err());
        assert!(model.can_undo_project_design());
    }

    /// A part's text reads as in its file, under the comment lines that say
    /// what its model leaves out. What a placement keeps is the card alone.
    #[test]
    fn a_parts_text_stands_under_its_comment_lines() {
        let index = build(&Model::session_start());
        let part = |name: &str| {
            let row = index.parts.iter().find(|part| part.name == name);
            row.unwrap_or_else(|| panic!("{name} is listed"))
        };
        let shipped = rspice_core::builtin_lib::parts::named_part("LM317").expect("it ships");
        let lm317 = part("LM317");
        assert!(lm317.comments.lines().count() > 1);
        assert_eq!(lm317.text_in_its_file(), shipped.text.trim_end());
        assert_eq!(lm317.text.as_deref(), Some(shipped.model()));
        let placed = lm317.placement(&ModelLibraryManager::new());
        let Some(Ok(PartPlacement::CellInstance(binding))) = placed else {
            panic!("the LM317 is placed as a part");
        };
        let kept = binding.device_card().expect("its card");
        assert_eq!(kept.text, shipped.model());
        assert!(kept.text.starts_with(".model LM317 "), "{}", kept.text);

        // The generic parts have the library's own, and a part whose file says
        // nothing has its text alone.
        let regulator = part("Linear Regulator").text_in_its_file();
        assert!(regulator.starts_with("* Linear regulator."), "{regulator}");
        assert!(regulator.contains("\n.subckt RSPICE_FN_LINREG "));
        assert!((index.parts.iter()).any(|part| part.text.is_some() && part.comments.is_empty()));
    }

    /// A project that defines a device's name runs its own, and the library's
    /// row steps back, until a part names the library for it.
    #[test]
    fn a_projects_own_card_runs_in_place_of_the_librarys_device() {
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        model
            .model_library_manager
            .load_library_bytes("own.lib", b".model 1N4148 D(Is=1n)\n".to_vec(), None)
            .expect("the fixture source parses");
        let diode = |params: &str| {
            let mut diode = crate::state::Component::new(
                1,
                ComponentType::Diode,
                crate::state::Point::new(0, 0),
            )
            .with_name_value("D1", "1N4148");
            diode.params = params.to_owned();
            diode
        };
        let library = |catalog: &Catalog| {
            let row = (catalog.parts.iter())
                .find(|part| part.is_library_device() && part.name == "1N4148");
            let row = row.expect("the 1N4148 is listed");
            (row.runs, row.also_in.clone(), row.used_by.len())
        };
        model.schematic.document_mut_for_test().components = vec![diode("")];
        let index = build(&model);
        assert_eq!(used_by(&index, "own", "1N4148"), ["D1"]);
        assert_eq!(library(&index), (false, vec!["own.lib".to_owned()], 0));

        model.schematic.document_mut_for_test().components =
            vec![diode("model_library=\"RSpice library\"")];
        let index = build(&model);
        assert!(used_by(&index, "own", "1N4148").is_empty());
        assert_eq!(library(&index), (true, vec!["own.lib".to_owned()], 1));

        // A test that does not read the file runs the library's device.
        model.schematic.document_mut_for_test().components = vec![diode("")];
        model.sim_setup.model_file_choices = vec![rspice_model_library::ModelFileChoice {
            enabled: false,
            ..rspice_model_library::ModelFileChoice::unchosen("own")
        }];
        let index = build(&model);
        assert!(used_by(&index, "own", "1N4148").is_empty());
        assert_eq!(library(&index), (true, vec!["own.lib".to_owned()], 1));
    }

    /// Where two files define a name, the copy the open test reads is the
    /// one the index says a run uses, with the parts that name no file, and
    /// a part that names a file is that copy's. Switching a file off moves
    /// both at once.
    #[test]
    fn the_copy_of_a_name_the_test_reads_is_the_one_that_runs() {
        let mut model = Model::session_start();
        model.model_library_manager.clear();
        for (file, card) in [
            ("first.lib", ".model fast D(Is=1n)\n"),
            ("second.lib", ".model fast D(Is=2n)\n"),
        ] {
            model
                .model_library_manager
                .load_library_bytes(file, card.as_bytes().to_vec(), None)
                .expect("the model file parses");
        }
        let mut named = diode(2, "D2");
        named.params = "model_library=second".to_owned();
        let runs = |model: &Model| {
            let index = model.parts_index();
            ["first", "second"].map(|file| {
                let part = index.part_named(file, "fast").expect("the part");
                (part.runs, used_by(&index, file, "fast").len())
            })
        };
        model.schematic.document_mut_for_test().components = vec![diode(1, "D1")];
        assert_eq!(runs(&model), [(true, 1), (false, 0)]);
        assert_eq!(
            model.parts_index().part_read("FAST").expect("read").library,
            Some("first".to_owned())
        );

        model.sim_setup.model_file_choices = vec![rspice_model_library::ModelFileChoice {
            enabled: false,
            ..rspice_model_library::ModelFileChoice::unchosen("first")
        }];
        assert_eq!(runs(&model), [(false, 0), (true, 1)]);
        assert_eq!(
            model.parts_index().part_read("FAST").expect("read").library,
            Some("second".to_owned())
        );

        model.sim_setup.model_file_choices = Default::default();
        model.schematic.document_mut_for_test().components = vec![diode(1, "D1"), named];
        assert_eq!(runs(&model), [(false, 0), (true, 2)]);
    }
}
