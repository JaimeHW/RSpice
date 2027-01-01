//! Connect rules: what converts at the design's analog/digital boundaries.
//!
//! Verilog-AMS converts every boundary with the connect module a
//! `connectrules` block selects (LRM 2.4 section 7.7). Simulate's bar names
//! the block the run selects (`.OPTIONS CONNECTRULES`), and the page states
//! that block's statements in one table: the run's own block is edited there
//! cell by cell, while a shipped set and a block the design or a bound model
//! library declares are shown as written, a project's one opening its
//! source. The run's block is stored with the plan's options and written into
//! the deck as a `.CONNECTRULES` card.
//!
//! Under them, the converters the checked run's decks insert, one row each
//! as the engine reports them (Virtuoso AMS's elaboration report of inserted
//! connect modules), each selecting the net it converts on the schematic.
//!
//! Two tables, each under its band, rather than one: a statement and an
//! inserted converter share no column, and one table holding both would
//! either carry nineteen heads or heads that mean two things. Each band states
//! what its table holds, and why it holds nothing when it does: the page
//! carries no prose, and what a control or a column means is its hover.

use egui::{RichText, Ui};

use crate::simulation::plan::connect_rules::{
    self, ConnectRuleColumn, DEFAULT_BASE, DeclaredConnectRules, DeclaredIn,
};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{
    CELL_PAD, Cell, CellEditor, Column, DataTable, EditOutcome, Group, TABLE_EDGE_INSET,
    TableState, fitted_standard_width,
};
use crate::ui::widgets::{Button, Problem, editable_select_mono, select_with_response};
use crate::workbench::app_state::run_preflight::{CheckedConverter, PreflightCurrency};
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, record_plan_refusal};
use rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticRoute;
use rspice_simulation_contract::options::{
    RUN_CONNECT_MODULES, RunConnectRules, RunConnectStatement, SimulationOptions,
};
use rspice_ui_kit::panels::{panel_body, section_header_explained, section_header_words};
use rspice_ui_kit::widgets::{editable_select_mono_width, select_width};

use super::page_solver::{commit_draft, released};
use super::pages::{preflight_currency, ran_converters};

/// The CONNECTRULES list's entry for an empty value, and the hint the empty
/// field shows.
const DESIGN_DEFAULT_RULES: &str = "(design default)";

/// The CONNECTRULES field's hover.
const RULES_HOVER: &str = "The connectrules block that converts at every analog/digital \
                           boundary. The design default takes the design's only block; \
                           run_rules is this run's own block; an rspice_ set is RSpice's; any \
                           other name is a block the design or a bound library declares.";

/// The most of the bar the rule set's field takes.
const RULES_FIELD_MAX_WIDTH: f32 = 240.0;

/// The statement table's name, under which it keeps its state and its open
/// cell.
const STATEMENTS: &str = "simulation.connect_rules.statements";

/// The converter table's name, under which it keeps its state.
const CONVERTERS: &str = "simulation.connect_rules.converters";

const REPORT_LABELS: [&str; 7] = [
    "Net",
    "Port",
    "Converts",
    "Module",
    "Rule",
    "Supply",
    "Set by statement",
];

const REPORT_HOVERS: [&str; 7] = [
    "The deck net an analog node and a discrete port share. Select a row to show it on the \
     schematic.",
    "The device and port whose discrete side meets the net.",
    "A\u{2192}D reads the net into a logic input, D\u{2192}A drives it from a logic output, \
     A\u{2194}D both ways; R is a real-valued port.",
    "The connect module inserted on the net.",
    "The connectrules block, or the rule set, that chose the module.",
    "The supply the converter converts against.",
    "The parameters the connect statement sets. Hover a row for every value and where it came \
     from.",
];

/// What the bar's controls were asked for this frame, which
/// [`hold_presses`] applies once the bar is drawn.
pub(super) struct BarPresses {
    /// A rule set picked from the list.
    picked: Option<String>,
    /// The typed name was let go of.
    typed: bool,
    /// The set the run's block now starts from.
    rebase: Option<String>,
    /// The shipped set to copy into a block the run owns.
    copy: Option<String>,
}

