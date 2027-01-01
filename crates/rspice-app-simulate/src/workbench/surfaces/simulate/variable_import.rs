//! Importing design variables from a CSV sheet, and exporting them to one.
//!
//! A sheet is read once and then shown: which of its columns feeds which
//! field, what each row adds or changes, and which rows cannot be imported and
//! why, each named by its line. Every row clears the checks a typed variable
//! clears (`DesignVariable::new_defect`), so a file is no laxer way in. A
//! sheet is read whatever its length, to what the machine's memory holds.
//!
//! A row whose name a variable of its scope has already updates that variable
//! with the columns the sheet has; the rest of it stays. The rows that are on
//! land together, as one step of Undo. Export writes every variable in the
//! columns the import reads, so a sheet exported, edited and imported again
//! changes what was edited and nothing else.

use rspice_formats::csv_sheet::{CsvSheet, CsvSheetError, decode_csv_sheet};
use rspice_vocabulary::property::deck_number_spelling;

use egui::Ui;

use crate::io::file_exchange::{self, FileKind};
use crate::product::SimulationPlanId;
use crate::state::{DesignVariable, DesignVariableDefect, DesignVariableQuantity, SimulationPage};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Dialog, DialogSize, select};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use crate::workbench::state::{
    DesignVariableDraft, DesignVariableImportDraft, DesignVariableImportRow,
    SimulationWorkflowDialog, VariableImportEffect, VariableImportRefusal,
};

use super::workflows::{
    commit_plan_change, finish_workflow_choice, workflow_section_heading, workflow_setting_row,
    workflow_split_over, workflow_validation_message,
};

/// The variable a row's draft describes, or the contract it breaks and why.
///
/// The selections a draft carries are indices into option lists this import
/// owns, so an index no list claims is a defect of the *record* rather than of
/// the variable. A half-written allowed range is a bound; everything past the
/// conversion is `DesignVariable::validate_defect`'s answer, unchanged.
fn design_variable_from_draft_categorized(
    draft: &DesignVariableDraft,
) -> Result<crate::state::DesignVariable, (DesignVariableDefect, String)> {
    use crate::state::DesignVariable;

    let record = |message: String| (DesignVariableDefect::Record, message);
    let quantity = DesignVariableQuantity::ALL
        .get(draft.quantity)
        .copied()
        .ok_or_else(|| record("Quantity selection is invalid.".to_owned()))?;
    let allowed_range = parse_design_variable_range(&draft.allowed_range)
        .map_err(|message| (DesignVariableDefect::Bounds, message))?;
    DesignVariable::new_defect(
        draft.name.clone(),
        draft.expression.clone(),
        quantity,
        draft.description.clone(),
        allowed_range,
        draft.tunable,
    )
}

/// The `minimum \u{2026} maximum` a draft carries, as a range.
fn parse_design_variable_range(
    value: &str,
) -> Result<Option<crate::state::DesignVariableRange>, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let split = value
        .split_once('\u{2026}')
        .or_else(|| value.split_once("..="))
        .or_else(|| value.split_once(".."));
    let Some((minimum, maximum)) = split else {
        return Err("Allowed range must be written as minimum \u{2026} maximum.".to_owned());
    };
    let minimum = minimum.trim();
    let maximum = maximum.trim();
    if minimum.is_empty() || maximum.is_empty() {
        return Err("Allowed range requires both a minimum and maximum.".to_owned());
    }
    Ok(Some(crate::state::DesignVariableRange {
        minimum: minimum.to_owned(),
        maximum: maximum.to_owned(),
    }))
}

