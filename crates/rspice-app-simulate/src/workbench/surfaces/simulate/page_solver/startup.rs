//! Initial conditions and node sets: where the run starts.
//!
//! Two node/value grids side by side, as Virtuoso ADE's Convergence Aids
//! forms give them. A row names a net of the plan's simulation root as the
//! design names it, or a net inside an instance as the deck spells it,
//! `x1.mid`, and its volts: a number, or an expression of the plan's design
//! variables, so a corner or a sweep that moves one moves where the run
//! starts. Each cell is edited where it stands; the Add node… row takes a new
//! net, then its value, and the row is set once both are typed. An open Node
//! cell lists the design's nets under it in the analysis forms' name list,
//! those inside instances by their address, narrowed to what is typed: a
//! click, or the arrows and Enter, take one. The row menu's Pick node on the
//! schematic sets a row's net, or adds a row, from the next click on the
//! drawing. A net the design does not have, ground, a net that holds no
//! voltage, an instance's port, a net already set or a variable the plan does
//! not define is refused on its cell, which keeps what was typed behind the
//! failure mark with the reason. A row whose net the design has since lost,
//! or whose value names a variable the plan no longer defines, carries the
//! same mark and reason. Delete removes the selected rows; Ctrl+C copies them
//! under their heads and Ctrl+V pastes such rows, a net the grid has taking
//! the pasted value; the row menu does the same. The rows are the plan's
//! options, written into the deck as `.IC` and `.NODESET` cards, so each edit
//! is one step of Undo. Over each grid, a filter narrows the rows to the
//! nets holding what it is given, the header counts them, From run… fills
//! the grid from an operating point a kept run solved, with a caption beside
//! it naming the run, and Remove all empties it; each is one step of Undo.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use egui::Ui;
use rspice_simulation::netlist_preparation::startup_nets::{StartupNets, settable, startup_value};
use rspice_simulation::output_contract::selection::OccurrenceNets;
use rspice_simulation_contract::design_names::DesignNameKind;
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::design_variable_quantity::typed_quantity;
use rspice_simulation_contract::options::{
    NodeVoltage, SimulationOptions, StartupKind, net_name_problem, parse_si_value,
};
use rspice_ui_kit::input::paste;
use rspice_ui_kit::panels::{panel_body, section_header};
use rspice_vocabulary::hierarchy_path::ProbeTarget;

use crate::quantity::StatedUnit;
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{
    Cell, CellEditor, Column, DataTable, EditOutcome, RowKey, SortKey, TableState,
    fitted_standard_width,
};
use crate::ui::widgets::{Button, Problem, search_field};
use crate::workbench::app_state::design_names::DesignNames;
use crate::workbench::app_state::model::TestContentKey;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, record_plan_refusal};
use crate::workbench::state::Workspace;
use crate::workbench::surfaces::simulate::name_field::{self, NOTHING_MATCHES, NameList};
use rspice_app_workbench::workbench::state::schematic_pick::{PickKind, PickRequest};

use super::commit_options_transaction;

mod from_run;

/// The design's nets as a row can name them, or why they cannot be read.
pub(super) type Nets<'a> = Result<&'a [OccurrenceNets], &'a String>;

/// What one grid keeps between frames.
#[derive(Debug, Clone, Default)]
pub(super) struct Grid {
    table: TableState,
    /// The cell open for entry.
    open: Option<OpenCell>,
    /// The cell whose last entry was refused, closed.
    refused: Option<RefusedCell>,
    /// The new row's net, taken, while its value is typed.
    adding: Option<String>,
    /// The row a right-click raised the menu on, by its place in the table
    /// and in the plan's list, and where.
    menu: Option<(usize, usize, egui::Pos2)>,
    /// The row menu's Copy, for the table to carry out the next frame.
    copy_asked: bool,
    /// The open Node cell's list of the design's nets.
    list: NameList,
    /// What the open Node cell held when its list was last lit: typing again
    /// narrows the list and lights the net typed in full.
    listed_for: Option<String>,
    /// What the filter field holds: the grid shows the rows whose net holds
    /// it.
    filter: String,
    /// The rows the last From run… set and the caption naming where they
    /// came from, shown while the grid still holds those rows.
    filled: Option<(String, Vec<NodeVoltage>)>,
    /// The From run… picker, while it is open.
    picker: Option<from_run::Picker>,
    /// The rows as the last frame resolved them.
    resolved: Option<Arc<Resolved>>,
}

/// A grid's rows resolved against the design, and what the table shows of
/// them: worked out once for each change of the test, its design or the
/// filter, and read by every frame between.
#[derive(Debug)]
struct Resolved {
    content: TestContentKey,
    /// The names of the design, while its nets can be read: another list of
    /// them is another design's.
    names: Option<Arc<DesignNames>>,
    filter: String,
    pixels_per_point: f32,
    /// The rows the filter shows, by their place in the plan's list.
    shown: Vec<usize>,
    /// The key of each row shown, then the Add node… row's.
    keys: Vec<RowKey>,
    /// Why the run could not start at each row of the plan's list.
    stale: Vec<Option<String>>,
    /// The widths the two columns take for the rows shown.
    widths: [f32; 2],
    /// What an open Node cell lists, made when one opens.
    listed: OnceLock<Listed>,
}