/// The page's controls in Simulate's bar: the rule set the run selects, typed
/// as well as picked, so a block the design declares in a source that does
/// not compile alone is entered as written; then, for the run's own block,
/// the set it starts from, and for a shipped set, the button that copies it
/// into a block the run owns.
pub(super) fn bar(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) -> BarPresses {
    let declared = declared_blocks(ui, cx);
    let run_block = run_block_name(cx);
    let choices = rule_choices(
        &cx.model.sim_setup.session.options_draft.connect_rules,
        &run_block,
        &declared,
    );
    let t = Tokens::get(ui.ctx());
    ui.label(
        RichText::new(SimulationOptions::CONNECT_RULES_LABEL)
            .font(theme::sans(tokens::FS_0, FontWeight::Regular))
            .color(t.color.text_dim),
    );
    let width = editable_select_mono_width(ui, &choices).min(RULES_FIELD_MAX_WIDTH);
    let output = editable_select_mono(
        ui,
        "simulation.connect_rules.selection",
        SimulationOptions::CONNECT_RULES_LABEL,
        &mut cx.model.sim_setup.session.options_draft.connect_rules,
        DESIGN_DEFAULT_RULES,
        &choices,
        width,
    );
    let field = output.field.on_hover_text(RULES_HOVER);
    let picked = output
        .picked
        .and_then(|index| choices.get(index))
        .map(|choice| {
            if choice == DESIGN_DEFAULT_RULES {
                String::new()
            } else {
                choice.clone()
            }
        });
    let mut presses = BarPresses {
        typed: picked.is_none() && released(&field),
        picked,
        rebase: None,
        copy: None,
    };
    match selected(cx, &declared) {
        Selected::Run(block) => {
            let sets = connect_rules::shipped_set_names();
            let base = block.base.as_deref().unwrap_or(DEFAULT_BASE);
            let output = select_with_response(
                ui,
                "simulation.connect_rules.base",
                "Start from",
                &format!("from {base}"),
                sets,
                // Wide enough for what the field says, "from" and the set.
                select_width(
                    ui,
                    &sets
                        .iter()
                        .map(|set| format!("from {set}"))
                        .collect::<Vec<_>>(),
                ),
            );
            let _ = output.response.on_hover_text(
                "The set the block starts from. A cell left empty takes the set's value, \
                 shown faint; clearing a typed value takes it back.",
            );
            presses.rebase = output.picked.and_then(|index| sets.get(index).cloned());
        }
        Selected::Shipped(name, _) => {
            if Button::new("Edit as this run's block")
                .show(ui)
                .on_hover_text("Copy these values into a block this run owns.")
                .clicked()
            {
                presses.copy = Some(name);
            }
        }
        Selected::Declared(_) | Selected::Unknown(_) => {}
    }
    presses
}

/// Apply what the bar's controls were asked for.
pub(super) fn hold_presses(cx: &mut Cx<'_, SimulateFeature>, presses: BarPresses) {
    if let Some(choice) = presses.picked {
        select_rules(cx, Some(choice));
    } else if presses.typed {
        select_rules(cx, None);
    }
    if let Some(base) = presses.rebase {
        let draft = &mut cx.model.sim_setup.session.options_draft;
        if let Some(block) = &draft.connect_rule_block {
            draft.connect_rule_block = Some(connect_rules::rebased(block, &base));
            commit_draft(cx);
        }
    }
    if let Some(name) = presses.copy {
        let draft = &mut cx.model.sim_setup.session.options_draft;
        let block = connect_rules::copied_from(draft.connect_rule_block.as_ref(), &name);
        draft.connect_rules.clone_from(&block.name);
        draft.connect_rule_block = Some(block);
        commit_draft(cx);
    }
}

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let declared = declared_blocks(ui, cx);
    panel_body(ui, |ui| {
        statements(ui, cx, &declared);
        converters(ui, cx);
    });
}

