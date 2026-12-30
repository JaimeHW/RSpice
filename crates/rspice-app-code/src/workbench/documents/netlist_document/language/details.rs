//! What Netlist details says of the card under the caret: read from the
//! deck's index once for each card and index, never on a frame that stays
//! on the same card.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rspice_core::netlist::{DeckCard, DeckCardKind, DeckSymbolKind, DeckToken, DeckTokenKind};

use super::NetlistProjectIndex;
use crate::workbench::{MessageCatalog, MessageId};

/// One section of Netlist details: what the card is or defines, then its
/// rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CardSection {
    /// "D1 · diode", "X1 · subcircuit rc", "dmod · diode model".
    pub(crate) heading: String,
    pub(crate) rows: Vec<CardRow>,
    /// The cards that read what the section defines, by their position
    /// among the index's cards, in source order, each once. They are named
    /// as they are drawn, so a model a thousand devices use costs a
    /// thousand numbers here. `None` for a section that defines nothing.
    pub(crate) used_by: Option<Vec<usize>>,
}

/// A label and its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CardRow {
    pub(crate) label: String,
    pub(crate) value: String,
    /// The value is a name, a number or what a card writes, set in mono;
    /// otherwise it is words.
    pub(crate) code: bool,
}

impl CardRow {
    fn code(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            code: true,
        }
    }

    fn words(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            code: false,
        }
    }
}

/// What Netlist details shows of one card, kept with the index it was read
/// from, which names the cards that use what it defines as they are drawn.
pub(crate) struct KeptCard {
    index: Arc<NetlistProjectIndex>,
    card: usize,
    messages: MessageCatalog,
    pub(crate) sections: Vec<CardSection>,
    /// "Used by", and what it says of a name nothing uses.
    used_by: (String, String),
    /// The width the rows' labels need and the pixels per point it was
    /// measured at, as bits, high and low; nothing measured yet while 0.
    label_width: AtomicU64,
}

impl KeptCard {
    /// The label of a section's first Used by row.
    pub(crate) fn used_by_label(&self) -> &str {
        &self.used_by.0
    }

    /// What a Used by row says of a name no card uses.
    pub(crate) fn used_by_nothing(&self) -> &str {
        &self.used_by.1
    }

    /// The width the label column of the rows needs at `points` pixels a
    /// point: measured by `measure` the first time, and kept.
    pub(crate) fn label_width(&self, points: f32, measure: impl FnOnce() -> f32) -> f32 {
        let kept = self.label_width.load(Ordering::Relaxed);
        if kept != 0 && (kept >> 32) as u32 == points.to_bits() {
            return f32::from_bits(kept as u32);
        }
        let width = measure();
        self.label_width.store(
            (u64::from(points.to_bits()) << 32) | u64::from(width.to_bits()),
            Ordering::Relaxed,
        );
        width
    }

    /// How card `card` is named in a "Used by" row: "D1 · main.cir, line 6".
    pub(crate) fn user_words(&self, card: usize, messages: MessageCatalog) -> String {
        let Some(card) = self.index.deck.card(card) else {
            return String::new();
        };
        let location = card.location();
        messages.format(
            MessageId::NetlistDetailsUser,
            &[
                ("name", &card.head()),
                ("file", &self.index.file_name(location.file, messages)),
                ("line", &location.line.to_string()),
            ],
        )
    }
}

/// What Netlist details shows of the card written on one-based `line` of
/// the source `dependency_identity` names: read from `index` on the frame
/// the caret reaches another card or the index is built again, and kept in
/// `ctx`'s memory for every frame after. `None` on a comment, a blank line,
/// or a line `index` has no card on.
pub(crate) fn kept_card(
    ctx: &egui::Context,
    index: &Arc<NetlistProjectIndex>,
    dependency_identity: Option<&str>,
    line: usize,
    messages: MessageCatalog,
) -> Option<Arc<KeptCard>> {
    let file = index.file_of(dependency_identity)?;
    let card = index.deck.card_on_line(file, line)?;
    let id = egui::Id::new("netlist-details-card");
    if let Some(kept) = ctx.data(|data| data.get_temp::<Arc<KeptCard>>(id))
        && kept.card == card
        && kept.messages == messages
        && Arc::ptr_eq(&kept.index, index)
    {
        return Some(kept);
    }
    let kept = Arc::new(KeptCard {
        sections: index.card_details(card, messages),
        index: Arc::clone(index),
        card,
        messages,
        used_by: (
            messages.text(MessageId::NetlistDetailsUsedBy),
            messages.text(MessageId::NetlistDetailsUsedByNothing),
        ),
        label_width: AtomicU64::new(0),
    });
    ctx.data_mut(|data| data.insert_temp(id, Arc::clone(&kept)));
    Some(kept)
}

