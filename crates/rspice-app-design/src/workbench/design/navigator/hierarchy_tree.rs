//! The design tree: the design's top cell, the sheets of each drawing that
//! has several, and the blocks each sheet places, down through the design.
//!
//! The design is read from its frozen projection, whose execution plan is the
//! one authority on which occurrence exists and what each of them binds to.
//! A cell the canvas shows outside that design (one opened on its own, or
//! any cell while the design does not resolve) is a second top row, read from
//! the drawings themselves, so the tree always shows where the canvas stands.
//!
//! Rows are built only under a row that is unfolded, once for each change of
//! the design or of what is unfolded, and only the rows in view are drawn.
//!
//! An occurrence whose master already stands on its own ancestry is a leaf
//! that says so. That is the resolver's own cycle rule, and it is why such an
//! occurrence carries no binding: there is nothing below it to descend into.

use rspice_design::occurrence::DocumentOccurrence;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Weak};

use egui::Ui;
use rspice_design::schematic::document::SchematicDocument;
use rspice_vocabulary::natural_order::natural_cmp;

use crate::schematic::view::sheet_visibility::SheetScope;
use crate::state::workspace::{DEFAULT_SCHEMATIC_VIEW, DesignProjection};
use crate::state::{
    CellViewRef, ComponentType, InstancePath, LibraryCellInstance, LibraryManager, SheetId,
};
use crate::workbench::app_state::Model;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::slots::DesignState;
use crate::workbench::slots::RunsState;
use crate::workbench::state::WorkbenchSession;
use crate::workbench::state::{NavigatorTreeNode, NavigatorTreeState};

use super::rows::{self, Column, LEVEL_INDENT, Lead, Row, VirtualRows};
use super::sheets::{SheetAsk, SheetGestures, SheetRow};
use super::{NavigatorObject, object_menu};
use crate::workbench::design_system::WorkbenchIcon;
use crate::workbench::docks::navigator::rail::{RailDisclosure, RailFold};
use crate::workbench::framework::requests::SheetRequest;

/// What a row says when its master is one the engine implements itself.
const DEVICE_MASTER_HINT: &str =
    "Built-in device model: the engine implements it, so there is no view to open";

// -----------------------------------------------------------------------------
// Model
// -----------------------------------------------------------------------------

/// How far one occurrence can be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OccurrenceState {
    /// Bound to a cell view the project holds.
    Bound,
    /// Its master already stands on its own ancestry, so the design stops
    /// here and so does the tree.
    Recursive,
    /// The design places the instance and nothing is bound there, with why
    /// where the resolver said it.
    Unbound(Option<String>),
    /// Bound to a master the engine implements itself: a built-in converter
    /// or functional part, or a generated Verilog-A device. These are staged
    /// under the engine's own `rspice` namespace, which is a binding label and
    /// not a library, so there is no cell view behind the row to go into.
    Device,
}

/// One cell of the design where it stands: the top cell, or a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockRow {
    pub path: InstancePath,
    /// The instance stepped through to reach it; the cell at the top.
    pub label: String,
    pub master: CellViewRef,
    pub state: OccurrenceState,
}

/// One sheet of a drawing of several, under the cell it is drawn for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetLine {
    pub path: InstancePath,
    pub sheet: SheetRow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeItem {
    Block(BlockRow),
    Sheet(SheetLine),
}

/// One row of the tree, in the order it is drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeLine {
    /// The top cell the row stands under.
    pub root: Arc<CellViewRef>,
    pub level: usize,
    /// The row that holds this one.
    pub parent: Option<usize>,
    /// The final direct child in display order. The branch ends at this row.
    last_child: Option<usize>,
    /// Whether the row is unfolded; `None` where nothing stands under it.
    pub unfolded: Option<bool>,
    pub node: NavigatorTreeNode,
    pub item: TreeItem,
}

impl TreeLine {
    fn path(&self) -> &InstancePath {
        match &self.item {
            TreeItem::Block(block) => &block.path,
            TreeItem::Sheet(sheet) => &sheet.path,
        }
    }
}

/// The rows of the tree, and where each stands among them.
#[derive(Debug, Default)]
pub struct TreeLines {
    pub lines: Vec<TreeLine>,
    index: HashMap<NavigatorTreeNode, usize>,
}

