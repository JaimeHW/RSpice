//! The design panel: the Navigator and the component shelf, with the tab
//! strip over them.
//!
//! The Navigator shows the structure of the design as a tree
//! ([`hierarchy_tree`]) and, under it, one list at a time of what the drawing
//! on the canvas holds ([`lists`]). While its search field holds text one
//! list of what the whole design holds of it stands in their place
//! ([`results`]).
//!
//! The panel's other tab is [`shelf`], which answers the opposite question:
//! what could be added.

use std::collections::BTreeMap;

use egui::{Key, Modifiers, Panel, Response, ScrollArea, Ui};
use rspice_ui_kit::arranged::Noted as _;
use serde::{Deserialize, Serialize};

use crate::schematic::view::sheet_visibility::{self, SheetScope};
use crate::state::{Point, SheetId};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::app::actions::reveal::{place_in_front, reaches_in};
use crate::workbench::app::dialogs::find_replace;
use crate::workbench::app_state::Model;
use crate::workbench::design::{DesignFeature, own_command_available};
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::{FocusNavigatorSearch, ShowOnSchematic};
use crate::workbench::slots::DesignState;
use crate::workbench::slots::RunsState;
use crate::workbench::state::WorkbenchSession;
use rspice_design::connectivity::summary::DesignNet;
use rspice_design::schematic::selection::Selection;

use crate::workbench::design::commands::DesignCommand;
use crate::workbench::design_system::WorkbenchIcon;
use crate::workbench::docks::navigator::rail;
use crate::workbench::docks::navigator::{
    PanelSearchKeys, SCHEMATIC_NAV_ROW_HEIGHT, panel_search_keys_counted, row_context_menu,
    search_focus_requested,
};
use crate::workbench::docks::{apply_splitter_step, hold_panel_height, surface_splitter};
use crate::workbench::state::{NavigatorTreeNode, Workspace};

mod cell_menu;
pub mod excitations;
pub mod hierarchy_tree;
pub mod lists;
mod results;
mod rows;
pub(in crate::workbench) mod sheets;
pub mod shelf;
pub mod stimulus;
pub mod symbol;

#[cfg(any(test, feature = "test-support"))]
pub mod tests;

use cell_menu::CellMenu;
use lists::NavigatorList;

/// The part of the panel the design tree takes at most until its divider is
/// dragged, the least it and the list under it keep, and one step of the
/// divider's keys.
const TREE_SHARE_LIMIT: f32 = 0.4;
const TREE_LEAST_ROWS: f32 = 2.0;
const LIST_LEAST_HEIGHT: f32 = 140.0;
const DIVIDER_STEP: f32 = SCHEMATIC_NAV_ROW_HEIGHT;
const TREE_PANEL_ID: &str = "workbench.design.navigator.tree-panel";
/// The air over and under the rows of the design tree.
const TREE_PAD: f32 = 4.0;
/// Air around the switch over the list.
const SWITCH_MARGIN: f32 = 8.0;

/// How the reader has set the Navigator, which the session keeps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NavigatorView {
    /// The list under the design tree.
    pub list: NavigatorList,
    /// The part of the panel the design tree takes, once its divider was
    /// dragged; until then the tree is as tall as its rows.
    pub tree_share: Option<f32>,
}

/// The Navigator's own state.
#[derive(Debug, Clone, Default)]
pub struct NavigatorState {
    pub view: NavigatorView,
    /// The drawing of which only the sheet in view is listed, by its key.
    one_sheet: Option<String>,
    kept: Kept,
}

/// What the Navigator last drew, kept until what it is read from changes.
#[derive(Debug, Clone, Default)]
struct Kept {
    tree: hierarchy_tree::KeptTree,
    lists: lists::KeptLists,
}

impl NavigatorState {
    /// Which objects of the drawing in front are listed: all of them, or
    /// those of the sheet in view once the reader picked a sheet of it.
    pub fn scope(&self, model: &Model) -> SheetScope {
        let key = model.workspace.content.active_schematic_reference().key();
        if self.one_sheet.as_ref() == Some(&key) && model.multi_sheet_catalog().is_some() {
            SheetScope::ActiveSheet
        } else {
            SheetScope::AllSheets
        }
    }

