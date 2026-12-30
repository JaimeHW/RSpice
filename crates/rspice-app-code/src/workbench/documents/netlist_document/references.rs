//! Find references and Rename for a deck: every place the engine's index of
//! the deck and its includes binds to the name under the caret, and the
//! edits renaming it makes.
//!
//! The places are the index's, never a search for the name's text: a read
//! the index binds to another definition of the same name is not one of
//! them. A rename refuses, and says where and why, rather than leave the
//! deck reading something else: a read of the name the index cannot bind
//! (inside a string, an expression it does not read, a `.control` block, a
//! longer name such as `x1.mid`, or bare on a card where it may name
//! something else), a file not open beside
//! the deck, or a new name a reader of the old one would already see.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use rspice_core::netlist::{
    DeckCard, DeckCardKind, DeckIndex, DeckNameAt, DeckSymbolKind, DeckToken, DeckTokenKind,
    OutputAnalysisKind,
};

use super::language::{NetlistProjectIndex, project_index_now};
use super::{
    Model, NetlistDocumentState, NetlistRoot, OwnedNetlistReplacement, canonical_root_document_in,
};
use crate::workbench::state::{ReferencesIn, SourceReferences};
use crate::workbench::{MessageCatalog, MessageId};

/// What a name under the caret names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DeckName {
    /// A definition, by its position among the index's symbols.
    Symbol(usize),
    /// A node, by its name and the scope it belongs to.
    Node { name: String, scope: usize },
}

/// One place a name is written: its file in the index and its bytes there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeckPlace {
    pub(crate) file: usize,
    pub(crate) span: Range<usize>,
}

/// The name under the caret, with the index that bound it and the texts the
/// index was built from, one to a file in the index's order.
#[derive(Debug, Clone)]
pub(crate) struct NameAtCaret {
    pub(crate) index: Arc<NetlistProjectIndex>,
    pub(crate) texts: Arc<[String]>,
    pub(crate) name: DeckName,
    /// The name as its definition writes it.
    pub(crate) written: String,
}

impl NameAtCaret {
    /// What the name is, in a word, and the same word heading a row.
    pub(crate) fn kind_words(&self) -> (MessageId, MessageId) {
        match &self.name {
            DeckName::Node { .. } => (MessageId::NetlistKindNode, MessageId::NetlistKindNodeLabel),
            DeckName::Symbol(symbol) => self.index.deck().symbol(*symbol).map_or(
                (MessageId::NetlistKindName, MessageId::NetlistKindNameLabel),
                |symbol| kind_words(symbol.kind()),
            ),
        }
    }

    /// Every place the name is written, in file and source order.
    pub(crate) fn places(&self) -> Vec<DeckPlace> {
        places(self.index.deck(), &self.texts, &self.name)
    }
}

/// What a definition of `kind` is, in a word, and the same word heading a
/// row.
pub(crate) const fn kind_words(kind: DeckSymbolKind) -> (MessageId, MessageId) {
    match kind {
        DeckSymbolKind::Parameter => (
            MessageId::NetlistKindParameter,
            MessageId::NetlistKindParameterLabel,
        ),
        DeckSymbolKind::Function => (
            MessageId::NetlistKindFunction,
            MessageId::NetlistKindFunctionLabel,
        ),
        DeckSymbolKind::Subcircuit => (
            MessageId::NetlistKindSubcircuit,
            MessageId::NetlistKindSubcircuitLabel,
        ),
        DeckSymbolKind::Model => (
            MessageId::NetlistKindModel,
            MessageId::NetlistKindModelLabel,
        ),
        DeckSymbolKind::Instance => (
            MessageId::NetlistKindDevice,
            MessageId::NetlistKindDeviceLabel,
        ),
    }
}

/// The texts `index` was built from, one to a file in its order, read from
/// the open deck and its includes, or the generated netlist and the files it
/// includes; `None` once any of them has changed.
fn indexed_texts(
    model: &Model,
    netlist: &NetlistDocumentState,
    index: &NetlistProjectIndex,
) -> Option<Arc<[String]>> {
    let root = index.root()?;
    let texts = (0..index.deck().files().len())
        .map(|file| file_text(model, netlist, root, index.file_dependency(file)))
        .collect::<Option<Vec<_>>>()?;
    let borrowed = texts.iter().map(String::as_str).collect::<Vec<_>>();
    index.indexed(&borrowed).then(|| texts.into())
}

/// The text of the open deck `deck`'s file `identity`, the deck itself for
/// `None`: for a file no tab holds, as the last check of the deck read it.
fn deck_text<'a>(
    netlist: &'a NetlistDocumentState,
    deck: crate::state::DeckId,
    identity: Option<&str>,
) -> Option<&'a crate::state::RevisedText> {
    netlist
        .decks
        .file(deck, identity)
        .map(|file| &file.text)
        .or_else(|| {
            netlist
                .decks
                .unopened_includes(deck)
                .find(|read| Some(read.key().as_str()) == identity)
                .map(|read| &read.text)
        })
}

/// The text of the file `identity` names under `root`, the root itself for
/// `None`.
fn file_text(
    model: &Model,
    netlist: &NetlistDocumentState,
    root: NetlistRoot,
    identity: Option<&str>,
) -> Option<String> {
    if root == NetlistRoot::Deck {
        let deck = netlist.front_deck()?.id;
        return deck_text(netlist, deck, identity).map(|text| text.as_str().to_owned());
    }
    let document = canonical_root_document_in(model, netlist, root)?;
    match identity {
        None => Some(document.source().to_owned()),
        Some(identity) => document
            .dependencies()
            .iter()
            .find(|dependency| dependency.locator().logical_identity() == identity)
            .and_then(crate::state::DependencyMetadata::source)
            .map(str::to_owned),
    }
}

