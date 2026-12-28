//! Importing design variables from a CSV sheet, and exporting them to one.
//!
//! A sheet is read once and then shown: which of its columns feeds which
//! field, what each row would become, and which rows cannot be added and why,
//! each named by its line. Every row clears the checks a typed variable clears
//! (`DesignVariable::new_defect`), so a file is no laxer way in. A sheet is
//! read whatever its length, to what the machine's memory holds.
//!
//! The ticked rows land together or none does, and a ticked row that cannot
//! land stops the import rather than being dropped from it: what lands is what
//! was on screen. Export writes every variable in the columns the import
//! reads, so a sheet exported and imported again gives back the same
//! variables.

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
    SimulationWorkflowDialog, VariableImportRefusal,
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
const SPEC_SHEET: FileKind = FileKind {
    label: "Design variable spec sheet",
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

/// The columns a spec sheet may name.
///
/// A header row binds each column to a field, so the order they appear in the
/// file is not load-bearing. Only the name and the value are required: the
/// rest fall back to their defaults, which is what makes a two-column sheet a
/// complete import rather than a partial one. A row with no quantity is a
/// plain number, because the quantity is a label. A row with no scope is the
/// test's own, as every row of a sheet written before the scope column was.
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
/// which opens the guided dialog on it rather than adopting it outright.
pub(super) fn import_from_file(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    if let Err(error) = file_exchange::open_file(ctx, exchange_id(), SPEC_SHEET, sheet_bytes()) {
        refuse(
            cx,
            &VariableImportRefusal::Schema {
                line: 0,
                detail: error,
            },
        );
    }
}

/// Open the guided import on a spec sheet the picker has finished reading.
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
        // adopt and the refusal on screen.
        Err(refusal) => DesignVariableImportDraft::refused(file_name, refusal),
    }
}

/// Resolve every row against the mapping the dialog is showing.
///
/// Called when a choice changes, never per frame: five hundred rows is several
/// hundred quantity parses, and a dialog resolving them at frame rate would do
/// so for as long as it stayed open.
///
/// Ticks are preserved across a re-resolve where the row is still adoptable, so
/// correcting one column's binding does not discard a selection made over the
/// rest of the sheet.
fn resolve_rows(model: &Model, plan_id: SimulationPlanId, draft: &mut DesignVariableImportDraft) {
    let previously_declined = draft
        .rows
        .iter()
        .filter(|row| !row.accepted)
        .map(|row| row.line)
        .collect::<std::collections::HashSet<_>>();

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
                "no column is bound to {}; every row needs {}",
                missing.join(", "),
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

    let mut rows = Vec::with_capacity(draft.cells.len());
    for (line, cells) in &draft.cells {
        let resolved = draft_from_row(cells, &binding);
        let (row_draft, shared, refusal) = match resolved {
            Ok((row_draft, shared)) => {
                let refusal = design_variable_from_draft_categorized(&row_draft)
                    .err()
                    .map(|(defect, detail)| {
                        refusal_for_defect(defect, *line, &row_draft.name, detail)
                    });
                (row_draft, shared, refusal)
            }
            Err(refusal) => (
                DesignVariableDraft::default(),
                false,
                Some(refusal.at_line(*line)),
            ),
        };
        let name = refusal
            .as_ref()
            .and_then(VariableImportRefusal::subject)
            .unwrap_or(row_draft.name.as_str())
            .to_owned();
        let adoptable = refusal.is_none();
        rows.push(DesignVariableImportRow {
            line: *line,
            name,
            draft: row_draft,
            shared,
            refusal,
            accepted: adoptable && !previously_declined.contains(line),
        });
    }
    draft.rows = rows;
    mark_collisions(model, plan_id, draft);
}