/// The converters the checked run's decks insert, one row each as the engine
/// reports them; selecting one shows the net it converts.
fn converters(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    // Rows stand only while the check they came from describes the design and
    // the plan as they are now: an edit of either since leaves none listed.
    // Once a run spends its check, they are that run's, on the same terms.
    let currency = preflight_currency(cx.model, cx.runs);
    let ran = matches!(currency, PreflightCurrency::Absent)
        .then(|| ran_converters(cx.model, cx.runs))
        .flatten();
    let sets = ran.unwrap_or(&cx.runs.preflight.converters);
    let current = ran.is_some()
        || !matches!(
            currency,
            PreflightCurrency::Absent | PreflightCurrency::Expired
        );
    let count: usize = sets.iter().map(|set| set.converters.len()).sum();
    const TITLE: &str = "Inserted converters";
    if !current || count == 0 {
        let (words, why) = match currency {
            PreflightCurrency::Absent if ran.is_none() => (
                "not checked",
                "Check the run to list the converters its decks insert.",
            ),
            PreflightCurrency::Expired => (
                "out of date",
                "The design or the test changed after the check; check the run again.",
            ),
            _ if ran.is_some() => ("none inserted", "The run inserted no converters."),
            _ => ("none inserted", "The checked decks insert no converters."),
        };
        section_header_explained(ui, TITLE, words, why);
        return;
    }
    section_header_words(
        ui,
        TITLE,
        Some(&format!(
            "{count} converter{}",
            if count == 1 { "" } else { "s" }
        )),
    );
    let mut rows: Vec<&CheckedConverter> = Vec::new();
    let mut groups = Vec::new();
    for set in sets {
        if sets.len() > 1 {
            groups.push(Group::new(set.tasks.join(", "), rows.len()));
        }
        rows.extend(&set.converters);
    }
    let cells = rows
        .iter()
        .map(|converter| converter_cells(converter))
        .collect::<Vec<_>>();
    let columns = fitted_columns(ui, &REPORT_LABELS, &REPORT_HOVERS, &cells);
    let state_id = egui::Id::new((CONVERTERS, "state"));
    let mut state = ui
        .data(|data| data.get_temp::<TableState>(state_id))
        .unwrap_or_default();
    let response = DataTable::new(CONVERTERS, &columns, cells.len())
        .state(&mut state)
        .groups(&groups)
        .standard_rows()
        .show(ui, |index| cells.get(index).cloned().unwrap_or_default());
    ui.data_mut(|data| data.insert_temp(state_id, state));
    if let Some(converter) = response.clicked.and_then(|row| rows.get(row)) {
        cx.model
            .diagnostics
            .request_route(DiagnosticRoute::Repair(converter.net.clone()));
    }
}

/// One converter's cells, its statement's every value and where each came
/// from on the hover of the last.
fn converter_cells(converter: &CheckedConverter) -> Vec<Cell> {
    let mut detail = Vec::new();
    if let Some(location) = &converter.location {
        detail.push(format!("The statement is at {location}."));
    }
    detail.extend(converter.values.iter().cloned());
    let last = converter.cells.len() - 1;
    converter
        .cells
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let cell = match index {
                // The report writes "-" for a port, a supply or a statement
                // the converter does not have: here that cell is empty.
                _ if text == "-" => Cell::empty(),
                // What it converts and the supply are words; the rest are
                // names the deck spells.
                2 | 5 => Cell::text(text.clone()),
                _ => Cell::code(text.clone()),
            };
            if index == last && !detail.is_empty() {
                cell.hint(detail.join("\n"))
            } else {
                cell
            }
        })
        .collect()
}

/// Each column as wide as its widest words, head included; the last takes
/// the rest.
fn fitted_columns(ui: &Ui, heads: &[&str], hovers: &[&str], cells: &[Vec<Cell>]) -> Vec<Column> {
    let last = heads.len().saturating_sub(1);
    heads
        .iter()
        .zip(hovers)
        .enumerate()
        .map(|(index, (head, hover))| {
            // The table's outer columns keep its edge inset, not a cell's
            // pad, between their words and the edge.
            let edge = if index == 0 || index == last {
                TABLE_EDGE_INSET - CELL_PAD
            } else {
                0.0
            };
            let width =
                fitted_standard_width(ui, head, cells.iter().filter_map(|row| row.get(index)))
                    + edge;
            if index == last {
                Column::name(*head, width)
            } else {
                Column::words(*head, width)
            }
            .tooltip(*hover)
            .unsortable()
        })
        .collect()
}

/// The blocks the design and the model files the test reads declare, read
/// once per source revision, file change and choice.
fn declared_blocks(
    ui: &Ui,
    cx: &Cx<'_, SimulateFeature>,
) -> std::sync::Arc<Vec<DeclaredConnectRules>> {
    let sources = &cx.model.workspace.content.project_sources;
    let choices = &cx.model.sim_setup.model_file_choices;
    let id = sources
        .iter_bundles()
        .fold(egui::Id::new("connect-rules-declared"), |id, bundle| {
            id.with((bundle.id(), bundle.revision().get()))
        });
    let id = id.with((cx.model.model_library_manager.content_stamp(), choices));
    if let Some(blocks) = ui.data(|data| data.get_temp(id)) {
        return blocks;
    }
    let blocks = std::sync::Arc::new(connect_rules::declared_blocks(
        sources,
        &cx.model.model_library_manager,
        choices,
    ));
    ui.data_mut(|data| data.insert_temp(id, std::sync::Arc::clone(&blocks)));
    blocks
}

