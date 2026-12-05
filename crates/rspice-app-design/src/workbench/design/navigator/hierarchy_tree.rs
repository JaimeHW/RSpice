//! The design navigator's hierarchy: the masters a design declares, and the
//! occurrences that instantiate them.
//!
//! Both groups read the frozen [`DesignProjection`]. The execution plan it
//! carries is the one authority on which occurrence exists and what each of
//! them binds to, so the tree never re-resolves the design and never answers
//! from the editor's own buffers.
//!
//! Children are built only under a node that is unfolded, so a design of a
//! million instances costs one row per *visible* row. A typed filter is the
//! exception, because it asks about the whole design rather than about the
//! part on screen; it walks, and [`TREE_ROW_BUDGET`] is where it stops.
//!
//! An occurrence whose master already stands on its own ancestry is a leaf
//! that says so. That is the resolver's own cycle rule, and it is why such an
//! occurrence carries no binding: there is nothing below it to descend into.

use std::collections::BTreeMap;
use std::sync::Arc;

use egui::{Align, Response, Ui};

use crate::state::workspace::{
    ConfigurationExecutionBinding, ConfigurationExecutionPlan, DEFAULT_SCHEMATIC_VIEW,
    DesignProjection,
};
use crate::state::{
    CellViewRef, ComponentType, DesignManagementCatalog, InstancePath, LibraryCellInstance,
    LibraryManager, SheetId,
};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::Tokens;
use crate::workbench::app_state::Model;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::slots::DesignState;
use crate::workbench::slots::RunsState;
use crate::workbench::state::WorkbenchSession;
use crate::workbench::state::{NavigatorTreeNode, NavigatorTreeState};

use super::{
    DesignNavigatorSection, NavigatorObject, WorkbenchIcon, empty_navigator_row, matches_query,
    navigator_object_context_menu, navigator_section_header, normalized,
};
use crate::workbench::docks::navigator::rail::{self, RailDisclosure, RailFold};
use crate::workbench::docks::navigator::{
    SCHEMATIC_NAV_LABEL_SIZE, SCHEMATIC_NAV_META_SIZE, SCHEMATIC_NAV_ROW_HEIGHT,
};

/// Rows the tree paints before it stops and says that it stopped.
///
/// The expanded hierarchy is bounded by the resolver at a million instances; a
/// navigator column is not a place to put a million rows. The cap is a
/// rendering decision, and the row that states it is part of the contract.
const TREE_ROW_BUDGET: usize = 500;

/// Horizontal offset one nesting level adds, matching the navigator's own
/// indented rows.
const TREE_LEVEL_INDENT: f32 = 14.0;

/// What a row says when its master is one the engine implements itself.
///
/// Both rails offer to open a master, and a reader has no way to tell by
/// looking which ones can be opened — so the ones that cannot say so where the
/// gesture would have been made.
const DEVICE_MASTER_HINT: &str =
    "Built-in device model: the engine implements it, so there is no view to open";

// -----------------------------------------------------------------------------
// Model
// -----------------------------------------------------------------------------

/// What the tree reads: one frozen projection, the project's sheet catalogs,
/// and the filter the navigator is holding.
pub struct TreeSource<'a> {
    pub projection: &'a DesignProjection,
    pub sheets: &'a DesignManagementCatalog,
    /// The project's own libraries, asked only whether a master names a view
    /// they hold — which is what decides whether descending into it lands
    /// anywhere.
    pub libraries: &'a LibraryManager,
    /// Folded filter text, empty when the navigator is unfiltered.
    pub query: &'a str,
}

/// How far one occurrence can be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OccurrenceState {
    /// Bound, with nothing below it.
    Leaf,
    /// Bound, with children this frame did not build.
    Collapsed,
    /// Bound, with its children in the rows that follow it.
    Expanded,
    /// Its master already stands on its own ancestry, so the design stops
    /// here and so does the tree.
    Recursive,
    /// The design places the instance and the plan bound nothing there.
    Unbound,
    /// Bound to a master the engine implements itself — a built-in XSPICE
    /// code model or a generated Verilog-A device. These are staged under the
    /// engine's own `rspice` namespace, which is a binding label and not a
    /// library, so there is no cell view behind the row to descend into.
    Device,
}

impl OccurrenceState {
    /// Whether descending into this occurrence would land anywhere.
    pub const fn is_bound(self) -> bool {
        matches!(self, Self::Leaf | Self::Collapsed | Self::Expanded)
    }

    /// What the row says about itself when that is a condition rather than
    /// the master it stands on.
    ///
    /// A device row is not one of them: the model it stands on is the useful
    /// thing to read there, and it is not a condition to warn about.
    const fn note(self) -> Option<&'static str> {
        match self {
            Self::Recursive => Some("recursive"),
            Self::Unbound => Some("unbound"),
            Self::Leaf | Self::Collapsed | Self::Expanded | Self::Device => None,
        }
    }
}

/// One occurrence, as the tree paints it.
pub struct OccurrenceRow {
    pub path: InstancePath,
    /// The instance stepped through to reach it; the root cell at the top.
    pub label: String,
    pub master: CellViewRef,
    pub state: OccurrenceState,
}