impl TreeLines {
    /// Paint only the part of each branch inside this row. The parent may
    /// be outside the visible range of the scrolling tree.
    fn paint_branches(&self, ui: &Ui, index: usize, rect: egui::Rect) {
        let line = &self.lines[index];
        let palette = crate::ui::tokens::Tokens::get(ui.ctx()).color;
        let stroke = egui::Stroke::new(1.0, palette.border.lerp_to_gamma(palette.text_dim, 0.32));
        let caret = |level: usize| {
            rect.left() + Column::Unfolding.icon_x() - rows::CARET_BEFORE_ICON
                + LEVEL_INDENT * level as f32
        };
        let middle = rect.center().y;
        let painter = ui.painter();
        if line.last_child.is_some() {
            painter.vline(caret(line.level), middle + 6.0..=rect.bottom(), stroke);
        }
        let mut child = index;
        while let Some(parent) = self.lines[child].parent {
            let ancestor = &self.lines[parent];
            let x = caret(ancestor.level);
            if ancestor.last_child != Some(child) {
                painter.vline(x, rect.y_range(), stroke);
            } else if child == index {
                painter.vline(x, rect.top()..=middle, stroke);
            }
            if child == index {
                let end = if line.unfolded.is_some() {
                    caret(line.level) - 5.0
                } else {
                    caret(line.level) + rows::CARET_BEFORE_ICON - 10.0
                };
                painter.hline(x..=end, middle, stroke);
            }
            child = parent;
        }
    }

    /// Whether there is a structure to show: a block placed, or a drawing of
    /// several sheets. One drawing of one sheet is the canvas itself.
    pub fn worth_drawing(&self) -> bool {
        self.lines.iter().any(|line| line.unfolded.is_some())
    }

    /// Whether a row stands for the drawing in front, where it stands.
    pub fn show_place(&self, model: &Model) -> bool {
        let content = &model.workspace.content;
        let node = cell_node(content.occurrence_root(), &content.occurrence_path());
        self.worth_drawing() && self.index.contains_key(&node)
    }

    /// The master of the line's top cell, and each instance stepped through
    /// from there to it with the master it stands on.
    fn chain(&self, index: usize) -> (CellViewRef, Vec<(String, CellViewRef)>) {
        let mut steps = Vec::new();
        let mut at = Some(index);
        while let Some(line) = at.and_then(|index| self.lines.get(index)) {
            if let TreeItem::Block(block) = &line.item
                && !block.path.is_root()
            {
                steps.push((block.label.clone(), block.master.clone()));
            }
            at = line.parent;
        }
        steps.reverse();
        ((*self.lines[index].root).clone(), steps)
    }
}

/// The node of the cell at `path` of the design under `root`.
pub fn cell_node(root: &CellViewRef, path: &InstancePath) -> NavigatorTreeNode {
    let root = root.key().to_ascii_lowercase();
    if path.is_root() {
        NavigatorTreeNode::Top(root)
    } else {
        NavigatorTreeNode::Occurrence(format!("{root}|{}", path.fold_key()))
    }
}

/// The node of `sheet` of the drawing at `path` of the design under `root`.
fn sheet_node(root: &CellViewRef, path: &InstancePath, sheet: SheetId) -> NavigatorTreeNode {
    let root = root.key().to_ascii_lowercase();
    NavigatorTreeNode::Sheet(format!("{root}|{}|{sheet}", path.fold_key()))
}

/// Everything the rows are built from. Equal reads build equal rows.
#[derive(Debug, Clone)]
struct TreeRead {
    projection: Weak<DesignProjection>,
    /// The top cell the canvas stands under.
    front: CellViewRef,
    /// The drawings, where a top row is read from them.
    drawings: Option<u64>,
    sheets: u64,
    libraries: u64,
    folds: u64,
}

impl TreeRead {
    fn same(&self, other: &Self) -> bool {
        self.projection.ptr_eq(&other.projection)
            && self.front == other.front
            && self.drawings == other.drawings
            && self.sheets == other.sheets
            && self.libraries == other.libraries
            && self.folds == other.folds
    }
}

/// The tree as it was last built, and where the canvas last stood on it.
/// Runtime only.
#[derive(Debug, Clone, Default)]
pub struct KeptTree {
    built: Option<(TreeRead, Arc<TreeLines>)>,
    /// The node the canvas stood on when the tree last followed it.
    place: Option<NavigatorTreeNode>,
}

/// A stamp of every drawing's sheets: their names, their order, what each
/// draws and which is in view.
pub(in crate::workbench) fn sheets_stamp(model: &Model) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault};
    let hasher = BuildHasherDefault::<std::collections::hash_map::DefaultHasher>::default();
    let catalogs = model.workspace.content.design_management.sheet_catalogs();
    catalogs.iter().fold(0, |fold, (key, catalog)| {
        fold ^ hasher.hash_one((key, catalog.revision(), catalog.active_sheet_id()))
    })
}