/// What a card's tokens past its head read as: a word written on its own,
/// or a `name=value` pair, by the tokens each spans.
enum Item {
    Word(Range<usize>),
    Pair(usize, Range<usize>),
}

/// The tokens of a card past its head and what they read as.
struct Written<'a> {
    index: &'a NetlistProjectIndex,
    file: usize,
    tokens: Vec<DeckToken>,
    items: Vec<Item>,
}

impl Written<'_> {
    /// The text `token` is written as.
    fn token_text(&self, token: &DeckToken) -> Cow<'_, str> {
        self.index
            .files
            .get(self.file)
            .map_or(Cow::Borrowed(""), |indexed| {
                indexed.text.slice(token.span.clone())
            })
    }

    /// The text of tokens `range`, with a space where the card writes one
    /// or more, or a line break and its `+`.
    fn text(&self, range: Range<usize>) -> String {
        let mut text = String::new();
        let mut last = None;
        for token in &self.tokens[range] {
            if last.is_some_and(|end| end != token.span.start) {
                text.push(' ');
            }
            text.push_str(&self.token_text(token));
            last = Some(token.span.end);
        }
        text
    }

    /// The words written on their own, less a parenthesis that opens a
    /// value list right after one.
    fn words(&self) -> Vec<String> {
        self.items
            .iter()
            .filter_map(|item| match item {
                Item::Word(range) => {
                    let word = self.text(range.clone());
                    Some(match word.strip_suffix('(') {
                        Some(stripped) => stripped.to_owned(),
                        None => word,
                    })
                }
                Item::Pair(..) => None,
            })
            .collect()
    }

    /// The pairs, as their names and values are written.
    fn pairs(&self) -> Vec<CardRow> {
        self.items
            .iter()
            .filter_map(|item| match item {
                Item::Pair(name, value) => Some(CardRow::code(
                    self.text(*name..*name + 1),
                    self.text(value.clone()),
                )),
                Item::Word(_) => None,
            })
            .collect()
    }

    /// The tokens from `from` up to the first pair after it, as one text:
    /// "DC 1 AC 1", "PULSE(0 1 0 1n 1n 5u 10u)".
    fn value_from(&self, from: usize) -> String {
        let end = self
            .items
            .iter()
            .find_map(|item| match item {
                Item::Pair(name, _) if *name >= from => Some(*name),
                _ => None,
            })
            .unwrap_or(self.tokens.len());
        if from >= end {
            return String::new();
        }
        self.text(from..end)
    }
}

impl NetlistProjectIndex {
    /// The position among the index's files of the source
    /// `dependency_identity` names: the root for `None`.
    fn file_of(&self, dependency_identity: Option<&str>) -> Option<usize> {
        self.files
            .iter()
            .position(|file| file.dependency_identity.as_deref() == dependency_identity)
    }

    /// How many lines the source `dependency_identity` names has.
    pub(crate) fn line_count_of(&self, dependency_identity: Option<&str>) -> Option<usize> {
        Some(self.deck.line_count(self.file_of(dependency_identity)?))
    }