/// One row of the occurrence tree, in paint order.
pub enum DesignTreeRow {
    Occurrence(OccurrenceRow),
    /// One sheet of the occurrence above it, offered only where its cell view
    /// has more than one — a single-sheet cell view is its sheet.
    Sheet {
        occurrence: InstancePath,
        id: SheetId,
        name: String,
        depth: usize,
    },
    /// The walk reached [`TREE_ROW_BUDGET`] and stopped.
    Truncated,
}

impl DesignTreeRow {
    /// The occurrence this row belongs to: itself for an occurrence, its owner
    /// for a sheet.
    fn occurrence(&self) -> Option<&InstancePath> {
        match self {
            Self::Occurrence(row) => Some(&row.path),
            Self::Sheet { occurrence, .. } => Some(occurrence),
            Self::Truncated => None,
        }
    }
}

/// The occurrence tree, from the design root down to whatever is unfolded.
pub fn occurrence_rows(source: &TreeSource<'_>, tree: &NavigatorTreeState) -> Vec<DesignTreeRow> {
    let plan = source.projection.plan();
    let root = InstancePath::root();
    let Some(binding) = plan.binding(&root) else {
        return Vec::new();
    };
    let walk = Walk { source, plan, tree };
    let mut ancestry = Vec::new();
    let mut budget = TREE_ROW_BUDGET;
    let mut rows = walk
        .visit(&root, binding, &mut ancestry, &mut budget)
        .unwrap_or_default();
    if budget == 0 {
        rows.push(DesignTreeRow::Truncated);
    }
    rows
}

/// One walk of the occurrence tree, against one reading position.
struct Walk<'a> {
    source: &'a TreeSource<'a>,
    plan: &'a ConfigurationExecutionPlan,
    tree: &'a NavigatorTreeState,
}

impl Walk<'_> {
    /// One occurrence and everything unfolded beneath it, or `None` when a
    /// filter is active and neither it nor anything below it answers to it.
    fn visit(
        &self,
        path: &InstancePath,
        binding: &ConfigurationExecutionBinding,
        ancestry: &mut Vec<String>,
        budget: &mut usize,
    ) -> Option<Vec<DesignTreeRow>> {
        if *budget == 0 {
            return None;
        }
        let filtering = !self.source.query.is_empty();
        let master = binding.resolved_reference().clone();
        let label = path
            .segments()
            .last()
            .cloned()
            .unwrap_or_else(|| master.cell.clone());
        let authored = authored_view(self.source.libraries, &master);
        // A cell view with several sheets lists them, whether or not it
        // places a block, as a flat design's top cell does.
        let expandable = authored
            && !binding.stop_boundary()
            && (places_instances(self.source.projection, &master)
                || !sheets_of(self.source.sheets, &master).is_empty());
        // A filter asks about the whole design, so it unfolds what it finds
        // instead of waiting to be unfolded.
        let unfold = expandable
            && (filtering
                || self
                    .tree
                    .is_expanded(&NavigatorTreeNode::Occurrence(path.fold_key())));
        let mut matched = !filtering
            || matches_query(self.source.query, &[label.as_str(), &master.display_path()]);
        let mut children = Vec::new();
        if unfold {
            matched |= self.visit_children(path, &master, ancestry, budget, &mut children);
        }

        if !matched {
            return None;
        }
        *budget = budget.saturating_sub(1);
        let state = if !authored {
            OccurrenceState::Device
        } else if !expandable {
            OccurrenceState::Leaf
        } else if unfold {
            OccurrenceState::Expanded
        } else {
            OccurrenceState::Collapsed
        };
        let mut rows = Vec::with_capacity(children.len() + 1);
        rows.push(DesignTreeRow::Occurrence(OccurrenceRow {
            path: path.clone(),
            label,
            master,
            state,
        }));
        rows.append(&mut children);
        Some(rows)
    }

    /// The sheets and the instances one unfolded occurrence owns. Returns
    /// whether anything below answered to the filter.
    fn visit_children(
        &self,
        path: &InstancePath,
        master: &CellViewRef,
        ancestry: &mut Vec<String>,
        budget: &mut usize,
        rows: &mut Vec<DesignTreeRow>,
    ) -> bool {
        let filtering = !self.source.query.is_empty();
        let mut matched = false;
        for (id, name) in sheets_of(self.source.sheets, master) {
            if filtering && !matches_query(self.source.query, &[name.as_str()]) {
                continue;
            }
            matched = true;
            *budget = budget.saturating_sub(1);
            rows.push(DesignTreeRow::Sheet {
                occurrence: path.clone(),
                id,
                name,
                depth: path.depth() + 1,
            });
        }
        ancestry.push(identity(master));
        for placed in placed_instances(self.source.projection, master) {
            let Ok(child) = path.child(&placed.name) else {
                continue;
            };
            if let Some(binding) = self.plan.binding(&child) {
                if let Some(mut subtree) = self.visit(&child, binding, ancestry, budget) {
                    matched = true;
                    rows.append(&mut subtree);
                }
                continue;
            }
            if filtering
                && !matches_query(
                    self.source.query,
                    &[placed.name.as_str(), &placed.requested.display_path()],
                )
            {
                continue;
            }
            matched = true;
            *budget = budget.saturating_sub(1);
            rows.push(DesignTreeRow::Occurrence(OccurrenceRow {
                state: if ancestry.contains(&identity(&placed.requested)) {
                    OccurrenceState::Recursive
                } else {
                    OccurrenceState::Unbound
                },
                path: child,
                label: placed.name,
                master: placed.requested,
            }));
        }
        ancestry.pop();
        matched
    }
}