/// The rows of the tree as they stand now, built only where something they
/// are read from changed.
pub fn tree_lines(model: &Model, tree: &NavigatorTreeState, kept: &mut KeptTree) -> Arc<TreeLines> {
    let projection = model.design_projection_through_gesture().ok();
    let front = model.workspace.content.occurrence_root().clone();
    let outside = projection
        .as_ref()
        .and_then(|projection| projection.plan().binding(&InstancePath::root()))
        .is_none_or(|top| *top.resolved_reference() != front);
    let read = TreeRead {
        projection: projection.as_ref().map(Arc::downgrade).unwrap_or_default(),
        drawings: (outside && !model.canvas_gesture_in_progress())
            .then(|| crate::workbench::app::dialogs::find_replace::drawings_stamp(model)),
        front,
        sheets: sheets_stamp(model),
        libraries: model.library_manager.catalog().stamp(),
        folds: tree.revision(),
    };
    if let Some((held, lines)) = &kept.built
        && held.same(&read)
    {
        return Arc::clone(lines);
    }
    let mut lines = TreeLines::default();
    if let Some(projection) = &projection {
        Walk::new(model, tree, Some(projection), &mut lines).top();
    }
    if outside && !model.is_netlist_first_without_schematic() {
        Walk::new(model, tree, None, &mut lines).top();
    }
    let lines = Arc::new(lines);
    kept.built = Some((read, Arc::clone(&lines)));
    lines
}

/// What one master is made of, read once however often it is placed.
struct Master {
    /// Whether the project's libraries hold it, so it can be opened.
    authored: bool,
    sheets: Vec<SheetRow>,
    blocks: Vec<Placed>,
}

/// One instance a master places.
struct Placed {
    name: String,
    requested: CellViewRef,
    sheet: Option<SheetId>,
}

/// One build of the rows under one top cell.
struct Walk<'a> {
    model: &'a Model,
    tree: &'a NavigatorTreeState,
    /// The design's projection; `None` reads the drawings themselves.
    projection: Option<&'a DesignProjection>,
    root: Arc<CellViewRef>,
    lines: &'a mut TreeLines,
    masters: HashMap<String, Arc<Master>>,
    /// Why each master that does not resolve does not, by its folded key.
    unresolved: BTreeMap<String, String>,
    ancestry: Vec<String>,
}

impl<'a> Walk<'a> {
    fn new(
        model: &'a Model,
        tree: &'a NavigatorTreeState,
        projection: Option<&'a DesignProjection>,
        lines: &'a mut TreeLines,
    ) -> Self {
        let unresolved = projection
            .into_iter()
            .flat_map(|projection| &projection.hierarchy_resolution().bindings)
            .filter(|binding| !binding.status.is_resolved())
            .map(|binding| (identity(&binding.reference), binding.why_unresolved()))
            .collect();
        Self {
            model,
            tree,
            projection,
            root: Arc::new(model.workspace.content.occurrence_root().clone()),
            lines,
            masters: HashMap::new(),
            unresolved,
            ancestry: Vec::new(),
        }
    }

    /// The top cell and everything unfolded beneath it.
    fn top(&mut self) {
        let path = InstancePath::root();
        let (master, stops) = match self.projection {
            None => ((*self.root).clone(), false),
            Some(projection) => {
                let Some(binding) = projection.plan().binding(&path) else {
                    return;
                };
                (
                    binding.resolved_reference().clone(),
                    binding.stop_boundary(),
                )
            }
        };
        self.root = Arc::new(master.clone());
        let label = master.cell.clone();
        self.bound(path, label, master, stops, 0, None);
    }

    /// A cell the design binds at `path`, and what it places where unfolded.
    fn bound(
        &mut self,
        path: InstancePath,
        label: String,
        reference: CellViewRef,
        stops: bool,
        level: usize,
        parent: Option<usize>,
    ) {
        let master = self.master(&reference);
        let holds =
            !stops && master.authored && (!master.blocks.is_empty() || !master.sheets.is_empty());
        let node = cell_node(&self.root, &path);
        let unfolded = holds.then(|| self.tree.is_expanded(&node));
        let state = if master.authored {
            OccurrenceState::Bound
        } else {
            OccurrenceState::Device
        };
        let here = self.push(
            level,
            parent,
            unfolded,
            node,
            TreeItem::Block(BlockRow {
                path: path.clone(),
                label,
                master: reference.clone(),
                state,
            }),
        );
        if unfolded != Some(true) {
            return;
        }
        self.ancestry.push(identity(&reference));
        if master.sheets.is_empty() {
            for placed in &master.blocks {
                self.placed(&path, placed, level + 1, here);
            }
        }
        for sheet in &master.sheets {
            let node = sheet_node(&self.root, &path, sheet.id);
            let on_it = |placed: &&Placed| placed.sheet == Some(sheet.id);
            let unfolded = master
                .blocks
                .iter()
                .any(|placed| on_it(&placed))
                .then(|| self.tree.is_expanded(&node));
            let line = TreeItem::Sheet(SheetLine {
                path: path.clone(),
                sheet: sheet.clone(),
            });
            let page = self.push(level + 1, Some(here), unfolded, node, line);
            if unfolded == Some(true) {
                for placed in master.blocks.iter().filter(on_it) {
                    self.placed(&path, placed, level + 2, page);
                }
            }
        }
        self.ancestry.pop();
    }