/// Mark the ticked rows that cannot be added because a name is already taken.
///
/// Collisions are a property of the *selection*, not of the sheet: unticking
/// one of two rows sharing a name resolves the other. So this is recomputed
/// whenever a tick changes, and only ticked rows are considered.
fn mark_collisions(
    model: &Model,
    plan_id: SimulationPlanId,
    draft: &mut DesignVariableImportDraft,
) {
    // Keyed by the scope and the lower-case name, as the plan compares names,
    // so a sheet of ten thousand rows is checked in one pass rather than row
    // against row. A shared name and one of the test's own may match: the
    // test's value then wins in the test.
    let keyed = |shared: bool, variables: &[DesignVariable]| {
        variables
            .iter()
            .map(|variable| {
                (
                    (shared, variable.name.to_ascii_lowercase()),
                    variable.name.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let own = model
        .workspace
        .content
        .plan_data(plan_id)
        .map_or(&[][..], |payload| payload.design_variables.as_slice());
    let owned = keyed(false, own)
        .into_iter()
        .chain(keyed(true, &model.sim_setup.shared_variables))
        .collect::<std::collections::HashMap<_, _>>();

    for row in &mut draft.rows {
        if matches!(row.refusal, Some(VariableImportRefusal::Collision { .. })) {
            row.refusal = None;
        }
    }

    let mut taken = std::collections::HashMap::<(bool, String), String>::new();
    for row in &mut draft.rows {
        if row.refusal.is_some() || !row.accepted {
            continue;
        }
        let name = row.name.clone();
        let key = (row.shared, name.to_ascii_lowercase());
        if let Some(existing) = owned.get(&key) {
            let detail = if row.shared {
                format!("the project already shares a variable named '{existing}'")
            } else {
                format!("this test already owns a design variable named '{existing}'")
            };
            row.refusal = Some(VariableImportRefusal::Collision {
                line: row.line,
                subject: name,
                detail,
            });
            continue;
        }
        if let Some(earlier) = taken.get(&key) {
            row.refusal = Some(VariableImportRefusal::Collision {
                line: row.line,
                subject: name,
                detail: format!("an earlier ticked row already names '{earlier}'"),
            });
            continue;
        }
        taken.insert(key, name);
    }

    // A refused row cannot be adopted, and the table disables its tick, so
    // leaving it ticked would show a selection the control cannot express and
    // the commit will not honour.
    for row in &mut draft.rows {
        if row.refusal.is_some() {
            row.accepted = false;
        }
    }
}

/// Why the import cannot be applied as it currently stands.
///
/// A ticked row that carries a refusal disables the commit rather than being
/// quietly left out. Dropping it would break the one promise this import makes:
/// what lands is exactly what was on screen, or nothing does.
fn import_refusal(draft: &DesignVariableImportDraft) -> Option<String> {
    if let Some(refusal) = &draft.sheet_refusal {
        return Some(refusal.message());
    }
    if let Some(row) = draft
        .rows
        .iter()
        .find(|row| row.accepted && !row.is_adoptable())
    {
        return row.refusal.as_ref().map(VariableImportRefusal::message);
    }
    if draft.accepted_count() == 0 {
        return Some(
            "No rows are selected. Tick at least one row, or cancel the import.".to_owned(),
        );
    }
    None
}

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
    let adoptable = draft.rows.iter().filter(|row| row.is_adoptable()).count();
    let total = draft.rows.len();
    let accepted = draft.accepted_count();

    let choice = Dialog::new("Import spec sheet", "Adopt selected rows")
    .description(
        "Bind the sheet's columns to the fields they supply, review what each row would become, \
         and adopt the rows you keep. The rows you keep are added together: if any of them is \
         refused, none is.",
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
                    import_note(ui, "This sheet has no header row to bind.");
                } else {
                    changed |= mapping_rows(ui, draft);
                    import_note(
                        ui,
                        &match unread_columns(draft) {
                            Some(unread) => format!(
                                "A column marked required must be supplied by every row; an \
                                 optional column the sheet does not have takes its default. \
                                 Nothing is reading {unread} — those columns are in the sheet \
                                 and are not being imported.",
                            ),
                            None => "A column marked required must be supplied by every row; an \
                                     optional column the sheet does not have takes its default."
                                .to_owned(),
                        },
                    );
                }
            },
            |ui, draft| {
                workflow_section_heading(
                    ui,
                    &format!("Rows \u{00b7} {adoptable} of {total} adoptable"),
                );
                if draft.rows.is_empty() {
                    import_note(
                        ui,
                        "Nothing resolves from this sheet yet. The refusal above says why.",
                    );
                } else if row_table(ui, draft) {
                    mark_collisions(cx.model, plan_id, draft);
                }
                import_note(
                    ui,
                    &format!(
                        "{accepted} of {total} row{} selected.",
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

/// One line per sheet row: what it would become, or why it cannot be adopted.
fn row_table(ui: &mut Ui, draft: &mut DesignVariableImportDraft) -> bool {
    let mut ticks_changed = false;
    let tokens = Tokens::get(ui.ctx());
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
                for row in &mut draft.rows[shown] {
                    ui.horizontal(|ui| {
                        let adoptable = row.is_adoptable();
                        let mut accepted = row.accepted;
                        // Named for the sheet line it adopts: a column of
                        // switches that publish nothing cannot be told apart.
                        let name = format!("Adopt line {} \u{b7} {}", row.line, row.name);
                        if ui
                            .add_enabled_ui(adoptable, |ui| {
                                super::page_kit::switch_cell(ui, &name, &mut accepted)
                            })
                            .inner
                            .changed()
                        {
                            row.accepted = accepted;
                            ticks_changed = true;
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
                        if row.shared {
                            ui.label(
                                egui::RichText::new("All tests")
                                    .font(theme::sans(tokens::FS_MICRO, FontWeight::Regular))
                                    .color(tokens.color.text_dim),
                            );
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
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&row.draft.expression)
                                            .font(theme::mono(
                                                tokens::FS_MICRO,
                                                FontWeight::Regular,
                                            ))
                                            .color(tokens.color.text_dim),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&row.draft.expression);
                            }
                        }
                    });
                }
            });
    });
    ticks_changed
}