/// The name under the caret of the source the editor shows, as the deck's
/// index binds it.
pub(crate) fn name_at_caret(
    model: &Model,
    netlist: &mut NetlistDocumentState,
    messages: MessageCatalog,
) -> Result<NameAtCaret, String> {
    let place_caret = || messages.text(MessageId::NetlistFollowPlaceCaret);
    let still_reading = || messages.text(MessageId::NetlistFollowStillReading);
    let index = project_index_now(model, netlist).ok_or_else(|| {
        if netlist.shown_language_off() {
            messages.text(MessageId::NetlistDeckLanguageOffShort)
        } else {
            messages.text(MessageId::NetlistFollowNoNames)
        }
    })?;
    let buffer = &model.simulation.source.netlist_content;
    let file = index
        .file_holding(netlist.front.include(), buffer)
        .ok_or_else(still_reading)?;
    let texts = indexed_texts(model, netlist, &index).ok_or_else(still_reading)?;
    let byte = buffer
        .char_indices()
        .nth(netlist.cursor_char_index)
        .map_or(buffer.len(), |(byte, _)| byte);
    let deck = index.deck();
    let name = match deck.name_at(file, byte) {
        Some(DeckNameAt::Definition(symbol)) => DeckName::Symbol(symbol),
        Some(DeckNameAt::Reference(reference)) => {
            let read = deck.reference(reference).ok_or_else(place_caret)?;
            DeckName::Symbol(read.target().ok_or_else(|| {
                messages.format(MessageId::NetlistFollowUndefined, &[("name", &read.name())])
            })?)
        }
        None => deck
            .node_at(file, byte)
            .map(|node| DeckName::Node {
                name: node.name().into_owned(),
                scope: node.scope(),
            })
            .ok_or_else(place_caret)?,
    };
    let written = match &name {
        DeckName::Symbol(symbol) => {
            let symbol = deck.symbol(*symbol).ok_or_else(place_caret)?;
            symbol.name().into_owned()
        }
        DeckName::Node { name, .. } => name.clone(),
    };
    Ok(NameAtCaret {
        index,
        texts,
        name,
        written,
    })
}

/// Every place `name` is written in the deck and its includes, in file and
/// source order: a definition and the reads the index binds to it, with the
/// `name=value` an instance of a subcircuit gives one of its parameters, a
/// parameter written bare as a value and a device whose quantity is asked
/// for; or every place a node of one scope is written.
fn places(deck: &DeckIndex, texts: &[String], name: &DeckName) -> Vec<DeckPlace> {
    let mut places = match name {
        DeckName::Node { name, scope } => deck
            .nodes()
            .filter(|node| node.scope() == *scope && node.name().eq_ignore_ascii_case(name))
            .map(|node| DeckPlace {
                file: node.file(),
                span: node.span(),
            })
            .collect::<Vec<_>>(),
        DeckName::Symbol(symbol) => {
            let Some(definition) = deck.symbol(*symbol) else {
                return Vec::new();
            };
            let mut places = std::iter::once(definition.location())
                .chain(deck.references_to(*symbol).map(|read| read.location()))
                .map(|location| DeckPlace {
                    file: location.file,
                    span: location.span,
                })
                .collect::<Vec<_>>();
            places.extend(instance_assignments(deck, texts, *symbol));
            places.extend(bare_values(deck, texts, *symbol));
            places.extend(device_quantities(deck, texts, *symbol));
            places
        }
    };
    places.sort_by_key(|place| (place.file, place.span.start, place.span.end));
    places.dedup();
    places
}

