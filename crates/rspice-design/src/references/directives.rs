//! Net names in the SPICE directives written on a drawing.
//!
//! A directive's cards name nets as the deck does, bare in an element card
//! and an `.ic`, and in a `V(...)` anywhere else. The engine's own index of
//! the cards says which words are nets, so a value, a comment or a node of a
//! subcircuit the note defines is none.

use std::ops::Range;

use rspice_core_netlist::netlist::{DeckIndex, DeckIndexSource, DeckSymbolKind, SourceKind};

use super::PathMappings;
use super::probe_rewrite::spliced;
use super::written_names::{SEPARATORS, WrittenNames, moved_node};
use crate::schematic::design_note::{DesignNote, DesignNoteKind};

fn index(text: &str) -> DeckIndex {
    DeckIndex::build(&[DeckIndexSource::copied(
        "directive",
        text,
        SourceKind::Included,
    )])
}

/// Each net the cards of `text` name in the drawing's own scope, and where.
fn named_nets(text: &str) -> Vec<(Range<usize>, String)> {
    let deck = index(text);
    let mut nets = (deck.nodes())
        .filter(|node| node.scope() == 0)
        .map(|node| (node.span(), node.name().into_owned()))
        .collect::<Vec<_>>();
    nets.sort_by_key(|(span, _)| span.start);
    nets.dedup_by_key(|(span, _)| span.start);
    nets
}

fn directives(notes: &[DesignNote]) -> impl Iterator<Item = &DesignNote> {
    notes
        .iter()
        .filter(|note| note.kind == DesignNoteKind::SpiceDirective)
}

/// `notes` with the nets their directives name moved as `paths` moves them,
/// each path from their drawing down; `None` when they name none that moves.
#[must_use]
pub fn follow_nets_in_directives(
    notes: &[DesignNote],
    paths: &PathMappings,
) -> Option<Vec<DesignNote>> {
    let moved = |note: &DesignNote| {
        let edits = named_nets(&note.text).into_iter();
        let edits = edits.filter_map(|(span, name)| Some((span, moved_node(&name, paths)?)));
        spliced(&note.text, edits.collect())
    };
    let moved = directives(notes)
        .filter_map(|note| Some((note.id, moved(note)?)))
        .collect::<Vec<_>>();
    if moved.is_empty() {
        return None;
    }
    let mut notes = notes.to_vec();
    for (id, text) in moved {
        if let Some(note) = notes.iter_mut().find(|note| note.id == id) {
            note.text = text;
        }
    }
    Some(notes)
}

/// Each directive among `notes` that names a net or a part `names` renames,
/// by the line it is read on, with the first such name.
#[must_use]
pub fn directives_reading(notes: &[DesignNote], names: &WrittenNames) -> Vec<(String, String)> {
    let reading = |note: &DesignNote| {
        let deck = index(&note.text);
        let nets = (deck.nodes())
            .filter(|node| node.scope() == 0 && names.renames_net(&node.name()))
            .map(|node| (node.span().start, node.name().into_owned()));
        let parts = (deck.references())
            .filter(|read| read.kind() == DeckSymbolKind::Instance)
            .filter(|read| names.renames_element(&read.name()))
            .map(|read| (read.span().start, read.name().into_owned()));
        let (at, name) = nets.chain(parts).min()?;
        let start = note.text[..at].rfind('\n').map_or(0, |end| end + 1);
        let line = note.text[start..].lines().next().unwrap_or_default();
        Some((line.trim().to_owned(), name))
    };
    directives(notes).filter_map(reading).collect()
}

/// Whether a directive among `notes` names a net inside a cell its drawing
/// places.
#[must_use]
pub fn directives_read_inside_a_cell(notes: &[DesignNote]) -> bool {
    directives(notes)
        .filter(|note| note.text.contains(SEPARATORS))
        .any(|note| {
            named_nets(&note.text)
                .iter()
                .any(|(_, name)| name.contains(SEPARATORS))
        })
}
