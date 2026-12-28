//! The cards two sections of one model file both define, each with its own
//! text.
//!
//! A test that reads two sections of a file reads every card both define
//! twice. Where the two give a card the same text, as a file both sections
//! include does, that is one definition read twice. Where they give it
//! different text, the run would hold two definitions of one name, which
//! Spectre refuses as a redefined model; the run check refuses it too.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::Path;

use super::{DeviceModel, ModelLibrary, ModelSourceContent, ModelSubcircuitInterface};

/// A card as one section defines it.
#[derive(Clone, Copy)]
enum Card<'a> {
    Model(&'a DeviceModel),
    Subcircuit(&'a ModelSubcircuitInterface),
}

impl<'a> Card<'a> {
    fn name(self) -> &'a str {
        match self {
            Self::Model(model) => &model.name,
            Self::Subcircuit(subcircuit) => &subcircuit.name,
        }
    }

    fn file(self) -> Option<&'a Path> {
        match self {
            Self::Model(model) => model.file_path.as_deref(),
            Self::Subcircuit(subcircuit) => subcircuit.file_path.as_deref(),
        }
    }

    fn line(self) -> Option<usize> {
        match self {
            Self::Model(model) => model.source_line,
            Self::Subcircuit(subcircuit) => subcircuit.source_line,
        }
    }
}

impl ModelLibrary {
    /// The names of the cards the sections `first` and `second` of the file
    /// both define, each with its own text, in the order the file declares
    /// them; empty where every card both define has the same text in each,
    /// as a file both read gives it. Names match ignoring case, as a netlist
    /// reads them.
    #[must_use]
    pub fn defined_differently(&self, first: &str, second: &str) -> Vec<String> {
        let theirs = self.cards_of(second);
        let contents = self
            .source_contents
            .iter()
            .map(|content| (content.path.as_path(), (content, OnceCell::new())))
            .collect();
        let mut texts = SourceLines {
            contents: &contents,
            files: HashMap::new(),
        };
        let mut clashing: Vec<Card<'_>> = self
            .cards_of(first)
            .into_values()
            .filter(|card| {
                theirs
                    .get(&card.name().to_ascii_lowercase())
                    .is_some_and(|other| !self.same_card(*card, *other, &mut texts))
            })
            .collect();
        clashing.sort_by(|left, right| {
            (left.file(), left.line(), left.name()).cmp(&(right.file(), right.line(), right.name()))
        });
        clashing
            .into_iter()
            .map(|card| card.name().to_owned())
            .collect()
    }

    /// Every card the section `section` defines, by its name in lower case:
    /// the models and subcircuits of each section it reads.
    fn cards_of(&self, section: &str) -> HashMap<String, Card<'_>> {
        let sections = self.sections_of_corner(section);
        let reads = |owner: Option<&str>| {
            owner.is_some_and(|owner| {
                sections
                    .iter()
                    .any(|section| section.eq_ignore_ascii_case(owner))
            })
        };
        let mut cards = HashMap::new();
        for card in self
            .section_models
            .iter()
            .filter(|(owner, _)| reads(Some(owner)))
            .flat_map(|(_, models)| models.values().map(Card::Model))
            .chain(
                self.subcircuits
                    .values()
                    .filter(|subcircuit| reads(subcircuit.section.as_deref()))
                    .map(Card::Subcircuit),
            )
        {
            cards
                .entry(card.name().to_ascii_lowercase())
                .or_insert(card);
        }
        cards
    }

    /// Whether two definitions of one name are the same card: read from the
    /// same place, or written with the same text. Where the file's text is
    /// not held, a model is the same card when it states the same values,
    /// and a subcircuit when it has the same ports and defaults.
    fn same_card<'a>(
        &'a self,
        one: Card<'a>,
        other: Card<'a>,
        texts: &mut SourceLines<'a>,
    ) -> bool {
        if one.line().is_some() && (one.file(), one.line()) == (other.file(), other.line()) {
            return true;
        }
        if matches!(one, Card::Subcircuit(_)) != matches!(other, Card::Subcircuit(_)) {
            return false;
        }
        let text = |card: Card<'a>, texts: &mut SourceLines<'a>| {
            let lines = texts.of(self, card.file())?;
            card_text(lines, card.line()?)
        };
        match (text(one, texts), text(other, texts)) {
            (Some(one), Some(other)) => one == other,
            _ => match (one, other) {
                (Card::Model(one), Card::Model(other)) => {
                    one.model_type == other.model_type
                        && one.level == other.level
                        && one.parameters == other.parameters
                        && one.string_parameters == other.string_parameters
                }
                (Card::Subcircuit(one), Card::Subcircuit(other)) => {
                    one.ports == other.ports && one.parameter_defaults == other.parameter_defaults
                }
                _ => false,
            },
        }
    }
}

/// The lines of each file the library holds the text of, decoded and split
/// once.
struct SourceLines<'a> {
    contents: &'a HashMap<&'a Path, (&'a ModelSourceContent, OnceCell<String>)>,
    files: HashMap<&'a Path, Vec<&'a str>>,
}

impl<'a> SourceLines<'a> {
    /// The lines of `file`, the library's root where a card names no file;
    /// `None` where the library holds no text for it.
    fn of(&mut self, library: &'a ModelLibrary, file: Option<&'a Path>) -> Option<&[&'a str]> {
        let file = file.or(library.root_path.as_deref())?;
        if !self.files.contains_key(file) {
            let (content, text) = self.contents.get(file)?;
            let text = text.get_or_init(|| content.text());
            self.files.insert(file, text.lines().collect());
        }
        self.files.get(file).map(Vec::as_slice)
    }
}

/// The text of the definition that starts on the one-based line `line`, in a
/// form two copies of it agree in: each line trimmed, its spacing made single
/// and its letters lower case, with blank and comment lines left out.
pub(crate) fn card_text(lines: &[&str], line: usize) -> Option<String> {
    let start = line.checked_sub(1).filter(|start| *start < lines.len())?;
    let card = lines[rspice_core_netlist::library::definition_lines(lines, start).lines]
        .iter()
        .map(|text| text.trim())
        .filter(|text| !text.is_empty() && !text.starts_with('*'))
        .map(|text| {
            text.trim_start_matches('+')
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase()
        })
        .collect::<Vec<_>>();
    Some(card.join("\n"))
}

#[cfg(test)]
mod tests;