/// Where the instances of a subcircuit give the parameter `symbol` a value,
/// when `symbol` is one the subcircuit's header declares: `gain` in
/// `X1 a b amp gain=3`.
fn instance_assignments(deck: &DeckIndex, texts: &[String], symbol: usize) -> Vec<DeckPlace> {
    let Some(parameter) = deck.symbol(symbol) else {
        return Vec::new();
    };
    let name = parameter.name();
    let Some(subcircuit) = (parameter.kind() == DeckSymbolKind::Parameter)
        .then(|| deck.scope(parameter.scope())?.symbol())
        .flatten()
        .filter(|subcircuit| {
            deck.symbol(*subcircuit)
                .is_some_and(|subcircuit| subcircuit.card() == parameter.card())
        })
    else {
        return Vec::new();
    };
    deck.symbols()
        .filter(|instance| {
            instance.kind() == DeckSymbolKind::Instance && instance.target() == Some(subcircuit)
        })
        .flat_map(|instance| {
            let file = instance.file();
            let text = texts.get(file).map_or("", String::as_str);
            let tokens = deck.card_tokens(instance.card());
            tokens
                .windows(2)
                .filter(|pair| {
                    pair[0].kind == DeckTokenKind::Name
                        && pair[1].kind == DeckTokenKind::Equals
                        && text
                            .get(pair[0].span.clone())
                            .is_some_and(|written| written.eq_ignore_ascii_case(&name))
                })
                .map(|pair| DeckPlace {
                    file,
                    span: pair[0].span.clone(),
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Where the parameter `symbol` is written bare as a card's value: `tstop` in
/// `.tran 1u tstop`, `rload` in `R2 out 0 rload`. Only where nothing but a
/// parameter reads: on an analysis card, and as the value of a resistor, a
/// capacitor, an inductor or an independent source.
fn bare_values(deck: &DeckIndex, texts: &[String], symbol: usize) -> Vec<DeckPlace> {
    let Some(parameter) = deck
        .symbol(symbol)
        .filter(|symbol| symbol.kind() == DeckSymbolKind::Parameter)
    else {
        return Vec::new();
    };
    let name = parameter.name();
    let kind = Some(DeckSymbolKind::Parameter);
    let mut places = Vec::new();
    for card in deck.cards() {
        let file = card.file();
        let Some(text) = texts.get(file) else {
            continue;
        };
        let takes_a_value = match card.kind() {
            DeckCardKind::Analysis => true,
            DeckCardKind::Instance => card
                .head()
                .starts_with(['R', 'r', 'C', 'c', 'L', 'l', 'V', 'v', 'I', 'i']),
            _ => false,
        };
        // Its text first: most cards do not hold the name, and reading a
        // card's tokens costs more than looking.
        if !takes_a_value
            || text
                .get(card.bytes())
                .is_none_or(|written| words(written, &name).next().is_none())
            || deck.resolve(DeckSymbolKind::Parameter, &name, card.scope()) != Some(symbol)
        {
            continue;
        }
        let tokens = card.tokens();
        for (at, token) in tokens.iter().enumerate() {
            let start = token.span.start;
            if token.kind == DeckTokenKind::Name
                && text
                    .get(token.span.clone())
                    .is_some_and(|written| written.eq_ignore_ascii_case(&name))
                && deck.name_at(file, start).is_none()
                && deck.node_at(file, start).is_none()
                && may_name(deck, kind, &name, text, &card, &tokens, at)
            {
                places.push(DeckPlace {
                    file,
                    span: token.span.clone(),
                });
            }
        }
    }
    places
}

/// Where a card asks for a quantity of the device `symbol`: `m1` in
/// `.save @m1[id]`.
fn device_quantities(deck: &DeckIndex, texts: &[String], symbol: usize) -> Vec<DeckPlace> {
    let Some(device) = deck
        .symbol(symbol)
        .filter(|symbol| symbol.kind() == DeckSymbolKind::Instance)
    else {
        return Vec::new();
    };
    let name = device.name();
    let mut places = Vec::new();
    for card in deck.cards() {
        let file = card.file();
        let Some(text) = texts.get(file) else {
            continue;
        };
        if card.kind() == DeckCardKind::Control
            || !text
                .get(card.bytes())
                .is_some_and(|written| written.contains('@'))
            || deck.resolve(DeckSymbolKind::Instance, &name, card.scope()) != Some(symbol)
        {
            continue;
        }
        places.extend(
            card.tokens()
                .into_iter()
                .filter(|token| {
                    token.kind == DeckTokenKind::Name
                        && text[..token.span.start].ends_with('@')
                        && text
                            .get(token.span.clone())
                            .is_some_and(|written| written.eq_ignore_ascii_case(&name))
                })
                .map(|token| DeckPlace {
                    file,
                    span: token.span,
                }),
        );
    }
    places
}

/// The physical line of `text` that `byte` is on, without its line break.
fn line_holding(text: &str, byte: usize) -> (Range<usize>, &str) {
    let start = text
        .get(..byte)
        .and_then(|before| before.rfind('\n'))
        .map_or(0, |newline| newline + 1);
    let end = text[start..].find('\n').map_or(text.len(), |at| start + at);
    let line = &text[start..end];
    (start..end, line.strip_suffix('\r').unwrap_or(line))
}

/// One row of the References page for each place `caret` names, each
/// under the name the page gives its file.
pub(crate) fn reference_rows(
    caret: &NameAtCaret,
    messages: MessageCatalog,
) -> Vec<crate::workbench::state::SourceReference> {
    let deck = caret.index.deck();
    caret
        .places()
        .into_iter()
        .map(|place| {
            let text = caret.texts.get(place.file).map_or("", String::as_str);
            let start = place.span.start;
            // The index knows the lines: none is counted from the top.
            let (on, written) = line_holding(text, start);
            crate::workbench::state::SourceReference {
                logical_path: caret.index.file_name(place.file, messages).into_owned(),
                include: caret.index.file_dependency(place.file).map(str::to_owned),
                line: deck.line_of(place.file, start).unwrap_or(1),
                column: text
                    .get(on.start..start)
                    .map_or(1, |before| before.chars().count() + 1),
                text: written.trim().to_owned(),
            }
        })
        .collect()
}

/// A rename the reader is writing: the name, and the new name as it stands
/// with what renaming to it would do, worked out once for each new name.
#[derive(Debug, Clone)]
pub(crate) struct DeckRename {
    pub(crate) caret: NameAtCaret,
    pub(crate) replacement: String,
    /// Why the last rename asked for did not happen.
    pub(crate) error: Option<String>,
    /// The revision of the deck the name was read from.
    revision: Option<u64>,
    /// The includes open beside the deck, which a rename may change.
    writable: Vec<String>,
    planned: Option<(String, Result<RenamePlan, String>)>,
    /// Every place the name is written, and the first that names it where
    /// Rename cannot follow, worked out once a new name is planned: they do
    /// not depend on it.
    found: Option<FoundPlaces>,
    /// How far a rename of the name reaches: its places and the files they
    /// sit in, whatever the new name.
    pub(crate) reach: (usize, usize),
    /// The catalogue its refusals and receipt are written from.
    messages: MessageCatalog,
}

/// Where a name is written, and the first read of it Rename cannot follow.
type FoundPlaces = (Vec<DeckPlace>, Option<(usize, usize, MessageId)>);

/// What a rename does: how many places it rewrites, and the new text of
/// each file it changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RenamePlan {
    /// How many places it rewrites.
    pub(crate) places: usize,
    /// Each file it changes, by its position in the index, with its new text
    /// and how many of its lines change.
    files: BTreeMap<usize, (String, usize)>,
}

impl RenamePlan {
    /// How many files it changes.
    pub(crate) fn file_count(&self) -> usize {
        self.files.len()
    }
}

impl DeckRename {
    /// Rename the name under the caret of the deck the editor shows.
    pub(crate) fn at_caret(
        model: &Model,
        netlist: &mut NetlistDocumentState,
        messages: MessageCatalog,
    ) -> Result<Self, String> {
        if netlist.front.root_kind() != NetlistRoot::Deck {
            return Err(messages.text(MessageId::NetlistRenameGeneratedDeck));
        }
        let caret = name_at_caret(model, netlist, messages)?;
        let replacement = caret.written.clone();
        let places = caret.places();
        let files = places
            .iter()
            .map(|place| place.file)
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        let writable = netlist
            .front_deck()
            .into_iter()
            .flat_map(|deck| {
                netlist
                    .decks
                    .read_by(deck.id)
                    .map(super::super::deck_files::OpenFile::key)
            })
            .collect();
        Ok(Self {
            caret,
            replacement,
            error: None,
            revision: deck_revision(model, netlist),
            writable,
            planned: None,
            found: None,
            reach: (places.len(), files),
            messages,
        })
    }

    /// Whether the deck is still the one the name was read from.
    pub(crate) fn is_current(&self, model: &Model, netlist: &NetlistDocumentState) -> bool {
        deck_revision(model, netlist) == self.revision
    }

    /// The new name as written, without the space around it.
    pub(crate) fn new_name(&self) -> &str {
        self.replacement.trim()
    }

    /// Whether the new name is the old one.
    pub(crate) fn unchanged(&self) -> bool {
        self.new_name().is_empty() || self.new_name() == self.caret.written
    }

    /// What renaming to the new name does, or why it refuses.
    pub(crate) fn plan(&mut self) -> &Result<RenamePlan, String> {
        let new_name = self.new_name().to_owned();
        if self
            .planned
            .as_ref()
            .is_some_and(|(planned, _)| *planned != new_name)
        {
            self.planned = None;
        }
        let caret = &self.caret;
        let writable = &self.writable;
        let messages = self.messages;
        let found = self.found.get_or_insert_with(|| {
            let places = caret.places();
            let unbound = unbound_read(caret, &places);
            (places, unbound)
        });
        &self
            .planned
            .get_or_insert_with(|| {
                let plan = plan(caret, found, &new_name, messages, |identity| {
                    writable.iter().any(|open| open == identity)
                });
                (new_name.clone(), plan)
            })
            .1
    }
}

/// Whether `name` is one a deck reads as a single name.
fn readable_name(name: &str, node: bool) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|c| c.is_whitespace() || "(){}[]=,;'\"*$".contains(c))
        && (node || !name.starts_with(|first: char| first.is_ascii_digit() || first == '.'))
}

/// Whether an expression reads `name`, called when `function`, as one name of
/// its own, which only the deck gives a meaning: not an operator between two
/// names, and not a constant, a quantity or a function of the simulator's,
/// which a definition of that name would not reach.
fn free_in_expressions(name: &str, function: bool) -> Result<(), MessageId> {
    use rspice_core::netlist::ParamContext;
    use rspice_core::netlist::expr::{
        ExprError, behavioral_expression_references_runtime_quantity, eval_expression,
    };
    let read = if function {
        format!("{name}(1)")
    } else {
        name.to_owned()
    };
    match eval_expression(&read, &ParamContext::new()) {
        Err(ExprError::UndefinedParam(found) | ExprError::UnknownFunction(found)) => {
            if !found.eq_ignore_ascii_case(name) {
                Err(MessageId::NetlistRenameNotOneName)
            } else if behavioral_expression_references_runtime_quantity(&read) {
                Err(MessageId::NetlistRenameSimulatorsName)
            } else {
                Ok(())
            }
        }
        Err(
            ExprError::UnexpectedChar(_)
            | ExprError::TrailingInput(_)
            | ExprError::InvalidNumber(_)
            | ExprError::MissingCloseParen
            | ExprError::MissingCloseQuote,
        ) => Err(MessageId::NetlistRenameNotOneName),
        _ => Err(MessageId::NetlistRenameSimulatorsName),
    }
}

/// What renaming the name `caret` names to `new_name` does, or why it
/// refuses; `writable` says whether the project writes an include.
fn plan(
    caret: &NameAtCaret,
    (places, unbound): &FoundPlaces,
    new_name: &str,
    messages: MessageCatalog,
    writable: impl Fn(&str) -> bool,
) -> Result<RenamePlan, String> {
    let old = caret.written.as_str();
    let where_ = |file: usize, byte: usize| {
        let line = caret.index.deck().line_of(file, byte).unwrap_or(1);
        messages.format(
            MessageId::NetlistSymbolPlace,
            &[
                ("file", &caret.index.file_name(file, messages)),
                ("line", &line.to_string()),
            ],
        )
    };
    let node = matches!(caret.name, DeckName::Node { .. });
    if node && (old == "0" || old.eq_ignore_ascii_case("gnd")) {
        return Err(messages.text(MessageId::NetlistRenameGround));
    }
    if !readable_name(new_name, node) {
        return Err(messages.format(
            if node {
                MessageId::NetlistRenameUnreadableNode
            } else {
                MessageId::NetlistRenameUnreadableName
            },
            &[
                ("name", new_name),
                ("characters", "( ) { } [ ] = , ; ' \" * $"),
            ],
        ));
    }
    // A node renamed to ground is joined to it.
    if node && rspice_design::schematic::ground_names::is_ground_reference(new_name) {
        return Err(messages.format(MessageId::NetlistRenameToGround, &[("name", new_name)]));
    }
    if let DeckName::Symbol(symbol) = &caret.name
        && let Some(function) = match caret.index.deck().symbol(*symbol).map(|named| named.kind()) {
            Some(DeckSymbolKind::Parameter) => Some(false),
            Some(DeckSymbolKind::Function) => Some(true),
            _ => None,
        }
        && let Err(refusal) = free_in_expressions(new_name, function)
    {
        return Err(messages.format(refusal, &[("name", new_name)]));
    }
    // SPICE knows a resistor from a capacitor by the name's first letter.
    let first = |name: &str| {
        name.chars()
            .next()
            .map(|letter| letter.to_ascii_uppercase())
    };
    if let DeckName::Symbol(symbol) = &caret.name
        && let Some(device) = caret.index.deck().symbol(*symbol)
        && device.kind() == DeckSymbolKind::Instance
        && let Some(letter) = first(old).filter(|letter| Some(*letter) != first(new_name))
        && !caret
            .index
            .deck()
            .reads_spectre(device.file(), device.location().line)
    {
        return Err(messages.format(
            MessageId::NetlistRenameDeviceLetter,
            &[("old", old), ("letter", &letter.to_string())],
        ));
    }
    if let Some(collision) = collision(caret, new_name, places) {
        let (file, byte, kind) = collision;
        return Err(messages.format(
            MessageId::NetlistRenameCollision,
            &[
                ("name", new_name),
                ("kind", &messages.text(kind)),
                ("old", old),
                ("place", &where_(file, byte)),
            ],
        ));
    }
    for file in places.iter().map(|place| place.file) {
        if let Some(identity) = caret.index.file_dependency(file)
            && !writable(identity)
        {
            return Err(messages.format(
                MessageId::NetlistRenameIncludeNotOpen,
                &[
                    ("file", &caret.index.file_name(file, messages)),
                    ("old", old),
                ],
            ));
        }
    }
    if let Some((file, byte, inside)) = *unbound {
        return Err(messages.format(
            MessageId::NetlistRenameUnbound,
            &[
                ("place", &where_(file, byte)),
                ("old", old),
                ("inside", &messages.text(inside)),
            ],
        ));
    }

    let mut files = BTreeMap::new();
    let mut by_file = BTreeMap::<usize, Vec<&DeckPlace>>::new();
    for place in places {
        by_file.entry(place.file).or_default().push(place);
    }
    for (file, in_file) in by_file {
        let text = caret.texts.get(file).map_or("", String::as_str);
        let mut renamed = String::with_capacity(text.len() + in_file.len() * new_name.len());
        let mut from = 0;
        for place in &in_file {
            renamed.push_str(&text[from..place.span.start]);
            renamed.push_str(new_name);
            from = place.span.end;
        }
        renamed.push_str(&text[from..]);
        let lines = in_file
            .iter()
            .map(|place| line_holding(text, place.span.start).0.start)
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        files.insert(file, (renamed, lines));
    }
    Ok(RenamePlan {
        places: places.len(),
        files,
    })
}

/// A definition of `new_name` a reader of the name `caret` names already
/// sees, as its file, byte and kind word: renaming would hand that reader
/// the other definition.
fn collision(
    caret: &NameAtCaret,
    new_name: &str,
    places: &[DeckPlace],
) -> Option<(usize, usize, MessageId)> {
    let deck = caret.index.deck();
    match &caret.name {
        DeckName::Node { name, scope } => deck
            .nodes()
            .find(|node| {
                let written = node.name();
                written.eq_ignore_ascii_case(new_name)
                    && !written.eq_ignore_ascii_case(name)
                    && (node.scope() == *scope || node.card_kind() == DeckCardKind::Global)
            })
            .map(|node| (node.file(), node.span().start, MessageId::NetlistKindNode)),
        DeckName::Symbol(symbol) => {
            let definition = deck.symbol(*symbol)?;
            // An instance reads its master as a subcircuit, else a model.
            let kinds: &[DeckSymbolKind] = match definition.kind() {
                DeckSymbolKind::Subcircuit | DeckSymbolKind::Model => {
                    &[DeckSymbolKind::Subcircuit, DeckSymbolKind::Model]
                }
                DeckSymbolKind::Parameter => &[DeckSymbolKind::Parameter],
                DeckSymbolKind::Function => &[DeckSymbolKind::Function],
                DeckSymbolKind::Instance => &[DeckSymbolKind::Instance],
            };
            let scopes = std::iter::once(definition.scope())
                .chain(deck.references_to(*symbol).map(|read| read.scope()))
                .chain(places.iter().filter_map(|place| {
                    let line = deck.line_of(place.file, place.span.start)?;
                    Some(deck.scope_on_line(place.file, line))
                }))
                .collect::<std::collections::BTreeSet<_>>();
            scopes.into_iter().find_map(|scope| {
                kinds.iter().find_map(|kind| {
                    let other = deck.resolve(*kind, new_name, scope)?;
                    let other = deck.symbol(other).filter(|_| other != *symbol)?;
                    Some((other.file(), other.span().start, kind_words(other.kind()).0))
                })
            })
        }
    }
}

/// A read of the name `caret` names that the index binds to nothing it knows,
/// outside `places`: inside a string, an expression it does not read, a
/// `.control` block or a longer name, or bare on a card. Its file, byte, and
/// where it is, in words.
fn unbound_read(caret: &NameAtCaret, places: &[DeckPlace]) -> Option<(usize, usize, MessageId)> {
    let deck = caret.index.deck();
    let texts = &caret.texts;
    let name = caret.written.as_str();
    let (kind, scope) = match &caret.name {
        DeckName::Node { scope, .. } => (None, *scope),
        DeckName::Symbol(symbol) => {
            let symbol = deck.symbol(*symbol)?;
            (Some(symbol.kind()), symbol.scope())
        }
    };
    let device = match caret.name {
        DeckName::Symbol(symbol) if kind == Some(DeckSymbolKind::Instance) => Some(symbol),
        _ => None,
    };
    // A word starts at `byte`, so a name the index knows covers it when one
    // is written over it at all.
    let place_at = |file: usize, byte: usize| {
        let after = places.partition_point(|place| (place.file, place.span.start) <= (file, byte));
        after
            .checked_sub(1)
            .map(|at| &places[at])
            .filter(|place| place.file == file && place.span.contains(&byte))
    };
    let known = |file: usize, byte: usize| {
        place_at(file, byte).is_some()
            || deck.name_at(file, byte).is_some()
            || deck.node_at(file, byte).is_some()
    };
    for card in deck.cards() {
        let file = card.file();
        let Some(text) = texts.get(file) else {
            continue;
        };
        match card.kind() {
            DeckCardKind::Title | DeckCardKind::Include | DeckCardKind::Library => {}
            DeckCardKind::Control => {
                let (start, _) = line_holding(text, card.location().span.start);
                let mut end = start.start;
                for _ in card.lines() {
                    end = text[end..].find('\n').map_or(text.len(), |at| end + at + 1);
                }
                if let Some(at) = words(&text[start.start..end], name).next() {
                    return Some((file, start.start + at, MessageId::NetlistInsideControl));
                }
            }
            _ => {
                let tokens = card.tokens();
                for (at, token) in tokens.iter().enumerate() {
                    let Some(written) = text.get(token.span.clone()) else {
                        continue;
                    };
                    let start = token.span.start;
                    // A string is text, whatever reads it: a word in it may
                    // be the name or only look like it.
                    let found = match token.kind {
                        DeckTokenKind::String => words(written, name)
                            .next()
                            .map(|at| (at, MessageId::NetlistInsideString)),
                        DeckTokenKind::Expression => words(written, name)
                            .find(|at| !known(file, start + at))
                            .map(|at| (at, MessageId::NetlistInsideExpression)),
                        DeckTokenKind::Name => {
                            let bound = known(file, start);
                            let in_places = place_at(file, start)
                                .is_some_and(|place| place.span.start == start);
                            let read =
                                matches!(deck.name_at(file, start), Some(DeckNameAt::Reference(_)));
                            (written.eq_ignore_ascii_case(name)
                                && (names_two_things(deck, kind, name, &card, in_places, read)
                                    || !bound
                                        && may_name(deck, kind, name, text, &card, &tokens, at)))
                            .then_some((0, MessageId::NetlistAsPlainWord))
                        }
                        _ => None,
                    };
                    let found = found.or_else(|| {
                        matches!(token.kind, DeckTokenKind::Name | DeckTokenKind::Expression)
                            .then(|| {
                                longer_names(written, name).find(|(_, path)| {
                                    scope_through(deck, path, card.scope()) == Some(scope)
                                        || kind == Some(DeckSymbolKind::Model)
                                            && path.eq_ignore_ascii_case("ako")
                                })
                            })
                            .flatten()
                            .map(|(at, _)| at)
                            .or_else(|| {
                                starts_longer_name(deck, device?, written, name, card.scope())
                            })
                            .map(|at| (at, MessageId::NetlistInsideLongerName))
                    });
                    if let Some((at, inside)) = found {
                        return Some((file, start + at, inside));
                    }
                }
            }
        }
    }
    None
}

/// Whether the word `tokens[at]` of `card`, written as the name `name` of
/// something of `kind` (a node for `None`) and bound to nothing the index
/// knows, may name it: it is no word of the card's own, and nothing else of
/// the name is read there, a device or, for a device, a parameter.
fn may_name(
    deck: &DeckIndex,
    kind: Option<DeckSymbolKind>,
    name: &str,
    text: &str,
    card: &DeckCard<'_>,
    tokens: &[DeckToken],
    at: usize,
) -> bool {
    let next = tokens.get(at + 1);
    let called = next.is_some_and(|next| text.get(next.span.clone()) == Some("("));
    let assigned = card.kind() != DeckCardKind::Conditional
        && next.is_some_and(|next| next.kind == DeckTokenKind::Equals);
    let form_fits = match kind {
        Some(DeckSymbolKind::Function) => called,
        None | Some(DeckSymbolKind::Parameter) => !called,
        // An element reads the devices it names by their place.
        Some(DeckSymbolKind::Instance) => card.kind() != DeckCardKind::Instance,
        Some(_) => true,
    };
    let of_the_card = match card.kind() {
        DeckCardKind::Option | DeckCardKind::LibrarySection | DeckCardKind::EndLibrarySection => {
            true
        }
        // `.model nch nmos`: the type.
        DeckCardKind::Model => at == 2,
        // `.meas tran peak max v(out)`: the measurement's own name.
        DeckCardKind::Measurement => {
            let after_an_analysis = tokens
                .get(1)
                .and_then(|token| text.get(token.span.clone()))
                .is_some_and(|word| OutputAnalysisKind::from_keyword(word).is_some());
            at <= 1 + usize::from(after_an_analysis)
        }
        // `.func gain(x) {x*2}`: the formals.
        DeckCardKind::Function => !tokens[..at]
            .iter()
            .any(|token| text.get(token.span.clone()) == Some(")")),
        _ => false,
    };
    form_fits
        && !assigned
        && !of_the_card
        && !CARD_WORDS
            .iter()
            .any(|word| word.eq_ignore_ascii_case(name))
        && deck
            .resolve(
                if kind == Some(DeckSymbolKind::Instance) {
                    DeckSymbolKind::Parameter
                } else {
                    DeckSymbolKind::Instance
                },
                name,
                card.scope(),
            )
            .is_none()
}

/// The words a card reads as its own where a name could stand.
const CARD_WORDS: &[&str] = &[
    "ac", "all", "am", "avg", "cross", "cur", "data", "dc", "dec", "deriv", "exp", "fall", "find",
    "freq", "from", "integ", "laplace", "lin", "list", "max", "min", "model", "noise", "oct",
    "off", "on", "op", "param", "params", "pol", "poly", "pp", "pulse", "pwl", "pz", "rise", "rms",
    "sffm", "sin", "sp", "startup", "steady", "table", "targ", "temp", "to", "tran", "trig", "uic",
    "value", "vol", "when", "zer",
];

/// Whether an output card lists the name bare and the deck has both a node
/// and a parameter of it: the simulator prints the node, and the index binds
/// the parameter. `in_places` and `read` say whether the word is one of the
/// name's places and whether the index binds it as a read.
fn names_two_things(
    deck: &DeckIndex,
    kind: Option<DeckSymbolKind>,
    name: &str,
    card: &DeckCard<'_>,
    in_places: bool,
    read: bool,
) -> bool {
    card.kind() == DeckCardKind::Output
        && match kind {
            None => {
                !in_places
                    && read
                    && deck
                        .resolve(DeckSymbolKind::Parameter, name, card.scope())
                        .is_some()
            }
            Some(DeckSymbolKind::Parameter) => {
                in_places
                    && deck
                        .nodes()
                        .any(|node| node.name().eq_ignore_ascii_case(name))
            }
            Some(_) => false,
        }
}

/// The scope the instances `path` names one inside the other (`x1.x2`) open,
/// as a card in `scope` sees them.
fn scope_through(deck: &DeckIndex, path: &str, scope: usize) -> Option<usize> {
    path.split(['.', ':']).try_fold(scope, |scope, instance| {
        let instance = deck.resolve(DeckSymbolKind::Instance, instance, scope)?;
        let of = deck.symbol(instance)?.target()?;
        deck.symbol(of)?.opens()
    })
}

/// Where `text`, on a card in `scope`, holds a longer name the device
/// `device`, called `name`, opens or stands inside: `x1` in `x1.mid` and
/// `v(x2.x1.mid)`, `v1` in `v1#branch` and `m1` in `m1:id`.
fn starts_longer_name(
    deck: &DeckIndex,
    device: usize,
    text: &str,
    name: &str,
    scope: usize,
) -> Option<usize> {
    let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | ':' | '#');
    let of = deck.symbol(device)?.scope();
    let lower = text.to_ascii_lowercase();
    lower
        .match_indices(&name.to_ascii_lowercase())
        .map(|(at, _)| at)
        .find(|at| {
            let mut after = text[at + name.len()..].chars();
            if !after
                .next()
                .is_some_and(|next| matches!(next, '.' | ':' | '#'))
                || !after.next().is_some_and(part)
            {
                return false;
            }
            let start = text[..*at].rfind(|c: char| !part(c)).map_or(0, |last| {
                last + text[last..].chars().next().map_or(1, char::len_utf8)
            });
            match &text[start..*at] {
                "" => deck.resolve(DeckSymbolKind::Instance, name, scope) == Some(device),
                path => path
                    .strip_suffix(['.', ':'])
                    .is_some_and(|path| scope_through(deck, path, scope) == Some(of)),
            }
        })
}

/// Each longer name in `text` that ends in `name`, as `x1.mid` ends in
/// `mid`: the byte `name` starts at, and what is written before it.
fn longer_names<'a>(text: &'a str, name: &str) -> impl Iterator<Item = (usize, &'a str)> {
    let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | ':' | '#');
    let ends = text
        .to_ascii_lowercase()
        .match_indices(&name.to_ascii_lowercase())
        .map(|(at, found)| (at, at + found.len()))
        .collect::<Vec<_>>();
    ends.into_iter().filter_map(move |(at, end)| {
        let before = text[..at].strip_suffix(['.', ':'])?;
        if text[end..].starts_with(part) {
            return None;
        }
        let path = before.rfind(|c: char| !part(c)).map_or(0, |last| {
            last + before[last..].chars().next().map_or(1, char::len_utf8)
        });
        (path < before.len()).then(|| (at, &before[path..]))
    })
}