/// The nets an open Node cell lists.
#[derive(Debug)]
struct Listed {
    /// Every net a row can name, as its cell writes it, and in lower case.
    addresses: Vec<(String, String)>,
    /// The nets the grid's rows set, in lower case.
    taken: HashSet<String>,
}

impl Resolved {
    /// What an open Node cell lists of `nets`, the nets these rows were
    /// resolved against.
    fn listed(&self, rows: &[NodeVoltage], nets: Nets<'_>) -> &Listed {
        self.listed.get_or_init(|| Listed {
            addresses: addresses(nets)
                .into_iter()
                .map(|address| {
                    let lower = address.to_lowercase();
                    (address, lower)
                })
                .collect(),
            taken: rows
                .iter()
                .map(|row| row.deck_net().to_lowercase())
                .collect(),
        })
    }
}

/// `kind`'s rows as they stand, resolved: the ones kept, while nothing they
/// were made from has changed.
fn resolved(
    ui: &Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    kind: StartupKind,
    nets: Nets<'_>,
    variables: &[DesignVariable],
) -> Arc<Resolved> {
    let content = cx.model.test_content_key();
    let names = nets.is_ok().then(|| cx.model.design_names());
    let pixels_per_point = ui.ctx().pixels_per_point();
    let grid = &mut cx.state.options.grids[slot(kind)];
    if let Some(held) = grid.resolved.as_ref().filter(|held| {
        held.content == content
            && held.filter == grid.filter
            && held.pixels_per_point == pixels_per_point
            && held.names.as_ref().map(Arc::as_ptr) == names.as_ref().map(Arc::as_ptr)
    }) {
        return Arc::clone(held);
    }
    let rows = rows_of(kind, &cx.model.sim_setup.options);
    let lookup = nets.ok().map(StartupNets::new);
    let stale = rows
        .iter()
        .map(|row| {
            row_net(&row.net, lookup.as_ref()?, names.as_deref()?)
                .and_then(|_| startup_value(&row.value, variables))
                .err()
        })
        .collect::<Vec<_>>();
    let shown = shown_rows(rows, &grid.filter);
    let keys = shown
        .iter()
        .map(|&index| RowKey::Text(rows[index].net.to_ascii_lowercase()))
        .chain(std::iter::once(RowKey::Number(0)))
        .collect();
    let cells = shown
        .iter()
        .map(|&index| stored_cells(&rows[index], stale[index].as_deref()))
        .collect::<Vec<_>>();
    let widths = [Col::Node, Col::Value].map(|col| {
        let cells = cells.iter().filter_map(|row| row.get(col.index()));
        fitted_standard_width(ui, col.head(), cells)
    });
    let made = Arc::new(Resolved {
        content,
        names,
        filter: grid.filter.clone(),
        pixels_per_point,
        shown,
        keys,
        stale,
        widths,
        listed: OnceLock::new(),
    });
    grid.resolved = Some(Arc::clone(&made));
    made
}

/// What one of the grids last refused and why, while its cell still shows
/// it.
pub(super) fn refused_field(grids: &[Grid; 2]) -> Option<String> {
    [StartupKind::InitialCondition, StartupKind::NodeSet]
        .into_iter()
        .find_map(|kind| {
            let refused = grids[slot(kind)].refused.as_ref()?;
            let reason = super::super::drafts::not_taken(&refused.text, &refused.reason);
            Some(format!("{}: {reason}", kind.label()))
        })
}

/// Where a cell stands: a set row, by its place in the plan's list, or the
/// Add node… row under them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Row(usize),
    New,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Col {
    Node,
    Value,
}

impl Col {
    const fn index(self) -> usize {
        match self {
            Self::Node => 0,
            Self::Value => 1,
        }
    }

    const fn head(self) -> &'static str {
        match self {
            Self::Node => "Node",
            Self::Value => "Value",
        }
    }

    const fn at(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::Node),
            1 => Some(Self::Value),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct OpenCell {
    place: Place,
    col: Col,
    text: String,
    focus: bool,
}

#[derive(Debug, Clone)]
struct RefusedCell {
    place: Place,
    col: Col,
    text: String,
    reason: String,
}

const fn slot(kind: StartupKind) -> usize {
    match kind {
        StartupKind::InitialCondition => 0,
        StartupKind::NodeSet => 1,
    }
}

const fn table_id(kind: StartupKind) -> &'static str {
    match kind {
        StartupKind::InitialCondition => "workbench.simulate.options.initial-conditions",
        StartupKind::NodeSet => "workbench.simulate.options.nodesets",
    }
}

fn rows_of(kind: StartupKind, options: &SimulationOptions) -> &[NodeVoltage] {
    match kind {
        StartupKind::InitialCondition => &options.initial_conditions,
        StartupKind::NodeSet => &options.nodesets,
    }
}

/// The design variables a value can name: the test's, shared ones among them.
pub(super) fn plan_variables(model: &crate::workbench::app_state::Model) -> Vec<DesignVariable> {
    model.test_variables().into_variables()
}