/// The largest sheet the import reads: what this machine's memory holds, or
/// what a browser page can hold where the machine cannot say.
fn sheet_bytes() -> usize {
    let bytes = rspice_simulation::execution::run_memory::machine_memory()
        .map_or(file_exchange::BROWSER_PAGE_BYTES, |memory| {
            memory.installed_bytes
        });
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

/// What the picker offers, and how a refused import names the file.
const IMPORT_SHEET: FileKind = FileKind {
    label: "Design variables",
    extensions: &["csv"],
    subject: "The sheet",
    fallback_name: "the sheet",
};

/// What Export… offers to save, and how a failed export names the file.
const EXPORT_SHEET: FileKind = FileKind {
    label: "Design variables",
    extensions: &["csv"],
    subject: "The variables sheet",
    fallback_name: "variables.csv",
};

/// The frame-context slot this surface's picker posts to.
fn exchange_id() -> egui::Id {
    egui::Id::new("simulation.variables.import")
}

/// The frame-context slot Export…'s save posts to.
fn export_id() -> egui::Id {
    egui::Id::new("simulation.variables.export")
}

/// The columns a sheet may name.
///
/// A header row binds each column to a field, so the order they appear in the
/// file is not load-bearing. Only the name and the value are required: the
/// rest fall back to what the variable has, or to their defaults for a new
/// one, which is what makes a two-column sheet a complete import rather than a
/// partial one. A new row with no quantity is a plain number, because the
/// quantity is a label. A row with no scope is the test's own, as every row of
/// a sheet written before the scope column was.
const COLUMNS: [&str; 8] = [
    "name",
    "quantity",
    "value",
    "minimum",
    "maximum",
    "tunable",
    "description",
    "scope",
];

const NAME: usize = 0;
const QUANTITY: usize = 1;
const EXPRESSION: usize = 2;
const MINIMUM: usize = 3;
const MAXIMUM: usize = 4;
const TUNABLE: usize = 5;
const DESCRIPTION: usize = 6;
const SCOPE: usize = 7;

const REQUIRED: [usize; 2] = [NAME, EXPRESSION];

/// Other headers a column is read from: a sheet written before the page
/// called a variable's value its value.
const ALIASES: [(&str, usize); 1] = [("expression", EXPRESSION)];

/// Start an import by asking for the sheet.
///
/// The click only starts the pick — a browser cannot hand back a file
/// synchronously — so the sheet itself arrives at [`poll_pending_import`],
/// which opens the guided dialog on it rather than importing it outright.
pub(super) fn import_from_file(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    if let Err(error) = file_exchange::open_file(ctx, exchange_id(), IMPORT_SHEET, sheet_bytes()) {
        refuse(
            cx,
            &VariableImportRefusal::Schema {
                line: 0,
                detail: error,
            },
        );
    }
}

/// Open the guided import on a sheet the picker has finished reading.
pub(super) fn poll_pending_import(
    ctx: &egui::Context,
    cx: &mut Cx<'_, SimulateFeature>,
    plan_id: SimulationPlanId,
) {
    match file_exchange::take_opened(ctx, exchange_id()) {
        Some(Ok(Some(sheet))) => {
            let draft = import_draft_for_sheet(cx.model, plan_id, &sheet.name, &sheet.text);
            cx.state.simulation_workflow =
                Some(SimulationWorkflowDialog::DesignVariableImport(draft));
        }
        // The picker failed before any of the sheet was read, so there is no
        // line to name and nothing about the table to describe.
        Some(Err(error)) => refuse(
            cx,
            &VariableImportRefusal::Schema {
                line: 0,
                detail: error,
            },
        ),
        // A cancelled pick is a choice, and there is nothing to report.
        Some(Ok(None)) | None => {}
    }
}

/// Report a refused import in one notice: the file is read only after it
/// is chosen.
fn refuse(cx: &mut Cx<'_, SimulateFeature>, refusal: &VariableImportRefusal) {
    cx.model
        .report_failure("Variables not imported", refusal.message());
}

/// The title of the notice an export that writes nothing raises.
const NOT_EXPORTED: &str = "Variables not exported";

/// Write every variable the test reads, the shared ones and its own, to a
/// CSV file the import reads back the same. A save that lands says nothing;
/// one that fails says why.
pub(super) fn export_to_file(
    ctx: &egui::Context,
    cx: &mut Cx<'_, SimulateFeature>,
    shared: &[DesignVariable],
    own: &[DesignVariable],
) {
    let saved = file_exchange::save_file(
        ctx,
        export_id(),
        EXPORT_SHEET,
        EXPORT_SHEET.fallback_name.to_owned(),
        sheet_text(shared, own).into_bytes(),
    );
    if let Err(error) = saved {
        cx.model.report_failure(NOT_EXPORTED, error);
    }
}

/// Say why an export failed, once its save has answered.
pub(super) fn poll_export(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    if let Some(Err(error)) = file_exchange::take_saved(ctx, export_id()) {
        cx.model.report_failure(NOT_EXPORTED, error);
    }
}

/// Every variable as the import reads it: the import's columns, one line per
/// variable in the plan's order, fields quoted where they need it.
pub fn sheet_text(shared: &[DesignVariable], own: &[DesignVariable]) -> String {
    let field = |text: &str| {
        if text.contains([',', '"', '\n', '\r']) {
            format!("\"{}\"", text.replace('"', "\"\""))
        } else {
            text.to_owned()
        }
    };
    let mut text = COLUMNS.join(",");
    text.push_str("\r\n");
    let scoped = shared
        .iter()
        .map(|variable| (variable, ALL_TESTS))
        .chain(own.iter().map(|variable| (variable, THIS_TEST)));
    for (variable, scope) in scoped {
        let (minimum, maximum) = variable.allowed_range.as_ref().map_or(("", ""), |range| {
            (range.minimum.as_str(), range.maximum.as_str())
        });
        let mut cells = [""; COLUMNS.len()];
        cells[NAME] = variable.name.as_str();
        cells[QUANTITY] = variable.quantity.label();
        cells[EXPRESSION] = variable.expression.as_str();
        cells[MINIMUM] = minimum;
        cells[MAXIMUM] = maximum;
        cells[TUNABLE] = if variable.tunable { "yes" } else { "no" };
        cells[DESCRIPTION] = variable.description.as_str();
        cells[SCOPE] = scope;
        let line = cells.map(field).join(",");
        text.push_str(&line);
        text.push_str("\r\n");
    }
    text
}

/// Which import refusal a rejected row amounts to.
///
/// The row is put through a variable's own checks, and those say which of
/// their rules the row broke. This only restates that answer in the
/// import's own vocabulary, so there is still exactly one definition of a valid
/// design variable and no second place where a name or a dimension is judged.
///
/// [`DesignVariableDefect::Record`] becomes a schema refusal because from a
/// sheet those fields — the description, the enumerated selections — arrive
/// from columns. The row is not wrong about a variable; the sheet is wrong
/// about the row.
fn refusal_for_defect(
    defect: DesignVariableDefect,
    line: u64,
    subject: &str,
    detail: String,
) -> VariableImportRefusal {
    let subject = subject.to_owned();
    match defect {
        DesignVariableDefect::Identifier => VariableImportRefusal::Identifier {
            line,
            subject,
            detail,
        },
        DesignVariableDefect::Dimension => VariableImportRefusal::Dimension {
            line,
            subject,
            detail,
        },
        DesignVariableDefect::Bounds => VariableImportRefusal::Bounds {
            line,
            subject,
            detail,
        },
        DesignVariableDefect::Record => VariableImportRefusal::Schema {
            line,
            detail: format!("{subject}: {detail}"),
        },
    }
}

/// A refusal about the table itself rather than about any variable in it.
fn schema(line: u64, detail: String) -> VariableImportRefusal {
    VariableImportRefusal::Schema { line, detail }
}

// The guided import
//=============================================================================

/// Decode the sheet, whatever its length, to what the machine's memory holds.
///
/// From text, the one way a CSV reader refuses a sheet is a line whose fields
/// do not match the header's, so that is what a refusal with a line says.
fn read_sheet(source: &str) -> Result<CsvSheet, VariableImportRefusal> {
    decode_csv_sheet(source, sheet_bytes(), usize::MAX).map_err(|error| {
        let line = error.line();
        let detail = match error {
            CsvSheetError::ByteLimit { .. } | CsvSheetError::RowLimit { .. } => {
                "the sheet is larger than this machine's memory".to_owned()
            }
            CsvSheetError::Empty => "the sheet names its columns but holds no variables".to_owned(),
            CsvSheetError::Csv(_) if line > 0 => {
                "the fields do not match the header's columns".to_owned()
            }
            CsvSheetError::Csv(_) => "the sheet does not read as CSV".to_owned(),
        };
        schema(line, detail)
    })
}

/// Bind each declared column to the sheet field whose header names it.
///
/// A header the import does not recognize binds nothing rather than refusing
/// the sheet. The dialog shows every binding, and states which of the sheet's
/// own columns nothing is reading, so an unrecognized header is visible and
/// correctable instead of fatal; dropping a column an engineer wrote silently
/// is how a sheet spelling its bound column `min` would import unbounded
/// variables.
///
/// A column the sheet names twice is still refused. Both spellings are
/// legitimate, nothing can choose between them, and a first-wins rule would
/// pick one silently.
fn auto_binding(headers: &[String]) -> Result<Vec<Option<usize>>, VariableImportRefusal> {
    let mut binding = vec![None; COLUMNS.len()];
    for (field, header) in headers.iter().enumerate() {
        let Some(column) = COLUMNS
            .iter()
            .position(|column| same_column(column, header))
            .or_else(|| {
                ALIASES
                    .iter()
                    .find(|(alias, _)| same_column(alias, header))
                    .map(|(_, column)| *column)
            })
        else {
            continue;
        };
        if binding[column].replace(field).is_some() {
            return Err(schema(
                1,
                format!("column '{}' is named twice", COLUMNS[column]),
            ));
        }
    }
    Ok(binding)
}

/// The draft the guided import opens on, for a sheet the picker has read.
///
/// Reading a sheet changes nothing, so this takes the application immutably and
/// hands back what the dialog should show. The caller decides that the dialog
/// opens; this only decides what is in it.
pub fn import_draft_for_sheet(
    model: &Model,
    plan_id: SimulationPlanId,
    file_name: &str,
    source: &str,
) -> DesignVariableImportDraft {
    match read_sheet(source).and_then(|sheet| {
        let binding = auto_binding(&sheet.headers)?;
        Ok(DesignVariableImportDraft::new(
            file_name,
            sheet.headers,
            sheet.rows,
            binding,
        ))
    }) {
        Ok(mut draft) => {
            resolve_rows(model, plan_id, &mut draft);
            draft
        }
        // A sheet that cannot be read at all still opens the dialog, because
        // the dialog is where the reason is shown. It opens with nothing to
        // import and the refusal on screen.
        Err(refusal) => DesignVariableImportDraft::refused(file_name, refusal),
    }
}

/// The variables the project and the test hold, by scope and lower-case name:
/// the plan compares names so, and a sheet of ten thousand rows is then read
/// in one pass. A shared name and one of the test's own may match, as the
/// test's value wins in the test.
type Held<'m> = std::collections::HashMap<(bool, String), &'m DesignVariable>;

fn held_variables(model: &Model, plan_id: SimulationPlanId) -> Held<'_> {
    let own = model
        .workspace
        .content
        .plan_data(plan_id)
        .map_or(&[][..], |payload| payload.design_variables.as_slice());
    let mut held = Held::new();
    for (shared, variables) in [
        (false, own),
        (true, model.sim_setup.shared_variables.as_slice()),
    ] {
        for variable in variables {
            held.insert((shared, variable.name.to_ascii_lowercase()), variable);
        }
    }
    held
}