/// The run's own block's name: the stored block's, else the name a new one
/// takes.
fn run_block_name(cx: &Cx<'_, SimulateFeature>) -> String {
    cx.model
        .sim_setup
        .session
        .options_draft
        .connect_rule_block
        .as_ref()
        .map_or_else(
            || RunConnectRules::DEFAULT_NAME.to_owned(),
            |block| block.name.clone(),
        )
}

/// Select `choice` (or the typed name, when `None`), creating the run's
/// block from the default set the first time it is selected.
fn select_rules(cx: &mut Cx<'_, SimulateFeature>, choice: Option<String>) {
    let draft = &mut cx.model.sim_setup.session.options_draft;
    if let Some(choice) = choice {
        draft.connect_rules = choice;
    }
    let selected = draft.connect_rules.trim().to_owned();
    if selected == RunConnectRules::DEFAULT_NAME && draft.connect_rule_block.is_none() {
        draft.connect_rule_block = Some(connect_rules::started_from(DEFAULT_BASE));
    }
    commit_draft(cx);
}

/// What the CONNECTRULES list offers: the design default, the run's own
/// block, the blocks the design declares, every shipped set, and the current
/// value when it is none of those. The design's own blocks come before
/// RSpice's sets: they are the ones a design that declares them is run with,
/// and after fifteen shipped sets they would sit below the list's fold.
fn rule_choices(current: &str, run_block: &str, declared: &[DeclaredConnectRules]) -> Vec<String> {
    let mut choices = vec![DESIGN_DEFAULT_RULES.to_owned(), run_block.to_owned()];
    for name in declared
        .iter()
        .map(|block| &block.name)
        .chain(connect_rules::shipped_set_names())
    {
        if !choices.contains(name) {
            choices.push(name.clone());
        }
    }
    let current = current.trim();
    if !current.is_empty() && !choices.iter().any(|choice| choice == current) {
        choices.push(current.to_owned());
    }
    choices
}

/// What the selection names, as the statement table shows it.
enum Selected<'a> {
    /// The run's own block: edited here.
    Run(RunConnectRules),
    /// A shipped set: shown as RSpice writes it.
    Shipped(String, Vec<RunConnectStatement>),
    /// Blocks the design declares: the one named, or every one for the
    /// design default.
    Declared(Vec<&'a DeclaredConnectRules>),
    /// A name nothing on this page knows.
    Unknown(String),
}

fn selected<'a>(
    cx: &Cx<'_, SimulateFeature>,
    declared: &'a [DeclaredConnectRules],
) -> Selected<'a> {
    let options = &cx.model.sim_setup.options;
    let name = options.connect_rules.as_deref().unwrap_or_default();
    if let Some(block) = &options.connect_rule_block
        && block.name == name
    {
        return Selected::Run(block.clone());
    }
    if name.is_empty() {
        return Selected::Declared(declared.iter().collect());
    }
    if let Some(statements) = connect_rules::shipped_statements(name) {
        return Selected::Shipped(name.to_owned(), statements);
    }
    let named: Vec<_> = declared.iter().filter(|block| block.name == name).collect();
    if named.is_empty() {
        Selected::Unknown(name.to_owned())
    } else {
        Selected::Declared(named)
    }
}