/// The bytes of `text` each whole-word `name` starts at, ignoring case. A
/// word runs over letters, digits, `_` and `.`.
fn words<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
    let part = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
    let lower = text.to_ascii_lowercase();
    let wanted = name.to_ascii_lowercase();
    let starts = lower
        .match_indices(&wanted)
        .map(|(at, _)| at)
        .collect::<Vec<_>>();
    starts.into_iter().filter(move |at| {
        let before = text[..*at].chars().next_back();
        let after = text[at + name.len()..].chars().next();
        !before.is_some_and(part) && !after.is_some_and(part)
    })
}

/// The edits a rename makes, one to a file it changes.
pub(crate) fn replacements(caret: &NameAtCaret, plan: &RenamePlan) -> Vec<OwnedNetlistReplacement> {
    plan.files
        .iter()
        .filter_map(|(file, (renamed, count))| {
            let original = caret.texts.get(*file)?;
            let count = *count;
            Some(match caret.index.file_dependency(*file) {
                None => OwnedNetlistReplacement::root(original, renamed.clone(), count),
                Some(identity) => {
                    OwnedNetlistReplacement::dependency(identity, original, renamed.clone(), count)
                }
            })
        })
        .collect()
}

/// Whether the texts the rename was planned over are still the deck's.
pub(crate) fn still_current(
    model: &Model,
    netlist: &NetlistDocumentState,
    caret: &NameAtCaret,
) -> bool {
    indexed_texts(model, netlist, &caret.index).is_some_and(|texts| texts == caret.texts)
}

