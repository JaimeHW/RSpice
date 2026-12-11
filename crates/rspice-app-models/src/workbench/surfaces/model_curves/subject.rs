//! A part a loaded library holds, as the engine measures it: the device its
//! card declares, or the op-amp its subcircuit's pins describe, and the text
//! the library was read from.

use std::path::{Component, Path, PathBuf};

use rspice_simulation::model_curves::{
    CurveDevice, CurveModel, CurveModelForm, ModelSourceFile, Polarity, Terminal,
};

use crate::state::model_library::{
    DeviceModel, LibraryPartKind, ModelLevel, ModelLibrary, ModelType,
};
use crate::state::part_placement::{PinRole, infer_pin_roles};

/// Why a part has no curves: said where the curves would be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoBench(pub String);

/// The model of `part_id` as the curve benches measure it.
pub fn curve_model_of_part(
    library: &ModelLibrary,
    part_id: &str,
    kind: LibraryPartKind,
) -> Result<CurveModel, NoBench> {
    let (device, form, section) = match kind {
        LibraryPartKind::Model => {
            let (card, section) = card_of(library, part_id).ok_or_else(|| {
                NoBench(format!("{} holds no card named {part_id}.", library.name))
            })?;
            let device = card_device(card).ok_or_else(|| {
                NoBench(format!(
                    "RSpice has no bench that measures a {} card.",
                    card.model_type.display_name()
                ))
            })?;
            (device, CurveModelForm::Card, section)
        }
        LibraryPartKind::Subcircuit => {
            let interface = library.subcircuits.get(part_id).ok_or_else(|| {
                NoBench(format!(
                    "{} holds no subcircuit named {part_id}.",
                    library.name
                ))
            })?;
            let pins = op_amp_pins(&interface.ports, interface.description.as_deref()).ok_or_else(
                || {
                    NoBench(
                        "Its pins do not name an op-amp's inputs, supplies and output, and \
                         no other subcircuit has a bench."
                            .to_owned(),
                    )
                },
            )?;
            (
                CurveDevice::OpAmp,
                CurveModelForm::Subcircuit { pins },
                interface.section.clone(),
            )
        }
    };
    Ok(CurveModel {
        name: part_id.to_owned(),
        device,
        form,
        sources: sources_of(library, part_id)?,
        section,
        instance_parameters: String::new(),
    })
}

/// The card `part_id` names, and the section a deck reads it from when no
/// top-level card has the name: the section the library runs, else the
/// first that holds it.
fn card_of<'a>(
    library: &'a ModelLibrary,
    part_id: &str,
) -> Option<(&'a DeviceModel, Option<String>)> {
    if let Some(card) = library.top_level_models.get(part_id) {
        return Some((card, None));
    }
    // The section a test that names none of the file's reads.
    let first = library.first_section();
    let chosen = first.as_deref();
    let mut sections = library
        .section_models
        .iter()
        .filter(|(_, cards)| cards.contains_key(part_id))
        .collect::<Vec<_>>();
    sections.sort_by_key(|(section, _)| (Some(section.as_str()) != chosen, section.as_str()));
    // A foundry's corner reads its devices' sections in turn, with the
    // parameters they share: a deck reads the corner, as a run does.
    let run =
        super::super::workspace::catalog::sections_run(library, &Vec::from_iter(first.clone()));
    if let Some(chosen) = chosen
        && let Some((_, cards)) = sections
            .iter()
            .find(|(section, _)| run.iter().any(|known| known.eq_ignore_ascii_case(section)))
    {
        return Some((&cards[part_id], Some(chosen.to_owned())));
    }
    if let Some((section, cards)) = sections.first() {
        return Some((&cards[part_id], Some((*section).clone())));
    }
    library.models.get(part_id).map(|card| (card, None))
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
            PinRole::Input | PinRole::Ground | PinRole::Bidirectional => None,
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

/// The text a part is read from: the library's own files, root first, named
/// from the folder that holds them all so an include between them finds its
/// file; or, for a part built into RSpice with no file, its card.
fn sources_of(library: &ModelLibrary, part_id: &str) -> Result<Vec<ModelSourceFile>, NoBench> {
    if library.source_contents.is_empty() {
        if let Some(family) = rspice_core::library::GenericDeviceFamily::named(part_id) {
            return Ok(vec![ModelSourceFile {
                name: "generic.lib".to_owned(),
                text: family.card_source(),
            }]);
        }
        return Err(NoBench(format!(
            "The text of {} is not held here, so its parts cannot be measured.",
            library.name
        )));
    }
    let folder = common_folder(
        library
            .source_contents
            .iter()
            .map(|file| file.path.as_path()),
    );
    let name = |path: &Path| {
        path.strip_prefix(&folder)
            .unwrap_or(path)
            .components()
            .filter_map(|part| match part {
                Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/")
    };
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
    Ok(files)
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
/// holds: a card on its own, or a subcircuit read among the rest of its
/// library's files. A card that is in no library yet is measured by the
/// device its type names.
pub fn curve_model_of_text(
    library: Option<&ModelLibrary>,
    part_id: &str,
    kind: LibraryPartKind,
    spice_type: Option<&str>,
    text: &str,
) -> Result<CurveModel, NoBench> {
    if let Some(library) = library
        && let Ok(mut model) = curve_model_of_part(library, part_id, kind)
    {
        // The text stands where the part's file writes it, so the parameters
        // and sections around it still read as they do in the file.
        let subcircuit = kind == LibraryPartKind::Subcircuit;
        let mut placed = false;
        for file in &mut model.sources {
            if let Some(spliced) = splice(&file.text, part_id, subcircuit, text) {
                file.text = spliced;
                placed = true;
            }
        }
        if !placed && !subcircuit {
            model.sources = vec![ModelSourceFile {
                name: "card.lib".to_owned(),
                text: text.to_owned(),
            }];
            model.section = None;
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
    Ok(CurveModel::card(part_id, device, text))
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