    /// One instance placed in the cell at `path`.
    fn placed(&mut self, path: &InstancePath, placed: &Placed, level: usize, parent: usize) {
        let Ok(child) = path.child(&placed.name) else {
            return;
        };
        let recursive = self.ancestry.contains(&identity(&placed.requested));
        let bound = match self.projection {
            Some(projection) => projection.plan().binding(&child).map(|binding| {
                (
                    binding.resolved_reference().clone(),
                    binding.stop_boundary(),
                )
            }),
            None => (!recursive && authored_view(&self.model.library_manager, &placed.requested))
                .then(|| (placed.requested.clone(), false)),
        };
        if let Some((reference, stops)) = bound {
            let label = placed.name.clone();
            self.bound(child, label, reference, stops, level, Some(parent));
            return;
        }
        let state = if recursive {
            OccurrenceState::Recursive
        } else {
            let why = self.unresolved.get(&identity(&placed.requested));
            OccurrenceState::Unbound(why.cloned())
        };
        let node = cell_node(&self.root, &child);
        self.push(
            level,
            Some(parent),
            None,
            node,
            TreeItem::Block(BlockRow {
                path: child,
                label: placed.name.clone(),
                master: placed.requested.clone(),
                state,
            }),
        );
    }

    fn push(
        &mut self,
        level: usize,
        parent: Option<usize>,
        unfolded: Option<bool>,
        node: NavigatorTreeNode,
        item: TreeItem,
    ) -> usize {
        let at = self.lines.lines.len();
        self.lines.index.insert(node.clone(), at);
        if let Some(parent) = parent {
            self.lines.lines[parent].last_child = Some(at);
        }
        self.lines.lines.push(TreeLine {
            last_child: None,
            root: Arc::clone(&self.root),
            level,
            parent,
            unfolded,
            node,
            item,
        });
        at
    }

    fn master(&mut self, reference: &CellViewRef) -> Arc<Master> {
        let key = identity(reference);
        if let Some(master) = self.masters.get(&key) {
            return Arc::clone(master);
        }
        let master = Arc::new(self.read_master(reference));
        self.masters.insert(key, Arc::clone(&master));
        master
    }

    fn read_master(&self, reference: &CellViewRef) -> Master {
        let document: Option<&SchematicDocument> = match self.projection {
            Some(projection) => {
                materialized(projection, reference).map(|drawing| drawing.document())
            }
            None => self
                .model
                .drawing(reference)
                .map(|drawing| drawing.document),
        };
        let content = &self.model.workspace.content;
        let catalog = content
            .design_management
            .sheet_catalog(&reference.key())
            .filter(|catalog| catalog.sheets().len() > 1);
        let mut blocks = document
            .into_iter()
            .flat_map(|document| &document.components)
            .filter(|component| component.kind == ComponentType::CellInstance)
            .filter_map(|component| {
                let binding = component.library_cell.as_ref()?;
                Some(Placed {
                    name: component.name.clone(),
                    requested: requested_reference(binding),
                    sheet: catalog.and_then(|catalog| {
                        catalog
                            .sheet_for_object(component.id)
                            .or(catalog.active_sheet_id())
                    }),
                })
            })
            .collect::<Vec<_>>();
        blocks.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        Master {
            // The drawing in front may be one no library holds yet.
            authored: authored_view(&self.model.library_manager, reference)
                || content.active_view == *reference,
            sheets: catalog.map(super::sheets::rows_of).unwrap_or_default(),
            blocks,
        }
    }
}

/// Whether a master names a view the project's libraries actually hold.
///
/// The plan binds two kinds of master. One is a cell view somebody authored,
/// which can be opened. The other is a device the engine implements (a
/// built-in converter or functional part, a generated Verilog-A device),
/// staged under the `rspice` namespace, which no library carries and no
/// document can be opened from. Offering to open the second kind hands the
/// reader a blank schematic belonging to no cell.
pub fn authored_view(libraries: &LibraryManager, reference: &CellViewRef) -> bool {
    libraries
        .get_library(&reference.library)
        .and_then(|library| library.get_cell(&reference.cell))
        .and_then(|cell| cell.get_view(&reference.view))
        .is_some()
}

/// The name a reader knows the master `library`/`cell` by: a built-in part's
/// own, else the cell's.
pub(super) fn master_name<'a>(library: &str, cell: &'a str) -> &'a str {
    LibraryCellInstance::part_name_of(library, cell).unwrap_or(cell)
}

