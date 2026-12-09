//! The fixture's deck: the model's own text, then the bench around it.

use std::path::{Path, PathBuf};

use super::{CurveDevice, CurveModel, CurveModelForm, CurveRunError, Terminal};

/// Where the model's files stand while their includes are read: a folder no
/// filesystem holds, so the same text expands the same way on every machine
/// and in the browser.
const VIRTUAL_FOLDER: &str = "C:/rspice/model-curves";

/// The model's text as one block a deck can hold: the root file with every
/// file it includes read in, and the section a `.lib` statement chooses.
///
/// A lone file with no section is its own text. A `.end` the model's files
/// carry would end the deck before the bench, so it is left out.
pub(super) fn model_text(
    model: &CurveModel,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<String, CurveRunError> {
    let Some(root) = model.sources.first() else {
        return Err(CurveRunError::Request(
            "The model has no text to measure.".to_owned(),
        ));
    };
    let expanded = if model.sources.len() == 1 && model.section.is_none() {
        root.text.clone()
    } else {
        // The model's files stand in a folder of their own beside the
        // statement that reads the root, which is a file of the bundle too:
        // an include is resolved from the file that makes it.
        let path = |name: &str| PathBuf::from(format!("{VIRTUAL_FOLDER}/model/{name}"));
        let deck_path = PathBuf::from(format!("{VIRTUAL_FOLDER}/curves.cir"));
        let statement = match &model.section {
            Some(section) => format!(".lib \"model/{}\" {section}\n", root.name),
            None => format!(".include \"model/{}\"\n", root.name),
        };
        let bundle = rspice_core::netlist::SealedSourceBundle::try_new_relative(
            std::iter::once((deck_path.clone(), statement.clone())).chain(
                model
                    .sources
                    .iter()
                    .map(|file| (path(&file.name), file.text.clone())),
            ),
        )
        .map_err(|error| {
            CurveRunError::Request(format!(
                "The model's files could not be read together: {error}"
            ))
        })?;
        let mut processor = rspice_core::netlist::IncludeProcessor::new_sealed(&deck_path, bundle);
        processor
            .expand_content_with_abort(&statement, Path::new(&deck_path), abort)
            .map_err(|error| {
                if abort.is_aborted() {
                    CurveRunError::Cancelled
                } else {
                    CurveRunError::Request(format!("The model's files could not be read: {error}"))
                }
            })?
    };
    Ok(without_end_cards(&expanded))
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