/// One grid under its section header, its head ruled from the header's
/// band as the band is ruled from what stands above it. Returns where the
/// grid's bottom edge stands: the body's closing gap under it is not the
/// grid's.
pub(super) fn show(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    kind: StartupKind,
    nets: Nets<'_>,
    variables: &[DesignVariable],
) -> f32 {
    take_picks(cx, kind, nets, variables);
    // The band and the head reach the column's edges.
    let edges = ui.max_rect().x_range();
    let bottom = panel_body(ui, |ui| {
        let rows = resolved(ui, cx, kind, nets, variables);
        let count = if rows.filter.trim().is_empty() {
            rows.stale.len().to_string()
        } else {
            format!("{} of {}", rows.shown.len(), rows.stale.len())
        };
        section_header(ui, kind.label(), Some(&count));
        band(ui, cx, kind);
        let head = ui.cursor().top();
        table(ui, cx, kind, nets, variables);
        // The head is the band's grey: without the band's own rule between
        // them the two read as one slab.
        ui.painter().hline(
            edges,
            head,
            egui::Stroke::new(1.0, Tokens::get(ui.ctx()).color.border),
        );
        ui.cursor().top()
    });
    row_menu(ui, cx, kind);
    bottom
}

/// The filter field's width: a net's address, typed in part.
const FILTER_WIDTH: f32 = 160.0;

/// The rows the filter shows, by their place in the plan's list: each whose
/// net, as the deck spells it, holds what the filter holds, in any case.
fn shown_rows(rows: &[NodeVoltage], filter: &str) -> Vec<usize> {
    let filter = filter.trim().to_ascii_lowercase();
    rows.iter()
        .enumerate()
        .filter(|(_, row)| {
            filter.is_empty() || row.deck_net().to_ascii_lowercase().contains(&filter)
        })
        .map(|(index, _)| index)
        .collect()
}

/// Where the table's row `index` stands when it shows the rows `shown`: a set
/// row, or the Add node… row under them.
fn place_in(shown: &[usize], index: usize) -> Option<Place> {
    match index.cmp(&shown.len()) {
        std::cmp::Ordering::Less => Some(Place::Row(shown[index])),
        std::cmp::Ordering::Equal => Some(Place::New),
        std::cmp::Ordering::Greater => None,
    }
}

/// The band over a grid: its filter, then From run… and Remove all at the
/// trailing edge, and between them, while the grid holds the rows From run…
/// set, the caption naming where they came from.
fn band(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, kind: StartupKind) {
    let unavailable = from_run_unavailable(cx.model);
    let rows = rows_of(kind, &cx.model.sim_setup.options);
    let held = rows.len();
    let grid = &mut cx.state.options.grids[slot(kind)];
    let mut remove = false;
    egui::Frame::NONE
        .inner_margin(egui::Margin::same(tokens::FORM_ROW_GAP as i8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = tokens::FORM_ROW_GAP;
                search_field(
                    ui,
                    egui::Id::new((table_id(kind), "filter")),
                    &format!("Filter {}", kind.label().to_lowercase()),
                    "Filter",
                    FILTER_WIDTH,
                    &mut grid.filter,
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let empty = rows.is_empty().then_some("There are no rows to remove");
                    if Button::new("Remove all")
                        .unavailable(empty)
                        .show(ui)
                        .clicked()
                        && empty.is_none()
                    {
                        remove = true;
                    }
                    let from = Button::new("From run\u{2026}")
                        .unavailable(unavailable)
                        .show(ui);
                    // An open picker follows its button as the page reflows.
                    let under = from.rect.left_bottom();
                    if let Some(picker) = &mut grid.picker {
                        picker.anchor = under;
                    } else if from.clicked() && unavailable.is_none() {
                        grid.picker = Some(from_run::Picker::at(under));
                    }
                    // Between the filter and the buttons, in the band's one
                    // row, so the grid's head stays level with its neighbour's.
                    if let Some((caption, _)) =
                        grid.filled.as_ref().filter(|(_, filled)| filled == rows)
                    {
                        let t = Tokens::get(ui.ctx());
                        ui.add(
                            egui::Label::new(egui::RichText::new(caption).color(t.color.text_dim))
                                .truncate(),
                        );
                    }
                });
            });
        });
    if remove {
        let places = (0..held).map(Place::Row).collect::<Vec<_>>();
        delete_rows(cx, kind, &places);
    }
    from_run_picker(ui, cx, kind);
}

/// Why From run… has nothing to offer: the test has no kept run.
pub(in crate::workbench::surfaces::simulate) fn from_run_unavailable(
    model: &crate::workbench::app_state::Model,
) -> Option<&'static str> {
    from_run::unavailable(model)
}

/// Open `kind`'s From run… picker at `anchor`: under the grid's band, or
/// under the operating-point form's row that asked for it.
pub(in crate::workbench::surfaces::simulate) fn open_from_run(
    cx: &mut Cx<'_, SimulateFeature>,
    kind: StartupKind,
    anchor: egui::Pos2,
) {
    let picker = &mut cx.state.options.grids[slot(kind)].picker;
    match picker {
        Some(picker) => picker.anchor = anchor,
        None => *picker = Some(from_run::Picker::at(anchor)),
    }
}