/// One instance the design places under a master.
struct PlacedInstance {
    name: String,
    requested: CellViewRef,
}

/// The instances one master places, in the order the design placed them.
///
/// This is the set the hierarchy resolver descends — a cell instance carrying
/// a library binding — read from the projection's materialized buffer.
fn placed_instances(projection: &DesignProjection, master: &CellViewRef) -> Vec<PlacedInstance> {
    materialized(projection, master).map_or_else(Vec::new, |schematic| {
        schematic
            .document()
            .components
            .iter()
            .filter(|component| component.kind == ComponentType::CellInstance)
            .filter_map(|component| {
                component
                    .library_cell
                    .as_ref()
                    .map(|binding| PlacedInstance {
                        name: component.name.clone(),
                        requested: requested_reference(binding),
                    })
            })
            .collect()
    })
}

/// Whether a master names a view the project's libraries actually hold.
///
/// The plan binds two kinds of master. One is a cell view somebody authored,
/// which both rails can open. The other is a device the engine implements —
/// a built-in XSPICE code model, a generated Verilog-A device — staged under
/// the `rspice` namespace, which no library carries and no document can be
/// opened from. Offering to open the second kind hands the reader a blank
/// schematic belonging to no cell, and re-roots every other rail onto it, so
/// the rails ask this before they offer the gesture.
pub fn authored_view(libraries: &LibraryManager, reference: &CellViewRef) -> bool {
    libraries
        .get_library(&reference.library)
        .and_then(|library| library.get_cell(&reference.cell))
        .and_then(|cell| cell.get_view(&reference.view))
        .is_some()
}

/// Whether a master places anything at all. This is what decides a disclosure
/// control, so it is asked without building the list a folded node will never
/// show.
fn places_instances(projection: &DesignProjection, master: &CellViewRef) -> bool {
    materialized(projection, master).is_some_and(|schematic| {
        schematic.document().components.iter().any(|component| {
            component.kind == ComponentType::CellInstance && component.library_cell.is_some()
        })
    })
}

/// The cell view one placed binding asks for, with the resolver's own symbol
/// substitution applied: placing a symbol requests the schematic behind it.
fn requested_reference(binding: &LibraryCellInstance) -> CellViewRef {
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
fn materialized<'a>(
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

/// The sheets of one cell view, in page order, and only where there is more
/// than one: a single-sheet cell view *is* its sheet, and a node offering to
/// enter what is already on screen is a row that does nothing.
pub fn sheets_of(
    catalog: &DesignManagementCatalog,
    master: &CellViewRef,
) -> Vec<(SheetId, String)> {
    let Some(sheets) = catalog.sheet_catalog(&master.key()) else {
        return Vec::new();
    };
    if sheets.sheets().len() < 2 {
        return Vec::new();
    }
    sheets
        .sheets()
        .iter()
        .map(|sheet| (sheet.id(), sheet.name().to_owned()))
        .collect()
}

/// What the resolver recorded against a master that did not resolve: the
/// condition in its own spelling, and why, where it said why.
pub struct MasterCondition {
    pub label: &'static str,
    pub diagnostic: Option<String>,
}

/// One master row: a cell view the design names, how many occurrences reach
/// it, and what became of it.
pub struct MasterRow {
    pub view: String,
    pub occurrences: usize,
    /// `None` while every occurrence of this master resolved.
    pub condition: Option<MasterCondition>,
}

/// Every master the design names, grouped library, then cell, then view.
///
/// Read from the resolution and not from the execution plan. The plan carries
/// only what resolved, so a master the design cannot find — a deleted cell, a
/// view the active configuration rejected — was absent from a rail called
/// Masters and absent from its count, while the Occurrences rail showed its
/// instances as `unbound`. The broken master is the one a reader most needs
/// to find here, so this rail is the one place that must not hide it.
///
/// Still the design's masters and not the library's: the resolution names a
/// cell view because the design reaches for it, and a library entry nothing
/// instantiates is still not a master of this design.
///
/// An unresolved master is counted the way a resolved one is. The number is
/// how many places in the design reach for it, which is what says how much
/// the breakage costs; a master that resolves nowhere would otherwise read as
/// a master used nowhere. The resolution already groups by master and keeps
/// the exact expanded multiplicity, so the count is its `instance_count` and
/// not a second tally of the same thing. Rows that name one cell view and
/// differ only in configured view order are one master here, and the first
/// condition any of them recorded is the one the row states — a master that
/// resolved somewhere and broke somewhere else is a broken master.
pub fn declared_masters(
    projection: &DesignProjection,
    query: &str,
) -> BTreeMap<String, BTreeMap<String, Vec<MasterRow>>> {
    let mut counted: BTreeMap<String, BTreeMap<String, BTreeMap<String, MasterRow>>> =
        BTreeMap::new();
    for binding in &projection.hierarchy_resolution().bindings {
        let reference = &binding.reference;
        if !matches_query(
            query,
            &[
                reference.library.as_str(),
                reference.cell.as_str(),
                reference.view.as_str(),
            ],
        ) {
            continue;
        }
        let row = counted
            .entry(reference.library.clone())
            .or_default()
            .entry(reference.cell.clone())
            .or_default()
            .entry(reference.view.clone())
            .or_insert_with(|| MasterRow {
                view: reference.view.clone(),
                occurrences: 0,
                condition: None,
            });
        row.occurrences = row.occurrences.saturating_add(binding.instance_count);
        if !binding.status.is_resolved() && row.condition.is_none() {
            row.condition = Some(MasterCondition {
                label: binding.status.label(),
                diagnostic: binding.diagnostic.clone(),
            });
        }
    }
    counted
        .into_iter()
        .map(|(library, cells)| {
            let cells = cells
                .into_iter()
                .map(|(cell, views)| (cell, views.into_values().collect()))
                .collect();
            (library, cells)
        })
        .collect()
}

// -----------------------------------------------------------------------------
// Rendering
// -----------------------------------------------------------------------------

/// One tree row's paint request.
pub(super) struct TreeRow<'a> {
    pub id: egui::Id,
    pub level: usize,
    /// Present when the node has children to disclose: which way it stands,
    /// and where that position is kept so the keyboard can move it too.
    pub disclosure: Option<RailDisclosure>,
    pub icon: WorkbenchIcon,
    pub label: &'a str,
    /// The label names a net or a deck identifier rather than a design object,
    /// so it is set in the mono face the deck is read in.
    pub mono: bool,
    pub meta: Option<&'a str>,
    /// The meta states a condition rather than a name or a count, so it is
    /// painted as one.
    pub alert: bool,
    /// The meta is half of what the row says (a net's pin count), so a reader
    /// working by ear is told it with the name, as the object rails' own rows
    /// announce theirs.
    pub announce_meta: bool,
    pub selected: bool,
    /// The row is where the canvas stands (the occurrence or the sheet in
    /// front), which is told apart from what is selected.
    pub current: bool,
}

