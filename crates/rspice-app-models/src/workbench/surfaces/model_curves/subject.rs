//! A part a loaded library holds, as the engine measures it: the device its
//! card declares, the op-amp its subcircuit's pins describe, or the power
//! MOSFET its subcircuit's body is, and the text a run of the open test reads
//! with it.

use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use rspice_model_library::ModelEditSite;

use rspice_simulation::model_curves::{
    CurveDevice, CurveLibrary, CurveModel, CurveModelForm, ModelSourceFile, ModelSourceInclude,
    Polarity, Terminal,
};

use super::size::is_sized;
use crate::state::model_library::{
    DeviceModel, LibraryPartKind, ModelLevel, ModelLibrary, ModelSubcircuitInterface, ModelType,
};
use crate::state::part_placement::{PinRole, infer_pin_roles};
use crate::workbench::app_state::Model;

/// Why a part has no curves: said where the curves would be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoBench {
    pub why: String,
    /// Its file no longer holds the part as it was opened. A page that gives
    /// a part no bench measures no room for curves keeps the room for this
    /// one, and says why there.
    pub lost: bool,
}

impl NoBench {
    fn new(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            lost: false,
        }
    }
}

/// What a run of the open test reads: each library it reads, in the order a
/// run looks a name up in, with the sections it reads of each at its
/// nominal point. A part's curves read the same, so they measure it with
/// the parameters, cards and subcircuits the rest of the project gives it.
#[derive(Clone, Default)]
pub struct RunReads<'a> {
    libraries: Vec<(&'a ModelLibrary, Vec<String>)>,
    /// The session, whose design says what size its transistors have.
    pub(super) model: Option<&'a Model>,
}

impl<'a> RunReads<'a> {
    /// What a run of `model`'s open test reads. A library whose text the
    /// project does not hold cannot be read by a bench, so it is left out.
    #[must_use]
    pub fn of(model: &'a Model) -> Self {
        let choices = &model.sim_setup.model_file_choices;
        let nominal = model.nominal_sections();
        Self {
            libraries: model
                .files_read()
                .into_iter()
                .filter(|library| {
                    library.has_execution_source() && !library.source_contents.is_empty()
                })
                .map(|library| {
                    let sections = rspice_model_library::sections_read(library, choices, &nominal);
                    (library, sections)
                })
                .collect(),
            model: Some(model),
        }
    }

    /// The sections a run reads of `library`. A library the test does not
    /// read is read as a test that names none of its sections reads it.
    fn run_of(&self, library: &ModelLibrary) -> Vec<String> {
        self.libraries
            .iter()
            .find(|(read, _)| read.name.eq_ignore_ascii_case(&library.name))
            .map_or_else(
                || {
                    rspice_model_library::sections_read(
                        library,
                        &[],
                        &rspice_vocabulary::product::ModelSections::chosen(),
                    )
                },
                |(_, sections)| sections.clone(),
            )
    }

    /// Everything the reads stand for, fed to `hasher`: which libraries,
    /// the text each holds and the sections read of each.
    pub(super) fn hash_into(&self, hasher: &mut impl Hasher) {
        for (library, sections) in &self.libraries {
            library.name.hash(hasher);
            library.source_closure.hash(hasher);
            library.source_contents.len().hash(hasher);
            library.source_authority.is_project_owned().hash(hasher);
            sections.hash(hasher);
        }
    }

    /// `model`, whose own library is `own`, reading every library a run
    /// reads, each in its place in the lookup order: `own` where the run
    /// reads it, else first.
    fn around(&self, own: CurveLibrary, mut model: CurveModel) -> CurveModel {
        let mut libraries = Vec::with_capacity(self.libraries.len() + 1);
        let mut own = Some(own);
        let mut at = None;
        for (library, sections) in &self.libraries {
            if own
                .as_ref()
                .is_some_and(|own| own.name.eq_ignore_ascii_case(&library.name))
            {
                at = Some(libraries.len());
                libraries.extend(own.take());
            } else if let Some(sources) = library_files(library) {
                libraries.push(CurveLibrary {
                    name: library.name.clone(),
                    sources,
                    includes: library_includes(library),
                    sections: sections.clone(),
                    project_owned: library.source_authority.is_project_owned(),
                });
            }
        }
        if let Some(own) = own {
            libraries.insert(0, own);
        }
        model.libraries = libraries;
        model.own = at.unwrap_or(0);
        model
    }
}