/// `kind`'s From run… picker, while it is open. A choice replaces the
/// grid's rows with the point's node voltages as one step of Undo, and the
/// grid's caption names where they came from.
pub(in crate::workbench::surfaces::simulate) fn from_run_picker(
    ui: &Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    kind: StartupKind,
) {
    let Some(picker) = &mut cx.state.options.grids[slot(kind)].picker else {
        return;
    };
    let mut open = true;
    let chosen = picker.show(
        ui,
        egui::Id::new((table_id(kind), "from-run")),
        &mut open,
        cx.model,
    );
    let fill = chosen.and_then(|choice| {
        let nets = cx.model.simulation_occurrence_nets().ok();
        let nets = nets.as_deref().map_or(&[][..], Vec::as_slice);
        choice.fill(cx.model, &StartupNets::new(nets))
    });
    let grid = &mut cx.state.options.grids[slot(kind)];
    if !open {
        grid.picker = None;
    }
    let Some(fill) = fill else {
        return;
    };
    grid.table.selection = None;
    grid.table.others.clear();
    grid.refused = None;
    grid.adding = None;
    if commit_rows(cx, kind, fill.rows.clone()).is_ok() {
        cx.state.options.grids[slot(kind)].filled = Some((fill.caption, fill.rows));
    }
}

/// What a row of the grid shows: its net as the deck spells it, its value,
/// and the failure's mark on the net when the run could not start there, for
/// the reason `stale`.
fn stored_cells(row: &NodeVoltage, stale: Option<&str>) -> Vec<Cell> {
    let net = row.deck_net();
    let node = match stale {
        Some(reason) => Cell::code(net.clone())
            .marked(Problem::Failure)
            .hint(reason),
        None => Cell::code(net.clone()),
    };
    let value = Cell::number(row.value.clone()).sort_by(
        parse_si_value(&row.value)
            .map_or_else(|_| SortKey::Text(row.value.clone()), SortKey::Number),
    );
    vec![
        node.editable().sort_by(SortKey::Text(net)),
        value.editable(),
    ]
}

/// The Add node… row: its net once taken, then its value to type. It sorts
/// under every set row whichever way a column runs.
fn new_cells(adding: Option<&str>) -> Vec<Cell> {
    let node = match adding {
        Some(net) => Cell::code(net.to_owned()),
        None => Cell::faint("Add node\u{2026}"),
    };
    let value = if adding.is_some() {
        Cell::empty().editable()
    } else {
        Cell::empty()
    };
    vec![
        node.editable().sort_by(SortKey::Missing),
        value.sort_by(SortKey::Missing),
    ]
}

/// What a press in the grid asked for.
enum Act {
    Commit(OpenCell),
    Cancel(OpenCell),
    Open(Place, Col),
    Delete(Vec<Place>),
    Menu(usize, usize, egui::Pos2),
    Paste(String),
}