    /// List the sheet in view alone, whichever sheet of this drawing that is.
    pub fn show_one_sheet(&mut self, model: &Model) {
        let drawing = model.workspace.content.active_schematic_reference();
        self.one_sheet = Some(drawing.key());
    }

    fn show_all_sheets(&mut self) {
        self.one_sheet = None;
    }

    /// Keep only how the reader set the panel, as when the project it was
    /// drawn for goes away.
    pub fn forget_project(&mut self) {
        *self = Self {
            view: self.view,
            ..Self::default()
        };
    }
}

pub(in crate::workbench) fn show(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    tabs(ui, cx.state);
    if cx.state.component_shelf_shown() {
        shelf::component_shelf(ui, cx);
    } else {
        navigator(ui, cx);
    }
}

fn tabs(ui: &mut Ui, design: &mut DesignState) {
    let t = Tokens::get(ui.ctx());
    let height = rspice_ui_kit::widgets::TAB_STRIP_H;
    let (rect, tablist_response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::hover(),
    );
    ui.ctx()
        .accesskit_node_builder(tablist_response.id, |node| {
            node.set_role(egui::accesskit::Role::TabList);
            node.set_label("Design side panel");
        });
    ui.painter().hline(
        rect.x_range(),
        rect.bottom(),
        egui::Stroke::new(1.0, t.color.border),
    );
    // Each tab, with whether it is the component shelf's.
    let entries = [(false, "Navigator"), (true, "Component shelf")];
    let tab_ids = [
        ui.id().with(("design-panel-tab", 0)),
        ui.id().with(("design-panel-tab", 1)),
    ];
    // The two pages share the panel's width equally, edge to edge, so the
    // open page's underline meets the panel's edge on its side.
    let tab_width = rect.width() / entries.len() as f32;
    for (index, (shelf, label)) in entries.iter().copied().enumerate() {
        let tab_left = rect.left() + tab_width * index as f32;
        let tab_rect = egui::Rect::from_min_max(
            egui::pos2(tab_left, rect.top()),
            egui::pos2(tab_left + tab_width, rect.bottom()),
        );
        let response = ui.interact(tab_rect, tab_ids[index], egui::Sense::click());
        let selected = design.component_shelf_shown() == shelf;
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::SelectableLabel,
                ui.is_enabled(),
                selected,
                label,
            )
        });
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(egui::accesskit::Role::Tab);
            node.set_label(label);
            node.set_selected(selected);
        });
        if response.hovered() {
            ui.painter().rect_filled(tab_rect, 0.0, t.color.bg_hover);
        }
        ui.painter().text(
            tab_rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            theme::sans(tokens::FS_1, FontWeight::Medium),
            if selected {
                t.color.text
            } else {
                t.color.text_dim
            },
        );
        if selected {
            ui.painter().rect_filled(
                tab_rect.with_min_y(tab_rect.bottom() - 2.0),
                0.0,
                t.color.accent,
            );
        }
        theme::paint_focus_ring(ui, &response, tab_rect);
        // The tab this frame brings forward, as whether it is the shelf's.
        let mut bring_forward = response.clicked().then_some(shelf);
        if response.has_focus() {
            let target = ui.input_mut(|input| {
                if input.consume_key(Modifiers::NONE, Key::ArrowLeft)
                    || input.consume_key(Modifiers::NONE, Key::ArrowRight)
                {
                    Some(1 - index)
                } else if input.consume_key(Modifiers::NONE, Key::Home) {
                    Some(0)
                } else if input.consume_key(Modifiers::NONE, Key::End) {
                    Some(entries.len() - 1)
                } else {
                    None
                }
            });
            if let Some(target) = target {
                bring_forward = Some(entries[target].0);
                ui.memory_mut(|memory| memory.request_focus(tab_ids[target]));
            }
        }
        match bring_forward {
            Some(true) => design.show_component_shelf(),
            Some(false) => design.show_navigator(),
            None => {}
        }
    }
}