/// Resolve every row against the mapping the dialog is showing.
///
/// Called when a choice changes, never per frame: five hundred rows is several
/// hundred quantity parses, and a dialog resolving them at frame rate would do
/// so for as long as it stayed open.
fn resolve_rows(model: &Model, plan_id: SimulationPlanId, draft: &mut DesignVariableImportDraft) {
    let missing = REQUIRED
        .iter()
        .filter(|column| draft.binding.get(**column).copied().flatten().is_none())
        .map(|column| COLUMNS[*column])
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        draft.rows.clear();
        draft.sheet_refusal = Some(schema(
            1,
            format!(
                "no column of the sheet is chosen for {}; every row needs {}",
                missing.join(" or "),
                if missing.len() == 1 { "it" } else { "them" }
            ),
        ));
        return;
    }
    draft.sheet_refusal = None;

    let mut binding = [None; COLUMNS.len()];
    for (column, field) in draft.binding.iter().enumerate().take(COLUMNS.len()) {
        binding[column] = *field;
    }

    let held = held_variables(model, plan_id);
    draft.rows = draft
        .cells
        .iter()
        .map(|(line, cells)| resolve_row(*line, cells, &binding, &held))
        .collect();
    mark_rows(draft);
}

/// One row of the sheet as a variable: what importing it does, or why it
/// cannot be imported.
fn resolve_row(
    line: u64,
    cells: &[String],
    binding: &[Option<usize>; COLUMNS.len()],
    held: &Held<'_>,
) -> DesignVariableImportRow {
    let mut effect = VariableImportEffect::Adds;
    let (row_draft, shared, refusal) = match draft_from_row(cells, binding, held) {
        Ok((row_draft, shared)) => {
            let refusal = match design_variable_from_draft_categorized(&row_draft) {
                Ok(variable) => {
                    if let Some(before) = held.get(&(shared, variable.name.to_ascii_lowercase())) {
                        effect = changes(before, &variable)
                            .map_or(VariableImportEffect::Keeps, VariableImportEffect::Updates);
                    }
                    None
                }
                Err((defect, detail)) => {
                    Some(refusal_for_defect(defect, line, &row_draft.name, detail))
                }
            };
            (row_draft, shared, refusal)
        }
        Err(refusal) => (
            DesignVariableDraft::default(),
            false,
            Some(refusal.at_line(line)),
        ),
    };
    let name = refusal
        .as_ref()
        .and_then(VariableImportRefusal::subject)
        .unwrap_or(row_draft.name.as_str())
        .to_owned();
    DesignVariableImportRow {
        line,
        name,
        draft: row_draft,
        shared,
        effect,
        refusal,
        accepted: false,
    }
}

/// What taking `row` in the place of `before` changes, in words: "1.8 to 1.2
/// and its range". `None` where it changes nothing.
fn changes(before: &DesignVariable, row: &DesignVariable) -> Option<String> {
    let mut changed = Vec::new();
    if before.expression != row.expression {
        changed.push(format!("{} to {}", before.expression, row.expression));
    }
    for (differs, words) in [
        (before.quantity != row.quantity, "its quantity"),
        (before.allowed_range != row.allowed_range, "its range"),
        (
            before.tunable != row.tunable,
            "whether the optimizer may tune it",
        ),
        (before.description != row.description, "its description"),
    ] {
        if differs {
            changed.push(words.to_owned());
        }
    }
    let last = changed.pop()?;
    Some(if changed.is_empty() {
        last
    } else {
        format!("{} and {last}", changed.join(", "))
    })
}

/// Say of every row whether it is on: it can be imported, the reader has not
/// switched it off, and no earlier row that is on has its name. What that
/// says of one row depends on the others, so it is said again whenever one is
/// switched.
fn mark_rows(draft: &mut DesignVariableImportDraft) {
    use std::collections::hash_map::Entry;

    let mut taken = std::collections::HashMap::<(bool, String), u64>::new();
    for row in &mut draft.rows {
        if matches!(row.refusal, Some(VariableImportRefusal::Collision { .. })) {
            row.refusal = None;
        }
        row.accepted = row.can_be_imported() && !draft.switched_off.contains(&row.line);
        if !row.accepted {
            continue;
        }
        match taken.entry((row.shared, row.name.to_ascii_lowercase())) {
            Entry::Vacant(free) => {
                free.insert(row.line);
            }
            Entry::Occupied(earlier) => {
                row.accepted = false;
                row.refusal = Some(VariableImportRefusal::Collision {
                    line: row.line,
                    subject: row.name.clone(),
                    detail: format!("line {} is on and has the same name", earlier.get()),
                });
            }
        }
    }
}

/// Why nothing can be imported as the dialog stands.
fn import_refusal(draft: &DesignVariableImportDraft) -> Option<String> {
    if let Some(refusal) = &draft.sheet_refusal {
        return Some(refusal.message());
    }
    if draft.accepted_count() > 0 {
        return None;
    }
    let words = if draft
        .rows
        .iter()
        .any(DesignVariableImportRow::can_be_imported)
    {
        "No row is switched on."
    } else if draft.rows.iter().all(|row| row.refusal.is_none()) {
        "The variables have everything this sheet states already."
    } else {
        "No row of this sheet can be imported."
    };
    Some(words.to_owned())
}

/// What the dialog's button does: "Import 12 variables".
fn import_label(rows: usize) -> String {
    match rows {
        0 => "Import variables".to_owned(),
        1 => "Import 1 variable".to_owned(),
        rows => format!("Import {rows} variables"),
    }
}

/// What the mapping asks of a sheet's columns.
const COLUMN_RULE: &str = "Every row must fill a column marked required. Where the sheet has no \
                           column for another field, a variable keeps what it has and a new one \
                           takes the default.";

/// The guided design-variable import.
pub(super) fn design_variable_import_dialog(
    ctx: &egui::Context,
    cx: &mut Cx<'_, SimulateFeature>,
    mut draft: DesignVariableImportDraft,
) {
    let Ok(plan) = cx.model.sim_setup.stable_analysis_plan() else {
        cx.state.simulation_workflow = None;
        return;
    };
    let plan_id = plan.id();

    let mut changed = false;
    draft.validation_error = import_refusal(&draft);
    let enabled = draft.validation_error.is_none();
    let importable = draft
        .rows
        .iter()
        .filter(|row| row.can_be_imported())
        .count();
    let total = draft.rows.len();
    let accepted = draft.accepted_count();

    let choice = Dialog::new("Import variables", import_label(accepted))
        .description(
            "Choose the column of the sheet that fills each field, and the rows to import. A row \
         whose name a variable has already updates that variable. The import is one step of Undo.",
        )
        .size(DialogSize::SimulationWorkflow)
        .flush_body()
        .ghost("Cancel")
        .primary_enabled(enabled)
        .primary_on_enter(false)
        .show(ctx, |ui| {
            // The refusal first. It is the one thing that decides whether the
            // primary control does anything, and under a tall left column it sat
            // below the fold of the body it governs.
            workflow_validation_message(ui, draft.validation_error.as_deref());
            workflow_split_over(
                ui,
                &mut draft,
                |ui, draft| {
                    workflow_setting_row(ui, "Source", "The sheet this import is reading.", |ui| {
                        ui.label(
                            egui::RichText::new(&draft.source_name)
                                .font(theme::mono(tokens::FS_0, FontWeight::Regular)),
                        );
                    });
                    workflow_section_heading(ui, "Column mapping");
                    if draft.headers.is_empty() {
                        import_note(ui, "This sheet has no header row.");
                    } else {
                        changed |= mapping_rows(ui, draft);
                        import_note(
                            ui,
                            &match unread_columns(draft) {
                                Some(unread) => format!(
                                    "{COLUMN_RULE} These columns of the sheet are not imported: \
                                 {unread}."
                                ),
                                None => COLUMN_RULE.to_owned(),
                            },
                        );
                    }
                },
                |ui, draft| {
                    workflow_section_heading(
                        ui,
                        &format!("Rows \u{00b7} {importable} of {total} can be imported"),
                    );
                    if draft.rows.is_empty() {
                        import_note(ui, "No row can be read yet, for the reason given above.");
                    } else {
                        row_table(ui, draft);
                    }
                    import_note(
                        ui,
                        &format!(
                            "{accepted} of {total} row{} switched on.",
                            if total == 1 { "" } else { "s" }
                        ),
                    );
                },
            );
        });

    if changed {
        resolve_rows(cx.model, plan_id, &mut draft);
    }
    finish_workflow_choice(cx, choice, draft, commit_selected_rows);
}