/// The cell view one placed binding asks for, with the resolver's own symbol
/// substitution applied: placing a symbol requests the schematic behind it.
pub(in crate::workbench) fn requested_reference(binding: &LibraryCellInstance) -> CellViewRef {
    let view = if binding.view.eq_ignore_ascii_case("symbol") {
        DEFAULT_SCHEMATIC_VIEW
    } else {
        binding.view.as_str()
    };
    CellViewRef::new(&binding.library, &binding.cell, view)
}

/// Two references name one master exactly when their folded cell-view keys
/// agree, which is the comparison the resolver closes its cycles with.
fn identity(reference: &CellViewRef) -> String {
    reference.key().to_ascii_lowercase()
}

/// The projection's materialized buffer for one cell view. The projection
/// keys its buffers in the design's own spelling, so the lookup folds case
/// rather than assuming one.
pub(in crate::workbench::design) fn materialized<'a>(
    projection: &'a DesignProjection,
    reference: &CellViewRef,
) -> Option<&'a rspice_design::projection::ProjectedSchematic> {
    let key = reference.key();
    projection
        .schematic_buffers()
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(&key))
        .map(|(_, schematic)| schematic)
}

// -----------------------------------------------------------------------------
// Following the canvas
// -----------------------------------------------------------------------------

/// Where the canvas stands and what is picked, as nodes from the nearest row
/// outward: the first of each that is a row of the tree is the one marked.
struct Marks {
    place: Vec<NavigatorTreeNode>,
    picked: Vec<NavigatorTreeNode>,
}

impl Marks {
    /// `one_sheet` is whether the list is of the sheet in view alone.
    fn of(model: &Model, one_sheet: bool) -> Self {
        let content = &model.workspace.content;
        let root = content.occurrence_root();
        let path = content.occurrence_path();
        let sheet = model
            .multi_sheet_catalog()
            .and_then(|catalog| catalog.active_sheet_id())
            .map(|sheet| sheet_node(root, &path, sheet));
        let mut cells = vec![cell_node(root, &path)];
        let mut at = path.parent();
        while let Some(parent) = at {
            cells.push(cell_node(root, &parent));
            at = parent.parent();
        }
        let block = selected_block(model).map(|path| cell_node(root, &path));
        let picked = block
            .into_iter()
            .chain(sheet.clone().filter(|_| one_sheet))
            .chain(cells.iter().cloned())
            .collect();
        Self {
            place: sheet.into_iter().chain(cells).collect(),
            picked,
        }
    }

    fn row(nodes: &[NavigatorTreeNode], lines: &TreeLines) -> Option<usize> {
        nodes.iter().find_map(|node| lines.index.get(node).copied())
    }
}

/// The occurrence of the one block the canvas has selected, if it has one.
fn selected_block(model: &Model) -> Option<InstancePath> {
    let component = model
        .schematic
        .session
        .editor
        .selection
        .single_component()?;
    let (instance, _) = crate::workbench::app::hierarchy_master_for_component(model, component)?;
    model
        .workspace
        .content
        .occurrence_path()
        .child(&instance)
        .ok()
}

/// Unfold the tree to where the canvas stands and to the block it has
/// selected, when either changed since the tree last followed it. Returns
/// the node to bring into view.
fn follow_canvas(
    model: &Model,
    tree: &mut NavigatorTreeState,
    kept: &mut KeptTree,
) -> Option<NavigatorTreeNode> {
    let content = &model.workspace.content;
    let root = content.occurrence_root();
    let path = content.occurrence_path();
    let front = cell_node(root, &path);
    let place = model
        .multi_sheet_catalog()
        .and_then(|catalog| catalog.active_sheet_id())
        .map_or_else(|| front.clone(), |sheet| sheet_node(root, &path, sheet));
    let mut show = None;
    if kept.place.as_ref() != Some(&place) {
        let mut at = path.parent();
        while let Some(parent) = at {
            tree.expand(cell_node(root, &parent));
            at = parent.parent();
        }
        kept.place = Some(place.clone());
        show = Some(place);
    }
    let block = selected_block(model);
    if block.as_ref() != tree.selection() {
        if let Some(block) = &block {
            tree.expand(front);
            let sheet = model
                .schematic
                .session
                .editor
                .selection
                .single_component()
                .and_then(|id| model.sheet_drawing(id));
            if let Some(sheet) = sheet {
                tree.expand(sheet_node(root, &path, sheet));
            }
            show = Some(cell_node(root, block));
        }
        tree.select(block);
    }
    show
}

// -----------------------------------------------------------------------------
// Drawing
// -----------------------------------------------------------------------------