pub fn navigator(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    let keys = navigator_search(ui, cx);
    // Enter in the search field shows the next result, Shift+Enter the one
    // before, and the field keeps the keyboard for the next press.
    if keys.submitted {
        let find = cx.wb.navigator_filter().trim().to_owned();
        let forward = !ui.input(|input| input.modifiers.shift);
        find_replace::step_hit(cx.state, cx.model, cx.wb, cx.runs, &find, forward);
        cx.wb.outbox.push(FocusNavigatorSearch);
    }
    // The Replace row stays unfolded while the reader empties the field to
    // type another search; only text in the field puts the results in place
    // of the design.
    let searching = !cx.wb.navigator_filter().trim().is_empty();
    if searching || cx.state.find_replace.replacing {
        results::controls(ui, cx);
    }
    if searching {
        rail_scroll(ui, "workbench.design.navigator.results", keys.rows, |ui| {
            results::list(ui, cx);
        });
        return;
    }
    let (lines, scroll_to) = hierarchy_tree::prepare(cx);
    path_line(ui, cx, &lines);
    let tree = lines.worth_drawing();
    let mut folded = None;
    if tree {
        folded = tree_panel(ui, cx, lines.lines.len(), |ui, cx| {
            rail_scroll(ui, "workbench.design.navigator.tree", keys.rows, |ui| {
                hierarchy_tree::show(ui, cx, &lines, scroll_to);
            })
        });
    }
    list_switch(ui, &mut cx.state.navigator.view.list, tree);
    let list = cx.state.navigator.view.list;
    let unfolded = rail_scroll(ui, list.label(), keys.rows && !tree, |ui| {
        lists::show(ui, cx);
    });
    // Applied after the rows are drawn, exactly as a press on a caret is:
    // every row was laid out against the folds the pass began with.
    if let Some(node) = folded.or(unfolded) {
        let workspace = cx.wb.workspace;
        cx.wb.navigator_trees.for_workspace(workspace).toggle(node);
    }
}

/// A scroll area of rows the arrow keys move through. `enter` puts the
/// keyboard on the first of them. Returns the row the keys folded.
fn rail_scroll(
    ui: &mut Ui,
    salt: &str,
    enter: bool,
    rows: impl FnOnce(&mut Ui),
) -> Option<NavigatorTreeNode> {
    rail::open(ui.ctx());
    ScrollArea::vertical()
        .id_salt(("workbench.design.navigator", salt))
        .auto_shrink([false, false])
        // A tree of two rows is as tall as its two rows.
        .min_scrolled_height(0.0)
        .show(ui, |ui| {
            rows(ui);
            // Inside the scroll area and below the last row: the traversal
            // needs every row before it can answer, and the row it lands on
            // is scrolled to by the area it sits in.
            rail::traverse(ui, enter)
        })
        .noted(ui.ctx())
        .inner
}