fn table(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    kind: StartupKind,
    nets: Nets<'_>,
    variables: &[DesignVariable],
) {
    let resolved = resolved(ui, cx, kind, nets, variables);
    let rows = rows_of(kind, &cx.model.sim_setup.options);
    let grid = &mut cx.state.options.grids[slot(kind)];
    let shown = resolved.shown.as_slice();
    let count = shown.len() + 1;
    let place_at = |index: usize| place_in(shown, index);
    let index_of = |place: Place| match place {
        Place::Row(index) => shown.binary_search(&index).ok(),
        Place::New => Some(shown.len()),
    };
    if grid
        .open
        .as_ref()
        .is_some_and(|open| matches!(open.place, Place::Row(index) if index >= rows.len()))
    {
        grid.open = None;
    }
    if grid
        .refused
        .as_ref()
        .is_some_and(|refused| matches!(refused.place, Place::Row(index) if index >= rows.len()))
    {
        grid.refused = None;
    }

    // The cell the test refused shows what was typed there.
    let refused = grid.refused.as_ref().and_then(|refused| {
        let sort = match refused.place {
            Place::New => SortKey::Missing,
            Place::Row(_) => SortKey::Text(refused.text.clone()),
        };
        let cell = Cell::code(refused.text.clone())
            .marked(Problem::Failure)
            .hint(refused.reason.clone())
            .editable()
            .sort_by(sort);
        Some((index_of(refused.place)?, refused.col.index(), cell))
    });
    let adding = new_cells(grid.adding.as_deref());
    // The columns fit the rows, kept, and the cells that are no row's yet.
    let widths = [Col::Node, Col::Value].map(|col| {
        let typed = grid
            .open
            .as_ref()
            .filter(|open| open.col == col)
            .map(|open| Cell::code(open.text.clone()));
        let refused = refused
            .as_ref()
            .filter(|(_, column, _)| *column == col.index())
            .map(|(.., cell)| cell);
        let unset = adding
            .get(col.index())
            .into_iter()
            .chain(&typed)
            .chain(refused);
        resolved.widths[col.index()].max(fitted_standard_width(ui, col.head(), unset))
    });
    let columns = [
        Column::name(Col::Node.head(), widths[0]),
        Column::number(Col::Value.head(), widths[1]),
    ];
    if let Some(open) = grid.open.as_mut().filter(|open| open.col == Col::Node) {
        let list = narrowed(resolved.listed(rows, nets), &open.text, rows, open.place);
        let shown = list.iter().collect::<Vec<_>>();
        // A press on a listed net writes it into the cell before the press
        // closes the cell.
        if let Some(address) = grid.list.pressed(ui) {
            open.text = address;
        } else {
            if grid.listed_for.as_deref() != Some(open.text.as_str()) {
                grid.list.open_on(&shown, &open.text);
                grid.listed_for = Some(open.text.clone());
            }
            // Escape stays the cell's: it lets the entry go.
            if let Some(at) = grid.list.keys(ui, shown.len(), false) {
                open.text.clone_from(shown[at]);
            }
        }
    } else {
        grid.list.close();
        grid.listed_for = None;
    }
    // A cell open on a row the filter hides stays open, unshown.
    let editor = grid.open.as_mut().and_then(|open| {
        Some(CellEditor {
            row: index_of(open.place)?,
            column: open.col.index(),
            text: &mut open.text,
            focus: std::mem::take(&mut open.focus),
        })
    });
    let response = DataTable::new(table_id(kind), &columns, count)
        .state(&mut grid.table)
        .keys(&resolved.keys)
        .standard_rows()
        .cell_selection()
        .multi_select()
        .copy_selection(std::mem::take(&mut grid.copy_asked))
        .editing(editor)
        .show(ui, |index| {
            let mut cells = match place_at(index) {
                Some(Place::Row(row)) => stored_cells(&rows[row], resolved.stale[row].as_deref()),
                Some(Place::New) => adding.clone(),
                None => Vec::new(),
            };
            if let Some((_, column, cell)) = refused.as_ref().filter(|(row, ..)| *row == index)
                && let Some(shown) = cells.get_mut(*column)
            {
                shown.clone_from(cell);
            }
            cells
        });

    let mut acts = Vec::new();
    match response.edited {
        Some(EditOutcome::Commit | EditOutcome::Left) => {
            acts.extend(grid.open.take().map(Act::Commit))
        }
        Some(EditOutcome::Cancel) => acts.extend(grid.open.take().map(Act::Cancel)),
        None => {}
    }
    if let Some((index, column)) = response.edit
        && let (Some(place), Some(col)) = (place_at(index), Col::at(column))
    {
        acts.push(Act::Open(place, col));
    }
    if response.delete && grid.open.is_none() {
        let selected = grid
            .table
            .selected_rows()
            .into_iter()
            .filter_map(place_at)
            .collect::<Vec<_>>();
        if !selected.is_empty() {
            acts.push(Act::Delete(selected));
        }
    }
    if let Some(request) = response.context_menu
        && let Some(place) = place_at(request.cell.row)
    {
        let row = match place {
            Place::Row(index) => index,
            Place::New => rows.len(),
        };
        acts.push(Act::Menu(request.cell.row, row, request.position));
    }
    // A paste goes to an open cell's own field; else to the grid when it
    // has the keyboard, or when the row menu's Paste asked for the
    // clipboard.
    if grid.open.is_none()
        && let Some(text) = paste::take(
            ui.ctx(),
            grid.table.paste_owner(table_id(kind)),
            response.focused,
        )
    {
        acts.push(Act::Paste(text));
    }

    for act in acts {
        match act {
            Act::Commit(cell) => {
                // A refused cell stays shut: Tab does not carry the reader on
                // past it.
                if !close_cell(cx, kind, cell, nets, variables) {
                    break;
                }
            }
            Act::Cancel(cell) => cancel_cell(cx, kind, &cell),
            Act::Open(place, col) if cx.state.options.grids[slot(kind)].open.is_none() => {
                open_cell(cx, kind, place, col);
            }
            Act::Open(..) => {}
            Act::Delete(places) => delete_rows(cx, kind, &places),
            Act::Menu(at, row, position) => {
                cx.state.options.grids[slot(kind)].menu = Some((at, row, position));
                ui.ctx().request_repaint();
            }
            Act::Paste(text) => paste_rows(cx, kind, &text, nets, variables),
        }
    }
    list_nets(
        ui,
        kind,
        &mut cx.state.options.grids[slot(kind)],
        &resolved,
        rows_of(kind, &cx.model.sim_setup.options),
        nets,
    );
}

/// Every net a row can name, as its cell writes it: a net of the simulation
/// root by its name, a net inside an instance by its address as the deck
/// spells it, `x1.out`. An instance's ports are left out: the engine knows
/// such a node only by the net it meets outside.
fn addresses(nets: Nets<'_>) -> Vec<String> {
    let Ok(occurrences) = nets else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for occurrence in occurrences {
        let path = occurrence.occurrence();
        let inside = !path.is_root();
        for net in occurrence.nets().iter().filter(|net| settable(net, inside)) {
            found.push(if inside {
                NodeVoltage {
                    net: format!("{path}/{}", net.name),
                    value: String::new(),
                }
                .deck_net()
            } else {
                net.name.clone()
            });
        }
    }
    found
}

/// The nets an open Node cell at `place` lists for `typed`: those whose
/// address holds it, whatever the case, less the nets the grid's other rows
/// already set.
fn narrowed(listed: &Listed, typed: &str, rows: &[NodeVoltage], place: Place) -> Vec<String> {
    let needle = typed.trim().to_lowercase();
    let own = match place {
        Place::Row(index) => rows.get(index).map(|row| row.deck_net().to_lowercase()),
        Place::New => None,
    };
    listed
        .addresses
        .iter()
        .filter(|(_, address)| {
            address.contains(&needle)
                && (own.as_ref() == Some(address) || !listed.taken.contains(address))
        })
        .map(|(address, _)| address.clone())
        .collect()
}

