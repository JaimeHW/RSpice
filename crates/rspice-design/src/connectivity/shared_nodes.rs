//! Whether each global the design names is one node in the whole netlist.
//!
//! A global is one node in every cell that names it. Where a cell draws it on
//! a net that is ground, or that is one of the cell's own pins, the netlist
//! writes that net under the other name, and the two are one node only where
//! the rest of the design agrees: every other cell that uses the global would
//! otherwise be cut off from what this one connects it to.

use super::ExtractedConnectivity;
use std::collections::BTreeSet;

/// What one cell view says about the nodes it shares with others.
#[derive(Debug, Default)]
pub struct ViewNodes {
    /// What placements call the cell by, or `None` for the top.
    pub master: Option<String>,
    /// The nodes of its pins, in the order a placement connects them.
    pub formals: Vec<String>,
    pub placements: Vec<PlacedMaster>,
    /// The globals it writes as nodes.
    written: BTreeSet<String>,
    /// Each global it draws on a net the netlist writes under another name,
    /// as drawn, with that name.
    renamed: Vec<(String, String)>,
}

/// One placement of a cell the netlist defines.
#[derive(Debug, Clone)]
pub struct PlacedMaster {
    pub instance: String,
    pub master: String,
    /// The node on each of the master's pins, and an empty name where that
    /// is not known.
    pub nodes: Vec<String>,
}

/// A global that would be more than one node of the netlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitGlobal {
    /// The view, of those given, that draws it on a net of another name.
    pub view: usize,
    pub global: String,
    /// The name of that net: `0`, or one of the cell's pins.
    pub net: String,
    /// Another view that uses the global, where one does. Without one it is
    /// the copies of the first that connect the pin to different nets.
    pub elsewhere: Option<usize>,
}

impl SplitGlobal {
    /// What is wrong and what to do about it, `place` naming a view.
    pub fn message(&self, place: impl Fn(usize) -> String) -> String {
        let remedy = match self.elsewhere {
            Some(_) => "use one name for both nets, or take the connection away".to_owned(),
            None => format!(
                "connect the pin to the same net on every copy, or take '{}' off it",
                self.global
            ),
        };
        format!("{}: {remedy}", self.fault(place))
    }

    /// What is wrong, `place` naming a view.
    pub fn fault(&self, place: impl Fn(usize) -> String) -> String {
        let Self { global, net, .. } = self;
        let wired = if net == "0" {
            "ground".to_owned()
        } else {
            format!("'{net}'")
        };
        match self.elsewhere {
            Some(other) => format!(
                "'{global}' is wired to {wired} in {}, but {} uses '{global}' too and would not \
                 be connected to {wired}",
                place(self.view),
                place(other)
            ),
            None => format!(
                "'{global}' is wired to the pin {wired} inside {}, and copies of it connect that \
                 pin to different nets, which '{global}' would join",
                place(self.view)
            ),
        }
    }
}

/// One node of the flattened netlist: shared by every cell, or a net of one
/// occurrence.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum DeckNode {
    Shared(String),
    Own(String, String),
}

impl ViewNodes {
    /// What the view of `connectivity` says, called `master` by the cells that
    /// place it and with its pins on `formals`. The caller adds what it places.
    pub fn of(
        connectivity: &ExtractedConnectivity,
        master: Option<String>,
        formals: Vec<String>,
    ) -> Self {
        Self {
            master,
            formals,
            placements: Vec::new(),
            written: connectivity
                .nets
                .iter()
                .filter(|net| net.global)
                .map(|net| net.spice_name().to_ascii_lowercase())
                .collect(),
            renamed: connectivity
                .renamed_globals()
                .map(|(global, net)| (global.to_owned(), net.spice_name()))
                .collect(),
        }
    }

    fn renames(&self, global: &str) -> bool {
        self.renamed
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(global))
    }
}

/// Each global that would be more than one node of the netlist `views` make
/// up, once, at the first view that draws it on a net of another name.
pub fn split_globals(views: &[ViewNodes]) -> Vec<SplitGlobal> {
    let mut judged = BTreeSet::new();
    let mut split = Vec::new();
    for (index, view) in views.iter().enumerate() {
        for (global, net) in &view.renamed {
            let key = global.to_ascii_lowercase();
            if !judged.insert(key.clone()) || nodes_of_global(views, &key).len() < 2 {
                continue;
            }
            let elsewhere = views
                .iter()
                .enumerate()
                .filter(|(other, _)| *other != index)
                .find(|(_, other)| other.written.contains(&key) || other.renames(&key))
                .map(|(other, _)| other);
            split.push(SplitGlobal {
                view: index,
                global: global.clone(),
                net: net.clone(),
                elsewhere,
            });
        }
    }
    split
}

/// Every node the netlist writes for `global`, a folded name. One is right.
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
        if let Some(node) = placed.nodes.get(formal).filter(|node| !node.is_empty()) {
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