/// One line per declared column, naming which of the sheet's own columns
/// feeds it.
///
/// One line rather than the three a setting row takes. The note this drops was
/// the same pair of sentences nine times over -- "Required. Every row must
/// supply this." against "Optional. Unbound rows take the default." --
/// which is one rule about the block, and belongs under it once.
/// Nine two-line rows are also what pushed the row-validation table, which is
/// the point of the import, below the fold of the body.
fn mapping_rows(ui: &mut Ui, draft: &mut DesignVariableImportDraft) -> bool {
    const UNBOUND: &str = "\u{2014} not in this sheet";
    let mut options = vec![UNBOUND.to_owned()];
    options.extend(draft.headers.iter().cloned());
    let mut changed = false;

    for (column, name) in COLUMNS.iter().enumerate() {
        let bound = draft.binding.get(column).copied().flatten();
        let current = bound
            .and_then(|field| draft.headers.get(field))
            .map_or(UNBOUND, String::as_str)
            .to_owned();
        let required = REQUIRED.contains(&column);
        let label = if required {
            format!("{name} \u{00b7} required")
        } else {
            (*name).to_owned()
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let row_width = ui.available_width().max(1.0);
            let trailing = crate::workbench::design_system::panel_inset(ui);
            super::paint_control_row_label(ui, &label, row_width);
            let select_width = (ui.available_width() - trailing).max(1.0);
            if let Some(picked) = select(
                ui,
                &format!("variable-import-column-{column}"),
                name,
                &current,
                &options,
                select_width,
            ) {
                let field = picked.checked_sub(1);
                if draft.binding.get(column).copied().flatten() != field {
                    // A field may feed only one declared column: two columns
                    // reading one cell is never what was meant, and the second
                    // choice is the one just made.
                    if let Some(field) = field {
                        for held in &mut draft.binding {
                            if *held == Some(field) {
                                *held = None;
                            }
                        }
                    }
                    if let Some(slot) = draft.binding.get_mut(column) {
                        *slot = field;
                    }
                    changed = true;
                }
            }
        });
    }
    changed
}

/// The sheet's own columns that no declared field is reading.
fn unread_columns(draft: &DesignVariableImportDraft) -> Option<String> {
    let unread = draft
        .headers
        .iter()
        .enumerate()
        .filter(|(field, _)| !draft.binding.contains(&Some(*field)))
        .map(|(_, header)| format!("'{header}'"))
        .collect::<Vec<_>>();
    (!unread.is_empty()).then(|| unread.join(", "))
}

/// The height the row table takes, and why it is not a constant.
///
/// The dialog gives its body a fixed height and the split hands each pane the
/// room under the header; this table used a hard 220 points of it and left the
/// rest of the surface blank. A five-row sheet showed two rows over three
/// hundred points of empty dialog — and the rows it hid were the refused ones,
/// which are the reason the import is being refused.
///
/// The body's own scroll viewport is the honest bound. Inside it `clip_rect` is
/// that viewport, so this is the room the split actually left, less what the
/// note under the table needs. Floored, because a stacked layout can put this
/// pane where almost nothing is left and a table of no height states nothing.
fn row_table_height(ui: &Ui) -> f32 {
    /// What the sentence under the table takes at its two-line worst.
    const NOTE_RESERVE: f32 = 56.0;
    /// Enough for two rows and the edge of a third, so a table that is
    /// scrollable looks scrollable.
    const MINIMUM: f32 = 140.0;
    (ui.clip_rect().bottom() - ui.cursor().top() - NOTE_RESERVE).max(MINIMUM)
}

/// A switch for every row, over one line per sheet row: what importing it
/// adds or changes, or why it cannot be imported.
fn row_table(ui: &mut Ui, draft: &mut DesignVariableImportDraft) {
    let mut switched = None;
    let tokens = Tokens::get(ui.ctx());
    let small = |words: &str| {
        egui::RichText::new(words)
            .font(theme::sans(tokens::FS_MICRO, FontWeight::Regular))
            .color(tokens.color.text_dim)
    };
    ui.horizontal(|ui| {
        let mut importable = draft
            .rows
            .iter()
            .filter(|row| row.can_be_imported())
            .peekable();
        let any = importable.peek().is_some();
        let mut every = any && importable.all(|row| row.accepted);
        if ui
            .add_enabled_ui(any, |ui| {
                super::page_kit::switch_cell(ui, "Import every row", &mut every)
            })
            .inner
            .changed()
        {
            switched = Some((None, every));
        }
        ui.label(small("Every row"));
    });
    // The height is given to the pane rather than to the scroll area alone:
    // the split hands each pane a `Ui` of no height at all, so a scroll area
    // asked only for a maximum collapsed to two rows whatever that maximum
    // said. `auto_shrink` still shrinks it to a short sheet.
    let height = row_table_height(ui);
    // Every row is as tall as its switch, so only the rows in view are laid
    // out: a sheet of ten thousand rows costs a frame what a screenful does.
    let row_height = tokens.metrics.ctl_h;
    let total = draft.rows.len();
    ui.allocate_ui(egui::vec2(ui.available_width(), height), |ui| {
        egui::ScrollArea::vertical()
            .auto_shrink([false, true])
            .show_rows(ui, row_height, total, |ui, shown| {
                for row in &draft.rows[shown] {
                    ui.horizontal(|ui| {
                        let mut accepted = row.accepted;
                        // Named for the sheet line it imports: a column of
                        // switches that publish nothing cannot be told apart.
                        let name = format!("Import line {} \u{b7} {}", row.line, row.name);
                        if ui
                            .add_enabled_ui(row.can_be_imported(), |ui| {
                                super::page_kit::switch_cell(ui, &name, &mut accepted)
                            })
                            .inner
                            .changed()
                        {
                            switched = Some((Some(row.line), accepted));
                        }
                        ui.label(
                            egui::RichText::new(format!("{:>4}", row.line))
                                .font(theme::mono(tokens::FS_MICRO, FontWeight::Regular))
                                .color(tokens.color.text_dim),
                        );
                        ui.label(
                            egui::RichText::new(&row.name)
                                .font(theme::mono(tokens::FS_0, FontWeight::Medium)),
                        );
                        // Which variable an update changes: a shared one
                        // reaches the other tests too.
                        if row.shared {
                            ui.label(small("All tests"));
                        } else if matches!(row.effect, VariableImportEffect::Updates(_)) {
                            ui.label(small("This test"));
                        }
                        // The last cell takes the room the row has left and no
                        // more. A refusal detail is a sentence, and an egui row
                        // extends its items rather than wrapping them: laid out
                        // at its natural width one sentence would carry the row
                        // past the pane, and the pane's own width out with it,
                        // so the note beneath the table would wrap at a width
                        // the pane never had and the surface's border would be
                        // drawn outside the header and footer it belongs to.
                        match &row.refusal {
                            Some(refusal) => {
                                crate::ui::widgets::paint_problem_mark(
                                    ui.painter(),
                                    egui::Rect::from_center_size(
                                        ui.cursor().left_center() + egui::vec2(5.5, 0.0),
                                        egui::Vec2::splat(11.0),
                                    ),
                                    crate::ui::widgets::Problem::Failure,
                                );
                                ui.add_space(17.0);
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(refusal.detail())
                                            .font(theme::sans(
                                                tokens::FS_MICRO,
                                                FontWeight::Regular,
                                            ))
                                            .color(tokens.color.text_dim),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(refusal.detail());
                            }
                            None => {
                                let value = row.draft.expression.as_str();
                                let (text, hover) = match &row.effect {
                                    VariableImportEffect::Adds => (
                                        egui::RichText::new(value)
                                            .font(theme::mono(
                                                tokens::FS_MICRO,
                                                FontWeight::Regular,
                                            ))
                                            .color(tokens.color.text_dim),
                                        value.to_owned(),
                                    ),
                                    VariableImportEffect::Updates(changed) => {
                                        let words = format!("updates {changed}");
                                        (small(&words), words)
                                    }
                                    VariableImportEffect::Keeps => {
                                        let words = format!("{value}, as it is now");
                                        (small(&words), words)
                                    }
                                };
                                ui.add(egui::Label::new(text).truncate())
                                    .on_hover_text(hover);
                            }
                        }
                    });
                }
            });
    });
    if let Some((line, on)) = switched {
        draft.switch(line, on);
        mark_rows(draft);
    }
}