fn import_note(ui: &mut Ui, text: &str) {
    let tokens = Tokens::get(ui.ctx());
    ui.label(
        egui::RichText::new(text)
            .font(theme::sans(tokens::FS_MICRO, FontWeight::Regular))
            .color(tokens.color.text_dim),
    );
}

/// Adopt the ticked rows as one step of Undo.
fn commit_selected_rows(
    cx: &mut Cx<'_, SimulateFeature>,
    draft: &DesignVariableImportDraft,
) -> Result<String, String> {
    // The same question the primary control is disabled on, asked again here.
    // The control is a courtesy; this is the guarantee, and it is what stops a
    // ticked row that cannot land from being quietly left out of the batch.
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
    for row in draft.accepted_rows() {
        let variable =
            design_variable_from_draft_categorized(&row.draft).map_err(|(defect, detail)| {
                refusal_for_defect(defect, row.line, &row.name, detail).message()
            })?;
        if row.shared {
            shared.push(variable);
        } else {
            variables.push(variable);
        }
    }
    let count = variables.len() + shared.len();
    let source_name = draft.source_name.clone();
    let detail = format!(
        "Imported {count} design variable{} from {source_name}.",
        if count == 1 { "" } else { "s" }
    );
    if !shared.is_empty() {
        // The shared rows reach every test: the import is one step of the
        // tests list, the test's own rows with them.
        let description = format!(
            "importing {count} variable{} from {source_name}",
            if count == 1 { "" } else { "s" }
        );
        cx.model
            .edit_variables(plan_id, &description, move |held, own| {
                held.extend(shared);
                own.extend(variables);
                Ok(())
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
            workspace
                .content
                .add_design_variables(plan_id, variables)
                .map_err(|error| error.to_string())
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
fn draft_from_row(
    row: &[String],
    columns: &[Option<usize>; COLUMNS.len()],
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
    let draft = DesignVariableDraft {
        name: name.to_owned(),
        expression: deck_number_spelling(expression),
        quantity: enumerated(
            "quantity",
            cell(QUANTITY),
            &quantity_choices(),
            Some(unlabelled()),
        )
        .map_err(unknown_option)?,
        description: cell(DESCRIPTION).to_owned(),
        allowed_range: allowed_range(
            &deck_number_spelling(cell(MINIMUM)),
            &deck_number_spelling(cell(MAXIMUM)),
        )
        .map_err(|detail| VariableImportRefusal::Bounds {
            line: 0,
            subject: name.to_owned(),
            detail,
        })?,
        tunable: enumerated("tunable", cell(TUNABLE), &TUNABLE_CHOICES, Some(0))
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
        let seed = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,quantity,expression\nRLOAD,Resistance,10 kohm\n",
        );
        commit_selected_rows(&mut harness.cx(), &seed).expect("the plan owns RLOAD");

        // A sheet that fails four ways at once reports all four, in place.
        let draft = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,quantity,expression,minimum,maximum\n\
             1BAD NAME,Resistance,50 ohm,,\n\
             RTERM,Resistance,not a resistance,,\n\
             RBIAS,Resistance,50 ohm,1 kohm,1 Mohm\n\
             rload,Resistance,22 kohm,,\n",
        );

        assert_eq!(
            row_ids(&draft),
            [
                Some("identifier"),
                Some("dimension"),
                Some("bounds"),
                Some("collision"),
            ]
        );
        // A refused row is never offered for adoption.
        assert_eq!(draft.accepted_count(), 0);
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

    /// The import promises that what lands is exactly what was on screen, or
    /// nothing does. A ticked row that cannot be adopted therefore stops the
    /// whole import rather than being quietly dropped from it.
    #[test]
    fn a_ticked_row_that_cannot_be_adopted_blocks_the_whole_import() {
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
        assert_eq!(row_ids(&draft), [None, Some("dimension")]);

        // Ticking the refused row is something an operator can only do on
        // purpose; the import must then refuse rather than adopt only RGOOD.
        draft.rows[1].accepted = true;
        let refusal = import_refusal(&draft).expect("a ticked refused row blocks the import");
        assert!(refusal.starts_with("Line 3, RBAD: "), "{refusal}");

        let before = serde_json::to_value(&harness.model.workspace).expect("workspace serializes");
        assert!(commit_selected_rows(&mut harness.cx(), &draft).is_err());
        assert_eq!(
            serde_json::to_value(&harness.model.workspace).expect("workspace still serializes"),
            before,
            "a refused import must not move the workspace"
        );
    }

    /// A collision is a property of the selection, not of the sheet: two rows
    /// may share a name as long as only one of them is being adopted.
    #[test]
    fn unticking_one_of_two_rows_sharing_a_name_clears_the_collision() {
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

        // Give up the first row and take the second instead. The collision was
        // never a fact about the sheet; it was a fact about taking both.
        draft.rows[0].accepted = false;
        draft.rows[1].accepted = true;
        mark_collisions(&harness.model, plan_id, &mut draft);

        assert_eq!(row_ids(&draft), [None, None]);
        assert_eq!(draft.accepted_count(), 1);
        commit_selected_rows(&mut harness.cx(), &draft).expect("one of the two adopts");
        assert_eq!(registry(&harness, plan_id), ["RLOAD"]);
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

    /// A shared row whose name the project shares already is refused, and
    /// says so.
    #[test]
    fn a_shared_row_the_project_shares_already_is_refused() {
        let mut harness = SimulateTestHost::harness();
        let plan_id = plan(&harness.model);
        let first = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,value,scope\nVDD,1.8,shared\n",
        );
        commit_selected_rows(&mut harness.cx(), &first).expect("the first sheet adopts");
        let again = open(
            &harness.model,
            &mut harness.state,
            plan_id,
            "name,value,scope\nvdd,1.2,shared\n",
        );
        assert_eq!(
            again.rows[0]
                .refusal
                .as_ref()
                .map(VariableImportRefusal::detail),
            Some("the project already shares a variable named 'VDD'")
        );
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