/// The model of `part_id` as the curve benches measure it: its library under
/// the sections a run of the open test reads of it, among every other
/// library that run reads.
pub fn curve_model_of_part(
    reads: &RunReads<'_>,
    library: &ModelLibrary,
    part_id: &str,
    kind: LibraryPartKind,
) -> Result<CurveModel, NoBench> {
    let run = reads.run_of(library);
    let (device, form, sections) = match kind {
        LibraryPartKind::Model => {
            let (card, sections) = card_of(library, part_id, &run).ok_or_else(|| {
                NoBench::new(format!("{} holds no card named {part_id}.", library.name))
            })?;
            (measured_card(card)?, CurveModelForm::Card, sections)
        }
        LibraryPartKind::Subcircuit => {
            let interface = library
                .subcircuit_named(part_id, &sections_run_of(library, &run))
                .ok_or_else(|| {
                    NoBench::new(format!(
                        "{} holds no subcircuit named {part_id}.",
                        library.name
                    ))
                })?;
            let (device, form) = measured_subcircuit(interface)?;
            let sections = match interface.section.as_deref() {
                Some(section) => sections_reading(library, &[section], &run),
                None => Vec::new(),
            };
            (device, form, sections)
        }
    };
    let own = CurveLibrary {
        name: library.name.clone(),
        sources: sources_of(library, part_id)?,
        includes: library_includes(library),
        sections,
        project_owned: library.source_authority.is_project_owned(),
    };
    Ok(reads.around(
        own,
        CurveModel {
            name: part_id.to_owned(),
            device,
            form,
            libraries: Vec::new(),
            own: 0,
            instance_parameters: String::new(),
        },
    ))
}

/// The card of `part_id`, where its curves are those of one size.
pub(super) fn sized_card<'a>(
    reads: &RunReads<'_>,
    library: &'a ModelLibrary,
    part_id: &str,
    kind: LibraryPartKind,
) -> Option<&'a DeviceModel> {
    (kind == LibraryPartKind::Model)
        .then(|| card_of(library, part_id, &reads.run_of(library)))?
        .map(|(card, _)| card)
        .filter(|card| is_sized(card))
}

/// The card `part_id` names, and the sections of its file a deck reads it
/// under, where `run` are those a run reads: none for a card outside every
/// section, which is read with the file read whole.
fn card_of<'a>(
    library: &'a ModelLibrary,
    part_id: &str,
    run: &[String],
) -> Option<(&'a DeviceModel, Vec<String>)> {
    if let Some(card) = library.top_level_models.get(part_id) {
        return Some((card, Vec::new()));
    }
    // The sections holding it, the one a test naming none of the file's
    // reads first.
    let first = library.typical_section();
    let mut holding = library
        .section_models
        .iter()
        .filter(|(_, cards)| cards.contains_key(part_id))
        .collect::<Vec<_>>();
    if holding.is_empty() {
        return library.models.get(part_id).map(|card| (card, Vec::new()));
    }
    holding
        .sort_by_key(|(section, _)| (Some(section.as_str()) != first.as_deref(), section.as_str()));
    let names = holding
        .iter()
        .map(|(section, _)| section.as_str())
        .collect::<Vec<_>>();
    let sections = sections_reading(library, &names, run);
    // The card as the sections read hold it.
    let read = sections_run_of(library, &sections);
    let (_, cards) = holding
        .iter()
        .find(|(section, _)| read.iter().any(|read| read.eq_ignore_ascii_case(section)))
        .unwrap_or(&holding[0]);
    Some((&cards[part_id], sections))
}

/// The sections of `library` a deck reads to read a definition the sections
/// `holding` hold: those a run reads, `run`, where they reach one of them,
/// as a foundry's corner reads its devices' sections in turn with the
/// parameters they share; else the first of `holding`.
fn sections_reading(library: &ModelLibrary, holding: &[&str], run: &[String]) -> Vec<String> {
    let held = |sections: &[String]| {
        sections.iter().any(|section| {
            holding
                .iter()
                .any(|held| held.eq_ignore_ascii_case(section))
        })
    };
    if !run.is_empty() && (held(run) || held(&sections_run_of(library, run))) {
        return run.to_vec();
    }
    holding
        .first()
        .map(|section| vec![(*section).to_owned()])
        .unwrap_or_default()
}