fn import_note(ui: &mut Ui, text: &str) {
    let tokens = Tokens::get(ui.ctx());
    ui.label(
        egui::RichText::new(text)
            .font(theme::sans(tokens::FS_MICRO, FontWeight::Regular))
            .color(tokens.color.text_dim),
    );
}

/// Put each of `rows` among `held`: in the place, and with the identity, of
/// the variable that has its name, or at the end where none has.
fn put_by_name(held: &mut Vec<DesignVariable>, rows: Vec<DesignVariable>) -> Result<(), String> {
    let mut places = held
        .iter()
        .enumerate()
        .map(|(place, variable)| (variable.name.to_ascii_lowercase(), place))
        .collect::<std::collections::HashMap<_, _>>();
    for mut variable in rows {
        let key = variable.name.to_ascii_lowercase();
        if let Some(&place) = places.get(&key) {
            let before = &mut held[place];
            variable.id = before.id;
            variable.revision = before.revision.next().map_err(|error| error.to_string())?;
            *before = variable;
        } else {
            places.insert(key, held.len());
            held.push(variable);
        }
    }
    Ok(())
}

/// Import the rows that are on as one step of Undo.
fn commit_selected_rows(
    cx: &mut Cx<'_, SimulateFeature>,
    draft: &DesignVariableImportDraft,
) -> Result<String, String> {
    if let Some(refusal) = import_refusal(draft) {
        return Err(refusal);
    }
    let plan_id = cx
        .model
        .sim_setup
        .stable_analysis_plan()
        .map_err(|error| error.to_string())?
        .id();

    let mut variables = Vec::new();
    let mut shared = Vec::new();
    let mut updated = 0_usize;
    for row in draft.accepted_rows() {
        let variable =
            design_variable_from_draft_categorized(&row.draft).map_err(|(defect, detail)| {
                refusal_for_defect(defect, row.line, &row.name, detail).message()
            })?;
        updated += usize::from(matches!(row.effect, VariableImportEffect::Updates(_)));
        if row.shared {
            shared.push(variable);
        } else {
            variables.push(variable);
        }
    }
    let count = variables.len() + shared.len();
    let counted = format!("{count} variable{}", if count == 1 { "" } else { "s" });
    let source_name = &draft.source_name;
    let detail = if updated == 0 {
        format!("Imported {counted} from {source_name}.")
    } else if updated == count {
        format!("Updated {counted} from {source_name}.")
    } else {
        format!(
            "Imported {counted} from {source_name}: {} new and {updated} updated.",
            count - updated
        )
    };
    if !shared.is_empty() {
        // The shared rows reach every test: the import is one step of the
        // tests list, the test's own rows with them.
        let description = format!("importing {counted} from {source_name}");
        cx.model
            .edit_variables(plan_id, &description, move |held, own| {
                put_by_name(held, shared)?;
                put_by_name(own, variables)
            })?;
        crate::workbench::simulate::invalidate_preflight(cx);
        cx.model.record_plan_receipt(detail.clone());
        return Ok(detail);
    }
    commit_plan_change(
        cx,
        plan_id,
        SimulationPage::Variables,
        &detail,
        move |workspace, plan_id| {
            let payload = workspace.content.ensure_active_plan_data(plan_id);
            put_by_name(&mut payload.design_variables, variables)
        },
    );

    let status = &cx.model.analysis_lifecycle_status;
    if status.is_refusal() {
        return Err(status.message().to_owned());
    }
    Ok(detail)
}

/// Header names are matched on their letters and digits alone, so `Tunable`,
/// `TUNABLE` and `tunable?` all bind the same column.
fn same_column(column: &str, header: &str) -> bool {
    fn key(text: &str) -> String {
        text.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|character| character.to_ascii_lowercase())
            .collect()
    }
    key(column) == key(header)
}

/// A sheet row as a variable's draft, and whether its scope is every test.
///
/// Where one of `held` has the name in that scope, the row is that variable
/// with what the sheet states put in: a column the sheet does not have keeps
/// what the variable has, and so does an empty quantity or tunable cell, which
/// states nothing. An empty description or range cell clears it, as an export
/// writes a variable that has none.
fn draft_from_row(
    row: &[String],
    columns: &[Option<usize>; COLUMNS.len()],
    held: &Held<'_>,
) -> Result<(DesignVariableDraft, bool), VariableImportRefusal> {
    let cell = |column: usize| {
        columns[column]
            .and_then(|field| row.get(field))
            .map(String::as_str)
            .unwrap_or_default()
            .trim()
    };
    let name = cell(NAME);
    let expression = cell(EXPRESSION);
    if name.is_empty() {
        // An unnamed row names nothing, so the refusal cannot either.
        return Err(VariableImportRefusal::Identifier {
            line: 0,
            subject: "(unnamed)".to_owned(),
            detail: "name is required".to_owned(),
        });
    }
    if expression.is_empty() {
        return Err(VariableImportRefusal::Dimension {
            line: 0,
            subject: name.to_owned(),
            detail: "value is required".to_owned(),
        });
    }
    // A cell that names an option the column does not offer is a fact about
    // the sheet, not about the variable: nothing has been asserted about the
    // name, the dimension or the bounds yet.
    let unknown_option = |detail: String| schema(0, format!("{name}: {detail}"));
    let shared =
        enumerated("scope", cell(SCOPE), &SCOPE_CHOICES, Some(0)).map_err(unknown_option)? == 1;
    let before = held.get(&(shared, name.to_ascii_lowercase())).copied();
    let range = before.and_then(|before| before.allowed_range.as_ref());
    let bound = |column: usize, kept: Option<&String>| match (columns[column], kept) {
        (None, Some(kept)) => kept.clone(),
        _ => deck_number_spelling(cell(column)),
    };
    let quantity = before.and_then(|before| {
        DesignVariableQuantity::ALL
            .iter()
            .position(|quantity| *quantity == before.quantity)
    });
    let draft = DesignVariableDraft {
        name: before
            .map_or(name, |before| before.name.as_str())
            .to_owned(),
        expression: deck_number_spelling(expression),
        quantity: enumerated(
            "quantity",
            cell(QUANTITY),
            &quantity_choices(),
            Some(quantity.unwrap_or_else(unlabelled)),
        )
        .map_err(unknown_option)?,
        description: match (columns[DESCRIPTION], before) {
            (None, Some(before)) => before.description.clone(),
            _ => cell(DESCRIPTION).to_owned(),
        },
        allowed_range: allowed_range(
            &bound(MINIMUM, range.map(|range| &range.minimum)),
            &bound(MAXIMUM, range.map(|range| &range.maximum)),
        )
        .map_err(|detail| VariableImportRefusal::Bounds {
            line: 0,
            subject: name.to_owned(),
            detail,
        })?,
        tunable: enumerated(
            "tunable",
            cell(TUNABLE),
            &TUNABLE_CHOICES,
            Some(usize::from(before.is_some_and(|before| before.tunable))),
        )
        .map_err(unknown_option)?
            == 1,
    };
    Ok((draft, shared))
}