/// The selected block's band, and its statements under it.
fn statements(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, declared: &[DeclaredConnectRules]) {
    let selection = selected(cx, declared);
    if !matches!(selection, Selected::Run(_)) {
        cx.state.connect_rules.open = None;
    }
    let statements = match &selection {
        Selected::Run(_) => RUN_CONNECT_MODULES.len(),
        Selected::Shipped(_, statements) => statements.len(),
        Selected::Declared(blocks) => blocks.iter().map(|block| block.statements.len()).sum(),
        Selected::Unknown(_) => 0,
    };
    match &selection {
        Selected::Run(block) => section_header_words(ui, &block.name, Some("this run's block")),
        Selected::Shipped(name, _) if statements > 0 => {
            section_header_words(ui, name, Some("shipped rule set"));
        }
        Selected::Shipped(name, _) => {
            let _ = section_header_explained(
                ui,
                name,
                "shipped rule set",
                "The set states no converter.",
            );
        }
        Selected::Declared(blocks) if statements > 0 => match blocks.as_slice() {
            [block] => section_header_words(ui, &block.name, Some(&declared_place(block))),
            blocks => section_header_words(
                ui,
                "Declared blocks",
                Some(&format!("{} blocks", blocks.len())),
            ),
        },
        Selected::Declared(_) => {
            let _ = section_header_explained(
                ui,
                "Design default",
                "none declared",
                "Neither the design nor a bound library declares a connectrules block. An HDL port \
             then converts with the rspice_builtin set, and a code model's digital port, such \
             as a converter's word, with ngspice's bridges. Choose run_rules or a shipped set \
             as the rule set to state the rules here.",
            );
        }
        Selected::Unknown(name) => {
            let _ = section_header_explained(
                ui,
                name,
                "not declared",
                "No source the page reads declares it. The engine looks for it in every source \
             the run compiles, and if none declares it, the run is refused, naming the blocks \
             it found.",
            );
        }
    }
    match selection {
        Selected::Run(block) => run_table(ui, cx, &block),
        Selected::Shipped(_, statements) if !statements.is_empty() => {
            let cells = statements.iter().map(statement_cells).collect::<Vec<_>>();
            let _ = statement_table(ui, &cells, &[], None);
        }
        Selected::Declared(blocks) if statements > 0 => declared_table(ui, cx, &blocks),
        Selected::Shipped(..) | Selected::Declared(_) | Selected::Unknown(_) => {}
    }
}

fn grid_labels() -> Vec<&'static str> {
    let mut labels = vec!["Module", "Converts"];
    labels.extend(ConnectRuleColumn::ALL.iter().map(|column| column.label()));
    labels
}

/// What each grid column takes, on its header's hover.
fn grid_hovers() -> Vec<&'static str> {
    let mut hovers = vec![
        "The connect module the statement selects.",
        "What it converts: A is the analog side, D a logic port, R a real one.",
    ];
    hovers.extend(ConnectRuleColumn::ALL.iter().map(|column| match column {
        ConnectRuleColumn::Supply => {
            "Volts; a net the converter tracks while it runs (vdd); or deck for the deck's own."
        }
        ConnectRuleColumn::ThresholdHigh | ConnectRuleColumn::ThresholdLow => {
            "Volts, or a share of the supply written with %, which follows a tracked supply."
        }
        ConnectRuleColumn::DriveHigh | ConnectRuleColumn::DriveLow => {
            "The output resistance driving the level, in ohms."
        }
        ConnectRuleColumn::Rise | ConnectRuleColumn::Fall => "The output's transition time.",
        ConnectRuleColumn::DriveDelay => {
            "How long after the logic changes the output starts to move."
        }
        ConnectRuleColumn::ReadRiseDelay => {
            "How long after the net passes Vth high the logic reads 1."
        }
        ConnectRuleColumn::ReadFallDelay => {
            "How long after the net passes Vth low the logic reads 0."
        }
    }));
    hovers
}

/// The cells of one statement as written: what it sets in the primary text,
/// what it leaves to the converter's default faint, and nothing under a
/// column the module does not take.
fn statement_cells(statement: &RunConnectStatement) -> Vec<Cell> {
    let mut cells = vec![
        Cell::code(statement.module.clone()),
        Cell::text(connect_rules::conversion(&statement.module)),
    ];
    for column in ConnectRuleColumn::ALL {
        cells.push(if column.applies(&statement.module) {
            connect_rules::cell(statement, column).map_or_else(
                || Cell::code(default_text(column)).dimmed(),
                |cell| Cell::code(cell.text),
            )
        } else {
            Cell::empty()
        });
    }
    cells
}

/// What a cell that states nothing takes.
fn default_text(column: ConnectRuleColumn) -> &'static str {
    match column {
        ConnectRuleColumn::Supply => "deck",
        _ => "default",
    }
}