/// The sections a run reads of `library` when it reads `read`: those and
/// every section they read in turn.
fn sections_run_of(library: &ModelLibrary, read: &[String]) -> Vec<String> {
    super::super::workspace::catalog::sections_run(library, read)
}

/// The device `card` declares, or why no bench measures it.
fn measured_card(card: &DeviceModel) -> Result<CurveDevice, NoBench> {
    card_device(card).ok_or_else(|| {
        NoBench::new(format!(
            "RSpice has no bench that measures a {} card.",
            card.model_type.display_name()
        ))
    })
}

/// The device a subcircuit is, an op-amp by its pins or a MOSFET by its
/// body, and how a bench places it, or why no bench measures it.
fn measured_subcircuit(
    interface: &ModelSubcircuitInterface,
) -> Result<(CurveDevice, CurveModelForm), NoBench> {
    op_amp_pins(&interface.ports, interface.description.as_deref())
        .map(|pins| (CurveDevice::OpAmp, pins))
        .or_else(|| {
            let mosfet = interface.power_mosfet.as_ref()?;
            let polarity = if mosfet.p_channel {
                Polarity::P
            } else {
                Polarity::N
            };
            Some((CurveDevice::Mosfet(polarity), mosfet_pins(&mosfet.roles)))
        })
        .map(|(device, pins)| (device, CurveModelForm::Subcircuit { pins }))
        .ok_or_else(|| {
            NoBench::new(format!(
                "RSpice draws curves for op-amp and MOSFET subcircuits, and it does not read {} \
                 as either.",
                interface.name
            ))
        })
}

/// The device a card declares, as a bench instantiates it.
fn card_device(card: &DeviceModel) -> Option<CurveDevice> {
    let soi = card.level == ModelLevel::BsimSoi;
    Some(match card.model_type {
        ModelType::Diode | ModelType::Varactor | ModelType::Esd => CurveDevice::Diode,
        ModelType::Npn => CurveDevice::Bipolar(Polarity::N),
        ModelType::Pnp => CurveDevice::Bipolar(Polarity::P),
        ModelType::Njfet => CurveDevice::Jfet(Polarity::N),
        ModelType::Pjfet => CurveDevice::Jfet(Polarity::P),
        ModelType::Nmesfet => CurveDevice::Mesfet(Polarity::N),
        ModelType::Pmesfet => CurveDevice::Mesfet(Polarity::P),
        ModelType::Nmos if soi => CurveDevice::SoiMosfet(Polarity::N),
        ModelType::Pmos if soi => CurveDevice::SoiMosfet(Polarity::P),
        ModelType::Nmos | ModelType::NVdmos => CurveDevice::Mosfet(Polarity::N),
        ModelType::Pmos | ModelType::PVdmos => CurveDevice::Mosfet(Polarity::P),
        // A bare VDMOS card states its channel as a flag, n unless it says p,
        // as the engine reads it.
        ModelType::Other if card.level == ModelLevel::Vdmos => {
            let flagged = |names: &[&str]| {
                card.parameters.iter().any(|(name, value)| {
                    *value != 0.0 && names.iter().any(|flag| name.eq_ignore_ascii_case(flag))
                }) || card
                    .string_parameters
                    .keys()
                    .any(|name| names.iter().any(|flag| name.eq_ignore_ascii_case(flag)))
            };
            CurveDevice::Mosfet(if flagged(&["PCHAN", "PCHANNEL", "PMOS"]) {
                Polarity::P
            } else {
                Polarity::N
            })
        }
        ModelType::Resistor
        | ModelType::Capacitor
        | ModelType::Inductor
        | ModelType::Rf
        | ModelType::Other => return None,
    })
}