/// List the design's nets under the open Node cell, narrowed to what it
/// holds, in the analysis forms' name list.
fn list_nets(
    ui: &Ui,
    kind: StartupKind,
    grid: &mut Grid,
    resolved: &Resolved,
    rows: &[NodeVoltage],
    nets: Nets<'_>,
) {
    let Some(open) = grid
        .open
        .as_ref()
        .filter(|open| open.col == Col::Node && grid.list.is_open())
    else {
        return;
    };
    // The cell's field, while it has the keyboard and stands in this grid.
    let span = ui.max_rect().x_range();
    let Some(field) = ui
        .memory(|memory| memory.focused())
        .and_then(|id| ui.ctx().read_response(id))
        .map(|response| response.rect)
        .filter(|field| span.contains(field.center().x))
    else {
        return;
    };
    let listed = resolved.listed(rows, nets);
    let list = narrowed(listed, &open.text, rows, open.place);
    let shown = list.iter().collect::<Vec<_>>();
    let empty = match nets {
        Err(reason) => reason.as_str(),
        Ok(_) if listed.addresses.is_empty() => "The design has no net to set",
        Ok(_) => NOTHING_MATCHES,
    };
    // A click was taken as it pressed, before the press closed the cell.
    let _ = grid.list.show(
        ui,
        field,
        egui::Id::new((table_id(kind), "listed-nets")),
        &shown,
        &[],
        empty,
    );
}

/// Who a pick on the schematic for one of `kind`'s rows answers.
const fn pick_owner(kind: StartupKind) -> &'static str {
    table_id(kind)
}

/// The key a pick for the row at `place` answers under.
const fn pick_field(place: Place) -> u64 {
    match place {
        Place::Row(index) => index as u64,
        Place::New => u64::MAX,
    }
}

/// Set the nets picked on the schematic for `kind`'s rows, each as if typed
/// into its Node cell: a row's net is replaced, and a pick for the Add node…
/// row takes its net and opens its value. A pick still armed for the grid
/// when its page shows again was given up.
fn take_picks(
    cx: &mut Cx<'_, SimulateFeature>,
    kind: StartupKind,
    nets: Nets<'_>,
    variables: &[DesignVariable],
) {
    let owner = pick_owner(kind);
    if cx.wb.workspace == Workspace::Simulate
        && cx
            .wb
            .schematic_pick
            .armed()
            .is_some_and(|pick| pick.owner == owner)
    {
        cx.wb.schematic_pick.cancel();
    }
    for answer in name_field::take_picked_names(cx.wb, owner) {
        let place = match usize::try_from(answer.field) {
            Ok(index) if answer.field != u64::MAX => Place::Row(index),
            _ => Place::New,
        };
        let cell = OpenCell {
            place,
            col: Col::Node,
            text: answer.name,
            focus: false,
        };
        if !close_cell(cx, kind, cell, nets, variables) {
            break;
        }
    }
}

/// Open `col` at `place` for entry, seeded with what it shows: the refused
/// text when the last entry there was refused. The Add node… row's value
/// waits for its net.
fn open_cell(cx: &mut Cx<'_, SimulateFeature>, kind: StartupKind, place: Place, col: Col) {
    let rows = rows_of(kind, &cx.model.sim_setup.options).to_vec();
    let grid = &mut cx.state.options.grids[slot(kind)];
    let col = if place == Place::New && grid.adding.is_none() {
        Col::Node
    } else {
        col
    };
    let held = grid
        .refused
        .as_ref()
        .filter(|refused| refused.place == place && refused.col == col)
        .map(|refused| refused.text.clone());
    let text = held.unwrap_or_else(|| match (place, col) {
        (Place::Row(index), Col::Node) => rows
            .get(index)
            .map(NodeVoltage::deck_net)
            .unwrap_or_default(),
        (Place::Row(index), Col::Value) => rows
            .get(index)
            .map(|row| row.value.clone())
            .unwrap_or_default(),
        (Place::New, Col::Node) => grid.adding.clone().unwrap_or_default(),
        (Place::New, Col::Value) => String::new(),
    });
    grid.open = Some(OpenCell {
        place,
        col,
        text,
        focus: true,
    });
}

/// Let go of an open cell unsaid: a refused cell's text goes with it, and
/// so does a new row whose value was not typed.
fn cancel_cell(cx: &mut Cx<'_, SimulateFeature>, kind: StartupKind, cell: &OpenCell) {
    let grid = &mut cx.state.options.grids[slot(kind)];
    if grid
        .refused
        .as_ref()
        .is_some_and(|refused| refused.place == cell.place && refused.col == cell.col)
    {
        grid.refused = None;
    }
    if cell.place == Place::New {
        grid.adding = None;
        grid.refused = None;
    }
}

/// The design's spelling of the net `name` names, or why a row cannot name
/// it. A net the design lacks is said as every name field says it; a name
/// no net can have, ground among them, keeps its own reason.
fn row_net(name: &str, nets: &StartupNets<'_>, names: &DesignNames) -> Result<String, String> {
    nets.address(name).map_err(|problem| {
        let unnamable = ProbeTarget::parse(name.trim())
            .ok()
            .is_none_or(|target| net_name_problem(&target.leaf).is_some());
        if unnamable {
            return problem;
        }
        names
            .stale(DesignNameKind::Net, false, name, &[])
            .unwrap_or(problem)
    })
}