/// The statement table over `cells`, under `groups`, with `editor` open on a
/// cell of the run's block.
fn statement_table(
    ui: &mut Ui,
    cells: &[Vec<Cell>],
    groups: &[Group],
    editor: Option<(CellEditor<'_>, &str)>,
) -> crate::ui::widgets::table::TableResponse {
    let columns = fitted_columns(ui, &grid_labels(), &grid_hovers(), cells);
    let state_id = egui::Id::new((STATEMENTS, "state"));
    let mut state = ui
        .data(|data| data.get_temp::<TableState>(state_id))
        .unwrap_or_default();
    let (editor, hint) = editor.map_or((None, ""), |(editor, hint)| (Some(editor), hint));
    if let Some(open) = &editor {
        state.select(open.row, None);
    }
    let response = DataTable::new(STATEMENTS, &columns, cells.len())
        .state(&mut state)
        .groups(groups)
        .standard_rows()
        .editing(editor)
        .editing_hint(hint)
        .show(ui, |index| cells.get(index).cloned().unwrap_or_default());
    ui.data_mut(|data| data.insert_temp(state_id, state));
    response
}

/// Where a declared block is written, as its band names it: `file:line`,
/// after the library's name for a bound one.
fn declared_place(block: &DeclaredConnectRules) -> String {
    match &block.origin {
        DeclaredIn::Project(_) => format!("{}:{}", block.logical_path, block.line),
        DeclaredIn::Library(library) => {
            format!("{library} \u{203a} {}:{}", block.logical_path, block.line)
        }
    }
}

/// The declared blocks' statements, a band each where there are several: a
/// project's own opening its statement in the source editor, a bound
/// library's read here only.
fn declared_table(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, blocks: &[&DeclaredConnectRules]) {
    let mut cells = Vec::new();
    let mut sources = Vec::new();
    let mut groups = Vec::new();
    for block in blocks {
        if blocks.len() > 1 {
            groups.push(
                Group::new(
                    format!("{} \u{b7} {}", block.name, declared_place(block)),
                    cells.len(),
                )
                .uncounted(),
            );
        }
        for (statement, line) in &block.statements {
            let mut row = statement_cells(statement);
            if let DeclaredIn::Project(bundle) = block.origin {
                row[0] = Cell::code(statement.module.clone())
                    .hint(format!("Click to open {}:{line}.", block.logical_path));
                sources.push(Some((bundle, block.logical_path.clone(), *line)));
            } else {
                sources.push(None);
            }
            cells.push(row);
        }
    }
    let response = statement_table(ui, &cells, &groups, None);
    if let Some(Some((bundle, logical_path, line))) =
        response.clicked.and_then(|row| sources.get(row))
    {
        cx.model
            .diagnostics
            .request_route(DiagnosticRoute::CodeDocument {
                bundle: *bundle,
                logical_path: logical_path.as_str().into(),
                line: Some(*line),
                column: None,
            });
    }
}

/// What the page keeps between frames: the cell of the run's block open for
/// entry, and the cells whose text it refused.
#[derive(Debug, Clone, Default)]
pub struct ConnectRulesPage {
    open: Option<OpenCell>,
    refused: Vec<RefusedCell>,
}

/// What the run's block last refused and why, while the cell still shows it.
pub(super) fn refused_field(page: &ConnectRulesPage) -> Option<String> {
    page.refused.first().map(|refused| {
        let reason = super::drafts::not_taken(&refused.text, &refused.reason);
        format!("{} of {}: {reason}", refused.column.label(), refused.module)
    })
}

/// A cell of the run's block open for entry.
#[derive(Debug, Clone)]
struct OpenCell {
    row: usize,
    column: usize,
    text: String,
    /// What the cell held when it opened: closing it unchanged changes
    /// nothing.
    was: String,
    /// The set's value, faint in the empty field.
    hint: String,
    focus: bool,
}

/// A cell's typed text the block refused, and why.
#[derive(Debug, Clone)]
struct RefusedCell {
    module: String,
    column: ConnectRuleColumn,
    text: String,
    reason: String,
}

/// What the cell of `module` in `column` last refused.
fn refused_in<'a>(
    refused: &'a [RefusedCell],
    module: &str,
    column: ConnectRuleColumn,
) -> Option<&'a RefusedCell> {
    refused
        .iter()
        .find(|cell| cell.module == module && cell.column == column)
}

/// The value column under the table's column `column`: the first two are
/// the module and what it converts.
fn value_column(column: usize) -> Option<ConnectRuleColumn> {
    column
        .checked_sub(2)
        .and_then(|index| ConnectRuleColumn::ALL.get(index).copied())
}