/// The design tree's part of the panel: a well on a ground of its own, over
/// a divider that can be dragged.
/// It is as tall as its `rows`, up to [`TREE_SHARE_LIMIT`] of the panel,
/// until the reader sets its share.
fn tree_panel<R>(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    rows: usize,
    contents: impl FnOnce(&mut Ui, &mut Cx<'_, DesignFeature>) -> R,
) -> R {
    let id = egui::Id::new(TREE_PANEL_ID);
    let room = ui.available_height();
    // The panel draws the divider's line inside its own height, under the
    // rows.
    let line = ui.visuals().widgets.noninteractive.bg_stroke.width.round();
    let around = 2.0 * TREE_PAD + line;
    let least = SCHEMATIC_NAV_ROW_HEIGHT * TREE_LEAST_ROWS + around;
    let most = (room - LIST_LEAST_HEIGHT).max(least);
    let view = &mut cx.state.navigator.view;
    let height = match view.tree_share {
        Some(share) => room * share,
        None => (rows as f32 * SCHEMATIC_NAV_ROW_HEIGHT + around).min(room * TREE_SHARE_LIMIT),
    }
    .clamp(least, most);
    let ctx = ui.ctx().clone();
    let (dragged, step) = surface_splitter(
        &ctx,
        id,
        "Resize the design tree",
        height,
        least..=most,
        DIVIDER_STEP,
    );
    if !dragged {
        hold_panel_height(&ctx, id, height);
    }
    if let Some(step) = step {
        let height = apply_splitter_step(height, step, DIVIDER_STEP);
        view.tree_share = height.map(|height| height.clamp(least, most) / room);
    }
    let t = Tokens::get(&ctx);
    let shown = Panel::top(id)
        .default_size(height)
        .size_range(least..=most)
        .resizable(true)
        .frame(
            egui::Frame::new()
                .fill(t.color.bg_app)
                .inner_margin(egui::Margin::symmetric(0, TREE_PAD as i8)),
        )
        .show(ui, |ui| {
            let shown = contents(ui, cx);
            // The panel is as tall as it was set, whatever its rows fill.
            ui.expand_to_include_rect(ui.max_rect());
            shown
        });
    // The divider's own line closes the well below.
    ui.painter().hline(
        shown.response.rect.x_range(),
        shown.response.rect.top() + 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
    if dragged {
        let height = shown.response.rect.height().clamp(least, most);
        cx.state.navigator.view.tree_share = Some(height / room);
    }
    shown.inner
}

/// The switch that says which list stands under the tree, or, where there is
/// none (`under_tree` is false), under the search field, which keeps its own
/// air below it.
fn list_switch(ui: &mut Ui, list: &mut NavigatorList, under_tree: bool) {
    let labels = NavigatorList::ALL.map(NavigatorList::label);
    let mut chosen = NavigatorList::ALL
        .iter()
        .position(|shown| shown == list)
        .unwrap_or_default();
    egui::Frame::new()
        .inner_margin(egui::Margin {
            top: if under_tree { SWITCH_MARGIN as i8 } else { 0 },
            ..egui::Margin::same(SWITCH_MARGIN as i8)
        })
        .show(ui, |ui| {
            crate::ui::widgets::segmented(
                ui,
                "workbench.design.navigator.list",
                &labels,
                &mut chosen,
                crate::ui::widgets::SegmentedWidth::Equal,
            );
        });
    *list = NavigatorList::ALL[chosen];
}

/// Where the canvas stands, `/X1 · lib/cell`, while no row of the tree shows
/// it: a press leaves the block. The tree says it otherwise.
fn path_line(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>, lines: &hierarchy_tree::TreeLines) {
    let content = &cx.model.workspace.content;
    if content.hierarchy_stack.len() <= 1 || lines.show_place(cx.model) {
        return;
    }
    let occurrence = content.occurrence_path().to_string();
    let master = format!(
        "{}/{}",
        content.active_view.library, content.active_view.cell
    );
    let t = Tokens::get(ui.ctx());
    let path = egui::Frame::new()
        .fill(t.color.bg_inset)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width().max(1.0));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let words = |text: &str, weight, color| {
                    egui::RichText::new(text)
                        .font(theme::mono(tokens::FS_1, weight))
                        .color(color)
                };
                let occurrence = words(&occurrence, FontWeight::Medium, t.color.text);
                let ascend = ui
                    .add(egui::Button::new(occurrence).frame(false))
                    .on_hover_text(DesignCommand::AscendHierarchy.declared_spec().label)
                    .clicked();
                ui.label(words("\u{00b7}", FontWeight::Regular, t.color.text_faint));
                ui.label(words(&master, FontWeight::Regular, t.color.text_dim));
                ascend
            })
            .inner
        });
    let rect = path.response.rect;
    ui.painter().hline(
        rect.x_range(),
        rect.bottom(),
        egui::Stroke::new(1.0, t.color.border),
    );
    if path.inner {
        cx.execute(DesignCommand::AscendHierarchy.key());
    }
}

/// The search field, with the number of objects it finds at its end.
fn navigator_search(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) -> PanelSearchKeys {
    let workspace = cx.wb.workspace;
    let mut focus = search_focus_requested::<FocusNavigatorSearch>(ui, &mut cx.wb.outbox);
    let query = cx.wb.navigator_trees.filter_mut(workspace);
    let form = &mut cx.state.find_replace;
    let model = &*cx.model;
    panel_search_keys_counted(
        ui,
        query,
        "workbench.design.navigator.search",
        "Find part, net or port\u{2026}",
        &mut focus,
        |query| match query.trim() {
            "" => String::new(),
            find => results::count(find, form, model),
        },
    )
}