/// What a row of the tree was asked for.
enum Ask {
    Fold(NavigatorTreeNode),
    /// Go into the cell the row stands for.
    Open(usize),
    /// Find the block on the drawing that places it.
    Locate(usize),
    Sheet(usize, SheetId),
}

/// The rows of the tree for this pass, unfolded to where the canvas stands,
/// and the row to bring into view.
pub(super) fn prepare(cx: &mut Cx<'_, DesignFeature>) -> (Arc<TreeLines>, Option<usize>) {
    let workspace = cx.wb.workspace;
    let tree = cx.wb.navigator_trees.for_workspace(workspace);
    let kept = &mut cx.state.navigator.kept.tree;
    let show = follow_canvas(cx.model, tree, kept);
    let lines = tree_lines(cx.model, tree, kept);
    let show = show.and_then(|node| lines.index.get(&node).copied());
    (lines, show)
}

/// Draw the tree's rows and carry out what one of them was asked for.
pub(super) fn show(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    lines: &TreeLines,
    scroll_to: Option<usize>,
) {
    let one_sheet = cx.state.navigator.scope(cx.model) == SheetScope::ActiveSheet;
    let marks = Marks::of(cx.model, one_sheet);
    let place = Marks::row(&marks.place, lines);
    let picked = Marks::row(&marks.picked, lines);
    let front = cx.model.workspace.content.occurrence_path();
    let front_root = cx.model.workspace.content.occurrence_root().clone();
    let mut gestures = SheetGestures::begin(ui.ctx(), cx.model);
    let list = VirtualRows {
        salt: "workbench.design.navigator.tree",
        count: lines.lines.len(),
        scroll_to,
        parent: &|index| lines.lines[index].parent,
    };
    let asked = list.show(ui, |ui, index| {
        let line = &lines.lines[index];
        let row = LineRow {
            index,
            line,
            place: place == Some(index),
            picked: picked == Some(index),
            in_front: *line.path() == front && *line.root == front_root,
        };
        let result = match &line.item {
            TreeItem::Block(block) => block_row(ui, cx, row, block),
            TreeItem::Sheet(sheet) => {
                let below = lines.lines[index + 1..]
                    .iter()
                    .take_while(|below| below.level > line.level)
                    .count();
                let (response, ask) = gestures.row(ui, cx, &row, &sheet.sheet, below);
                let ask = ask.map(|ask| match ask {
                    SheetAsk::Fold => Ask::Fold(line.node.clone()),
                    SheetAsk::Show(sheet) => Ask::Sheet(index, sheet),
                });
                (response, ask)
            }
        };
        lines.paint_branches(ui, index, result.0.rect);
        result
    });
    gestures.finish(ui, cx);
    let Some(asked) = asked else {
        return;
    };
    match asked {
        Ask::Fold(node) => {
            let workspace = cx.wb.workspace;
            cx.wb.navigator_trees.for_workspace(workspace).toggle(node);
        }
        Ask::Open(index) => open_line(cx, lines, index),
        Ask::Locate(index) => locate_line(cx, lines, index),
        Ask::Sheet(index, sheet) => {
            let line = &lines.lines[index];
            let elsewhere = *line.path() != front || *line.root != front_root;
            if elsewhere && !arrive(cx, lines, index) {
                return;
            }
            cx.state.navigator.show_one_sheet(cx.model);
            cx.wb.outbox.push(SheetRequest::Open(sheet));
        }
    }
}

/// One line of the tree with how this pass marks it.
pub(super) struct LineRow<'a> {
    pub index: usize,
    pub line: &'a TreeLine,
    pub place: bool,
    pub picked: bool,
    /// The line is of the drawing in front, at the place it stands.
    pub in_front: bool,
}

impl<'a> LineRow<'a> {
    /// Where the row's icon stands, from its left end.
    pub fn icon_x(&self) -> f32 {
        Column::Unfolding.icon_x() + LEVEL_INDENT * self.line.level as f32
    }