    /// What Netlist details says of card `card`: nothing for a title, an
    /// `.ends`, a `.control` block or anything else that defines and reads
    /// nothing.
    pub(crate) fn card_details(&self, card: usize, messages: MessageCatalog) -> Vec<CardSection> {
        let Some(card) = self.deck.card(card) else {
            return Vec::new();
        };
        match card.kind() {
            DeckCardKind::Instance => self.instance_details(&card, messages),
            DeckCardKind::Model => self.model_details(&card, messages),
            DeckCardKind::Parameter | DeckCardKind::Function | DeckCardKind::Subcircuit => {
                self.definition_details(&card, messages)
            }
            DeckCardKind::Analysis => vec![self.analysis_details(&card, messages)],
            DeckCardKind::Include | DeckCardKind::Library => {
                self.include_details(&card, messages).into_iter().collect()
            }
            DeckCardKind::Option
            | DeckCardKind::Global
            | DeckCardKind::Measurement
            | DeckCardKind::Output
            | DeckCardKind::Directive => vec![self.directive_details(&card, messages)],
            DeckCardKind::Title
            | DeckCardKind::LibrarySection
            | DeckCardKind::EndLibrarySection
            | DeckCardKind::EndSubcircuit
            | DeckCardKind::Conditional
            | DeckCardKind::Control
            | DeckCardKind::End => Vec::new(),
        }
    }

    /// Where symbol `symbol` is defined: "models.inc, line 2", or
    /// "Generated netlist, line 7".
    fn place_of(&self, symbol: usize, messages: MessageCatalog) -> Option<String> {
        let location = self.deck.symbol(symbol)?.location();
        Some(messages.format(
            MessageId::NetlistDetailsPlace,
            &[
                ("file", &self.file_name(location.file, messages)),
                ("line", &location.line.to_string()),
            ],
        ))
    }

    /// The cards that read symbol `symbol`, each once, in source order: an
    /// `.ends` that names its subcircuit uses nothing.
    fn users_of(&self, symbol: usize) -> Vec<usize> {
        let mut cards = self
            .deck
            .references_to(symbol)
            .map(|reference| reference.card())
            .filter(|card| {
                self.deck
                    .card(*card)
                    .is_some_and(|card| card.kind() != DeckCardKind::EndSubcircuit)
            })
            .collect::<Vec<_>>();
        cards.sort_unstable();
        cards.dedup();
        cards
    }