/// The statement of the run's block a cell of `row` sets `column` of, when
/// the block selects that module and the module takes the column.
fn settable(
    block: &RunConnectRules,
    row: usize,
    column: usize,
) -> Option<(&RunConnectStatement, ConnectRuleColumn)> {
    let module = RUN_CONNECT_MODULES.get(row)?;
    let column = value_column(column)?;
    let statement = block.statement(module).filter(|_| column.applies(module))?;
    Some((statement, column))
}

/// The run's block, one row per shipped module: the logic converters always,
/// the real ones while the block selects them, each value the run's own in
/// the primary text and the set's faint, a refused one behind the failure's
/// mark with why.
fn run_cells(refused: &[RefusedCell], block: &RunConnectRules) -> Vec<Vec<Cell>> {
    RUN_CONNECT_MODULES
        .iter()
        .enumerate()
        .map(|(row, module)| {
            let lead = Cell::code(*module);
            let lead = if row < 3 {
                lead
            } else {
                lead.check(block.statement(module).is_some())
            };
            let mut cells = vec![lead, Cell::text(connect_rules::conversion(module))];
            for index in 0..ConnectRuleColumn::ALL.len() {
                let Some((statement, column)) = settable(block, row, index + 2) else {
                    cells.push(Cell::empty());
                    continue;
                };
                cells.push(
                    match (
                        refused_in(refused, module, column),
                        connect_rules::cell(statement, column),
                    ) {
                        (Some(refused), _) => Cell::code(refused.text.clone())
                            .marked(Problem::Failure)
                            .hint(refused.reason.clone()),
                        (None, Some(cell)) if !cell.from_base => Cell::code(cell.text),
                        (None, Some(cell)) => Cell::code(cell.text).dimmed(),
                        (None, None) => Cell::code(default_text(column)).dimmed(),
                    }
                    .editable(),
                );
            }
            cells
        })
        .collect()
}

/// The cell of `row`'s `column` opened for entry: the run's own value, or
/// the refused text, with the set's value as the empty field's hint.
fn opened(
    refused: &[RefusedCell],
    block: &RunConnectRules,
    row: usize,
    column: usize,
) -> Option<OpenCell> {
    let (statement, value) = settable(block, row, column)?;
    let refused = refused_in(refused, &statement.module, value);
    let (own, hint) = match connect_rules::cell(statement, value) {
        Some(cell) if !cell.from_base => (cell.text, String::new()),
        Some(cell) => (String::new(), cell.text),
        None => (String::new(), default_text(value).to_owned()),
    };
    let text = refused.map_or(own, |refused| refused.text.clone());
    Some(OpenCell {
        row,
        column,
        was: text.clone(),
        text,
        hint,
        focus: true,
    })
}

/// The cell Tab moves on to past `row`'s last editable one (Shift+Tab, its
/// first): the next row's first (the previous row's last) that takes a
/// value, rows the block does not select passed over.
fn onward_cell(block: &RunConnectRules, row: usize, onward: isize) -> Option<(usize, usize)> {
    let columns = 2..2 + ConnectRuleColumn::ALL.len();
    let mut at = row.checked_add_signed(onward)?;
    while at < RUN_CONNECT_MODULES.len() {
        let found = if onward > 0 {
            columns
                .clone()
                .find(|column| settable(block, at, *column).is_some())
        } else {
            columns
                .clone()
                .rev()
                .find(|column| settable(block, at, *column).is_some())
        };
        if let Some(column) = found {
            return Some((at, column));
        }
        at = at.checked_add_signed(onward)?;
    }
    None
}

/// What one press asked of the run's block.
enum Edit {
    Select(bool),
    Cell(ConnectRuleColumn, String),
}