/// What the reader did to one row.
pub(super) struct TreeRowResponse {
    pub row: Response,
    /// Present exactly when the row disclosed children.
    pub disclosure: Option<Response>,
}

/// Paint one tree row, with its disclosure control as its own hit target.
///
/// The two gestures mean different things — unfolding a node reads it,
/// activating it navigates to it — and a tree that conflates them cannot show
/// a subtree without leaving the sheet the reader is on.
///
/// The object rails share this painter wherever a row has to state a condition
/// in its meta column, because the navigator's own indented row paints every
/// meta faint and a warning that reads as a count is not a warning.
pub(super) fn tree_row(ui: &mut Ui, row: TreeRow<'_>) -> TreeRowResponse {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), SCHEMATIC_NAV_ROW_HEIGHT),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            row.selected,
            match row.meta {
                Some(meta) if row.announce_meta => format!("{}, {meta}", row.label),
                _ => row.label.to_owned(),
            },
        )
    });
    let unfolded = row
        .disclosure
        .as_ref()
        .map(|disclosure| disclosure.unfolded);
    if let Some(unfolded) = unfolded {
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_expanded(unfolded);
        });
    }
    if row.selected || response.hovered() {
        ui.painter().rect_filled(
            rect,
            0.0,
            if row.selected {
                t.color.accent_dim
            } else {
                t.color.bg_hover
            },
        );
    }
    if row.selected {
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                rect.left_top(),
                egui::pos2(rect.left() + 2.0, rect.bottom()),
            ),
            0.0,
            t.color.accent,
        );
    }

    let indent = TREE_LEVEL_INDENT * row.level as f32;
    let caret_id = row.id.with("disclosure");
    let disclosure = unfolded.map(|unfolded| {
        let caret = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 14.0 + indent, rect.center().y),
            egui::Vec2::splat(SCHEMATIC_NAV_ROW_HEIGHT),
        );
        let response = ui.interact(caret, caret_id, egui::Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::Button,
                ui.is_enabled(),
                unfolded,
                if unfolded { "Collapse" } else { "Expand" },
            )
        });
        let glyph = if unfolded {
            WorkbenchIcon::ChevronDown
        } else {
            WorkbenchIcon::ChevronRight
        };
        glyph.paint(
            ui.painter(),
            egui::Rect::from_center_size(caret.center(), egui::Vec2::splat(9.0)),
            if response.hovered() {
                t.color.text
            } else {
                t.color.text_faint
            },
        );
        theme::paint_focus_ring(ui, &response, caret);
        response
    });

    row.icon.paint(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::pos2(rect.left() + 33.5 + indent, rect.center().y),
            egui::Vec2::splat(15.0),
        ),
        if row.selected || row.current {
            t.color.text
        } else {
            t.color.text_dim
        },
    );
    let meta_color = if row.alert {
        t.color.warn
    } else {
        t.color.text_faint
    };
    let meta_width = row.meta.map_or(0.0, |meta| {
        ui.painter()
            .layout_no_wrap(
                meta.to_owned(),
                theme::mono(SCHEMATIC_NAV_META_SIZE, FontWeight::Regular),
                meta_color,
            )
            .size()
            .x
    });
    let label_left = rect.left() + 47.0 + indent;
    let label_right = if row.meta.is_some() {
        rect.right() - 14.0 - meta_width
    } else {
        rect.right() - 8.0
    };
    ui.painter()
        .with_clip_rect(egui::Rect::from_x_y_ranges(
            label_left..=label_right.max(label_left),
            rect.y_range(),
        ))
        .text(
            egui::pos2(label_left, rect.center().y),
            egui::Align2::LEFT_CENTER,
            row.label,
            {
                let weight = if row.current {
                    FontWeight::SemiBold
                } else {
                    FontWeight::Regular
                };
                if row.mono {
                    theme::mono(SCHEMATIC_NAV_LABEL_SIZE, weight)
                } else {
                    theme::sans(SCHEMATIC_NAV_LABEL_SIZE, weight)
                }
            },
            if row.selected || row.current {
                t.color.text
            } else {
                t.color.text_dim
            },
        );
    if let Some(meta) = row.meta {
        ui.painter().text(
            egui::pos2(rect.right() - 8.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            meta,
            theme::mono(SCHEMATIC_NAV_META_SIZE, FontWeight::Regular),
            meta_color,
        );
    }
    theme::paint_focus_ring(ui, &response, rect);
    // The caret is a hit target of its own and sits in the Tab ring beside the
    // row, so the traversal is told about both: a reader who arrives on the
    // caret is on the row, not between two of them.
    //
    // One level deeper than the row draws itself, because the rail's level 0
    // is the section band this tree hangs under.
    rail::row_with_caret(ui, &response, caret_id, row.level + 1, row.disclosure);
    TreeRowResponse {
        row: response,
        disclosure,
    }
}

