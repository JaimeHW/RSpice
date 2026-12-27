//! A supply that one cell wires to another net has to be that net everywhere.
//!
//! A global is one node in every cell that names it, and a net has one name in
//! the deck. Where a cell wires a global to an interface pin, to another global
//! or to ground, the net is written under the other name there, while every
//! other cell still writes the global: two nodes for what is drawn as one. The
//! deck is right only when nothing else in it writes the global, or when the
//! other name comes to the same node, so anything else is refused.

use std::collections::BTreeSet;

use super::*;

/// What one written cell view says about the nodes it shares with others.
#[derive(Debug, Default)]
pub(super) struct ViewNodes {
    /// The `.subckt` name, or `None` for the top of the deck.
    pub(super) master: Option<String>,
    pub(super) reference: Option<CellViewRef>,
    formals: Vec<String>,
    /// The globals it writes as nodes.
    written: BTreeSet<String>,
    /// Each global it draws on a net the deck writes under another name, as
    /// drawn, with that name.
    renamed: Vec<(String, String)>,
    placements: Vec<PlacedMaster>,
}

/// One placement of a cell the deck defines.
#[derive(Debug, Clone)]
pub(super) struct PlacedMaster {
    pub(super) instance: String,
    pub(super) master: String,
    pub(super) nodes: Vec<String>,
}

/// One node of the flattened deck: shared by every cell, or a net of one
/// occurrence.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum DeckNode {
    Shared(String),
    Own(String, String),
}

impl NetlistGenerator<'_> {
    /// The nodes this cell view shares, once its cards are written.
    pub(super) fn take_view_nodes(
        &mut self,
        master: Option<(&str, &CellViewRef, &[String])>,
    ) -> ViewNodes {
        ViewNodes {
            master: master.map(|(name, _, _)| name.to_owned()),
            reference: master.map(|(_, reference, _)| reference.clone()),
            formals: master.map_or_else(Vec::new, |(_, _, formals)| formals.to_vec()),
            written: self
                .connectivity
                .nets
                .iter()
                .filter(|net| net.global)
                .map(|net| net.spice_name().to_ascii_lowercase())
                .collect(),
            renamed: self
                .connectivity
                .renamed_globals()
                .map(|(global, net)| (global.to_owned(), net.spice_name()))
                .collect(),
            placements: std::mem::take(&mut self.placed_masters),
        }
    }

    /// Refuse a global that the deck would write as more than one node.
    pub(super) fn refuse_split_globals(&mut self) {
        let top = self.take_view_nodes(None);
        let mut views = std::mem::take(&mut self.view_nodes);
        views.push(top);
        let mut judged = BTreeSet::new();
        let mut refusals = Vec::new();
        for view in &views {
            for (global, name) in &view.renamed {
                let key = global.to_ascii_lowercase();
                if !judged.insert(key.clone()) {
                    continue;
                }
                let nodes = nodes_of_global(&views, &key);
                if nodes.len() < 2 {
                    continue;
                }
                let elsewhere = views
                    .iter()
                    .filter(|other| !std::ptr::eq(*other, view))
                    .find(|other| {
                        other.written.contains(&key)
                            || other
                                .renamed
                                .iter()
                                .any(|(other, _)| other.eq_ignore_ascii_case(global))
                    });
                let place = |view: &ViewNodes| {
                    view.reference
                        .as_ref()
                        .or(self.cell_view.as_ref())
                        .map_or_else(
                            || "the top drawing".to_owned(),
                            |view| format!("{}/{}", view.library, view.cell),
                        )
                };
                let wired = if name == "0" {
                    "ground".to_owned()
                } else {
                    format!("'{name}'")
                };
                refusals.push(match elsewhere {
                    Some(other) => format!(
                        "'{global}' is wired to {wired} in {}, but {} uses '{global}' too and \
                         would not be connected to {wired}: use one name for both nets, or take \
                         the connection away",
                        place(view),
                        place(other)
                    ),
                    None => format!(
                        "'{global}' is wired to the pin {wired} inside {}, and copies of it \
                         connect that pin to different nets, which '{global}' would join: connect \
                         the pin to the same net on every copy, or take '{global}' off it",
                        place(view)
                    ),
                });
            }
        }
        self.errors.extend(refusals.into_iter().map(Into::into));
    }
}

/// Every node the deck writes for `global`, a folded name. One is right.
fn nodes_of_global(views: &[ViewNodes], global: &str) -> BTreeSet<DeckNode> {
    let mut nodes = BTreeSet::new();
    for view in views {
        if view.written.contains(global) {
            nodes.insert(DeckNode::Shared(global.to_owned()));
        }
        for (name, node) in &view.renamed {
            if name.eq_ignore_ascii_case(global) {
                deck_nodes(views, view, node, &mut nodes);
            }
        }
    }
    nodes
}

/// Add the node `name` of `view` is in each of the view's occurrences.
fn deck_nodes(views: &[ViewNodes], view: &ViewNodes, name: &str, nodes: &mut BTreeSet<DeckNode>) {
    let key = name.to_ascii_lowercase();
    if key == "0" || view.written.contains(&key) {
        nodes.insert(DeckNode::Shared(key));
        return;
    }
    let formal = view
        .formals
        .iter()
        .position(|formal| formal.eq_ignore_ascii_case(name));
    let Some(formal) = formal else {
        for path in occurrences(views, view) {
            nodes.insert(DeckNode::Own(path, key.clone()));
        }
        return;
    };
    for (parent, placed) in placements_of(views, view) {
        if let Some(node) = placed.nodes.get(formal) {
            deck_nodes(views, parent, node, nodes);
        }
    }
}

fn placements_of<'v>(
    views: &'v [ViewNodes],
    view: &'v ViewNodes,
) -> impl Iterator<Item = (&'v ViewNodes, &'v PlacedMaster)> {
    views.iter().flat_map(move |parent| {
        parent
            .placements
            .iter()
            .filter(move |placed| {
                view.master
                    .as_ref()
                    .is_some_and(|master| placed.master.eq_ignore_ascii_case(master))
            })
            .map(move |placed| (parent, placed))
    })
}

/// The instance path of every occurrence of `view`.
fn occurrences(views: &[ViewNodes], view: &ViewNodes) -> Vec<String> {
    if view.master.is_none() {
        return vec![String::new()];
    }
    placements_of(views, view)
        .flat_map(|(parent, placed)| {
            occurrences(views, parent)
                .into_iter()
                .map(move |path| format!("{path}/{}", placed.instance))
        })
        .collect()
}