/// Show an object of the cell view in front as a row's click does, through
/// the one route every "show me this" takes: its sheet forward, `selection`
/// in place of the old one, and the canvas centred on `point`.
fn show_on_canvas(
    cx: &mut Cx<'_, DesignFeature>,
    sheet: Option<SheetId>,
    point: Point,
    selection: Selection,
) -> bool {
    let cell_view = cx.model.workspace.content.active_schematic_reference();
    cx.state
        .navigation_parts(cx.model, cx.wb, cx.runs)
        .show_on_schematic(ShowOnSchematic {
            cell_view,
            sheet,
            point,
            selection,
        })
}

/// Select one part of the cell view in front, on its own sheet, centred.
fn show_navigator_component(cx: &mut Cx<'_, DesignFeature>, id: u64) {
    select_placed(cx.state, cx.model, cx.wb, cx.runs, id);
}

/// Select the bus drawn as `segments`, centred where the sheet in view draws
/// it, or else on the sheet that does.
pub(in crate::workbench) fn select_navigator_bus(cx: &mut Cx<'_, DesignFeature>, segments: &[u64]) {
    let drawn = cx
        .model
        .schematic
        .document()
        .buses
        .iter()
        .filter(|bus| segments.contains(&bus.id))
        .filter_map(|bus| Some((bus.id, *bus.points.first()?)))
        .collect::<Vec<_>>();
    let place = match drawn
        .iter()
        .find(|(id, _)| sheet_visibility::object_is_on_active_sheet(cx.model, *id))
    {
        Some(&(_, point)) => Some((point, None)),
        None => drawn
            .first()
            .map(|&(id, point)| (point, cx.model.sheet_drawing(id))),
    };
    let Some((point, sheet)) = place else {
        return;
    };
    let mut selection = Selection::default();
    for id in segments {
        selection.select_bus(*id);
    }
    show_on_canvas(cx, sheet, point, selection);
}

/// One interface pin, as the Ports list shows it.
#[derive(Debug, Clone)]
pub struct PortRow {
    component_id: u64,
    pub spec: crate::state::PortSpec,
    contract: crate::state::PortContract,
    /// Where the pin sits in the interface: the order the contract declares,
    /// or the document position that stands in for one until the typed editor
    /// rewrites it.
    order: usize,
    /// The document position, which breaks a tie between two pins declaring
    /// the same order.
    document_index: usize,
    /// Another pin of this cell carries the same name, folded for case.
    pub duplicated: bool,
}

impl PortRow {
    /// The meta column: the interface position, the direction declared there,
    /// and the conductors the pin carries when its name declares a vector.
    pub fn meta(&self) -> String {
        let mut meta = format!("#{} \u{00b7} {}", self.order, self.spec.direction.keyword());
        let width = self.spec.width();
        if width > 1 {
            meta.push_str(&format!(" \u{00b7} [{width}]"));
        }
        meta
    }

    /// The whole contract this pin declares, which the meta column has room
    /// for only the position and the direction of.
    pub fn tooltip(&self) -> String {
        let mut lines = vec![
            format!("{} \u{00b7} #{}", self.spec.name, self.order),
            format!(
                "{} \u{00b7} {} \u{00b7} {}",
                self.contract.direction.keyword(),
                self.contract.signal_type.keyword(),
                self.contract.discipline.keyword()
            ),
        ];
        let width = self.spec.width();
        if width > 1 {
            lines.push(format!("{width} conductors"));
        }
        let documentation = self.contract.documentation.trim();
        if !documentation.is_empty() {
            lines.push(documentation.to_owned());
        }
        if self.duplicated {
            lines.push(
                "This name is declared more than once, so the interface takes the first \
                 declaration and the rest add no pin"
                    .to_owned(),
            );
        }
        lines.join("\n")
    }
}