    /// The row's paint request, for the caller to finish.
    pub fn row(&self, lead: Lead, name: &'a str) -> Row<'a> {
        Row {
            level: self.line.level,
            disclosure: self.line.unfolded.map(|unfolded| RailDisclosure {
                unfolded,
                fold: RailFold::Tree(self.line.node.clone()),
            }),
            mono: false,
            selected: self.picked,
            place: self.place,
            structure: true,
            ..Row::new(
                egui::Id::new(("navigator-tree-row", &self.line.node)),
                Column::Unfolding,
                lead,
                name,
            )
        }
    }
}

/// One cell of the design. A click finds a block on the sheet that places it,
/// and a double-click goes into it. A click on the row of the drawing in
/// front lists all its sheets, and one on another top cell opens it.
fn block_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    row: LineRow<'_>,
    block: &BlockRow,
) -> (egui::Response, Option<Ask>) {
    let top = block.path.is_root();
    let lead = Lead::Icon(match block.state {
        OccurrenceState::Recursive => WorkbenchIcon::Refresh,
        _ if top => WorkbenchIcon::Design,
        _ => WorkbenchIcon::Instance,
    });
    let (meta, alert) = match block.state {
        OccurrenceState::Recursive => ("recursive", true),
        OccurrenceState::Unbound(_) => ("unbound", true),
        // The top cell's own name is the row's.
        _ if top => ("", false),
        _ => (
            master_name(&block.master.library, &block.master.cell),
            false,
        ),
    };
    let drawn = rows::draw(
        ui,
        Row {
            meta,
            alert,
            ..row.row(lead, &block.label)
        },
    );
    let response = if drawn.row.hovered() {
        drawn.row.on_hover_text(block_hover(cx.model, block))
    } else {
        drawn.row
    };
    let ask = if drawn.caret_pressed {
        Some(Ask::Fold(row.line.node.clone()))
    } else if response.double_clicked() || (top && !row.in_front && response.clicked()) {
        Some(Ask::Open(row.index))
    } else if response.clicked() && row.in_front {
        cx.state.navigator.show_all_sheets();
        None
    } else if response.clicked() {
        Some(Ask::Locate(row.index))
    } else {
        None
    };
    block_menu(&response, cx, row.line, block);
    (response, ask)
}

/// Why a row cannot be opened, as its hover and a refused open say it;
/// `None` for a row that opens.
pub fn cannot_open(block: &BlockRow) -> Option<String> {
    let name = &block.label;
    let master = block.master.display_path();
    match &block.state {
        OccurrenceState::Bound => None,
        OccurrenceState::Device => Some(DEVICE_MASTER_HINT.to_owned()),
        OccurrenceState::Unbound(Some(why)) => Some(format!("{name} cannot be opened: {why}.")),
        OccurrenceState::Unbound(None) => Some(format!(
            "{name} cannot be opened: the configuration binds no view of {master} there."
        )),
        OccurrenceState::Recursive => Some(format!(
            "{name} cannot be opened: {master} already encloses it, so it would place itself."
        )),
    }
}

/// What a block's row says on hover: why it cannot be opened, or the cell
/// view it stands on and how often the design places that.
fn block_hover(model: &Model, block: &BlockRow) -> String {
    if let Some(reason) = cannot_open(block) {
        return reason;
    }
    let master = block.master.display_path();
    let uses = model
        .design_projection_through_gesture()
        .ok()
        .map(|projection| {
            let bindings = &projection.hierarchy_resolution().bindings;
            let same = |other: &CellViewRef| identity(other) == identity(&block.master);
            let uses = bindings.iter().filter(|binding| same(&binding.reference));
            uses.map(|binding| binding.instance_count).sum::<usize>()
        });
    match uses {
        Some(uses) if uses > 1 && !block.path.is_root() => {
            format!("{master}, placed {uses} times in this design")
        }
        _ => master,
    }
}

/// The menu of the object a block's row stands for, and of the cell it
/// places.
///
/// The object's commands act on a selected object of the sheet on screen, so
/// they are offered exactly where there is one: on a block of the drawing in
/// front. The cell's own can act wherever the block stands.
fn block_menu(
    response: &egui::Response,
    cx: &mut Cx<'_, DesignFeature>,
    line: &TreeLine,
    block: &BlockRow,
) {
    let here = |model: &Model| {
        let content = &model.workspace.content;
        if *line.root != *content.occurrence_root()
            || block.path.parent().as_ref() != Some(&content.occurrence_path())
        {
            return None;
        }
        model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.name.eq_ignore_ascii_case(&block.label))
            .map(|component| NavigatorObject::Component {
                id: component.id,
                label: component.name.clone(),
            })
    };
    let cell = (block.master.library.as_str(), block.master.cell.as_str());
    object_menu(response, cx, here, Some(cell));
}

// -----------------------------------------------------------------------------
// Going there
// -----------------------------------------------------------------------------

/// Land the canvas on the cell the line stands in: a block's own drawing, or
/// the drawing a sheet is of. Returns whether it arrived.
fn arrive(cx: &mut Cx<'_, DesignFeature>, lines: &TreeLines, index: usize) -> bool {
    let (root, steps) = lines.chain(index);
    let path = lines.lines[index].path();
    land(cx.state, cx.model, cx.wb, cx.runs, &root, steps, path);
    let content = &cx.model.workspace.content;
    *content.occurrence_root() == root && content.occurrence_path() == *path
}

