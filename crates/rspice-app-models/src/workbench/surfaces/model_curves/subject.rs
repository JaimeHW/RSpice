//! A part a loaded library holds, as the engine measures it: the device its
//! card declares, the op-amp its subcircuit's pins describe, or the power
//! MOSFET its subcircuit's body is, and the text a run of the open test reads
//! with it.

use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};

use rspice_simulation::model_curves::{
    CurveDevice, CurveLibrary, CurveModel, CurveModelForm, ModelSourceFile, ModelSourceInclude,
    Polarity, Terminal,
};

use crate::state::model_library::{
    DeviceModel, LibraryPartKind, ModelLevel, ModelLibrary, ModelType,
};
use crate::state::part_placement::{PinRole, infer_pin_roles};
use crate::workbench::app_state::Model;

/// Why a part has no curves: said where the curves would be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoBench(pub String);

/// What a run of the open test reads: each library it reads, in the order a
/// run looks a name up in, with the sections it reads of each at its
/// nominal point. A part's curves read the same, so they measure it with
/// the parameters, cards and subcircuits the rest of the project gives it.
#[derive(Debug, Clone, Default)]
pub struct RunReads<'a> {
    libraries: Vec<(&'a ModelLibrary, Vec<String>)>,
}

impl<'a> RunReads<'a> {
    /// What a run of `model`'s open test reads. A library whose text the
    /// project does not hold cannot be read by a bench, so it is left out.
    #[must_use]
    pub fn of(model: &'a Model) -> Self {
        let choices = &model.sim_setup.model_file_choices;
        let nominal = model.sim_setup.run_set.nominal_sections();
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
        }
    }

    /// The sections a run reads of `library`, where it reads the library.
    fn sections_of(&self, library: &ModelLibrary) -> Option<&[String]> {
        self.libraries
            .iter()
            .find(|(read, _)| read.name.eq_ignore_ascii_case(&library.name))
            .map(|(_, sections)| sections.as_slice())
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
    // A library the test does not read is read as a test that names none of
    // its sections reads it.
    let run = reads.sections_of(library).map_or_else(
        || {
            rspice_model_library::sections_read(
                library,
                &[],
                &rspice_vocabulary::product::ModelSections::chosen(),
            )
        },
        <[String]>::to_vec,
    );
    let (device, form, sections) = match kind {
        LibraryPartKind::Model => {
            let (card, sections) = card_of(library, part_id, &run).ok_or_else(|| {
                NoBench(format!("{} holds no card named {part_id}.", library.name))
            })?;
            let device = card_device(card).ok_or_else(|| {
                NoBench(format!(
                    "RSpice has no bench that measures a {} card.",
                    card.model_type.display_name()
                ))
            })?;
            (device, CurveModelForm::Card, sections)
        }
        LibraryPartKind::Subcircuit => {
            let interface = library
                .subcircuit_named(part_id, &sections_run_of(library, &run))
                .ok_or_else(|| {
                    NoBench(format!(
                        "{} holds no subcircuit named {part_id}.",
                        library.name
                    ))
                })?;
            // An op-amp by its pins, or a MOSFET by its body.
            let (device, pins) = op_amp_pins(&interface.ports, interface.description.as_deref())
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
                .ok_or_else(|| {
                    NoBench(format!(
                        "RSpice draws curves for op-amp and MOSFET subcircuits, and it does \
                         not read {} as either.",
                        interface.name
                    ))
                })?;
            let sections = match interface.section.as_deref() {
                Some(section) => sections_reading(library, &[section], &run),
                None => Vec::new(),
            };
            (device, CurveModelForm::Subcircuit { pins }, sections)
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
        return Ok(vec![ModelSourceFile {
            name: "generic.lib".to_owned(),
            text: family.card_source(),
        }]);
    }
    Err(NoBench(format!(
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
            text: String::from_utf8_lossy(&file.bytes).into_owned(),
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

/// The model of `part_id` as `text` writes it in place of what its file
/// holds: the text spliced into its library's files, or a card on its own,
/// among the libraries a run of the open test reads. A card that is in no
/// library yet is measured by the device its type names.
pub fn curve_model_of_text(
    reads: &RunReads<'_>,
    library: Option<&ModelLibrary>,
    part_id: &str,
    kind: LibraryPartKind,
    spice_type: Option<&str>,
    text: &str,
) -> Result<CurveModel, NoBench> {
    if let Some(library) = library
        && let Ok(mut model) = curve_model_of_part(reads, library, part_id, kind)
    {
        // The text stands where the part's file writes it, so the parameters
        // and sections around it still read as they do in the file.
        let subcircuit = kind == LibraryPartKind::Subcircuit;
        let own = &mut model.libraries[model.own];
        let mut placed = false;
        for file in &mut own.sources {
            if let Some(spliced) = splice(&file.text, part_id, subcircuit, text) {
                file.text = spliced;
                placed = true;
            }
        }
        if !placed && !subcircuit {
            own.sources = vec![ModelSourceFile {
                name: "card.lib".to_owned(),
                text: text.to_owned(),
            }];
            own.includes = Vec::new();
            own.sections = Vec::new();
        }
        return Ok(model);
    }
    let device = match spice_type.map(str::to_ascii_uppercase).as_deref() {
        Some("D") => CurveDevice::Diode,
        Some("NPN") => CurveDevice::Bipolar(Polarity::N),
        Some("PNP") => CurveDevice::Bipolar(Polarity::P),
        Some("NJF") => CurveDevice::Jfet(Polarity::N),
        Some("PJF") => CurveDevice::Jfet(Polarity::P),
        Some("NMOS" | "NVDMOS") => CurveDevice::Mosfet(Polarity::N),
        Some("PMOS" | "PVDMOS") => CurveDevice::Mosfet(Polarity::P),
        Some("VDMOS") => CurveDevice::Mosfet(if text.to_ascii_lowercase().contains("pchan") {
            Polarity::P
        } else {
            Polarity::N
        }),
        _ => {
            return Err(NoBench(
                "Curves show once the card names a device type RSpice can measure.".to_owned(),
            ));
        }
    };
    let mut card = CurveModel::card(part_id, device, text);
    let own = card.libraries.remove(0);
    Ok(reads.around(own, card))
}

/// `file` with the part `name` writes replaced by `text`, or `None` when the
/// file does not write it.
fn splice(file: &str, name: &str, subcircuit: bool, text: &str) -> Option<String> {
    let old = super::super::workspace::card::part_text(file, name, subcircuit)?;
    let lines = file.lines().collect::<Vec<_>>();
    let last = (old.first_line + old.text.lines().count()).min(lines.len());
    let mut joined = lines[..old.first_line].join("\n");
    if !joined.is_empty() {
        joined.push('\n');
    }
    joined.push_str(text);
    for line in &lines[last..] {
        joined.push('\n');
        joined.push_str(line);
    }
    Some(joined)
}