/// The Masters group: every cell view this design binds, library then cell
/// then view, with the number of occurrences that reach each one.
pub(super) fn masters_section(
    ui: &mut Ui,
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
) -> bool {
    let query = normalized(wb.navigator_filter());
    let Some(projection) = resolved_projection(ui, model, DesignNavigatorSection::Masters) else {
        return true;
    };
    let masters = declared_masters(&projection, &query);
    let total = masters
        .values()
        .flat_map(|cells| cells.values())
        .map(|views| views.len())
        .sum::<usize>();
    // While a filter is typed, a rail it empties is not drawn at all: one
    // line under Find says when nothing matches anywhere.
    if masters.is_empty() && !query.is_empty() {
        return false;
    }
    if !navigator_section_header(ui, DesignNavigatorSection::Masters, &total.to_string()) {
        return true;
    }
    // An empty rail says so with the "0" on its band.
    if masters.is_empty() {
        return true;
    }

    let workspace = wb.workspace;
    let mut tree = std::mem::take(wb.navigator_trees.for_workspace(workspace));
    let mut open = None;
    for (library, cells) in &masters {
        let library_node = NavigatorTreeNode::Master(library.to_ascii_lowercase());
        let unfolded = !query.is_empty() || tree.is_expanded(&library_node);
        let cell_count = cells.len().to_string();
        let response = tree_row(
            ui,
            TreeRow {
                id: ui.id().with(("navigator-master-library", library)),
                level: 0,
                disclosure: Some(RailDisclosure {
                    unfolded,
                    fold: RailFold::Tree(library_node.clone()),
                }),
                icon: WorkbenchIcon::Models,
                label: library.as_str(),
                mono: false,
                meta: Some(cell_count.as_str()),
                alert: false,
                announce_meta: false,
                selected: false,
                current: false,
            },
        );
        if response.row.clicked() || response.disclosure.is_some_and(|caret| caret.clicked()) {
            tree.toggle(library_node);
        }
        if !unfolded {
            continue;
        }
        for (cell, views) in cells {
            let key = format!("{library}/{cell}").to_ascii_lowercase();
            let cell_node = NavigatorTreeNode::Master(key.clone());
            let unfolded = !query.is_empty() || tree.is_expanded(&cell_node);
            let view_count = views.len().to_string();
            let response = tree_row(
                ui,
                TreeRow {
                    id: ui.id().with(("navigator-master-cell", &key)),
                    level: 1,
                    disclosure: Some(RailDisclosure {
                        unfolded,
                        fold: RailFold::Tree(cell_node.clone()),
                    }),
                    icon: WorkbenchIcon::Design,
                    label: cell.as_str(),
                    mono: false,
                    meta: Some(view_count.as_str()),
                    alert: false,
                    announce_meta: false,
                    selected: false,
                    current: false,
                },
            );
            if response.row.clicked() || response.disclosure.is_some_and(|caret| caret.clicked()) {
                tree.toggle(cell_node);
            }
            cell_context_menu(&response.row, model, wb, library, cell);
            if !unfolded {
                continue;
            }
            for master in views {
                let reference = CellViewRef::new(library, cell, &master.view);
                let occurrences = master.occurrences.to_string();
                // The meta states a condition rather than a count exactly
                // where there is one — the rail's own grammar, and the same
                // one the occurrence rows below carry.
                let meta = master
                    .condition
                    .as_ref()
                    .map_or(occurrences.as_str(), |condition| condition.label);
                let response = tree_row(
                    ui,
                    TreeRow {
                        id: ui.id().with(("navigator-master-view", reference.key())),
                        level: 2,
                        disclosure: None,
                        icon: WorkbenchIcon::Layers,
                        label: master.view.as_str(),
                        mono: false,
                        meta: Some(meta),
                        alert: master.condition.is_some(),
                        announce_meta: false,
                        selected: model.workspace.content.active_view == reference,
                        current: false,
                    },
                );
                // A master that did not resolve says why, and how much of the
                // design is waiting on it — the count its meta column gave up
                // to state the condition.
                if let Some(condition) = master.condition.as_ref() {
                    let occurrences = master.occurrences;
                    response.row.on_hover_text(match &condition.diagnostic {
                        Some(diagnostic) => format!(
                            "{diagnostic}\nReached from {occurrences} occurrence(s) in this design"
                        ),
                        None => format!(
                            "{} is {}, and is reached from {occurrences} occurrence(s) in this design",
                            reference.display_path(),
                            condition.label
                        ),
                    });
                    continue;
                }
                if !authored_view(&model.library_manager, &reference) {
                    response.row.on_hover_text(DEVICE_MASTER_HINT);
                    continue;
                }
                if response
                    .row
                    .on_hover_text(format!(
                        "Open {}, instantiated {} time(s) in this design",
                        reference.display_path(),
                        master.occurrences
                    ))
                    .clicked()
                {
                    open = Some(reference);
                }
            }
        }
    }
    *wb.navigator_trees.for_workspace(workspace) = tree;
    if let Some(reference) = open {
        design
            .navigation_parts(model, wb, runs)
            .open_workspace_view(reference);
    }
    true
}