/// The design's spelling of the net `text` names, or why the grid's row at
/// `place` cannot name it.
fn drawn_net(
    rows: &[NodeVoltage],
    place: Place,
    text: &str,
    nets: Nets<'_>,
    names: &DesignNames,
) -> Result<String, String> {
    let nets = StartupNets::new(nets.map_err(Clone::clone)?);
    let net = row_net(text, &nets, names)?;
    let taken = rows
        .iter()
        .enumerate()
        .any(|(index, row)| Place::Row(index) != place && row.net.eq_ignore_ascii_case(&net));
    if taken {
        return Err(format!("{text} is already set"));
    }
    Ok(net)
}

/// Close an open cell: set what it holds, or refuse it on the cell. Whether
/// it was taken.
fn close_cell(
    cx: &mut Cx<'_, SimulateFeature>,
    kind: StartupKind,
    cell: OpenCell,
    nets: Nets<'_>,
    variables: &[DesignVariable],
) -> bool {
    let read = match cell.col {
        Col::Value => typed_quantity(
            &cell.text,
            StatedUnit::of("V"),
            cx.model.preferences.quantity_presentation_policy(),
            cx.wb.number_locale,
        ),
        Col::Node => Ok(cell.text.trim().to_owned()),
    };
    let text = read.as_deref().unwrap_or_default().to_owned();
    let mut rows = rows_of(kind, &cx.model.sim_setup.options).to_vec();
    let names = cx.model.design_names();
    let grid = &mut cx.state.options.grids[slot(kind)];
    let outcome = match (cell.place, cell.col) {
        (_, Col::Value) if read.is_err() => read.map(|_| None),
        // A new row with no net was never wanted.
        (Place::New, Col::Node) if text.is_empty() => {
            grid.adding = None;
            grid.refused = None;
            return true;
        }
        (Place::New, Col::Node) => drawn_net(&rows, Place::New, &text, nets, &names).map(|net| {
            grid.adding = Some(net);
            grid.refused = None;
            grid.open = Some(OpenCell {
                place: Place::New,
                col: Col::Value,
                text: String::new(),
                focus: true,
            });
            None
        }),
        (Place::New, Col::Value) => {
            let Some(net) = grid.adding.clone() else {
                return true;
            };
            startup_value(&text, variables).map(|value| {
                rows.push(NodeVoltage { net, value });
                Some(rows)
            })
        }
        (Place::Row(index), Col::Node) => {
            drawn_net(&rows, cell.place, &text, nets, &names).map(|net| match rows.get_mut(index) {
                Some(row) if row.net != net => {
                    row.net = net;
                    Some(rows)
                }
                _ => None,
            })
        }
        (Place::Row(index), Col::Value) => {
            startup_value(&text, variables).map(|value| match rows.get_mut(index) {
                Some(row) if row.value != value => {
                    row.value = value;
                    Some(rows)
                }
                _ => None,
            })
        }
    };
    match outcome {
        Ok(None) => {
            let grid = &mut cx.state.options.grids[slot(kind)];
            if grid
                .refused
                .as_ref()
                .is_some_and(|refused| refused.place == cell.place)
            {
                grid.refused = None;
            }
            true
        }
        Ok(Some(rows)) => {
            let taken = commit_rows(cx, kind, rows).is_ok();
            if taken {
                let grid = &mut cx.state.options.grids[slot(kind)];
                grid.refused = None;
                if cell.place == Place::New {
                    grid.adding = None;
                }
            }
            taken
        }
        Err(reason) => {
            refuse(cx, kind, cell.place, cell.col, text, reason);
            false
        }
    }
}

/// Keep `text` on its cell behind the failure mark, and say why.
fn refuse(
    cx: &mut Cx<'_, SimulateFeature>,
    kind: StartupKind,
    place: Place,
    col: Col,
    text: String,
    reason: String,
) {
    record_plan_refusal(
        cx,
        format!("{} were not changed. {text}: {reason}", kind.label()),
    );
    cx.state.options.grids[slot(kind)].refused = Some(RefusedCell {
        place,
        col,
        text,
        reason,
    });
}

/// Make `rows` the plan's `kind` rows, as one step of Undo.
fn commit_rows(
    cx: &mut Cx<'_, SimulateFeature>,
    kind: StartupKind,
    rows: Vec<NodeVoltage>,
) -> Result<bool, String> {
    let mut options = cx.model.sim_setup.options.clone();
    match kind {
        StartupKind::InitialCondition => options.initial_conditions = rows,
        StartupKind::NodeSet => options.nodesets = rows,
    }
    let outcome = commit_options_transaction(cx, &options);
    cx.model.sim_setup.session.options_draft =
        crate::simulation::plan::OptionsDialogState::from_options(&cx.model.sim_setup.options);
    if let Err(error) = &outcome {
        record_plan_refusal(cx, format!("{} were not changed. {error}", kind.label()));
    }
    outcome
}

/// Delete the rows at `places`, as one step; the Add node… row among them
/// lets its half-typed net go.
fn delete_rows(cx: &mut Cx<'_, SimulateFeature>, kind: StartupKind, places: &[Place]) {
    let grid = &mut cx.state.options.grids[slot(kind)];
    if places.contains(&Place::New) {
        grid.adding = None;
    }
    grid.refused = None;
    grid.table.selection = None;
    grid.table.others.clear();
    let rows = rows_of(kind, &cx.model.sim_setup.options);
    let kept = rows
        .iter()
        .enumerate()
        .filter(|(index, _)| !places.contains(&Place::Row(*index)))
        .map(|(_, row)| row.clone())
        .collect::<Vec<_>>();
    if kept.len() != rows.len() {
        let _ = commit_rows(cx, kind, kept);
    }
}