/// The revision of the deck the editor's names are read from: the editor's
/// of the open deck's text, or the generated netlist's own.
fn deck_revision(model: &Model, netlist: &NetlistDocumentState) -> Option<u64> {
    let root = netlist.front.root_kind();
    if root == NetlistRoot::Deck {
        return netlist.front_deck().map(|_| netlist.revision);
    }
    canonical_root_document_in(model, netlist, root).map(|document| document.revision().get())
}

/// Find references: every place the name under the caret is written, one
/// row each on the References page, which comes forward; and the count, in
/// words, for the status bar.
pub(crate) fn find_references(
    model: &Model,
    netlist: &mut NetlistDocumentState,
    workbench: &mut crate::workbench::state::WorkbenchSession,
) -> Result<String, String> {
    let messages = workbench.messages();
    let caret = name_at_caret(model, netlist, messages)?;
    let rows = reference_rows(&caret, messages);
    let files = rows
        .iter()
        .map(|row| row.logical_path.as_str())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let count = rows.len();
    let name = caret.written.clone();
    let root = netlist.front.root_kind();
    let deck = netlist
        .front_deck()
        .filter(|_| root == NetlistRoot::Deck)
        .map(|deck| deck.id);
    workbench.show_references(if let Some(deck) = deck {
        let texts = (0..caret.index.deck().files().len())
            .filter_map(|file| {
                let identity = caret.index.file_dependency(file);
                deck_text(netlist, deck, identity)
                    .map(|text| (identity.map(str::to_owned), text.clone()))
            })
            .collect();
        SourceReferences::deck(name, deck, texts, rows)
    } else {
        let revision = canonical_root_document_in(model, netlist, root)
            .map(|document| document.revision().get())
            .unwrap_or_default();
        SourceReferences::generated(name, revision, rows)
    });
    Ok(messages.format(
        MessageId::NetlistReferencesFound,
        &[
            ("kind", &messages.text(caret.kind_words().1)),
            ("name", &caret.written),
            (
                "places",
                &messages.counted(count, MessageId::CountOnePlace, MessageId::CountPlaces),
            ),
            (
                "files",
                &messages.counted(files, MessageId::CountOneFile, MessageId::CountFiles),
            ),
        ],
    ))
}