/// The bench role of each of an op-amp subcircuit's pins, read from their
/// names and the vendor's pin-order comment; `None` where the pins do not
/// name both inputs, both supplies and the output. A ground pin, or one no
/// name explains, is tied to ground.
pub(super) fn op_amp_pins(
    ports: &[String],
    description: Option<&str>,
) -> Option<Vec<Option<Terminal>>> {
    let pins = infer_pin_roles(ports, description)
        .into_iter()
        .map(|role| match role {
            PinRole::NonInvertingInput => Some(Terminal::NonInverting),
            PinRole::InvertingInput => Some(Terminal::Inverting),
            PinRole::PositiveSupply => Some(Terminal::PositiveSupply),
            PinRole::NegativeSupply => Some(Terminal::NegativeSupply),
            PinRole::Output => Some(Terminal::Output),
            PinRole::Input
            | PinRole::Ground
            | PinRole::Bidirectional
            | PinRole::Drain
            | PinRole::Gate
            | PinRole::Source
            | PinRole::Bulk => None,
        })
        .collect::<Vec<_>>();
    let named = |terminal: Terminal| pins.iter().filter(|pin| **pin == Some(terminal)).count() == 1;
    [
        Terminal::NonInverting,
        Terminal::Inverting,
        Terminal::PositiveSupply,
        Terminal::NegativeSupply,
        Terminal::Output,
    ]
    .into_iter()
    .all(named)
    .then_some(pins)
}

/// The terminal each pin of a MOSFET subcircuit is, by its role: the drain,
/// the gate, the source and the bulk, which the bench ties to the source,
/// and none for any other pin.
fn mosfet_pins(roles: &[PinRole]) -> Vec<Option<Terminal>> {
    roles
        .iter()
        .map(|role| match role {
            PinRole::Drain => Some(Terminal::Drain),
            PinRole::Gate => Some(Terminal::Gate),
            PinRole::Source => Some(Terminal::Source),
            PinRole::Bulk => Some(Terminal::Bulk),
            _ => None,
        })
        .collect()
}

/// The text a part is read from: its library's own files; or, for a part
/// built into RSpice with no file, its card.
fn sources_of(library: &ModelLibrary, part_id: &str) -> Result<Vec<ModelSourceFile>, NoBench> {
    if let Some(files) = library_files(library) {
        return Ok(files);
    }
    if let Some(family) = rspice_core::library::GenericDeviceFamily::named(part_id) {
        return Ok(vec![ModelSourceFile::new(
            "generic.lib",
            family.card_source(),
        )]);
    }
    Err(NoBench::new(format!(
        "The text of {} is not held here, so its parts cannot be measured.",
        library.name
    )))
}

/// A library's own files, root first, named from the folder that holds them
/// all so an include between them finds its file; none where the project
/// does not hold its text.
fn library_files(library: &ModelLibrary) -> Option<Vec<ModelSourceFile>> {
    if library.source_contents.is_empty() {
        return None;
    }
    let name = file_names(library);
    let mut files = library
        .source_contents
        .iter()
        .map(|file| ModelSourceFile {
            name: name(&file.path),
            source: file.bytes.clone(),
        })
        .collect::<Vec<_>>();
    if let Some(root) = library.root_path.as_deref().map(name)
        && let Some(at) = files.iter().position(|file| file.name == root)
    {
        files.swap(0, at);
    }
    Some(files)
}

/// Which of `library`'s files each of its includes reads, each file named
/// as [`library_files`] names it.
fn library_includes(library: &ModelLibrary) -> Vec<ModelSourceInclude> {
    let name = file_names(library);
    library
        .source_edges
        .iter()
        .map(|edge| ModelSourceInclude {
            file: name(&edge.owner),
            requested: edge.requested_path.clone(),
            reads: name(&edge.target),
        })
        .collect()
}

/// The name of each of `library`'s files from the folder that holds them
/// all, so an include between them finds its file.
fn file_names(library: &ModelLibrary) -> impl Fn(&Path) -> String {
    let folder = common_folder(
        library
            .source_contents
            .iter()
            .map(|file| file.path.as_path()),
    );
    move |path: &Path| {
        path.strip_prefix(&folder)
            .unwrap_or(path)
            .components()
            .filter_map(|part| match part {
                Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/")
    }
}

/// The deepest folder every path stands in.
fn common_folder<'a>(paths: impl Iterator<Item = &'a Path>) -> PathBuf {
    let mut common: Option<Vec<Component<'a>>> = None;
    for path in paths {
        let folder = path
            .parent()
            .unwrap_or(path)
            .components()
            .collect::<Vec<_>>();
        common = Some(match common {
            None => folder,
            Some(shared) => shared
                .into_iter()
                .zip(folder)
                .take_while(|(left, right)| left == right)
                .map(|(left, _)| left)
                .collect(),
        });
    }
    common.unwrap_or_default().into_iter().collect()
}

/// A part's text as it is edited, and where the text it was opened with
/// stands.
#[derive(Clone, Copy)]
pub struct EditedText<'a> {
    /// The library the part was opened from; none for a model of no file.
    pub library: Option<&'a ModelLibrary>,
    /// The name its library lists it by.
    pub part_id: &'a str,
    pub kind: LibraryPartKind,
    /// The place in the library the part was opened from, where it is known.
    pub site: Option<&'a ModelEditSite>,
    /// The text the library's file holds.
    pub saved: &'a str,
    /// The text to draw.
    pub text: &'a str,
}

