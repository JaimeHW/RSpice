//! The fixture's deck: the model's own text, then the bench around it.

use std::path::PathBuf;

use rspice_core::netlist::{ParseError, ParseWithAbortError};
use rspice_model_library::lookup::DefinitionKind;
use rspice_model_library::{
    CornerModelBinding, MaterializedPlanBinding, NamedModelSources, model_bin_family,
    resolve_materialized_definition_namespace,
};

use super::{CurveDevice, CurveLibrary, CurveModel, CurveModelForm, CurveRunError, Terminal};

/// Where each library's files stand while their includes are read: a folder
/// no filesystem holds, so the same text expands the same way on every
/// machine and in the browser.
const VIRTUAL_FOLDER: &str = "C:/rspice/model-curves";

/// The model's text as one block a deck can hold: each library under the
/// sections the deck reads of it, as a run reads it, with one definition of
/// each name kept, the way a run keeps it for a part naming its library;
/// the model's own library first, the rest in the order given.
///
/// A card given on its own is its own text. A `.end` the model's files
/// carry would end the deck before the bench, so it is left out.
pub(super) fn model_text(
    model: &CurveModel,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<String, CurveRunError> {
    let own = model
        .own_library()
        .filter(|library| !library.sources.is_empty())
        .ok_or_else(|| CurveRunError::Request("The model has no text to measure.".to_owned()))?;
    if model.libraries.len() == 1 && own.sources.len() == 1 && own.sections.is_empty() {
        return Ok(without_end_cards(own.sources[0].source.text()));
    }
    let mut read = Vec::new();
    for (index, library) in model.libraries.iter().enumerate() {
        read.extend(materialized(index, library, index == model.own, abort)?);
    }
    let kept = resolve_materialized_definition_namespace(read, &named_by_model(model, own))
        .map_err(|error| {
            CurveRunError::Request(format!(
                "The model's files could not be read together: {error}"
            ))
        })?;
    let mine = format!("{}: ", model.own);
    let (own_reads, others): (Vec<_>, Vec<_>) = kept
        .into_iter()
        .partition(|binding| binding.source_label.starts_with(&mine));
    Ok(own_reads
        .iter()
        .chain(&others)
        .map(|binding| binding.materialized_model_cards.as_str())
        .collect())
}

/// What a run reads of `library`, the `index`th the deck reads and the
/// model's `own` or another: each of its sections in turn, or the whole root
/// where it names none, read from its own files as a run reads a model file,
/// each include through the file the project recorded for it first.
fn materialized(
    index: usize,
    library: &CurveLibrary,
    own: bool,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<Vec<MaterializedPlanBinding>, CurveRunError> {
    let Some(root) = library.sources.first() else {
        return Ok(Vec::new());
    };
    let path = |name: &str| PathBuf::from(format!("{VIRTUAL_FOLDER}/{index}/{name}"));
    let refused =
        |error: &ParseError| CurveRunError::Request(unreadable(index, library, own, error));
    let bundle = rspice_core::netlist::SealedSourceBundle::try_new_relative_with_edges(
        library
            .sources
            .iter()
            .map(|file| (path(&file.name), file.source.text().to_string())),
        library
            .includes
            .iter()
            .map(|include| rspice_core::netlist::SealedSourceEdge {
                owner: path(&include.file),
                requested_path: include.requested.clone(),
                target: path(&include.reads),
            }),
    )
    .map_err(|error| refused(&error))?;
    let root_path = path(&root.name);
    let mut processor = rspice_core::netlist::IncludeProcessor::new_sealed(&root_path, bundle)
        .reading_sources_through(rspice_core::library::importable_source_text);
    let sections = if library.sections.is_empty() {
        vec![None]
    } else {
        library
            .sections
            .iter()
            .map(|section| Some(section.as_str()))
            .collect()
    };
    let mut read = Vec::with_capacity(sections.len());
    for section in sections {
        let cards = processor
            .process_sealed_root_with_abort(&root_path, section, abort)
            .map_err(|error| match error {
                ParseWithAbortError::Parse(error) if !abort.is_aborted() => refused(&error),
                _ => CurveRunError::Cancelled,
            })?;
        // A section of Verilog-A alone gives a deck no cards, as it gives a
        // run none.
        let Some(cards) = crate::model_sources::without_veriloga_source_directives(cards)
            .filter(|cards| !cards.trim().is_empty())
        else {
            continue;
        };
        let binding = MaterializedPlanBinding::try_new(
            CornerModelBinding {
                sections: rspice_vocabulary::product::ModelSections::chosen(),
                source_label: label_of(index, library, section),
                section: section.map(str::to_owned),
                materialized_model_cards: cards,
            },
            library.name.clone(),
            library.project_owned,
        )
        .map_err(|error| {
            CurveRunError::Request(format!(
                "{} could not be read: {}",
                listed_name(library),
                in_library(index, library, &error)
            ))
        })?;
        read.push(binding);
    }
    Ok(read)
}

/// Why `library`, the `index`th the deck reads, could not be read, in the
/// words of the Models page: the file by the name the page lists it by, each
/// file of it by its name in its folder, and an include whose file the
/// project did not keep with it said so. Of a library other than the
/// model's `own`, that a run of the test reads it too, which is why it
/// stops the curves: a run of the test is refused for it as well.
fn unreadable(index: usize, library: &CurveLibrary, own: bool, error: &ParseError) -> String {
    let listed = listed_name(library);
    let each = match error {
        ParseError::MissingSources(each) => each.iter().collect(),
        one => vec![one],
    };
    let mut not_kept = false;
    let reasons = each
        .into_iter()
        .map(|reason| match reason {
            ParseError::SourceNotInDeck {
                origin, requested, ..
            } => {
                not_kept = true;
                let at = origin.as_ref().map_or_else(
                    || listed.clone(),
                    |origin| in_library(index, library, &origin.to_string()),
                );
                format!("{at} includes {requested}, which the project did not keep with it")
            }
            other => in_library(index, library, &other.to_string()),
        })
        .collect::<Vec<_>>()
        .join("; ");
    let reasons = reasons.trim_end_matches('.');
    let said = if own {
        format!("{listed} could not be read: {reasons}.")
    } else {
        format!("Every run of this test reads {listed} too, and it could not be read: {reasons}.")
    };
    if not_kept {
        format!("{said} Add {listed} again together with the files it includes.")
    } else {
        said
    }
}

/// The name the Models page lists `library` by: its first file's name.
fn listed_name(library: &CurveLibrary) -> String {
    library
        .sources
        .first()
        .and_then(|root| root.name.rsplit('/').next())
        .map_or_else(|| library.name.clone(), str::to_owned)
}

/// `text` with each path of `library`'s files, the `index`th the deck
/// reads, written as the file's name in its folder: no reader knows the
/// folder the deck reads them from.
fn in_library(index: usize, library: &CurveLibrary, text: &str) -> String {
    let mut files = library
        .sources
        .iter()
        .map(|file| {
            (
                format!("{VIRTUAL_FOLDER}/{index}/{}", file.name),
                &file.name,
            )
        })
        .collect::<Vec<_>>();
    files.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
    let mut text = text.to_owned();
    for (path, name) in files {
        text = text
            .replace(&path, name)
            .replace(&path.replace('/', "\\"), name);
    }
    let folder = format!("{VIRTUAL_FOLDER}/{index}/");
    text.replace(&folder, "")
        .replace(&folder.replace('/', "\\"), "")
}

/// The name a library's reading goes by while the deck's names are
/// settled: its place among the deck's libraries, its name and the section
/// read.
fn label_of(index: usize, library: &CurveLibrary, section: Option<&str>) -> String {
    match section {
        Some(section) => format!("{index}: {} [{section}]", library.name),
        None => format!("{index}: {}", library.name),
    }
}

/// The source the model names for its own name, as a placed part names its
/// library: its card, and for a size bin its family, or its subcircuit.
fn named_by_model(model: &CurveModel, own: &CurveLibrary) -> NamedModelSources {
    let name = model.name.trim().to_ascii_lowercase();
    let mut named = NamedModelSources::new();
    match model.form {
        CurveModelForm::Card => {
            if let Some(family) = model_bin_family(&name) {
                named.insert((DefinitionKind::Model, family.to_owned()), own.name.clone());
            }
            named.insert((DefinitionKind::Model, name), own.name.clone());
        }
        CurveModelForm::Subcircuit { .. } => {
            named.insert((DefinitionKind::Subcircuit, name), own.name.clone());
        }
    }
    named
}

/// `text` without its `.end` cards: a model file that closes with one would
/// otherwise close the fixture's deck before the bench is written.
fn without_end_cards(text: &str) -> String {
    let mut kept = String::with_capacity(text.len() + 1);
    for line in text.lines() {
        if line.trim().eq_ignore_ascii_case(".end") {
            continue;
        }
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}

/// The whole deck: a title, the model's text, the bench's own lines.
pub(super) fn deck(title: &str, model_text: &str, bench: &str) -> String {
    format!("* {title}\n{model_text}\n* The bench\n{bench}.end\n")
}

/// The line that places the device: its own card's instance line, or an `X`
/// line with one node per pin. `nodes` gives the node of each terminal the
/// fixture drives; a MOSFET's bulk and an SOI MOSFET's body follow its
/// source, a substrate is ground, and a pin no role names is ground.
pub(super) fn instance(
    model: &CurveModel,
    nodes: &[(Terminal, &str)],
) -> Result<String, CurveRunError> {
    let node = |terminal: Terminal| -> Result<&str, CurveRunError> {
        let found = nodes
            .iter()
            .find(|(named, _)| *named == terminal)
            .map(|(_, node)| *node);
        Ok(match (found, terminal) {
            (Some(node), _) => node,
            (None, Terminal::Bulk) => nodes
                .iter()
                .find(|(named, _)| *named == Terminal::Source)
                .map_or("0", |(_, node)| *node),
            (None, Terminal::Substrate) => "0",
            (None, terminal) => {
                return Err(CurveRunError::Request(format!(
                    "This bench does not drive the {} terminal.",
                    terminal_word(terminal)
                )));
            }
        })
    };
    let parameters = match model.instance_parameters.trim() {
        "" => String::new(),
        parameters => format!(" {parameters}"),
    };
    let name = &model.name;
    match &model.form {
        CurveModelForm::Card => {
            let line = match model.device {
                CurveDevice::Diode => format!(
                    "D1 {} {} {name}",
                    node(Terminal::Anode)?,
                    node(Terminal::Cathode)?
                ),
                CurveDevice::Bipolar(_) => format!(
                    "Q1 {} {} {} {name}",
                    node(Terminal::Collector)?,
                    node(Terminal::Base)?,
                    node(Terminal::Emitter)?
                ),
                CurveDevice::Mosfet(_) => format!(
                    "M1 {} {} {} {} {name}",
                    node(Terminal::Drain)?,
                    node(Terminal::Gate)?,
                    node(Terminal::Source)?,
                    node(Terminal::Bulk)?
                ),
                CurveDevice::SoiMosfet(_) => {
                    // The card's internal geometry defaults do not converge
                    // on a bare instance, so a width and length are always
                    // written, as a placed SOI MOSFET writes them.
                    let geometry = if parameters.is_empty() {
                        " w=1u l=180n"
                    } else {
                        ""
                    };
                    return Ok(format!(
                        "M1 {} {} {} {} {} {name}{parameters}{geometry}",
                        node(Terminal::Drain)?,
                        node(Terminal::Gate)?,
                        node(Terminal::Source)?,
                        node(Terminal::Substrate)?,
                        node(Terminal::Bulk)?
                    ));
                }
                CurveDevice::Jfet(_) => format!(
                    "J1 {} {} {} {name}",
                    node(Terminal::Drain)?,
                    node(Terminal::Gate)?,
                    node(Terminal::Source)?
                ),
                CurveDevice::Mesfet(_) => format!(
                    "Z1 {} {} {} {name}",
                    node(Terminal::Drain)?,
                    node(Terminal::Gate)?,
                    node(Terminal::Source)?
                ),
                CurveDevice::OpAmp => {
                    return Err(CurveRunError::Request(
                        "An op-amp is measured as a subcircuit, with the role of each pin."
                            .to_owned(),
                    ));
                }
            };
            Ok(format!("{line}{parameters}"))
        }
        CurveModelForm::Subcircuit { pins } => {
            for terminal in model.device.terminals() {
                if !pins.contains(&Some(*terminal)) {
                    return Err(CurveRunError::Request(format!(
                        "None of the subcircuit's pins is its {}. Name the pin that is.",
                        terminal_word(*terminal)
                    )));
                }
            }
            let mut line = "X1".to_owned();
            for pin in pins {
                line.push(' ');
                line.push_str(match pin {
                    Some(terminal) => node(*terminal)?,
                    None => "0",
                });
            }
            Ok(format!("{line} {name}{parameters}"))
        }
    }
}

/// A terminal as a sentence names it.
pub(super) const fn terminal_word(terminal: Terminal) -> &'static str {
    match terminal {
        Terminal::Anode => "anode",
        Terminal::Cathode => "cathode",
        Terminal::Collector => "collector",
        Terminal::Base => "base",
        Terminal::Emitter => "emitter",
        Terminal::Substrate => "substrate",
        Terminal::Drain => "drain",
        Terminal::Gate => "gate",
        Terminal::Source => "source",
        Terminal::Bulk => "bulk",
        Terminal::NonInverting => "non-inverting input",
        Terminal::Inverting => "inverting input",
        Terminal::PositiveSupply => "positive supply",
        Terminal::NegativeSupply => "negative supply",
        Terminal::Output => "output",
    }
}

/// A number as a deck writes it: exactly, so the deck solves the value the
/// biases hold and not a rounding of it.
pub(super) fn number(value: f64) -> String {
    format!("{value:e}")
}