/// Compose the draft's `minimum … maximum` bound from the two columns.
///
/// One bound without the other is refused rather than half-applied: the record
/// editor enforces the same rule, because a variable with only a floor is not
/// something preflight can check.
fn allowed_range(minimum: &str, maximum: &str) -> Result<String, String> {
    match (minimum.is_empty(), maximum.is_empty()) {
        (true, true) => Ok(String::new()),
        (false, false) => {
            for (column, bound) in [("minimum", minimum), ("maximum", maximum)] {
                if bound.contains('…') || bound.contains("..") {
                    return Err(format!(
                        "{column} '{bound}' contains a range separator; give each bound its own column"
                    ));
                }
            }
            Ok(format!("{minimum} … {maximum}"))
        }
        _ => Err("a bounded variable needs both a minimum and a maximum".to_owned()),
    }
}

/// Resolve one enumerated cell to the index its draft field holds.
///
/// A cell may carry the label the studio shows or a short token, matched
/// ignoring case. An empty cell takes the default; a column with no default is
/// required.
fn enumerated(
    column: &str,
    cell: &str,
    choices: &[(&str, usize)],
    default: Option<usize>,
) -> Result<usize, String> {
    if cell.is_empty() {
        return default.ok_or_else(|| format!("{column} is required"));
    }
    choices
        .iter()
        .find(|(spelling, _)| spelling.eq_ignore_ascii_case(cell))
        .map(|(_, index)| *index)
        .ok_or_else(|| {
            format!(
                "{column} '{cell}' is not one of: {}",
                choices
                    .iter()
                    .map(|(spelling, _)| *spelling)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}

/// Every label paired with its draft index, then the short spellings a spec
/// sheet is likely to carry instead of a phrase with punctuation in it.
///
/// Deriving the indices from the label array is what keeps the accepted
/// spellings from drifting out of step with the options the studio offers.
fn spellings(
    labels: &[&'static str],
    aliases: &[(&'static str, usize)],
) -> Vec<(&'static str, usize)> {
    labels
        .iter()
        .enumerate()
        .map(|(index, label)| (*label, index))
        .chain(aliases.iter().copied())
        .collect()
}

/// Quantity labels are single words already, so they need no short form.
fn quantity_choices() -> Vec<(&'static str, usize)> {
    spellings(
        &DesignVariableQuantity::ALL.map(DesignVariableQuantity::label),
        &[],
    )
}

/// The quantity a row with none takes: a plain number.
fn unlabelled() -> usize {
    DesignVariableQuantity::ALL
        .iter()
        .position(|quantity| *quantity == DesignVariableQuantity::Dimensionless)
        .unwrap_or_default()
}

/// The scope column's words for a variable every test reads, and for one
/// the test alone reads.
const ALL_TESTS: &str = "all tests";
const THIS_TEST: &str = "this test";

/// A scope cell names every test or this test alone, in the export's words
/// or the short ones a sheet is likely to carry.
const SCOPE_CHOICES: [(&str, usize); 8] = [
    (THIS_TEST, 0),
    (ALL_TESTS, 1),
    ("test", 0),
    ("testbench", 0),
    ("own", 0),
    ("shared", 1),
    ("every test", 1),
    ("project", 1),
];

/// A tunable cell is a yes or a no, in the spellings a sheet is likely to use.
const TUNABLE_CHOICES: [(&str, usize); 8] = [
    ("no", 0),
    ("yes", 1),
    ("false", 0),
    ("true", 1),
    ("0", 0),
    ("1", 1),
    ("fixed", 0),
    ("tunable", 1),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::super::fixtures::{open, plan};
    use super::*;
    use crate::workbench::framework::feature::harness::FeatureHarness;
    use crate::workbench::simulate::test_host::SimulateTestHost;

    const SHEET: &str = "name,quantity,expression,minimum,maximum,tunable,description\n\
         RLOAD,Resistance,10 kohm,1 kohm,1 Mohm,yes,Output load\n\
         CFILT,Capacitance,4.7 nF,1 nF,10 nF,no,Filter cap\n\
         VBIAS,Voltage,1.8 V,,,,\n";

    fn registry(
        harness: &FeatureHarness<SimulateFeature>,
        plan_id: SimulationPlanId,
    ) -> Vec<String> {
        harness
            .model
            .workspace
            .content
            .plan_data(plan_id)
            .map(|payload| {
                payload
                    .design_variables
                    .iter()
                    .map(|variable| variable.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn revision(harness: &FeatureHarness<SimulateFeature>) -> u64 {
        harness
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("the test instance owns a stable plan")
            .revision()
            .get()
    }

    /// What kind of thing a refusal is about.
    fn kind(refusal: &VariableImportRefusal) -> &'static str {
        match refusal {
            VariableImportRefusal::Schema { .. } => "schema",
            VariableImportRefusal::Identifier { .. } => "identifier",
            VariableImportRefusal::Dimension { .. } => "dimension",
            VariableImportRefusal::Bounds { .. } => "bounds",
            VariableImportRefusal::Collision { .. } => "collision",
        }
    }

    /// The kind of each row's refusal, in file order.
    fn row_ids(draft: &DesignVariableImportDraft) -> Vec<Option<&'static str>> {
        draft
            .rows
            .iter()
            .map(|row| row.refusal.as_ref().map(kind))
            .collect()
    }

    fn stored(
        harness: &FeatureHarness<SimulateFeature>,
        plan_id: SimulationPlanId,
    ) -> Vec<DesignVariable> {
        harness
            .model
            .workspace
            .content
            .plan_data(plan_id)
            .map(|payload| payload.design_variables.clone())
            .unwrap_or_default()
    }

    #[test]
    fn a_well_formed_sheet_previews_every_row_and_lands_as_one_transaction() {
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let before = revision(&harness);

        let draft = open(&harness.model, &mut harness.state, plan_id, SHEET);

        // Everything the sheet holds is previewed, and every row is offered.
        assert_eq!(row_ids(&draft), [None, None, None]);
        assert_eq!(
            draft
                .rows
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            ["RLOAD", "CFILT", "VBIAS"]
        );
        assert_eq!(draft.accepted_count(), 3);
        assert_eq!(
            draft.rows[0].line, 2,
            "the file's own line, not the row index"
        );

        commit_selected_rows(&mut harness.cx(), &draft).expect("a clean sheet adopts");

        assert_eq!(registry(&harness, plan_id), ["RLOAD", "CFILT", "VBIAS"]);
        // One transaction, so one revision.
        assert_eq!(revision(&harness), before + 1);
        let imported = &harness
            .model
            .workspace
            .content
            .plan_data(plan_id)
            .expect("plan payload")
            .design_variables[0];
        assert_eq!(imported.quantity, DesignVariableQuantity::Resistance);
        assert!(imported.tunable, "the sheet ticks RLOAD tunable");
        assert_eq!(imported.description, "Output load");
        assert_eq!(
            imported
                .allowed_range
                .as_ref()
                .map(|range| (range.minimum.as_str(), range.maximum.as_str())),
            Some(("1 kohm", "1 Mohm"))
        );
        // The unbounded row is a real choice, not a missing value.
        assert!(
            harness
                .model
                .workspace
                .content
                .plan_data(plan_id)
                .expect("plan payload")
                .design_variables[2]
                .allowed_range
                .is_none()
        );
    }

    /// Every kind of refusal this import can report, each produced by a sheet
    /// that earns it rather than by constructing the variant directly, and
    /// each reported on its own row rather than one sentence about whichever
    /// row came first.
    #[test]
    fn every_kind_of_refusal_is_reachable_from_a_sheet() {
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        // A sheet that fails four ways at once reports all four, in place.
        let draft = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,quantity,expression,minimum,maximum\n\
             1BAD NAME,Resistance,50 ohm,,\n\
             RTERM,Resistance,not a resistance,,\n\
             RBIAS,Resistance,50 ohm,1 kohm,1 Mohm\n\
             RLOAD,Resistance,10 kohm,,\n\
             rload,Resistance,22 kohm,,\n",
        );

        assert_eq!(
            row_ids(&draft),
            [
                Some("identifier"),
                Some("dimension"),
                Some("bounds"),
                None,
                Some("collision"),
            ]
        );
        // A refused row is never on.
        assert_eq!(draft.accepted_count(), 1);
        // Each refusal names the line it came from and what it is about.
        assert_eq!(
            draft.rows[1]
                .refusal
                .as_ref()
                .map(VariableImportRefusal::line),
            Some(3)
        );
        assert_eq!(
            draft.rows[1]
                .refusal
                .as_ref()
                .and_then(VariableImportRefusal::subject),
            Some("RTERM")
        );

        // The fifth kind is about the table rather than about any row.
        let schema_refused = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,quantity\nRTERM,Resistance\n",
        );
        assert_eq!(
            schema_refused.sheet_refusal.as_ref().map(kind),
            Some("schema")
        );
    }

    /// A refused row is off, switching it on leaves it so, and the import
    /// takes the rest.
    #[test]
    fn a_refused_row_cannot_be_switched_on() {
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let mut draft = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,quantity,expression\n\
             RGOOD,Resistance,50 ohm\n\
             RBAD,Resistance,not a resistance\n",
        );
        draft.switch(None, true);
        mark_rows(&mut draft);
        assert_eq!(row_ids(&draft), [None, Some("dimension")]);
        assert_eq!(draft.accepted_count(), 1);
        commit_selected_rows(&mut harness.cx(), &draft).expect("the row that reads lands");
        assert_eq!(registry(&harness, plan_id), ["RGOOD"]);

        draft.switch(None, false);
        mark_rows(&mut draft);
        assert!(commit_selected_rows(&mut harness.cx(), &draft).is_err());
    }

    /// Two rows may share a name as long as only one of them is on: the later
    /// one comes on when the earlier is switched off.
    #[test]
    fn switching_off_one_of_two_rows_sharing_a_name_brings_the_other_on() {
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let mut draft = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,quantity,expression\n\
             RLOAD,Resistance,10 kohm\n\
             RLOAD,Resistance,22 kohm\n",
        );
        assert_eq!(row_ids(&draft), [None, Some("collision")]);

        draft.switch(Some(2), false);
        mark_rows(&mut draft);

        assert_eq!(row_ids(&draft), [None, None]);
        assert_eq!(
            draft
                .accepted_rows()
                .map(|row| row.line)
                .collect::<Vec<_>>(),
            [3]
        );
        commit_selected_rows(&mut harness.cx(), &draft).expect("one of the two lands");
        assert_eq!(stored(&harness, plan_id)[0].expression, "22 kohm");
    }

    /// A row whose name exists in its scope updates that variable, with the
    /// columns the sheet has: the value it had and the one it gets are shown,
    /// whichever rows are on, and updates and additions land as one step that
    /// keeps the variables' identities.
    #[test]
    fn a_row_whose_name_exists_updates_that_variable() {
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let first = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,quantity,value,minimum,maximum,tunable,description,scope\n\
             VDD,Voltage,1.8,,,,,all tests\n\
             RLOAD,Resistance,10k,1k,1Meg,yes,Output load,this test\n\
             W1,,4u,,,,,this test\n",
        );
        commit_selected_rows(&mut harness.cx(), &first).expect("the first sheet lands");
        let before = (
            harness.model.sim_setup.shared_variables.clone(),
            stored(&harness, plan_id),
        );

        let mut draft = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,value,scope\n\
             vdd,1.2,all tests\n\
             RLOAD,22k,this test\n\
             W1,4u,this test\n\
             W2,8u,this test\n\
             RLOAD,5,all tests\n",
        );
        let effects = [
            VariableImportEffect::Updates("1.8 to 1.2".to_owned()),
            VariableImportEffect::Updates("10k to 22k".to_owned()),
            VariableImportEffect::Keeps,
            VariableImportEffect::Adds,
            VariableImportEffect::Adds,
        ];
        for line in [6, 5] {
            assert_eq!(
                draft
                    .rows
                    .iter()
                    .map(|row| row.effect.clone())
                    .collect::<Vec<_>>(),
                effects
            );
            draft.switch(Some(line), line == 5);
            mark_rows(&mut draft);
        }
        assert_eq!(
            draft
                .accepted_rows()
                .map(|row| row.line)
                .collect::<Vec<_>>(),
            [2, 3, 5],
            "a row that changes nothing is off, and so is the one switched off"
        );
        let said = commit_selected_rows(&mut harness.cx(), &draft).expect("the rows land");
        assert_eq!(
            said,
            "Imported 3 variables from spec.csv: 1 new and 2 updated."
        );

        let shared = &harness.model.sim_setup.shared_variables;
        assert_eq!(
            (shared[0].id, shared[0].expression.as_str()),
            (before.0[0].id, "1.2")
        );
        assert_eq!(shared[0].name, "VDD", "the variable keeps its name");
        let own = stored(&harness, plan_id);
        assert_eq!(own.len(), 3);
        let expected = DesignVariable {
            expression: "22k".to_owned(),
            revision: own[0].revision,
            ..before.1[0].clone()
        };
        assert_eq!(own[0], expected, "the rest of it stays");
        assert_ne!(own[0].revision, before.1[0].revision);

        harness
            .model
            .undo_simulation_setup()
            .expect("a step to take back")
            .expect("the import is taken back");
        assert_eq!(harness.model.sim_setup.shared_variables, before.0);
        assert_eq!(stored(&harness, plan_id), before.1);
    }

    /// A column the import does not recognize does not refuse the sheet,
    /// because the dialog shows that nothing is reading it. What it must never
    /// do is drop it silently: a sheet spelling its bound column `min` would
    /// otherwise import unbounded variables with nothing saying so.
    #[test]
    fn a_column_nothing_reads_is_named_rather_than_dropped() {
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let draft = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,quantity,expression,min\nRLOAD,Resistance,10 kohm,1 kohm\n",
        );

        assert_eq!(unread_columns(&draft).as_deref(), Some("'min'"));
        // The row still resolves; it simply has no bound.
        assert_eq!(row_ids(&draft), [None]);
        assert!(draft.rows[0].draft.allowed_range.is_empty());
    }

    /// Binding a column the sheet spelled differently re-resolves the rows,
    /// which is the whole point of the mapping being editable.
    #[test]
    fn rebinding_a_column_re_resolves_every_row() {
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let mut draft = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,quantity,expression,min,maximum\nRLOAD,Resistance,10 kohm,1 kohm,1 Mohm\n",
        );
        // `min` binds nothing, so a maximum without a minimum is a bound
        // refusal rather than an unbounded variable.
        assert_eq!(row_ids(&draft), [Some("bounds")]);

        draft.binding[MINIMUM] = Some(3);
        resolve_rows(&harness.model, plan_id, &mut draft);

        assert_eq!(row_ids(&draft), [None]);
        assert_eq!(draft.rows[0].draft.allowed_range, "1 kohm \u{2026} 1 Mohm");
        assert_eq!(
            draft.accepted_count(),
            1,
            "a row that was off only because it did not read comes on"
        );
    }

    /// A voltage written as a plain number, and a row with no quantity at
    /// all, both adopt: the unit and the quantity are labels.
    #[test]
    fn a_plain_number_and_a_missing_quantity_adopt() {
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let draft = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,quantity,expression\nVDD,Voltage,1.8\nW1,,4u\n",
        );
        assert_eq!(row_ids(&draft), [None, None]);
        commit_selected_rows(&mut harness.cx(), &draft).expect("both rows adopt");
        let payload = harness
            .model
            .workspace
            .content
            .plan_data(plan_id)
            .expect("plan payload");
        let quantities = payload
            .design_variables
            .iter()
            .map(|variable| (variable.expression.as_str(), variable.quantity))
            .collect::<Vec<_>>();
        assert_eq!(
            quantities,
            [
                ("1.8", DesignVariableQuantity::Voltage),
                ("4u", DesignVariableQuantity::Dimensionless),
            ]
        );
    }

    /// A required field with nothing bound to it is a refusal about the sheet,
    /// and it is recoverable: binding a column clears it without re-picking the
    /// file.
    #[test]
    fn a_required_field_with_no_column_refuses_the_sheet_until_it_is_bound() {
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let mut draft = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,quantity,amount\nRLOAD,Resistance,10 kohm\n",
        );
        let refusal = draft.sheet_refusal.as_ref().expect("the value is unbound");
        assert_eq!(kind(refusal), "schema");
        assert!(refusal.detail().contains("value"), "{}", refusal.message());
        assert!(
            draft.rows.is_empty(),
            "nothing resolves while a required field is unbound"
        );

        draft.binding[EXPRESSION] = Some(2);
        resolve_rows(&harness.model, plan_id, &mut draft);

        assert!(draft.sheet_refusal.is_none());
        assert_eq!(row_ids(&draft), [None]);
    }

    #[test]
    fn column_order_is_not_load_bearing() {
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let ordered = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,quantity,expression,minimum,maximum,description\n\
             RLOAD,Resistance,10 kohm,1 kohm,1 Mohm,Output load\n",
        );
        let shuffled = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "Description,MAXIMUM,expression,Quantity,minimum,Name\n\
             Output load,1 Mohm,10 kohm,Resistance,1 kohm,RLOAD\n",
        );

        let fields = |draft: &DesignVariableImportDraft| {
            draft
                .rows
                .iter()
                .map(|row| {
                    (
                        row.draft.name.clone(),
                        row.draft.expression.clone(),
                        row.draft.quantity,
                        row.draft.allowed_range.clone(),
                        row.draft.description.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(fields(&ordered), fields(&shuffled));
    }

    #[test]
    fn a_sheet_with_only_a_header_row_imports_nothing() {
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let draft = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,quantity,expression\n",
        );
        let refusal = draft
            .sheet_refusal
            .as_ref()
            .expect("a sheet with no rows is refused");
        assert_eq!(kind(refusal), "schema");
        assert!(
            refusal.detail().contains("holds no variables"),
            "{}",
            refusal.message()
        );
    }

    /// A column the sheet names twice is ambiguous, and nothing can choose
    /// between the two. Unlike an unrecognized column there is no honest
    /// default, so this stays a refusal.
    #[test]
    fn a_column_named_twice_is_refused() {
        let refusal = auto_binding(&[
            "name".to_owned(),
            "quantity".to_owned(),
            "expression".to_owned(),
            "Name".to_owned(),
        ])
        .expect_err("an ambiguous binding is refused");
        assert_eq!(kind(&refusal), "schema");
        assert!(
            refusal.detail().contains("named twice"),
            "{}",
            refusal.message()
        );
    }

    /// Export writes every variable, and the sheet it writes imports as the
    /// same variables: names, values, labels, ranges, ticks and descriptions,
    /// commas and quotes included.
    #[test]
    fn an_exported_sheet_imports_as_the_same_variables() {
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let sheet = "name,quantity,value,minimum,maximum,tunable,description\n\
             RLOAD,Resistance,10 kohm,1 kohm,1 Mohm,yes,\"Load, \"\"output\"\" side\"\n\
             W1,,4u,,,,\n\
             W2,,2*W1,,,no,twice W1\n\
             TJ,Temperature,85,0,125,yes,junction\n";
        let draft = open(&harness.model, &mut harness.state, plan_id, sheet);
        commit_selected_rows(&mut harness.cx(), &draft).expect("the sheet adopts");
        let exported = stored(&harness, plan_id);
        assert_eq!(exported.len(), 4);
        let text = sheet_text(&[], &exported);
        assert_eq!(text.lines().count(), 5, "a header and every variable");

        let mut again = SimulateTestHost::harness();
        let again_plan = plan(&again.model);
        let draft = open(&again.model, &mut again.state, again_plan, &text);
        assert_eq!(draft.accepted_count(), 4, "every exported row adopts");
        commit_selected_rows(&mut again.cx(), &draft).expect("the export adopts");

        let fields = |variables: &[DesignVariable]| {
            variables
                .iter()
                .map(|variable| {
                    (
                        variable.name.clone(),
                        variable.expression.clone(),
                        variable.quantity,
                        variable.allowed_range.clone(),
                        variable.tunable,
                        variable.description.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(fields(&stored(&again, again_plan)), fields(&exported));
    }

    /// The scope column sends each row to the variables every test reads or
    /// to the test's own, as one step; a test's own row may take a shared
    /// name. An export writes the scope, and reads back the same.
    #[test]
    fn the_scope_column_sends_each_row_to_every_test_or_to_this_one() {
        let pairs = |variables: &[DesignVariable]| {
            variables
                .iter()
                .map(|variable| (variable.name.clone(), variable.expression.clone()))
                .collect::<Vec<_>>()
        };
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let sheet = "name,value,scope\nVDD,1.8,all tests\nW1,4u,this test\nVDD,1.2,\n";
        let draft = open(&harness.model, &mut harness.state, plan_id, sheet);
        assert_eq!(
            draft.accepted_count(),
            3,
            "the test's VDD stands beside the shared"
        );
        commit_selected_rows(&mut harness.cx(), &draft).expect("the sheet adopts");
        let shared = harness.model.sim_setup.shared_variables.clone();
        let own = stored(&harness, plan_id);
        assert_eq!(pairs(&shared), [("VDD".to_owned(), "1.8".to_owned())]);
        assert_eq!(
            pairs(&own),
            [
                ("W1".to_owned(), "4u".to_owned()),
                ("VDD".to_owned(), "1.2".to_owned())
            ]
        );

        let text = sheet_text(&shared, &own);
        assert!(
            text.contains("VDD,Dimensionless,1.8,,,no,,all tests"),
            "{text}"
        );
        let mut again = SimulateTestHost::harness();
        let again_plan = plan(&again.model);
        let draft = open(&again.model, &mut again.state, again_plan, &text);
        commit_selected_rows(&mut again.cx(), &draft).expect("the export adopts");
        assert_eq!(
            pairs(&again.model.sim_setup.shared_variables),
            pairs(&shared)
        );
        assert_eq!(pairs(&stored(&again, again_plan)), pairs(&own));

        again
            .model
            .undo_simulation_setup()
            .expect("a step to undo")
            .expect("the import is undone");
        assert!(again.model.sim_setup.shared_variables.is_empty());
        assert!(stored(&again, again_plan).is_empty(), "one step took both");
    }

    /// A sheet is read whatever its length: ten thousand rows preview and
    /// land as one step.
    #[test]
    fn ten_thousand_rows_import() {
        use std::fmt::Write as _;

        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let before = revision(&harness);
        let mut sheet = String::from("name,value\n");
        for index in 0..10_000 {
            let _ = writeln!(sheet, "V{index},{index}m");
        }

        let draft = open(&harness.model, &mut harness.state, plan_id, &sheet);
        assert!(draft.sheet_refusal.is_none(), "{:?}", draft.sheet_refusal);
        assert_eq!(draft.rows.len(), 10_000);
        assert_eq!(draft.accepted_count(), 10_000);
        commit_selected_rows(&mut harness.cx(), &draft).expect("every row adopts");

        assert_eq!(registry(&harness, plan_id).len(), 10_000);
        assert_eq!(revision(&harness), before + 1);
    }

    /// A line whose fields do not match the header is named by its number,
    /// in words, with no code in front of it.
    #[test]
    fn a_malformed_line_is_named_by_its_number_in_plain_words() {
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let draft = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,value\nA,1\nB,2,3\nC,4\n",
        );
        let refusal = draft
            .sheet_refusal
            .as_ref()
            .expect("a line with a field too many refuses the sheet");
        assert_eq!(
            refusal.message(),
            "Line 3: the fields do not match the header's columns."
        );
        assert!(draft.rows.is_empty(), "nothing is offered from it");

        // A row's own refusal reads the same way, naming the variable.
        let draft = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,value\nA,1\n9B,2\n",
        );
        let row = draft.rows[1].refusal.as_ref().expect("9B is no name");
        assert!(
            row.message().starts_with("Line 3, 9B: "),
            "{}",
            row.message()
        );
    }
}