/// Say on the References page when a file its list was read from has changed
/// since. Another deck in front, or an include opened on a tab, changes none:
/// a text read again and found the same is the same.
pub(crate) fn settle_deck_references(
    model: &Model,
    netlist: &NetlistDocumentState,
    workbench: &mut crate::workbench::state::WorkbenchSession,
) {
    let Some(list) = workbench
        .source_references
        .as_mut()
        .filter(|list| !list.stale)
    else {
        return;
    };
    list.stale = match list.source {
        ReferencesIn::Bundle(_) => return,
        ReferencesIn::Deck(deck) => list.texts.iter_mut().any(|(identity, listed)| {
            let Some(now) = deck_text(netlist, deck, identity.as_deref()) else {
                // The deck was closed, or its files are being read again.
                return false;
            };
            if now.revision() == listed.revision() {
                return false;
            }
            let same = now == &*listed;
            if same {
                // One look at the text answers for this revision.
                *listed = now.clone();
            }
            !same
        }),
        ReferencesIn::GeneratedNetlist => {
            canonical_root_document_in(model, netlist, NetlistRoot::Generated)
                .is_none_or(|document| document.revision().get() != list.revision)
        }
    };
}

/// Rename the name the open rename names to its new name, as one change
/// that Undo takes back in every file at once. The words for the status bar.
pub(crate) fn commit_rename(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    rename: &mut DeckRename,
) -> Result<String, String> {
    let messages = rename.messages;
    if !rename.is_current(model, netlist) || !still_current(model, netlist, &rename.caret) {
        return Err(messages.text(MessageId::SourceRenameDeckChanged));
    }
    let new_name = rename.new_name().to_owned();
    let old = rename.caret.written.clone();
    let plan = rename.plan().clone()?;
    let replacements = replacements(&rename.caret, &plan);
    super::replace_deck_files_as(
        model,
        netlist,
        replacements,
        messages.format(
            MessageId::NetlistRenameStep,
            &[("old", &old), ("new", &new_name)],
        ),
        messages,
    )?;
    Ok(messages.format(
        MessageId::NetlistRenamed,
        &[
            ("old", &old),
            ("new", &new_name),
            (
                "places",
                &messages.counted(
                    plan.places,
                    MessageId::CountOnePlace,
                    MessageId::CountPlaces,
                ),
            ),
            (
                "files",
                &messages.counted(
                    plan.file_count(),
                    MessageId::CountOneFile,
                    MessageId::CountFiles,
                ),
            ),
        ],
    ))
}