/// The model `edited.text` writes, in the place of the text it was opened
/// with: spliced into its library's file, so the parameters and sections
/// around it still read as they do there, or on its own where it is in no
/// library, among the libraries a run of the open test reads. Its name and
/// the device it is are the text's own.
pub fn curve_model_of_text(
    reads: &RunReads<'_>,
    edited: EditedText<'_>,
) -> Result<CurveModel, NoBench> {
    let held = edited
        .library
        .and_then(|library| Some((library, library_files(library)?)));
    let stands = match &held {
        Some((library, files)) => {
            Some(place_of(library, files, &edited).ok_or_else(|| NoBench {
                why: format!(
                    "The text of {} in {} is no longer as it was opened, so its curves cannot be \
                     drawn. Open the model again to edit it as it is now.",
                    edited.part_id, library.name
                ),
                lost: true,
            })?)
        }
        None => None,
    };
    let holding = match (&held, &stands) {
        (Some((library, files)), Some(place)) => {
            sections_holding(library, &edited, &files[place.file].name, &place.lines)
        }
        _ => Vec::new(),
    };
    let (name, device, form) = measured_text(&edited, holding.first().map(String::as_str))?;
    let own = match (held, stands) {
        (Some((library, mut sources)), Some(place)) => {
            let file = &mut sources[place.file];
            let kept = file.source.text();
            let stands = kept.lines().skip(place.lines.start).take(place.lines.len());
            if !stands.eq(edited.text.lines()) {
                file.source = spliced(kept, place.lines, edited.text).into_bytes().into();
            }
            let run = reads.run_of(library);
            CurveLibrary {
                name: library.name.clone(),
                sources,
                includes: library_includes(library),
                sections: sections_reading(
                    library,
                    &holding.iter().map(String::as_str).collect::<Vec<_>>(),
                    &run,
                ),
                project_owned: library.source_authority.is_project_owned(),
            }
        }
        _ => CurveLibrary::file("model.lib", edited.text),
    };
    Ok(reads.around(
        own,
        CurveModel {
            name,
            device,
            form,
            libraries: Vec::new(),
            own: 0,
            instance_parameters: String::new(),
        },
    ))
}

/// The card `edited.text` writes, where its curves are those of one size.
pub(super) fn sized_card_of_text(edited: &EditedText<'_>) -> Option<DeviceModel> {
    if edited.kind != LibraryPartKind::Model {
        return None;
    }
    let read = rspice_core::library::LibParser::new("/").parse_string(edited.text);
    let card = read.top_level_models.first()?;
    Some(DeviceModel::from_parsed(card, Path::new("model.lib"), None)).filter(is_sized)
}

/// The name the text being edited gives its part, and the device it is, a
/// subcircuit's read with the cards `section` of its library gives it.
fn measured_text(
    edited: &EditedText<'_>,
    section: Option<&str>,
) -> Result<(String, CurveDevice, CurveModelForm), NoBench> {
    let read = rspice_core::library::LibParser::new("/").parse_string(edited.text);
    let path = Path::new("model.lib");
    match edited.kind {
        LibraryPartKind::Model => {
            let card = read.top_level_models.first().ok_or_else(|| {
                NoBench::new("Curves show once the text is a model card RSpice can read.")
            })?;
            let device = measured_card(&DeviceModel::from_parsed(card, path, None))?;
            Ok((card.name.clone(), device, CurveModelForm::Card))
        }
        LibraryPartKind::Subcircuit => {
            let block = read.top_level_subcircuits.first().ok_or_else(|| {
                NoBench::new("Curves show once the text is a subcircuit RSpice can read.")
            })?;
            let none = std::collections::HashMap::new();
            let interface = ModelSubcircuitInterface::from_parsed(
                block,
                path,
                section,
                edited
                    .library
                    .and_then(|library| library.section_models.get(section?)),
                edited
                    .library
                    .map_or(&none, |library| &library.top_level_models),
            );
            let (device, form) = measured_subcircuit(&interface)?;
            Ok((interface.name, device, form))
        }
    }
}