/// The pins the Ports list shows, in the order the interface declares them.
///
/// The sort key is `(netlist_order, document order)` — the key
/// [`crate::state::SchematicState::interface_ports`] sorts by — because that
/// order is the `.SUBCKT` port list and the node order of every instance of
/// this cell. A list in document order would number the pins in an order no
/// deck has.
///
/// Duplicate names are counted over the whole cell rather than over the rows
/// of the one sheet listed: a repeated name is a fact about the interface.
pub fn port_rows(model: &Model, scope: SheetScope) -> Vec<PortRow> {
    let mut declared: BTreeMap<String, usize> = BTreeMap::new();
    for spec in model
        .schematic
        .document()
        .components
        .iter()
        .filter_map(crate::state::Component::port_spec)
    {
        *declared.entry(spec.name.to_ascii_lowercase()).or_default() += 1;
    }
    let mut rows = model
        .schematic
        .document()
        .components
        .iter()
        .enumerate()
        .filter_map(|(document_index, component)| {
            let spec = component.port_spec()?;
            let contract = component.port_contract()?;
            Some(PortRow {
                order: contract.netlist_order.unwrap_or(document_index + 1),
                duplicated: declared
                    .get(&spec.name.to_ascii_lowercase())
                    .is_some_and(|count| *count > 1),
                component_id: component.id,
                document_index,
                spec,
                contract,
            })
        })
        .filter(|row| sheet_visibility::object_is_in_scope(model, scope, row.component_id))
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| (row.order, row.document_index));
    rows
}

/// Show placed instance `component_id` of `occurrence` of the design the open
/// test simulates, however deep it is drawn: the descent a row of this rail
/// makes, for every other list that names an instance below the sheet on
/// screen.
pub fn show_placed_in_occurrence(
    cx: &mut Cx<'_, DesignFeature>,
    occurrence: &crate::state::InstancePath,
    component_id: u64,
) {
    let Ok(projection) = cx.model.plan_execution_projection() else {
        return;
    };
    hierarchy_tree::open_occurrence_in(cx.state, cx.model, cx.wb, cx.runs, &projection, occurrence);
    if reaches_in(cx.model, Some(occurrence)) {
        select_placed(cx.state, cx.model, cx.wb, cx.runs, component_id);
    }
}

/// Land the session on the occurrence a row names, then select and centre the
/// instance it names there.
///
/// The descent is the hierarchy tree's own, so a click here and a double click
/// on the row of its block end in the same place: ascend to the shared
/// prefix, descend the rest, never part of the way. The selection is applied
/// only once the session is actually standing on that occurrence, because a
/// component id is unique inside one buffer and repeats across them — applying
/// it to a failed descent would select whatever the sheet on screen happened to
/// carry under that id.
///
/// The position is read after the descent rather than carried from the
/// projection: a materialized buffer translates its components onto per-sheet
/// offsets, so the projection's coordinates are not the ones the canvas is
/// about to be centred in.
fn descend_to_placed(
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
    occurrence: &crate::state::InstancePath,
    component_id: u64,
) {
    hierarchy_tree::open_occurrence(design, model, wb, runs, occurrence);
    if model.workspace.content.occurrence_path() == *occurrence {
        select_placed(design, model, wb, runs, component_id);
    }
}

/// Select and centre an instance of the drawing in front, on its own sheet.
pub(super) fn select_placed(
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
    component_id: u64,
) {
    if let Some(place) = place_in_front(model, &[component_id]) {
        design
            .navigation_parts(model, wb, runs)
            .show_on_schematic(place);
    }
}

/// What a row stands for on the drawing in front, for its click and its menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavigatorObject {
    Component {
        id: u64,
        label: String,
    },
    Net {
        name: String,
        wire_ids: Vec<u64>,
        component_ids: Vec<u64>,
    },
}

impl NavigatorObject {
    fn of_net(net: &DesignNet) -> Self {
        Self::Net {
            name: net.name.clone(),
            wire_ids: net.wire_ids.clone(),
            component_ids: net
                .terminals
                .iter()
                .map(|terminal| terminal.component_id)
                .collect(),
        }
    }