/// Open the open deck `deck`, or the generated netlist with none, at
/// `place`: the file an include's identity names, or the deck itself, and
/// the one-based line and column there, with the caret on it.
pub fn open_deck_place(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut std::collections::HashSet<crate::workbench::state::WorkspaceDocumentId>,
    workbench: &mut crate::workbench::state::WorkbenchSession,
    deck: Option<crate::state::DeckId>,
    (include, line, column): (Option<&str>, usize, usize),
) -> Result<(), String> {
    let messages = workbench.messages();
    if let Some(refusal) = super::deck_place_refusal(model, netlist, deck, include, messages) {
        return Err(refusal);
    }
    let root = match deck {
        Some(deck) => {
            if netlist.front_deck_id() != Some(deck) {
                crate::workbench::documents::deck_files::show_deck(model, netlist, deck);
            }
            NetlistRoot::Deck
        }
        None => NetlistRoot::Generated,
    };
    super::language::open_project_location_in(
        model,
        netlist,
        open_documents,
        &super::language::ProjectSourceLocation {
            root,
            dependency_identity: include.map(str::to_owned),
            line,
            column,
        },
        messages,
    )?;
    netlist.requested_column = Some(column);
    netlist.keyboard_wanted = true;
    workbench.activate(crate::workbench::state::Workspace::Netlist);
    Ok(())
}

#[cfg(test)]
mod tests;