/// Where in a library's files a part's text stands: which of them, and the
/// lines it takes there, from zero.
struct TextPlace {
    file: usize,
    lines: Range<usize>,
}

/// Where the text `edited` was opened with stands in `files`: at the place
/// it was opened from, else the only place that reads as it does.
fn place_of(
    library: &ModelLibrary,
    files: &[ModelSourceFile],
    edited: &EditedText<'_>,
) -> Option<TextPlace> {
    // Blank lines around the text are no part of what its file keeps.
    let saved = edited.saved.lines().collect::<Vec<_>>();
    let written = |line: &&str| !line.trim().is_empty();
    let first = saved.iter().position(|line| written(&line))?;
    let last = saved.iter().rposition(|line| written(&line))?;
    let saved = &saved[first..=last];
    let opener = saved
        .iter()
        .position(|line| !line.trim_start().starts_with('*') && !line.trim().is_empty())
        .unwrap_or(0);
    let reads_at = |lines: &[&str], start: usize| {
        lines
            .get(start..start + saved.len())
            .is_some_and(|held| held == saved)
    };
    if let Some(site) = edited.site {
        let name = file_names(library)(&site.member.path);
        let file = files.iter().position(|file| file.name == name)?;
        let lines = files[file].source.text().lines().collect::<Vec<_>>();
        // The place says where the text starts, or where its card does under
        // the comments above it.
        let start = [
            Some(site.first_line + first),
            site.first_line.checked_sub(opener),
        ]
        .into_iter()
        .flatten()
        .find(|start| reads_at(&lines, *start))?;
        return Some(TextPlace {
            file,
            lines: start..start + saved.len(),
        });
    }
    let mut found = None;
    for (file, held) in files.iter().enumerate() {
        let lines = held.source.text().lines().collect::<Vec<_>>();
        for start in 0..lines.len() {
            if reads_at(&lines, start)
                && found
                    .replace(TextPlace {
                        file,
                        lines: start..start + saved.len(),
                    })
                    .is_some()
            {
                return None;
            }
        }
    }
    found
}

/// The sections of `library` that hold the definition standing on `lines` of
/// its file `file`, the one a test naming none of the file's reads first:
/// none where it is outside every section.
fn sections_holding(
    library: &ModelLibrary,
    edited: &EditedText<'_>,
    file: &str,
    lines: &Range<usize>,
) -> Vec<String> {
    let name = file_names(library);
    let stands = |path: Option<&PathBuf>, line: Option<usize>| {
        path.or(library.root_path.as_ref())
            .is_some_and(|path| name(path) == file)
            && line.is_some_and(|line| line > lines.start && line <= lines.end)
    };
    let mut holding = match edited.kind {
        LibraryPartKind::Model => {
            let here = |card: &DeviceModel| stands(card.file_path.as_ref(), card.source_line);
            if library
                .top_level_models
                .get(edited.part_id)
                .is_some_and(here)
            {
                return Vec::new();
            }
            library
                .section_models
                .iter()
                .filter(|(_, cards)| cards.get(edited.part_id).is_some_and(here))
                .map(|(section, _)| section.clone())
                .collect::<Vec<_>>()
        }
        LibraryPartKind::Subcircuit => {
            let blocks = library
                .subcircuits
                .values()
                .filter(|block| {
                    block.name.eq_ignore_ascii_case(edited.part_id)
                        && stands(block.file_path.as_ref(), block.source_line)
                })
                .collect::<Vec<_>>();
            if blocks.iter().any(|block| block.section.is_none()) {
                return Vec::new();
            }
            blocks
                .into_iter()
                .filter_map(|block| block.section.clone())
                .collect()
        }
    };
    let first = library.typical_section();
    holding.sort_by_key(|section| (Some(section) != first.as_ref(), section.clone()));
    holding
}

/// `file` with `lines` of it replaced by `text`.
fn spliced(file: &str, lines: Range<usize>, text: &str) -> String {
    let held = file.lines().collect::<Vec<_>>();
    held[..lines.start]
        .iter()
        .copied()
        .chain(text.lines())
        .chain(held[lines.end..].iter().copied())
        .collect::<Vec<_>>()
        .join("\n")
}