    /// What the row calls the object, for a menu item that names it.
    fn name(&self) -> &str {
        match self {
            Self::Component { label, .. } | Self::Net { name: label, .. } => label,
        }
    }
}

fn select_navigator_object(cx: &mut Cx<'_, DesignFeature>, object: &NavigatorObject) {
    match object {
        NavigatorObject::Component { id, .. } => show_navigator_component(cx, *id),
        NavigatorObject::Net {
            name,
            wire_ids,
            component_ids,
        } => {
            select_net(
                cx.state,
                cx.model,
                cx.wb,
                cx.runs,
                &[name.as_str()],
                wire_ids,
                component_ids,
            );
        }
    }
}

fn select_design_net(cx: &mut Cx<'_, DesignFeature>, net: &DesignNet) {
    select_navigator_object(cx, &NavigatorObject::of_net(net));
}

/// Select the nets on the sheet that draws them. Preserve the exact name
/// for a single net, including one bit sharing bus geometry with its peers.
/// Returns whether the drawing shows it.
pub(in crate::workbench) fn select_net(
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
    names: &[&str],
    wire_ids: &[u64],
    component_ids: &[u64],
) -> bool {
    let selection = model.design_net_selection(names, wire_ids, component_ids.iter().copied());
    if selection.is_empty() && names.iter().any(|name| name.contains('#')) {
        return false;
    }
    match model.net_place(names, &selection) {
        Some((point, sheet)) => {
            let cell_view = model.workspace.content.active_schematic_reference();
            let shown =
                design
                    .navigation_parts(model, wb, runs)
                    .show_on_schematic(ShowOnSchematic {
                        cell_view,
                        sheet,
                        point,
                        selection,
                    });
            if !shown {
                return false;
            }
        }
        // A net nothing draws has nowhere to go; it is still selected.
        None => {
            let editor = &mut model.schematic.session.editor;
            editor.selection = selection;
            editor.center_request = None;
        }
    }
    let wires = wire_ids.iter().copied().collect();
    let highlight = &mut model.schematic.session.editor.net_highlight;
    match names {
        [name] => highlight.highlight_named_wires(*name, wires),
        _ => highlight.highlight_wires(wires),
    }
    true
}

/// Whether the navigator may draw a row's menu this pass: one is open, or
/// this pass's input opens one (a secondary click, a touch held past a
/// click, or Shift+F10 on the focused row). Only a row's menu reads the
/// dispatcher's answer for Show in netlist, so the shell takes the answers
/// for the navigator's context only then.
pub fn row_menu_may_show(ctx: &egui::Context) -> bool {
    if egui::Popup::is_any_open(ctx) {
        return true;
    }
    let max_click_duration = ctx.options(|options| options.input_options.max_click_duration);
    ctx.input(|input| {
        let held = input.any_touches()
            && input.pointer.primary_down()
            && input
                .pointer
                .press_start_time()
                .is_some_and(|start| input.time - start > max_click_duration);
        input.pointer.secondary_clicked() || held || input.key_pressed(Key::F10)
    })
}

/// The menu of a row: what can be done with the object it stands for, and
/// with the library cell a block places.
///
/// `object` finds the row's object on the drawing in front, where the
/// commands act, and is asked only once the menu opens. `cell` is the
/// library and the cell of a block, which its own items act on wherever the
/// block stands. A row with neither opens no menu.
fn object_menu(
    response: &Response,
    cx: &mut Cx<'_, DesignFeature>,
    object: impl FnOnce(&Model) -> Option<NavigatorObject>,
    cell: Option<(&str, &str)>,
) {
    let (popup, keyboard_open) = row_context_menu(response);
    let opening = response.secondary_clicked() || keyboard_open;
    let popup_id = egui::Popup::default_response_id(response);
    if !opening && !egui::Popup::is_id_open(&response.ctx, popup_id) {
        return;
    }
    let object = object(cx.model);
    let cell = cell.and_then(|(library, cell)| CellMenu::of(cx.model, library, cell));
    if object.is_none() && cell.is_none() {
        return;
    }
    if opening && let Some(object) = &object {
        select_navigator_object(cx, object);
    }
    popup.show(|ui| {
        // No caption and no summary: the reader right-clicked the row the
        // menu is about, and it is still under the pointer.
        if let Some(object) = &object {
            object_items(ui, cx, object);
        }
        if let Some(cell) = cell {
            if object.is_some() {
                ui.separator();
            }
            cell.show(ui, cx.wb);
        }
    });
}