/// A Masters cell row's housekeeping, where the reader is drawing: rename,
/// copy, move or delete the cell through the project's reviewed
/// transactions, which remap or count every placement. A library the
/// project may not write offers only Copy, and a master no library holds
/// (one that did not resolve, or a built-in device) has no cell to act on,
/// so its row offers nothing.
fn cell_context_menu(
    row: &Response,
    model: &Model,
    wb: &mut WorkbenchSession,
    library: &str,
    cell: &str,
) {
    use crate::workbench::framework::requests::{CellHousekeeping, CellHousekeepingAction};
    let Some(held) = model
        .library_manager
        .get_library(library)
        .filter(|held| held.get_cell(cell).is_some())
    else {
        return;
    };
    let writable = !held.read_only;
    let (popup, _) = crate::workbench::docks::navigator::row_context_menu(row);
    popup.show(|ui| {
        for (label, action, enabled) in [
            (
                "Rename cell\u{2026}",
                CellHousekeepingAction::Rename,
                writable,
            ),
            ("Copy cell\u{2026}", CellHousekeepingAction::Copy, true),
            ("Move cell\u{2026}", CellHousekeepingAction::Move, writable),
            (
                "Delete cell\u{2026}",
                CellHousekeepingAction::Delete,
                writable,
            ),
        ] {
            if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                wb.outbox.push(CellHousekeeping {
                    library: library.to_owned(),
                    cell: cell.to_owned(),
                    action,
                });
                ui.close();
            }
        }
    });
}

/// What the Occurrences band states beside its title.
///
/// What the rail holds, which is what every band here states — not what this
/// frame disclosed. The tree builds children only under an unfolded node, so
/// counting the rows it painted moved the number whenever the reader folded
/// something: a tally of the furniture rather than of the design, and the one
/// number on the panel that said less the more of it you could see.
///
/// Unfiltered, the figure is the resolver's own: the design root plus every
/// occurrence below it, resolved or not. That is the same count preflight and
/// the configuration surface report, so the three surfaces cannot disagree
/// about how big the design is, and it stays right when the row budget cuts
/// the walk short — the truncation row says the list is cut, not the count.
///
/// Under a filter the band answers the filter instead, the way the object
/// rails do: the filter asks about the whole design and the walk has already
/// unfolded everything that answered, so the rows are the answer.
pub fn occurrence_band_count(
    projection: &DesignProjection,
    query: &str,
    rows: &[DesignTreeRow],
) -> usize {
    if query.is_empty() {
        return projection.hierarchy_resolution().total_instances;
    }
    rows.iter()
        .filter(|row| matches!(row, DesignTreeRow::Occurrence(_)))
        .count()
}