/// Paste rows copied from this grid, the other or a sheet: a net and a value
/// a line, tab-separated, under an optional head. A net the grid has takes
/// the pasted value. Every row that reads is set as one step; the rest are
/// named on the status line.
fn paste_rows(
    cx: &mut Cx<'_, SimulateFeature>,
    kind: StartupKind,
    text: &str,
    nets: Nets<'_>,
    variables: &[DesignVariable],
) {
    let mut rows = rows_of(kind, &cx.model.sim_setup.options).to_vec();
    let names = cx.model.design_names();
    let nets = nets.map(StartupNets::new).map_err(Clone::clone);
    let mut problems = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let mut words = line.split('\t').map(str::trim);
        let (Some(node), Some(value)) = (words.next(), words.next()) else {
            problems.push(format!("{line}: give a node and a value"));
            continue;
        };
        if node.eq_ignore_ascii_case("node") && value.eq_ignore_ascii_case("value") {
            continue;
        }
        let read = nets
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|nets| row_net(node, nets, &names))
            .and_then(|net| startup_value(value, variables).map(|value| (net, value)));
        match read {
            Ok((net, value)) => match rows
                .iter_mut()
                .find(|row| row.net.eq_ignore_ascii_case(&net))
            {
                Some(row) => row.value = value,
                None => rows.push(NodeVoltage { net, value }),
            },
            Err(reason) => problems.push(format!("{node}: {reason}")),
        }
    }
    let landed =
        rows != rows_of(kind, &cx.model.sim_setup.options) && commit_rows(cx, kind, rows).is_ok();
    // The clipboard's text is read only when it is pasted, so the lines it
    // refused are one notice: a warning beside the rows that landed, a
    // failure where none did.
    if !problems.is_empty() {
        let detail = problems.join("; ");
        if landed {
            cx.model.report_warning(
                format!("Some {} not pasted", kind.label().to_lowercase()),
                detail,
            );
        } else {
            cx.model
                .report_failure(format!("{} not pasted", kind.label()), detail);
        }
    }
}

/// The row menu a right-click raised: Pick node on the schematic for the
/// row, then Copy, Paste and Delete, on the selected rows when the row is
/// one of them, else on the row alone. On the Add node… row it picks the new
/// row's net and pastes.
fn row_menu(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>, kind: StartupKind) {
    let Some((at, row, position)) = cx.state.options.grids[slot(kind)].menu else {
        return;
    };
    #[derive(Clone, Copy)]
    enum Choice {
        Pick,
        Copy,
        Paste,
        Delete,
    }
    let adding = row >= rows_of(kind, &cx.model.sim_setup.options).len();
    let menu_id = egui::Id::new((table_id(kind), "menu"));
    let mut open = true;
    let mut chosen = None;
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(position),
        egui::LayerId::new(egui::Order::Foreground, menu_id),
    )
    .open_bool(&mut open)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        if ui.button("Pick node on the schematic").clicked() {
            chosen = Some(Choice::Pick);
        }
        ui.separator();
        if !adding
            && ui
                .add(egui::Button::new("Copy").shortcut_text("Ctrl+C"))
                .clicked()
        {
            chosen = Some(Choice::Copy);
        }
        if ui
            .add(egui::Button::new("Paste").shortcut_text("Ctrl+V"))
            .clicked()
        {
            chosen = Some(Choice::Paste);
        }
        if !adding {
            ui.separator();
            if ui
                .add(egui::Button::new("Delete").shortcut_text("Del"))
                .clicked()
            {
                chosen = Some(Choice::Delete);
            }
        }
    });
    let rows = rows_of(kind, &cx.model.sim_setup.options);
    let key = rows
        .get(row)
        .map(|stored| RowKey::Text(stored.net.to_ascii_lowercase()));
    let grid = &mut cx.state.options.grids[slot(kind)];
    if !open || chosen.is_some() {
        grid.menu = None;
    }
    if matches!(chosen, Some(Choice::Copy | Choice::Paste | Choice::Delete))
        && !adding
        && !grid.table.is_selected(at)
    {
        grid.table.select(at, key);
    }
    match chosen {
        Some(Choice::Pick) => {
            let place = if adding { Place::New } else { Place::Row(row) };
            name_field::pick_on_schematic(
                cx.model,
                cx.wb,
                PickRequest {
                    kind: PickKind::Net,
                    owner: pick_owner(kind).to_owned(),
                    field: pick_field(place),
                    label: kind.label().to_lowercase(),
                    repeat: false,
                    return_to: Workspace::Simulate,
                },
            );
        }
        Some(Choice::Copy) => grid.copy_asked = true,
        Some(Choice::Paste) => {
            paste::request(ui.ctx(), grid.table.paste_owner(table_id(kind)));
        }
        Some(Choice::Delete) => {
            let shown = shown_rows(rows_of(kind, &cx.model.sim_setup.options), &grid.filter);
            let places = grid
                .table
                .selected_rows()
                .into_iter()
                .filter_map(|index| place_in(&shown, index))
                .collect::<Vec<_>>();
            delete_rows(cx, kind, &places);
        }
        None => {}
    }
}

#[cfg(test)]
mod tests;