fn object_items(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>, object: &NavigatorObject) {
    if ui.button("Open").clicked() {
        select_navigator_object(cx, object);
        match object {
            NavigatorObject::Component { id, .. }
                if crate::workbench::app::hierarchy_master_for_component(cx.model, *id)
                    .is_some() =>
            {
                cx.state
                    .navigation_parts(cx.model, cx.wb, cx.runs)
                    .open_selected_instance_master();
            }
            NavigatorObject::Component { .. }
                if own_command_available(cx, DesignCommand::ObjectProperties) =>
            {
                cx.execute(DesignCommand::ObjectProperties.key());
            }
            NavigatorObject::Net { .. } | NavigatorObject::Component { .. } => {}
        }
        ui.close();
    }
    let properties = ui.add_enabled(
        own_command_available(cx, DesignCommand::ObjectProperties),
        egui::Button::new("Properties\u{2026}"),
    );
    if properties.clicked() {
        cx.execute(DesignCommand::ObjectProperties.key());
        ui.close();
    }
    let rename = ui.add_enabled(
        own_command_available(cx, DesignCommand::RenameSelection),
        egui::Button::new("Rename\u{2026}"),
    );
    if rename.clicked() {
        cx.execute(DesignCommand::RenameSelection.key());
        ui.close();
    }
    // Only an instance emits a deck card, so the row that is not one never
    // offers the jump rather than offering a permanently dead one.
    if matches!(object, NavigatorObject::Component { .. }) {
        let show_in_netlist = ui.add_enabled(
            cx.foreign_available(ids::SHOW_IN_NETLIST),
            egui::Button::new("Show in netlist"),
        );
        if show_in_netlist.clicked() {
            cx.execute(ids::SHOW_IN_NETLIST);
            ui.close();
        }
        source_verbs(ui, cx);
    }
    ui.separator();
    if ui.button(format!("Find {}", object.name())).clicked() {
        find_navigator_object_references(cx.state, cx.wb, object);
        ui.close();
    }
}

/// The stimulus verbs of a placed source's row, as the drawing's menu offers
/// them for the same selection: a verb that could never apply is left out,
/// and one that cannot act now is drawn off and says why.
fn source_verbs(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    use crate::workbench::app::actions::stimulus::on_source::{self, SourceVerb};
    let verbs = [
        (SourceVerb::Use, DesignCommand::UseStimulusOnSource),
        (SourceVerb::Open, DesignCommand::OpenSourceStimulus),
        (
            SourceVerb::MakeLocalCopy,
            DesignCommand::MakeSourceLocalCopy,
        ),
        (SourceVerb::Save, DesignCommand::SaveSourceAsStimulus),
    ];
    let offered: Vec<_> = verbs
        .into_iter()
        .filter(|(verb, _)| on_source::offered(*verb, cx.model))
        .collect();
    if offered.is_empty() {
        return;
    }
    ui.separator();
    for (verb, command) in offered {
        let row = ui.add_enabled(
            own_command_available(cx, command),
            egui::Button::new(command.declared_spec().label),
        );
        let row = match on_source::refusal(verb, cx.model) {
            Some(refusal) => row.on_disabled_hover_text(refusal.sentence()),
            None => row,
        };
        if row.clicked() {
            cx.execute(command.key());
            ui.close();
        }
    }
}

/// Search the design for the name of the row's object. The workspace is
/// activated first because the route transition restores that workspace's
/// saved dock layout.
pub fn find_navigator_object_references(
    design: &mut DesignState,
    wb: &mut WorkbenchSession,
    object: &NavigatorObject,
) {
    wb.activate(Workspace::Design);
    *wb.navigator_trees.filter_mut(Workspace::Design) = object.name().to_owned();
    wb.navigator_visible = true;
    design.show_navigator();
    wb.outbox.push(FocusNavigatorSearch);
}