/// The Occurrences group: the design root and everything unfolded below it.
pub fn occurrences_section(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) -> bool {
    let query = normalized(cx.wb.navigator_filter());
    let Some(projection) = resolved_projection(ui, cx.model, DesignNavigatorSection::Occurrences)
    else {
        return true;
    };
    let workspace = cx.wb.workspace;
    let mut tree = std::mem::take(cx.wb.navigator_trees.for_workspace(workspace));
    reveal_canvas_selection(cx.model, &mut tree);
    let rows = occurrence_rows(
        &TreeSource {
            projection: projection.as_ref(),
            sheets: &cx.model.workspace.content.design_management,
            libraries: &cx.model.library_manager,
            query: query.as_str(),
        },
        &tree,
    );
    let occurrences = occurrence_band_count(projection.as_ref(), query.as_str(), &rows);

    // While a filter is typed, a rail it empties is not drawn at all: one
    // line under Find says when nothing matches anywhere.
    if rows.is_empty() && !query.is_empty() {
        *cx.wb.navigator_trees.for_workspace(workspace) = tree;
        return false;
    }
    if !navigator_section_header(
        ui,
        DesignNavigatorSection::Occurrences,
        &occurrences.to_string(),
    ) {
        *cx.wb.navigator_trees.for_workspace(workspace) = tree;
        return true;
    }
    if rows.is_empty() {
        *cx.wb.navigator_trees.for_workspace(workspace) = tree;
        empty_navigator_row(ui, "The top cell has no schematic.");
        return true;
    }

    // Where the canvas stands is marked only on the design it stands in: a
    // library cell opened on its own is no occurrence of this tree.
    let content = &cx.model.workspace.content;
    let tree_root = rows.iter().find_map(|entry| match entry {
        DesignTreeRow::Occurrence(row) if row.path.depth() == 0 => Some(row.master.key()),
        _ => None,
    });
    let active = tree_root
        .is_some_and(|root| {
            root.eq_ignore_ascii_case(&content.active_occurrence_or_root().root.key())
        })
        .then(|| content.occurrence_path());
    let active_sheet = cx.model.active_sheet_id();
    let selected = canvas_selected_occurrence(cx.model);
    let scroll_to = tree.take_scroll_to();
    let mut descend = None;
    let mut locate = None;
    let mut refused = None;
    let mut enter_sheet = None;
    for entry in &rows {
        let painted = match entry {
            DesignTreeRow::Occurrence(row) => {
                let note = row
                    .state
                    .note()
                    .map_or_else(|| row.master.cell.clone(), str::to_owned);
                let mut response = tree_row(
                    ui,
                    TreeRow {
                        id: ui.id().with(("navigator-occurrence", row.path.fold_key())),
                        level: row.path.depth(),
                        disclosure: matches!(
                            row.state,
                            OccurrenceState::Collapsed | OccurrenceState::Expanded
                        )
                        .then(|| RailDisclosure {
                            unfolded: row.state == OccurrenceState::Expanded,
                            fold: RailFold::Tree(NavigatorTreeNode::Occurrence(
                                row.path.fold_key(),
                            )),
                        }),
                        icon: if row.state == OccurrenceState::Recursive {
                            WorkbenchIcon::Refresh
                        } else {
                            WorkbenchIcon::Instance
                        },
                        label: row.label.as_str(),
                        mono: false,
                        meta: Some(note.as_str()),
                        alert: row.state.note().is_some(),
                        announce_meta: false,
                        selected: selected.as_ref() == Some(&row.path),
                        current: active.as_ref() == Some(&row.path),
                    },
                );
                if let Some(reason) = cannot_open(row) {
                    response.row = response.row.on_hover_text(reason);
                }
                // A click finds the block on the sheet that places it; a
                // double-click goes into it. The top cell has nothing above
                // it to be found on, so a click opens it.
                let opens = response.row.double_clicked()
                    || (row.path.depth() == 0 && response.row.clicked());
                if response.disclosure.is_some_and(|caret| caret.clicked()) {
                    tree.toggle(NavigatorTreeNode::Occurrence(row.path.fold_key()));
                } else if opens {
                    tree.select(row.path.clone());
                    match cannot_open(row) {
                        Some(reason) => refused = Some(reason),
                        None => descend = Some(row.path.clone()),
                    }
                } else if response.row.clicked() {
                    tree.select(row.path.clone());
                    locate = Some((row.path.clone(), row.label.clone()));
                    refused = cannot_open(row).filter(|_| row.state != OccurrenceState::Device);
                }
                occurrence_context_menu(&response.row, cx, row);
                Some(response.row)
            }
            DesignTreeRow::Sheet {
                occurrence,
                id,
                name,
                depth,
            } => {
                let response = tree_row(
                    ui,
                    TreeRow {
                        id: ui
                            .id()
                            .with(("navigator-sheet", occurrence.fold_key(), *id)),
                        level: *depth,
                        disclosure: None,
                        icon: WorkbenchIcon::File,
                        label: name.as_str(),
                        mono: false,
                        // The row's own file icon already says it is a
                        // sheet, on every sheet row there is.
                        meta: None,
                        alert: false,
                        announce_meta: false,
                        selected: false,
                        current: active.as_ref() == Some(occurrence) && active_sheet == Some(*id),
                    },
                );
                if response.row.clicked() {
                    enter_sheet = Some((occurrence.clone(), *id));
                }
                Some(response.row)
            }
            DesignTreeRow::Truncated => {
                empty_navigator_row(
                    ui,
                    "This hierarchy is longer than the navigator lists; filter it to reach the rest",
                );
                None
            }
        };
        if let (Some(response), Some(target), Some(path)) =
            (painted, scroll_to.as_ref(), entry.occurrence())
            && target == path
        {
            response.scroll_to_me(Some(Align::Center));
        }
    }
    *cx.wb.navigator_trees.for_workspace(workspace) = tree;

    if let Some((occurrence, sheet)) = enter_sheet {
        open_occurrence(cx.state, cx.model, cx.wb, cx.runs, &occurrence);
        let outcome = cx
            .model
            .activate_sheet(sheet, cx.state.interaction.drag.let_go());
        let _ = cx.wb.report(outcome);
    } else if let Some(path) = descend {
        open_occurrence(cx.state, cx.model, cx.wb, cx.runs, &path);
    } else if let Some((path, instance)) = locate {
        locate_occurrence(cx, &path, &instance);
    }
    if let Some(reason) = refused {
        cx.wb.prompt(reason);
    }
    true
}

