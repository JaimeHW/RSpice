//! Where a navigator tree is unfolded, and which node it is pointing at.
//!
//! Expansion is a reading position rather than project data, so it is keyed by
//! what the design calls the node — a folded instance path, a sheet's id, a
//! net's name — and never by a row index. That is what lets it survive a
//! re-render, a re-resolve, and a design edit that inserts a row above it.
//!
//! One state per workspace. A navigator serves whichever workspace is showing,
//! and each of them reads a different tree, so a shared unfold would move a
//! reader's position in a workspace they are not looking at. The filter box
//! above the tree is the same kind of reading position and is kept here for
//! the same reason: one shared query would carry a search for a net into the
//! workspace that lists models.

use std::collections::{BTreeSet, HashMap};

use crate::state::InstancePath;

use super::{WorkbenchSession, Workspace};

/// One node a navigator can unfold.
///
/// The kinds key different spaces over the same design, so the variant is
/// what keeps a net named `x1` from colliding with the block `X1`.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum NavigatorTreeNode {
    /// A design's top cell, keyed by its cell view.
    Top(String),
    /// A sheet, keyed by the instance path it is drawn for and its id.
    Sheet(String),
    /// An occurrence, keyed by [`InstancePath::fold_key`].
    Occurrence(String),
    /// A net's pins, keyed by the net's name.
    Net(String),
    /// A bus's bits, keyed by the bus's name.
    Bus(String),
    /// A family of the stimulus library's list, keyed by its name, which
    /// stands folded where it is held.
    StimulusFamily(String),
}

impl NavigatorTreeNode {
    /// Whether the node stands unfolded until it is folded: the top of a
    /// design and its sheets do, so that a design opens on the blocks its
    /// own sheets place and no deeper.
    const fn starts_unfolded(&self) -> bool {
        matches!(self, Self::Top(_) | Self::Sheet(_))
    }
}

/// What one navigator has unfolded and which occurrence it is pointing at.
#[derive(Debug, Clone, Default)]
pub struct NavigatorTreeState {
    /// The nodes that stand otherwise than they start.
    turned: BTreeSet<NavigatorTreeNode>,
    selection: Option<InstancePath>,
    /// Counts every fold and unfold, for what is kept of the rows.
    revision: u64,
}

impl NavigatorTreeState {
    pub fn is_expanded(&self, node: &NavigatorTreeNode) -> bool {
        node.starts_unfolded() != self.turned.contains(node)
    }

    pub fn toggle(&mut self, node: NavigatorTreeNode) {
        self.revision += 1;
        if !self.turned.remove(&node) {
            self.turned.insert(node);
        }
    }

    pub fn expand(&mut self, node: NavigatorTreeNode) {
        if !self.is_expanded(&node) {
            self.toggle(node);
        }
    }

    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// The occurrence the tree is pointing at.
    pub fn selection(&self) -> Option<&InstancePath> {
        self.selection.as_ref()
    }

    /// Point at one occurrence, or at none.
    pub fn select(&mut self, occurrence: Option<InstancePath>) {
        self.selection = occurrence;
    }
}

/// One navigator tree state and one filter query per workspace.
///
/// The two are separate maps because a tree state is taken out and put back
/// while its rows are built, and the filter has to stay readable throughout.
#[derive(Debug, Clone, Default)]
pub struct NavigatorTrees {
    trees: HashMap<Workspace, NavigatorTreeState>,
    filters: HashMap<Workspace, String>,
}

impl NavigatorTrees {
    pub fn for_workspace(&mut self, workspace: Workspace) -> &mut NavigatorTreeState {
        self.trees.entry(workspace).or_default()
    }

    /// The nodes of this workspace's tree that stand otherwise than they
    /// start.
    #[must_use]
    pub fn turned(&self, workspace: Workspace) -> BTreeSet<NavigatorTreeNode> {
        (self.trees.get(&workspace)).map_or_else(BTreeSet::new, |tree| tree.turned.clone())
    }

    /// Have just `nodes` of this workspace's tree stand otherwise than they
    /// start.
    pub fn turn(&mut self, workspace: Workspace, nodes: BTreeSet<NavigatorTreeNode>) {
        let tree = self.for_workspace(workspace);
        if tree.turned != nodes {
            tree.turned = nodes;
            tree.revision += 1;
        }
    }

    /// What this workspace's navigator is filtering by. A workspace nobody has
    /// typed a query into filters nothing.
    pub fn filter(&self, workspace: Workspace) -> &str {
        self.filters
            .get(&workspace)
            .map_or("", |filter| filter.as_str())
    }

    /// The buffer the workspace's filter box edits in place.
    pub fn filter_mut(&mut self, workspace: Workspace) -> &mut String {
        self.filters.entry(workspace).or_default()
    }

    /// Whether this workspace's tree holds `node`, asked without taking the
    /// tree.
    ///
    /// [`Self::for_workspace`] mints a state for a workspace nobody has touched
    /// yet, which a painter that only reads has no business doing — and cannot
    /// do at all from the shared borrow a frame resolves its rows under.
    #[must_use]
    pub fn holds(&self, workspace: Workspace, node: &NavigatorTreeNode) -> bool {
        self.trees
            .get(&workspace)
            .is_some_and(|tree| tree.is_expanded(node))
    }
}

impl WorkbenchSession {
    /// What the navigator is filtering by in the workspace now showing.
    #[must_use]
    pub fn navigator_filter(&self) -> &str {
        self.navigator_trees.filter(self.workspace)
    }

    /// Narrow the showing workspace's navigator to one query. A workspace the
    /// reader is not in keeps whatever it was filtering by.
    pub fn set_navigator_filter(&mut self, query: impl Into<String>) {
        *self.navigator_trees.filter_mut(self.workspace) = query.into();
    }

    /// Show the showing workspace's navigator unfiltered again.
    pub fn clear_navigator_filter(&mut self) {
        self.navigator_trees.filter_mut(self.workspace).clear();
    }
}