/// Go into the cell the line stands for, or say why it cannot be opened.
fn open_line(cx: &mut Cx<'_, DesignFeature>, lines: &TreeLines, index: usize) {
    let TreeItem::Block(block) = &lines.lines[index].item else {
        return;
    };
    match cannot_open(block) {
        Some(reason) => cx.wb.prompt_warning(reason),
        None => {
            arrive(cx, lines, index);
        }
    }
}

/// Find a block on the sheet that places it: the drawing it is placed in
/// opens, and the block is selected and centred on its own sheet.
fn locate_line(cx: &mut Cx<'_, DesignFeature>, lines: &TreeLines, index: usize) {
    let line = &lines.lines[index];
    let (TreeItem::Block(block), Some(parent)) = (&line.item, line.parent) else {
        return;
    };
    if arrive(cx, lines, parent) {
        let placed = cx
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.name.eq_ignore_ascii_case(&block.label))
            .map(|component| component.id);
        if let Some(id) = placed {
            super::select_placed(cx.state, cx.model, cx.wb, cx.runs, id);
        }
    }
    // A built-in part has no view, which its hover says; only a broken block
    // is worth a notice when it is merely found.
    if block.state != OccurrenceState::Device
        && let Some(reason) = cannot_open(block)
    {
        cx.wb.prompt_warning(reason);
    }
}

/// Land the session on one occurrence, through the descent the breadcrumb
/// uses.
///
/// Every master is read from the plan before anything moves, so a path the
/// projection cannot spell end to end navigates nowhere rather than part of
/// the way.
pub fn open_occurrence(
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
    path: &InstancePath,
) {
    if let Ok(projection) = model.workspace.design_projection(
        &model.library_manager,
        &model.workspace.content.active_view,
        &model.schematic,
    ) {
        open_occurrence_in(design, model, wb, runs, &projection, path);
    }
}

/// [`open_occurrence`] of the design `projection` resolves, which a test may
/// simulate beside the project's own.
pub fn open_occurrence_in(
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
    projection: &DesignProjection,
    path: &InstancePath,
) {
    let plan = projection.plan();
    let Some(root) = plan
        .binding(&InstancePath::root())
        .map(|binding| binding.resolved_reference().clone())
    else {
        return;
    };
    let mut steps = Vec::with_capacity(path.depth());
    let mut prefix = InstancePath::root();
    for segment in path.segments() {
        let Ok(next) = prefix.child(segment) else {
            return;
        };
        let Some(binding) = plan.binding(&next) else {
            return;
        };
        steps.push((segment.clone(), binding.resolved_reference().clone()));
        prefix = next;
    }
    land(design, model, wb, runs, &root, steps, path);
}

/// [`open_occurrence`] of a design another page resolved: each instance with
/// the cell view it found there.
pub fn open_resolved_occurrence(
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
    occurrence: &DocumentOccurrence,
) {
    let steps = (occurrence.steps.iter())
        .map(|step| (step.instance_name.clone(), step.master.clone()))
        .collect();
    let path = occurrence.instance_path();
    land(design, model, wb, runs, &occurrence.root, steps, &path);
}

/// Land on `path` of the design under `root`, stepping through `steps`, each
/// an instance with the master it stands on.
///
/// A path ending on a master the engine implements itself goes nowhere: there
/// is no cell view behind a built-in part or a generated Verilog-A device.
/// Ascending to the shared prefix and descending only the rest is what keeps
/// a click on a sibling from re-entering every level it already stands on.
fn land(
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
    root: &CellViewRef,
    steps: Vec<(String, CellViewRef)>,
    path: &InstancePath,
) {
    if let Some((_, terminal)) = steps.last()
        && !authored_view(&model.library_manager, terminal)
    {
        return;
    }
    let rooted_here = model
        .workspace
        .content
        .active_occurrence()
        .is_some_and(|occurrence| occurrence.root == *root);
    let current = model.workspace.content.occurrence_path();
    let shared = if rooted_here {
        shared_prefix(&current, path)
    } else {
        design
            .navigation_parts(model, wb, runs)
            .descend_into_instance(None, root.clone());
        0
    };
    if rooted_here && shared < current.depth() {
        design
            .navigation_parts(model, wb, runs)
            .focus_workspace_breadcrumb(shared);
    }
    for (instance, master) in steps.into_iter().skip(shared) {
        design
            .navigation_parts(model, wb, runs)
            .descend_into_instance(Some(instance), master);
    }
}

/// How many leading instances two occurrences agree on.
fn shared_prefix(current: &InstancePath, target: &InstancePath) -> usize {
    let mut shared = InstancePath::root();
    for segment in target.segments() {
        let Ok(next) = shared.child(segment) else {
            break;
        };
        if !current.starts_with(&next) {
            break;
        }
        shared = next;
    }
    shared.depth()
}