/// Why an occurrence row cannot be opened, as the row's hover and a refused
/// open say it; `None` for a row that opens.
fn cannot_open(row: &OccurrenceRow) -> Option<String> {
    match row.state {
        OccurrenceState::Leaf | OccurrenceState::Collapsed | OccurrenceState::Expanded => None,
        OccurrenceState::Device => Some(DEVICE_MASTER_HINT.to_owned()),
        OccurrenceState::Unbound => Some(format!(
            "{} cannot be opened: the configuration binds no view of {} there.",
            row.label,
            row.master.display_path()
        )),
        OccurrenceState::Recursive => Some(format!(
            "{} cannot be opened: {} already encloses it, so it would place itself.",
            row.label,
            row.master.display_path()
        )),
    }
}

/// Find the block an occurrence row stands for on the sheet that places it:
/// its parent occurrence opens, and the instance is selected and centred
/// on its own sheet.
fn locate_occurrence(cx: &mut Cx<'_, DesignFeature>, path: &InstancePath, instance: &str) {
    let Some(parent) = path.parent() else {
        return;
    };
    open_occurrence(cx.state, cx.model, cx.wb, cx.runs, &parent);
    if cx.model.workspace.content.occurrence_path() != parent {
        return;
    }
    let Some((id, position)) = cx
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name.eq_ignore_ascii_case(instance))
        .map(|component| (component.id, component.pos))
    else {
        return;
    };
    super::show_navigator_component(cx, id, position);
}

/// The occurrence of the one block the canvas has selected, if it has one.
fn canvas_selected_occurrence(model: &Model) -> Option<InstancePath> {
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

/// The design projection, or the reason there is none, stated in the
/// section's own place. A tree built from the editor's buffers would offer
/// occurrences the run has no binding for.
fn resolved_projection(
    ui: &mut Ui,
    model: &Model,
    section: DesignNavigatorSection,
) -> Option<Arc<DesignProjection>> {
    match model.design_projection_through_gesture() {
        Ok(projection) => Some(projection),
        Err(error) => {
            if navigator_section_header(ui, section, "\u{2014}") {
                empty_navigator_row(ui, &error.to_string());
            }
            None
        }
    }
}

/// The context menu of the object one occurrence row stands for.
///
/// Those commands act on a selected object in the sheet on screen, so the menu
/// is offered exactly where there is one: on a child of the occurrence being
/// edited. A row deeper in the tree names an instance none of them can reach.
fn occurrence_context_menu(
    response: &Response,
    cx: &mut Cx<'_, DesignFeature>,
    row: &OccurrenceRow,
) {
    if row.path.parent().as_ref() != Some(&cx.model.workspace.content.occurrence_path()) {
        return;
    }
    let Some(object) = cx
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name.eq_ignore_ascii_case(&row.label))
        .map(|component| NavigatorObject::Component {
            id: component.id,
            label: component.name.clone(),
            position: component.pos,
        })
    else {
        return;
    };
    navigator_object_context_menu(response, cx, object);
}

/// Point the tree at the instance the canvas has selected.
///
/// The canvas names an occurrence and the tree reveals it; the other
/// direction is the row click, which finds the block on its sheet.
fn reveal_canvas_selection(model: &Model, tree: &mut NavigatorTreeState) {
    let Some(path) = canvas_selected_occurrence(model) else {
        return;
    };
    if tree.selection() == Some(&path) {
        return;
    }
    let mut ancestor = InstancePath::root();
    tree.expand(NavigatorTreeNode::Occurrence(ancestor.fold_key()));
    for segment in path.segments() {
        let Ok(next) = ancestor.child(segment) else {
            return;
        };
        ancestor = next;
        tree.expand(NavigatorTreeNode::Occurrence(ancestor.fold_key()));
    }
    tree.reveal(path);
}

/// Land the session on one occurrence, through the descent the breadcrumb
/// uses.
///
/// Every master is read from the plan before anything moves, so a path the
/// projection cannot spell end to end navigates nowhere rather than part of
/// the way. A path ending on a master the engine implements itself is one of
/// those: there is no cell view behind a built-in XSPICE code model or a
/// generated Verilog-A device, and landing on one would re-root the session
/// onto a blank schematic belonging to no cell. Ascending to the shared prefix
/// and descending only the rest is what keeps a click on a sibling from
/// re-entering every level it already stands on.
pub fn open_occurrence(
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
    path: &InstancePath,
) {
    let Ok(projection) = model.workspace.design_projection(
        &model.library_manager,
        &model.workspace.content.active_view,
        &model.schematic,
    ) else {
        return;
    };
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
    drop(projection);
    if let Some((_, terminal)) = steps.last()
        && !authored_view(&model.library_manager, terminal)
    {
        return;
    }

    let rooted_here = model
        .workspace
        .content
        .active_occurrence()
        .is_some_and(|occurrence| occurrence.root == root);
    let current = model.workspace.content.occurrence_path();
    let shared = if rooted_here {
        shared_prefix(&current, path)
    } else {
        design
            .navigation_parts(model, wb, runs)
            .descend_into_instance(None, root);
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