    /// The tokens of `card` past its head, read into words and pairs. A
    /// value runs over the tokens written against it, its parentheses
    /// balanced, so `V=v(in)*2` is one value and `vth0=0.4)` stops before
    /// the parenthesis that closes the card's list.
    fn written<'a>(&'a self, card: &DeckCard<'_>) -> Written<'a> {
        let head = card.location().span;
        let mut written = Written {
            index: self,
            file: card.file(),
            tokens: card
                .tokens()
                .into_iter()
                .filter(|token| token.span.start >= head.end)
                .collect(),
            items: Vec::new(),
        };
        let tokens = &written.tokens;
        let is =
            |at: usize, kind: DeckTokenKind| tokens.get(at).is_some_and(|token| token.kind == kind);
        let starts_pair =
            |at: usize| is(at, DeckTokenKind::Name) && is(at + 1, DeckTokenKind::Equals);
        let punctuation = |at: usize, what: &str| {
            is(at, DeckTokenKind::Punctuation) && written.token_text(&tokens[at]) == what
        };
        // The end of the tokens from `at` written against each other, short
        // of a pair or a closing parenthesis that opens nowhere among them.
        let run = |at: usize, stop_at_equals: bool| {
            let mut depth = 0usize;
            let mut end = at;
            while end < tokens.len() {
                if end > at
                    && (tokens[end].span.start != tokens[end - 1].span.end
                        || starts_pair(end)
                        || (stop_at_equals && is(end, DeckTokenKind::Equals)))
                {
                    break;
                }
                if punctuation(end, "(") {
                    depth += 1;
                } else if punctuation(end, ")") {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                end += 1;
            }
            end
        };
        let mut items = Vec::new();
        let mut at = 0;
        while at < tokens.len() {
            if starts_pair(at) {
                let end = run(at + 2, false);
                if end > at + 2 {
                    items.push(Item::Pair(at, at + 2..end));
                }
                at = end.max(at + 2);
            } else if is(at, DeckTokenKind::Equals)
                || punctuation(at, "(")
                || punctuation(at, ")")
                || punctuation(at, ",")
            {
                at += 1;
            } else {
                let end = run(at, true).max(at + 1);
                items.push(Item::Word(at..end));
                at = end;
            }
        }
        written.items = items;
        written
    }

    /// An element: its pins and their nets, its value or its model, and
    /// what the model's card writes; a subcircuit's instance: its ports and
    /// their nets, and where the subcircuit is defined.
    fn instance_details(&self, card: &DeckCard<'_>, messages: MessageCatalog) -> Vec<CardSection> {
        let name = card.head().into_owned();
        let Some(letter) = name.chars().next() else {
            return Vec::new();
        };
        let symbol = card
            .symbols()
            .find(|symbol| symbol.kind() == DeckSymbolKind::Instance);
        let target = symbol
            .as_ref()
            .and_then(|symbol| symbol.target())
            .and_then(|target| self.deck.symbol(target));
        let written = self.written(card);
        // The pins are the nets written before the first value: a net a
        // value probes, `v(in)`, is no pin.
        let first_value = written
            .tokens
            .iter()
            .find(|token| {
                matches!(
                    token.kind,
                    DeckTokenKind::Equals | DeckTokenKind::Expression
                ) || (token.kind == DeckTokenKind::Punctuation && written.token_text(token) == "(")
            })
            .map_or(usize::MAX, |token| token.span.start);
        let pins = card
            .lines()
            .flat_map(|line| self.deck.nodes_on_line(card.file(), line))
            .map(|(_, node)| (node.name().into_owned(), node.span()))
            .filter(|(_, span)| span.start < first_value)
            .collect::<Vec<_>>();
        // The token after the last pin, where the model or the value is
        // written.
        let after_pins = pins.last().map_or(0, |(_, span)| {
            written
                .tokens
                .iter()
                .position(|token| token.span.start >= span.end)
                .unwrap_or(written.tokens.len())
        });
        let mut rows = Vec::new();
        if letter.eq_ignore_ascii_case(&'x') {
            let subcircuit = target
                .as_ref()
                .filter(|target| target.kind() == DeckSymbolKind::Subcircuit);
            let of = symbol
                .as_ref()
                .map(|symbol| symbol.detail().into_owned())
                .unwrap_or_default();
            let ports = subcircuit
                .and_then(|subcircuit| subcircuit.opens())
                .and_then(|scope| self.deck.scope(scope))
                .map(|scope| scope.ports())
                .unwrap_or_default();
            for (at, (net, _)) in pins.iter().enumerate() {
                let label = ports.get(at).map_or_else(
                    || {
                        messages.format(
                            MessageId::NetlistDetailsPortNumber,
                            &[("number", &(at + 1).to_string())],
                        )
                    },
                    ToString::to_string,
                );
                rows.push(CardRow::code(label, net.clone()));
            }
            if let Some(place) =
                subcircuit.and_then(|subcircuit| self.place_of(subcircuit.id(), messages))
            {
                rows.push(CardRow::words(
                    messages.text(MessageId::NetlistDetailsDefinedAt),
                    place,
                ));
            }
            rows.extend(written.pairs());
            return vec![CardSection {
                heading: messages.format(
                    MessageId::NetlistDetailsSubcircuitInstance,
                    &[("name", &name), ("subcircuit", &of)],
                ),
                rows,
                used_by: None,
            }];
        }
        let terminals = super::super::completion::device_terminals(letter);
        for (at, (net, _)) in pins.iter().enumerate() {
            let label = terminals.get(at).map_or_else(
                || {
                    messages.format(
                        MessageId::NetlistDetailsPinNumber,
                        &[("number", &(at + 1).to_string())],
                    )
                },
                |terminal| messages.text(*terminal),
            );
            rows.push(CardRow::code(label, net.clone()));
        }
        let model = target
            .as_ref()
            .filter(|target| target.kind() == DeckSymbolKind::Model);
        let mut value_from = after_pins;
        if let Some(model) = model {
            // The model's name is the word after the pins. An A-device writes
            // the end of its last port list, and the ports it leaves open,
            // before it.
            let named = symbol.as_ref().map(|symbol| symbol.detail());
            let is_name = |range: &Range<usize>| {
                if letter.eq_ignore_ascii_case(&'a') {
                    range.start >= after_pins
                        && named.as_deref() == Some(written.text(range.clone()).as_str())
                } else {
                    range.start == after_pins
                }
            };
            if let Some(end) = written.items.iter().find_map(|item| match item {
                Item::Word(range) if is_name(range) => Some(range.end),
                _ => None,
            }) {
                value_from = end;
            }
            rows.push(CardRow::code(
                messages.text(MessageId::NetlistDetailsModel),
                model.name(),
            ));
            if let Some(place) = self.place_of(model.id(), messages) {
                rows.push(CardRow::words(
                    messages.text(MessageId::NetlistDetailsDefinedAt),
                    place,
                ));
            }
        } else if "dqjmzso".contains(letter.to_ascii_lowercase())
            && let Some(named) = written.items.iter().find_map(|item| match item {
                Item::Word(range) if range.start == after_pins => Some(range.clone()),
                _ => None,
            })
        {
            // Nothing in reach defines the model of a part that always has
            // one: the word where its name is written is still that name.
            value_from = named.end;
            rows.push(CardRow::code(
                messages.text(MessageId::NetlistDetailsModel),
                written.text(named),
            ));
        }
        let value = written.value_from(value_from);
        if !value.is_empty() {
            rows.push(CardRow::code(
                messages.text(MessageId::NetlistDetailsValue),
                value,
            ));
        }
        rows.extend(written.pairs());
        let mut sections = vec![CardSection {
            heading: messages.format(
                MessageId::NetlistDetailsHeading,
                &[
                    ("name", &name),
                    ("kind", &messages.text(device_kind(letter))),
                ],
            ),
            rows,
            used_by: None,
        }];
        // What the model's card writes, under the device.
        if let Some(model) = model {
            let model_written = self.written(&model.card_view());
            let values = model_written.pairs();
            if !values.is_empty() {
                sections.push(CardSection {
                    heading: model_heading(&model.name(), &model_written.words(), messages),
                    rows: values,
                    used_by: None,
                });
            }
        }
        sections
    }

    /// A `.model` card: its values, and the cards that use it.
    fn model_details(&self, card: &DeckCard<'_>, messages: MessageCatalog) -> Vec<CardSection> {
        let written = self.written(card);
        let words = written.words();
        let values = written.pairs();
        card.symbols()
            .filter(|symbol| symbol.kind() == DeckSymbolKind::Model)
            .map(|symbol| CardSection {
                heading: model_heading(&symbol.name(), &words, messages),
                rows: values.clone(),
                used_by: Some(self.users_of(symbol.id())),
            })
            .collect()
    }

    /// A `.param`, `.func` or `.subckt` card: each name it defines, what it
    /// is written as, and the cards that use it.
    fn definition_details(
        &self,
        card: &DeckCard<'_>,
        messages: MessageCatalog,
    ) -> Vec<CardSection> {
        let subcircuit_values = if card.kind() == DeckCardKind::Subcircuit {
            self.written(card).pairs()
        } else {
            Vec::new()
        };
        card.symbols()
            .filter(|symbol| symbol.kind() != DeckSymbolKind::Instance)
            .map(|symbol| {
                let kind = symbol.kind();
                let (label, detail) = match kind {
                    // A subcircuit's ports by name.
                    DeckSymbolKind::Subcircuit => (
                        MessageId::NetlistDetailsPorts,
                        symbol
                            .opens()
                            .and_then(|scope| self.deck.scope(scope))
                            .map(|scope| scope.ports().join(" "))
                            .unwrap_or_default(),
                    ),
                    DeckSymbolKind::Function => (
                        MessageId::NetlistDetailsArguments,
                        symbol.detail().trim_matches(['(', ')']).to_owned(),
                    ),
                    _ => (MessageId::NetlistDetailsValue, symbol.detail().into_owned()),
                };
                let mut rows = Vec::new();
                if !detail.is_empty() {
                    rows.push(CardRow::code(messages.text(label), detail));
                }
                if kind == DeckSymbolKind::Subcircuit {
                    rows.extend(subcircuit_values.iter().cloned());
                }
                let kind_word = super::super::references::kind_words(kind).0;
                CardSection {
                    heading: messages.format(
                        MessageId::NetlistDetailsHeading,
                        &[
                            ("name", &symbol.name()),
                            ("kind", &messages.text(kind_word)),
                        ],
                    ),
                    rows,
                    used_by: Some(self.users_of(symbol.id())),
                }
            })
            .collect()
    }

    /// An analysis card: each field it writes, by what the field is.
    fn analysis_details(&self, card: &DeckCard<'_>, messages: MessageCatalog) -> CardSection {
        let head = card.head().into_owned();
        let keyword = head.trim_start_matches('.').to_ascii_lowercase();
        let written = self.written(card);
        let words = written.words();
        let (kind, fields, rest_label) = analysis_fields(&keyword, &words);
        let mut rows = Vec::new();
        let mut rest = Vec::new();
        for (at, word) in words.into_iter().enumerate() {
            match fields.get(at) {
                Some(field) => rows.push(CardRow::code(messages.text(*field), word)),
                None => rest.push(word),
            }
        }
        if !rest.is_empty() {
            rows.push(CardRow::code(messages.text(rest_label), rest.join(" ")));
        }
        rows.extend(written.pairs());
        CardSection {
            heading: messages.format(
                MessageId::NetlistDetailsHeading,
                &[("name", &head), ("kind", &messages.text(kind))],
            ),
            rows,
            used_by: None,
        }
    }

    /// An include card: the file it reads, and the section a `.lib` line
    /// selects.
    fn include_details(
        &self,
        card: &DeckCard<'_>,
        messages: MessageCatalog,
    ) -> Option<CardSection> {
        let include = self
            .deck
            .includes()
            .find(|include| include.card() == card.id())?;
        let mut rows = Vec::new();
        if let Some(section) = include.section() {
            rows.push(CardRow::code(
                messages.text(MessageId::NetlistDetailsSection),
                section,
            ));
        }
        let kind = if card.kind() == DeckCardKind::Library {
            MessageId::NetlistDetailsLibrary
        } else {
            MessageId::NetlistDetailsInclude
        };
        Some(CardSection {
            heading: messages.format(
                MessageId::NetlistDetailsHeading,
                &[("name", &include.path()), ("kind", &messages.text(kind))],
            ),
            rows,
            used_by: None,
        })
    }

    /// Any other dot card: what it writes, as written.
    fn directive_details(&self, card: &DeckCard<'_>, messages: MessageCatalog) -> CardSection {
        let written = self.written(card);
        let label = match card.kind() {
            DeckCardKind::Global => MessageId::NetlistDetailsNodes,
            DeckCardKind::Output => MessageId::NetlistDetailsSignals,
            _ => MessageId::NetlistDetailsWrittenAs,
        };
        let mut rows = Vec::new();
        let value = written.value_from(0);
        if !value.is_empty() {
            rows.push(CardRow::code(messages.text(label), value));
        }
        rows.extend(written.pairs());
        CardSection {
            heading: card.head().into_owned(),
            rows,
            used_by: None,
        }
    }
}

/// "dmod · diode model", from the model's name and the words of its card,
/// whose second is its type.
fn model_heading(name: &str, words: &[String], messages: MessageCatalog) -> String {
    let kind = words.get(1).map_or_else(
        || messages.text(MessageId::NetlistKindModel),
        |kind| match model_kind(kind) {
            Some(id) => messages.text(id),
            None => messages.format(MessageId::NetlistDetailsModelOf, &[("type", kind)]),
        },
    );
    messages.format(
        MessageId::NetlistDetailsHeading,
        &[("name", name), ("kind", &kind)],
    )
}

/// What an element of this letter is, in a word.
const fn device_kind(letter: char) -> MessageId {
    match letter.to_ascii_uppercase() {
        'R' => MessageId::NetlistDeviceResistor,
        'C' => MessageId::NetlistDeviceCapacitor,
        'L' => MessageId::NetlistDeviceInductor,
        'K' => MessageId::NetlistDeviceCoupling,
        'V' => MessageId::NetlistDeviceVoltageSource,
        'I' => MessageId::NetlistDeviceCurrentSource,
        'D' => MessageId::NetlistDeviceDiode,
        'Q' => MessageId::NetlistDeviceBipolar,
        'M' => MessageId::NetlistDeviceMosfet,
        'J' => MessageId::NetlistDeviceJfet,
        'Z' => MessageId::NetlistDeviceMesfet,
        'E' => MessageId::NetlistDeviceVcvs,
        'G' => MessageId::NetlistDeviceVccs,
        'F' => MessageId::NetlistDeviceCccs,
        'H' => MessageId::NetlistDeviceCcvs,
        'B' => MessageId::NetlistDeviceBehavioral,
        'S' => MessageId::NetlistDeviceSwitch,
        'W' => MessageId::NetlistDeviceCurrentSwitch,
        'T' | 'O' => MessageId::NetlistDeviceLine,
        _ => MessageId::NetlistDeviceOther,
    }
}

/// What a model of this type is, in words, for the types every simulator
/// shares; any other is named by its type.
fn model_kind(kind: &str) -> Option<MessageId> {
    Some(match kind.to_ascii_lowercase().as_str() {
        "d" => MessageId::NetlistModelDiode,
        "npn" => MessageId::NetlistModelNpn,
        "pnp" => MessageId::NetlistModelPnp,
        "nmos" => MessageId::NetlistModelNmos,
        "pmos" => MessageId::NetlistModelPmos,
        "njf" => MessageId::NetlistModelNjf,
        "pjf" => MessageId::NetlistModelPjf,
        "r" | "res" => MessageId::NetlistModelResistor,
        "c" | "cap" => MessageId::NetlistModelCapacitor,
        "l" | "ind" => MessageId::NetlistModelInductor,
        "sw" | "csw" => MessageId::NetlistModelSwitch,
        _ => return None,
    })
}

/// What an analysis of this keyword is, its positional fields in the order
/// its card writes them, and the label of what it writes past them.
fn analysis_fields(
    keyword: &str,
    words: &[String],
) -> (MessageId, &'static [MessageId], MessageId) {
    use MessageId::{
        NetlistDetailsFieldFrequency as FREQUENCY, NetlistDetailsFieldLargestStep as LARGEST,
        NetlistDetailsFieldOutput as OUTPUT, NetlistDetailsFieldPoints as POINTS,
        NetlistDetailsFieldSource as SOURCE, NetlistDetailsFieldStart as START,
        NetlistDetailsFieldStep as STEP, NetlistDetailsFieldStop as STOP,
        NetlistDetailsFieldSweep as SWEEP, NetlistDetailsOptions as OPTIONS,
    };
    let swept = words.first().is_some_and(|word| {
        ["lin", "dec", "oct"]
            .iter()
            .any(|sweep| word.eq_ignore_ascii_case(sweep))
    });
    match keyword {
        // A card with one field writes only where the run stops.
        "tran" if words.len() == 1 => (MessageId::NetlistAnalysisTransient, &[STOP], OPTIONS),
        "tran" => (
            MessageId::NetlistAnalysisTransient,
            &[STEP, STOP, START, LARGEST],
            OPTIONS,
        ),
        "ac" => (
            MessageId::NetlistAnalysisAc,
            &[SWEEP, POINTS, START, STOP],
            OPTIONS,
        ),
        "dc" if swept => (
            MessageId::NetlistAnalysisDc,
            &[SWEEP, SOURCE, START, STOP, POINTS],
            MessageId::NetlistDetailsSecondSweep,
        ),
        "dc" => (
            MessageId::NetlistAnalysisDc,
            &[SOURCE, START, STOP, STEP],
            MessageId::NetlistDetailsSecondSweep,
        ),
        "op" => (MessageId::NetlistAnalysisOperatingPoint, &[], OPTIONS),
        "noise" => (
            MessageId::NetlistAnalysisNoise,
            &[OUTPUT, SOURCE, SWEEP, POINTS, START, STOP],
            OPTIONS,
        ),
        "tf" => (
            MessageId::NetlistAnalysisTransfer,
            &[OUTPUT, SOURCE],
            OPTIONS,
        ),
        "sens" => (MessageId::NetlistAnalysisSensitivity, &[OUTPUT], OPTIONS),
        "four" | "fourier" => (
            MessageId::NetlistAnalysisFourier,
            &[FREQUENCY],
            MessageId::NetlistDetailsSignals,
        ),
        _ => (
            MessageId::NetlistAnalysisOther,
            &[],
            MessageId::NetlistDetailsWrittenAs,
        ),
    }
}

#[cfg(test)]
mod tests;