/// The run's block, edited cell by cell: a cell opens on a click, Enter, F2
/// or Tab and takes what was typed when it closes; Tab walks the block row by
/// row; a real converter's box selects it.
fn run_table(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, block: &RunConnectRules) {
    let page = &mut cx.state.connect_rules;
    let mut open = page
        .open
        .take()
        .filter(|open| settable(block, open.row, open.column).is_some());
    let cells = run_cells(&page.refused, block);
    let groups = [
        Group::new("electrical \u{2194} logic", 0).uncounted(),
        Group::new("electrical \u{2194} real", 3).uncounted(),
    ];
    let response = {
        let editor = open.as_mut().map(|open| {
            let OpenCell {
                row,
                column,
                text,
                hint,
                focus,
                ..
            } = open;
            (
                CellEditor {
                    row: *row,
                    column: *column,
                    text,
                    focus: std::mem::take(focus),
                },
                hint.as_str(),
            )
        });
        statement_table(ui, &cells, &groups, editor)
    };

    let mut edits = Vec::new();
    match response.edited {
        Some(EditOutcome::Commit | EditOutcome::Left) => {
            if let Some(closed) = open.take()
                && closed.text != closed.was
                && let Some((statement, column)) = settable(block, closed.row, closed.column)
            {
                edits.push((statement.module.clone(), Edit::Cell(column, closed.text)));
            }
        }
        Some(EditOutcome::Cancel) => {
            // Escape gives up what the cell last refused with what it holds.
            if let Some(closed) = open.take()
                && let Some((statement, column)) = settable(block, closed.row, closed.column)
            {
                cx.state
                    .connect_rules
                    .refused
                    .retain(|cell| cell.module != statement.module || cell.column != column);
            }
        }
        None => {}
    }
    if let Some((row, on)) = response.checked
        && let Some(module) = RUN_CONNECT_MODULES.get(row).filter(|_| row >= 3)
    {
        edits.push(((*module).to_owned(), Edit::Select(on)));
    }
    let mut carried = true;
    for (module, edit) in edits {
        carried &= apply(cx, &module, edit);
    }
    // A refused cell stays shut: Tab does not carry the reader on past it.
    let next = response.edit.or_else(|| {
        response
            .tabbed_past
            .and_then(|(row, onward)| onward_cell(block, row, onward))
    });
    if carried
        && open.is_none()
        && let Some((row, column)) = next
    {
        open = opened(&cx.state.connect_rules.refused, block, row, column);
    }
    cx.state.connect_rules.open = open;
}

/// Apply one edit to the run's block, through the plan's one transaction.
/// Refused text stays on its cell, behind the failure's mark, with why, until
/// it is typed again. Returns whether the block took it.
fn apply(cx: &mut Cx<'_, SimulateFeature>, module: &str, edit: Edit) -> bool {
    let draft = &mut cx.model.sim_setup.session.options_draft;
    let Some(block) = draft.connect_rule_block.as_mut() else {
        return false;
    };
    let typed = (
        cx.model.preferences.quantity_presentation_policy(),
        cx.wb.number_locale,
    );
    let applied = match &edit {
        Edit::Select(on) => {
            connect_rules::set_selected(block, module, *on);
            Ok(())
        }
        Edit::Cell(column, text) => {
            cx.state
                .connect_rules
                .refused
                .retain(|cell| cell.module != module || cell.column != *column);
            connect_rules::set_cell(block, module, *column, text, typed)
        }
    };
    match applied {
        Ok(()) => {
            commit_draft(cx);
            true
        }
        Err(error) => {
            if let Edit::Cell(column, text) = edit {
                cx.state.connect_rules.refused.push(RefusedCell {
                    module: module.to_owned(),
                    column,
                    text,
                    reason: error.clone(),
                });
            }
            record_plan_refusal(cx, format!("Connect rules were not changed \u{b7} {error}"));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DESIGN_DEFAULT_RULES, DeclaredConnectRules, DeclaredIn, rule_choices};

    /// The list opens on the design default and the run's block, then the
    /// blocks the design declares ahead of every shipped set, each once, and
    /// keeps a typed name nothing declares.
    #[test]
    fn the_list_offers_the_run_block_the_declared_blocks_then_the_shipped_sets() {
        let listed = rule_choices("", "run_rules", &[]);
        assert_eq!(listed[..2], [DESIGN_DEFAULT_RULES, "run_rules"]);
        assert_eq!(listed.len(), 2 + 15, "{listed:?}");
        assert_eq!(rule_choices("rspice_1v8_slow", "run_rules", &[]), listed);
        let typed = rule_choices(" gate_rules ", "run_rules", &[]);
        assert_eq!(typed.last().map(String::as_str), Some("gate_rules"));

        let block = |name: &str| DeclaredConnectRules {
            name: name.to_owned(),
            origin: DeclaredIn::Library("rules".to_owned()),
            logical_path: "rules.vams".to_owned(),
            line: 1,
            statements: Vec::new(),
        };
        let declared = rule_choices("", "run_rules", &[block("Low"), block("High")]);
        assert_eq!(
            declared[..4],
            [DESIGN_DEFAULT_RULES, "run_rules", "Low", "High"],
            "the design's own blocks lead the list"
        );
        assert_eq!(declared.len(), 4 + 15, "{declared:?}");
    }
}
