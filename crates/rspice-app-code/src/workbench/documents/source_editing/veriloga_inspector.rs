//! What the compiler knows about the Verilog-A source in front of the reader.
//!
//! The Design workspace's inspector dock draws this body, and the editor reads
//! its compile status and diagnostics from here too, so it sits below both the
//! docks and the surfaces. Everything here is derived from the exact compile
//! receipt or failure whose token matches the selected bundle: a receipt from
//! another cell view, or from an earlier revision of this one, never reads as
//! current.

use std::sync::Arc;

use egui::{Align, Color32, Layout, Sense, Ui, Vec2};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{StatusMark, paint_status_mark};
use crate::workbench::design_system::{
    FACT_MARK_ROOM, Fact, Problem, code_inspector_section, fact_label_width, fact_row_wrapped_on,
    fact_rows_on, paint_problem_mark, panel_bleed, panel_inset, problem_line, property_row_height,
    rule_over_row,
};
use crate::workbench::{MessageCatalog, MessageId};

use rspice_app_state::workbench::app_state::model::compiled_parameters;
use rspice_design::library::metadata::{CellParameter, ParameterValueType};

use super::page::VerilogAWorkbenchState;
use super::{
    SelectedVerilogASource, SourceEditorDiagnostic, SourceEditorSeverity, VerilogAModuleKey,
    VerilogAModuleStanding,
};
use crate::state::VerilogACompileReceipt;
use crate::state::code_diagnostics::SourceDiagnosticCollection;
use rspice_app_state::workbench::app_state::model::Model;

/// The receipt of the last compile of the module `selected` names, if it
/// compiled the text the source holds now.
pub fn veriloga_receipt<'a>(
    state: &'a VerilogAWorkbenchState,
    selected: &SelectedVerilogASource,
) -> Option<&'a VerilogACompileReceipt> {
    let key = VerilogAModuleKey::of(selected);
    let digest = state.compiles.digest_of(selected.bundle());
    state
        .compiles
        .record(&key)
        .and_then(|record| record.compile.as_ref())
        .filter(|compile| compile.token.closure_digest == digest)
        .and_then(super::VerilogAModuleCompile::receipt)
}

/// The findings that stand for the module `selected` names, of the text its
/// source holds now: an empty list where nothing has been found in it.
#[cfg(any(test, feature = "test-support"))]
pub fn veriloga_diagnostics(
    state: &VerilogAWorkbenchState,
    selected: &SelectedVerilogASource,
) -> Arc<SourceDiagnosticCollection> {
    veriloga_current_diagnostics(state, selected)
        .unwrap_or_else(|| Arc::new(SourceDiagnosticCollection::default()))
}

/// The findings of the last look at exactly this text, a compile's or the
/// check's made while it is written, or `None` when the text changed after
/// it: the editor then keeps the last findings, outdated, rather than show
/// the text as clean.
pub fn veriloga_current_diagnostics(
    state: &VerilogAWorkbenchState,
    selected: &SelectedVerilogASource,
) -> Option<Arc<SourceDiagnosticCollection>> {
    state
        .compiles
        .findings(selected.bundle(), &VerilogAModuleKey::of(selected))
        .filter(|found| found.current)
        .map(|found| found.findings)
}

/// Where the module `selected` names stands with the compiler.
pub fn veriloga_standing(
    state: &VerilogAWorkbenchState,
    selected: &SelectedVerilogASource,
) -> VerilogAModuleStanding {
    state
        .compiles
        .standing(selected.bundle(), &VerilogAModuleKey::of(selected))
}

/// One phrase for where the module stands with the compiler, and whether the
/// reader has to act on it.
///
/// The editor's status strip and the inspector's status row both read this,
/// so the two can never disagree about whether the visible text compiled.
/// Compiling and edited-since-the-last-compile are where the source is, not
/// something wrong with it, so they carry no mark; a failure, ports that
/// disagree with the schematic, and advisories left in Diagnostics do.
pub fn veriloga_compile_status(
    state: &VerilogAWorkbenchState,
    selected: &SelectedVerilogASource,
    messages: MessageCatalog,
) -> Option<(String, Option<Problem>)> {
    let found = |status: MessageId, counts: Option<(String, Option<Problem>)>| match counts {
        Some((findings, problem)) => (
            messages.format(
                MessageId::VerilogAStatusFound,
                &[("status", &messages.text(status)), ("findings", &findings)],
            ),
            problem,
        ),
        None => (messages.text(status), None),
    };
    Some(match veriloga_standing(state, selected) {
        VerilogAModuleStanding::Compiling(elapsed) => {
            let elapsed = super::veriloga::compile_time_text(elapsed);
            (
                messages.format(MessageId::VerilogAStatusCompiling, &[("elapsed", &elapsed)]),
                None,
            )
        }
        VerilogAModuleStanding::Waiting => (messages.text(MessageId::VerilogAStatusWaiting), None),
        VerilogAModuleStanding::Failed { errors } => {
            let errors = counted_findings(errors.max(1), 0, 0, messages);
            found(MessageId::VerilogAStatusFailed, errors)
        }
        // Text no compile has read says what the check found in it.
        standing @ (VerilogAModuleStanding::NotCompiled | VerilogAModuleStanding::Edited) => {
            let checked = veriloga_current_diagnostics(state, selected).and_then(|findings| {
                let summary = findings.summary();
                counted_findings(
                    summary.errors,
                    summary.warnings,
                    summary.information + summary.hints,
                    messages,
                )
            });
            let status = if matches!(standing, VerilogAModuleStanding::NotCompiled) {
                MessageId::VerilogAStatusNotCompiled
            } else {
                MessageId::VerilogAStatusModified
            };
            found(status, checked)
        }
        // The module compiled, but it is not the cell its schematic defines.
        VerilogAModuleStanding::Compiled {
            ports_differ: true, ..
        } => (
            messages.text(MessageId::VerilogAStatusPortsDiffer),
            Some(Problem::Failure),
        ),
        VerilogAModuleStanding::Compiled {
            warnings, notes, ..
        } => found(
            MessageId::VerilogAStatusCompiled,
            counted_findings(0, warnings, notes, messages),
        ),
    })
}

/// How far the compile of the module `selected` names has come, while it
/// runs. The browser compiles in a worker that reports no stage, so there
/// it says none rather than reading as reading throughout.
fn veriloga_compile_stage(
    state: &VerilogAWorkbenchState,
    selected: &SelectedVerilogASource,
    messages: MessageCatalog,
) -> Option<String> {
    use rspice_simulation::project_veriloga::compile_service::CompileStage;

    if cfg!(target_arch = "wasm32") {
        return None;
    }
    let key = VerilogAModuleKey::of(selected);
    let running = state
        .compiles
        .running()
        .filter(|running| running.key == key)?;
    Some(messages.text(match running.cancellation.stage() {
        CompileStage::Reading => MessageId::VerilogACompileStageReading,
        CompileStage::Checking => MessageId::VerilogACompileStageChecking,
        CompileStage::Building => MessageId::VerilogACompileStageBuilding,
    }))
}

/// How long the module's last compile took, where it compiled the text as it
/// stands and was timed.
fn veriloga_compile_took(
    state: &VerilogAWorkbenchState,
    selected: &SelectedVerilogASource,
) -> Option<String> {
    let key = VerilogAModuleKey::of(selected);
    state
        .compiles
        .record(&key)
        .and_then(|record| record.compile.as_ref())
        .filter(|compile| {
            compile.token.closure_digest == state.compiles.digest_of(selected.bundle())
        })
        .and_then(|compile| compile.duration)
        .map(|duration| {
            rspice_app_state::workbench::app_state::model::compile_duration_text(
                u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
            )
        })
}

/// What a compile or the check found, counted as the Problems page counts
/// it, with the mark its worst finding takes: "2 errors", "1 warning,
/// 2 notes". `None` when it found nothing.
fn counted_findings(
    errors: usize,
    warnings: usize,
    notes: usize,
    messages: MessageCatalog,
) -> Option<(String, Option<Problem>)> {
    let counted = |count: usize, one: MessageId, many: MessageId| {
        (count > 0).then(|| {
            messages.format(
                if count == 1 { one } else { many },
                &[("count", &count.to_string())],
            )
        })
    };
    let counts = [
        counted(
            errors,
            MessageId::VerilogAErrorSingular,
            MessageId::VerilogAErrors,
        ),
        counted(
            warnings,
            MessageId::VerilogAWarningSingular,
            MessageId::VerilogAWarnings,
        ),
        counted(
            notes,
            MessageId::VerilogANoteSingular,
            MessageId::VerilogANotes,
        ),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    // A note is advice, not a warning.
    let problem = if errors > 0 {
        Some(Problem::Failure)
    } else if warnings > 0 {
        Some(Problem::Warning)
    } else {
        None
    };
    (!counts.is_empty()).then(|| (counts.join(", "), problem))
}

/// [`counted_findings`] of a compile's findings, for the status bar's word
/// on it.
pub(super) fn counted_compile_findings(
    findings: &SourceDiagnosticCollection,
    messages: MessageCatalog,
) -> Option<String> {
    let summary = findings.summary();
    counted_findings(
        summary.errors,
        summary.warnings,
        summary.information + summary.hints,
        messages,
    )
    .map(|(counts, _)| counts)
}

/// What the reader asked the inspector to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerilogAInspectorAction {
    /// Put the editor's caret where a finding is: the document of the
    /// bundle that holds it, and its one-based line and column.
    RevealFinding {
        bundle: crate::state::ProjectSourceId,
        logical_path: Arc<str>,
        line: usize,
        column: Option<usize>,
    },
}

/// The inspector body: the module, where it stands with the compiler and the
/// line endings of the file in front, what the compiler found in it, and the
/// parameters an instance of it takes.
pub fn show_veriloga_inspector(
    ui: &mut Ui,
    state: &VerilogAWorkbenchState,
    model: &Model,
    selected: &SelectedVerilogASource,
    messages: MessageCatalog,
) -> Option<VerilogAInspectorAction> {
    let t = Tokens::get(ui.ctx());
    ui.set_width(ui.available_width());
    let receipt = veriloga_receipt(state, selected);
    module_section(ui, state, selected, receipt, messages);
    let mut action = None;
    // What was found in the text as it stands: a compile's findings, or the
    // check's made while it is written. Text nothing has looked at yet has
    // nothing to list.
    let files = FindingFiles {
        root: selected.bundle().root().logical_path(),
        shown: shown_file(state, selected),
    };
    if let Some(findings) = veriloga_current_diagnostics(state, selected)
        && let Some(finding) = diagnostics_section(ui, &findings, files, messages)
        && let Some(line) = finding.line
    {
        // A finding in text read without a document name is in the root.
        let logical_path = finding
            .source_path
            .clone()
            .unwrap_or_else(|| Arc::from(selected.bundle().root().logical_path()));
        action = Some(VerilogAInspectorAction::RevealFinding {
            bundle: selected.bundle().id(),
            logical_path,
            line,
            column: finding.column,
        });
    }
    // What the view states is of the text its last compile read: it stands
    // for the text in front only where that text is what compiled, as a
    // compile of an earlier session.
    let parameters = receipt
        .map(|receipt| compiled_parameters(&receipt.compilation.report().abi))
        .or_else(|| {
            matches!(
                state
                    .compiles
                    .standing(selected.bundle(), &VerilogAModuleKey::of(selected)),
                super::VerilogAModuleStanding::Compiled { .. }
            )
            .then(|| stated_parameters(model, selected.view()))
            .flatten()
        });
    parameters_section(ui, parameters, messages, &t);
    action
}

/// The parameters the view states an instance takes: what its last compile
/// wrote as its parameter contract, which instances read. `None` for a view
/// no compile has stated them for.
fn stated_parameters(
    model: &Model,
    view: &crate::state::CellViewRef,
) -> Option<Vec<CellParameter>> {
    let cell = model
        .library_manager
        .get_library(&view.library)?
        .get_cell(&view.cell)?;
    let view = cell.get_view(&view.view);
    rspice_design::library::metadata::declares_parameter_contract(cell, view)
        .then(|| rspice_design::library::metadata::cell_parameter_contract(cell, view).ok())
        .flatten()
}

/// Gap between two columns of the parameter table. The table's rows are panel
/// rows: one row tall, on the panel inset.
const PARAMETER_COLUMN_GAP: f32 = 8.0;

/// The parameters an instance of the compiled module takes, one dense row
/// each: name, type, default, range and units, with the module's description
/// of the parameter on hover. These are exactly what the compile writes as the
/// view's parameter contract, so the table and an instance's property sheet
/// cannot disagree.
fn parameters_section(
    ui: &mut Ui,
    parameters: Option<Vec<CellParameter>>,
    messages: MessageCatalog,
    t: &Tokens,
) {
    // A module that takes no parameters has no section to show it.
    if parameters
        .as_deref()
        .is_some_and(<[CellParameter]>::is_empty)
    {
        return;
    }
    let required = messages.text(MessageId::VerilogACompileRequired);
    let count = parameters
        .as_ref()
        .map(|parameters| parameters.len().to_string());
    // Not compiled yet is where the module is, not a fault in it.
    let status = count.as_deref().unwrap_or(required.as_str());
    code_inspector_section(
        ui,
        &messages.text(MessageId::VerilogAParameters),
        Some(status),
        None,
        |ui| match parameters.as_deref() {
            None => muted_row(ui, &messages.text(MessageId::VerilogAParametersNotCompiled)),
            Some(parameters) => parameter_table(ui, parameters, messages, t),
        },
    );
}

/// One parameter's cells, as the table shows them.
struct ParameterCells {
    name: String,
    kind: String,
    default: String,
    range: String,
    units: String,
    description: Option<String>,
}

impl ParameterCells {
    fn of(parameter: &CellParameter, messages: MessageCatalog) -> Self {
        let declaration = parameter.declaration.as_ref();
        let kind = match declaration.map(|declaration| declaration.value_type) {
            Some(ParameterValueType::Integer) => MessageId::VerilogAParameterTypeInteger,
            Some(ParameterValueType::String) => MessageId::VerilogAParameterTypeString,
            _ => MessageId::VerilogAParameterTypeReal,
        };
        // In a narrow column the interval reads without its `from`.
        let range = declaration
            .and_then(|declaration| declaration.range.as_ref())
            .map(|range| {
                let text = range.source_text();
                text.strip_prefix("from ")
                    .map_or(text.clone(), str::to_owned)
            })
            .unwrap_or_else(|| messages.text(MessageId::VerilogAParameterAnyValue));
        Self {
            name: parameter.name.clone(),
            kind: messages.text(kind),
            default: parameter
                .default_display()
                .unwrap_or_else(|| messages.text(MessageId::VerilogAParameterComputed)),
            range,
            units: declaration
                .and_then(|declaration| declaration.units.clone())
                .unwrap_or_default(),
            description: declaration
                .and_then(|declaration| declaration.description.clone())
                .filter(|description| !description.trim().is_empty()),
        }
    }

    fn columns(&self) -> [&str; 5] {
        [
            &self.name,
            &self.kind,
            &self.default,
            &self.range,
            &self.units,
        ]
    }
}

/// Narrowest a column is narrowed to before the next one gives way.
const PARAMETER_COLUMN_MIN_W: f32 = 36.0;

/// Column widths for a table `available` wide: each column as wide as its
/// widest cell and the spare width to the range. When the cells do not fit,
/// the range gives way first, since its full text is on hover; then the
/// default, the name, and the type, each no narrower than a few characters.
fn parameter_column_widths(natural: [f32; 5], available: f32) -> [f32; 5] {
    let room = (available - PARAMETER_COLUMN_GAP * 4.0).max(0.0);
    let mut widths = natural;
    let total: f32 = natural.iter().sum();
    if total <= room {
        widths[3] += room - total;
        return widths;
    }
    let mut excess = total - room;
    for column in [3, 2, 0, 1] {
        let give = (widths[column] - PARAMETER_COLUMN_MIN_W)
            .max(0.0)
            .min(excess);
        widths[column] -= give;
        excess -= give;
    }
    widths
}

fn parameter_table(
    ui: &mut Ui,
    parameters: &[CellParameter],
    messages: MessageCatalog,
    t: &Tokens,
) {
    let mono = theme::mono(tokens::FS_0, FontWeight::Regular);
    let sans = theme::sans(tokens::FS_0, FontWeight::Regular);
    let caption = theme::sans(tokens::FS_MICRO, FontWeight::Medium);
    let cells = parameters
        .iter()
        .map(|parameter| ParameterCells::of(parameter, messages))
        .collect::<Vec<_>>();
    let captions = [
        MessageId::VerilogAParameterName,
        MessageId::VerilogAParameterType,
        MessageId::VerilogAParameterDefault,
        MessageId::VerilogAParameterRange,
        MessageId::VerilogAParameterUnits,
    ]
    .map(|id| messages.text(id));
    // Units are painted in the sans face: the mono face has no `Ω`.
    let font_of = |column: usize| if column == 4 { &sans } else { &mono };
    let measure = |text: &str, font: &egui::FontId| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), t.color.text)
            .size()
            .x
    };
    let mut natural = [0.0_f32; 5];
    for (column, width) in natural.iter_mut().enumerate() {
        *width = cells
            .iter()
            .map(|row| measure(row.columns()[column], font_of(column)))
            .fold(measure(&captions[column], &caption), f32::max);
    }
    let width = ui.available_width();
    let pad = panel_inset(ui);
    let row_height = property_row_height(ui);
    let widths = parameter_column_widths(natural, width - 2.0 * pad);
    let lefts = {
        let mut left = pad;
        widths.map(|width| {
            let start = left;
            left += width + PARAMETER_COLUMN_GAP;
            start
        })
    };
    let paint_cells = |ui: &Ui,
                       rect: egui::Rect,
                       texts: [&str; 5],
                       fonts: [&egui::FontId; 5],
                       colors: [Color32; 5]| {
        for column in 0..5 {
            let cell = egui::Rect::from_min_size(
                egui::pos2(rect.left() + lefts[column], rect.top()),
                Vec2::new(widths[column], rect.height()),
            );
            let shown = crate::workbench::design_system::elide_text(
                ui,
                texts[column],
                fonts[column],
                cell.width(),
            );
            ui.painter().with_clip_rect(cell).text(
                egui::pos2(cell.left(), cell.center().y),
                egui::Align2::LEFT_CENTER,
                shown,
                fonts[column].clone(),
                colors[column],
            );
        }
    };

    let (header, _) = ui.allocate_exact_size(Vec2::new(width, row_height), Sense::hover());
    paint_cells(
        ui,
        header,
        [
            &captions[0],
            &captions[1],
            &captions[2],
            &captions[3],
            &captions[4],
        ],
        [&caption; 5],
        [t.color.text_faint; 5],
    );
    for row in &cells {
        let (rect, response) = ui.allocate_exact_size(Vec2::new(width, row_height), Sense::hover());
        if response.hovered() {
            ui.painter()
                .rect_filled(panel_bleed(ui, rect), 0.0, t.color.bg_hover);
        }
        paint_cells(
            ui,
            rect,
            row.columns(),
            [&mono, &mono, &mono, &mono, &sans],
            [
                t.color.text,
                t.color.text_dim,
                t.color.text_dim,
                t.color.text_dim,
                t.color.text_dim,
            ],
        );
        let summary = [
            row.kind.as_str(),
            row.default.as_str(),
            row.range.as_str(),
            row.units.as_str(),
        ]
        .into_iter()
        .filter(|cell| !cell.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
        let spoken = format!("{}: {summary}", row.name);
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, true, spoken.clone())
        });
        let _ = response.on_hover_text(match row.description.as_deref() {
            Some(description) => format!("{spoken}\n{description}"),
            None => spoken.clone(),
        });
    }
}

fn module_section(
    ui: &mut Ui,
    state: &VerilogAWorkbenchState,
    selected: &SelectedVerilogASource,
    receipt: Option<&VerilogACompileReceipt>,
    messages: MessageCatalog,
) {
    // The module a compile actually elaborated outranks the one the bundle
    // asks for: with no explicit entry the compiler chooses, and the receipt
    // is the record of what it chose.
    let module = receipt
        .map(|receipt| receipt.compilation.report().abi.module_name.to_string())
        .or_else(|| selected.selected_module().map(str::to_owned))
        .unwrap_or_else(|| messages.text(MessageId::VerilogAModuleAuto));
    // Where the source stands with the compiler, in the editor strip's
    // words; a clean compile whose time is not known still says it compiled.
    // Ports that differ from the schematic are a failure of the compile, so
    // this row is where they are stated.
    // A compile under way says how far it has come beside its time.
    let compile = veriloga_compile_status(state, selected, messages).map(|(status, problem)| {
        let status = match veriloga_compile_stage(state, selected, messages) {
            Some(stage) => messages.format(
                MessageId::VerilogAStatusStage,
                &[("status", &status), ("stage", &stage)],
            ),
            None => status,
        };
        match veriloga_compile_took(state, selected) {
            Some(duration) => (
                messages.format(
                    MessageId::VerilogAStatusTimed,
                    &[("status", &status), ("duration", &duration)],
                ),
                problem,
            ),
            None => (status, problem),
        }
    });
    let line_endings = crate::workbench::documents::deck_files::LineEnding::detect(
        selected
            .bundle()
            .file_content(shown_file(state, selected))
            .unwrap_or_default(),
    )
    .label(messages);
    code_inspector_section(
        ui,
        &messages.text(MessageId::VerilogAModuleSection),
        None,
        None,
        |ui| {
            let module_label = messages.text(MessageId::VerilogAModuleRow);
            let compile_label = messages.text(MessageId::SourceCompile);
            let line_endings_label = messages.text(MessageId::SourceLineEndings);
            // The Compile row wraps: its count of what was found is at its
            // end, where eliding would cut it.
            let compile = compile
                .as_ref()
                .map(|(status, problem)| (counts_kept_whole(status), *problem));
            let compile = compile
                .as_ref()
                .map(|(status, problem)| Fact::new(&compile_label, status).marked(*problem));
            let label_width = fact_label_width(
                ui,
                [
                    Some(&module_label),
                    compile.map(|_| &compile_label),
                    Some(&line_endings_label),
                ]
                .into_iter()
                .flatten()
                .map(String::as_str),
            ) + if compile.is_some_and(|fact| fact.problem.is_some()) {
                FACT_MARK_ROOM
            } else {
                0.0
            };
            let _ = fact_rows_on(ui, &[Fact::new(&module_label, &module)], label_width);
            if let Some(compile) = &compile {
                fact_row_wrapped_on(ui, compile, label_width);
            }
            let _ = fact_rows_on(
                ui,
                &[Fact::new(&line_endings_label, &line_endings)],
                label_width,
            );
            // A compile that produced no bytecode leaves nothing a run can
            // execute; every other build target is the engine's concern.
            if receipt.is_some_and(|receipt| !receipt.bytecode_available) {
                problem_line(
                    ui,
                    Problem::Failure,
                    &messages.text(MessageId::VerilogANoBytecode),
                );
            }
        },
    );
}

/// `text` with each count joined to what it counts by a no-break space, so
/// a wrapping row breaks before "2 errors" or "73 ms", never inside it.
fn counts_kept_whole(text: &str) -> String {
    let mut previous = None;
    text.chars()
        .map(|character| {
            let kept = if character == ' '
                && previous.is_some_and(|before: char| before.is_ascii_digit())
            {
                '\u{a0}'
            } else {
                character
            };
            previous = Some(character);
            kept
        })
        .collect()
}

/// The file of the bundle the editor shows: the one chosen on the Files
/// rail, else the main file.
fn shown_file<'a>(
    state: &'a VerilogAWorkbenchState,
    selected: &'a SelectedVerilogASource,
) -> &'a str {
    let bundle = selected.bundle();
    state
        .selected_file
        .as_ref()
        .filter(|chosen| {
            chosen.bundle_id == bundle.id() && bundle.contains_file(&chosen.logical_path)
        })
        .map_or(bundle.root().logical_path(), |chosen| {
            chosen.logical_path.as_str()
        })
}

/// What was found in the module's text as it stands, all of it, scrolling
/// with the inspector. Text found clean has nothing to list, so it has no
/// section; the Compile row above counts what is listed. Returns the finding
/// the reader activated.
fn diagnostics_section(
    ui: &mut Ui,
    diagnostics: &SourceDiagnosticCollection,
    files: FindingFiles<'_>,
    messages: MessageCatalog,
) -> Option<SourceEditorDiagnostic> {
    if diagnostics.is_empty() {
        return None;
    }
    let mut activated = None;
    code_inspector_section(
        ui,
        &messages.text(MessageId::VerilogADiagnostics),
        None,
        None,
        |ui| {
            for (index, diagnostic) in diagnostics.iter().enumerate() {
                if diagnostic_row(ui, diagnostic, index > 0, files, messages) {
                    activated = Some(diagnostic.clone());
                }
            }
        },
    );
    activated
}

/// The files a finding's place is told against: the module's root, where a
/// finding read without a document name is, and the file the editor shows.
#[derive(Clone, Copy)]
struct FindingFiles<'a> {
    root: &'a str,
    shown: &'a str,
}

fn muted_row(ui: &mut Ui, text: &str) {
    crate::workbench::design_system::inspector::muted_inspector_copy(ui, text);
}

/// Space above and below a finding's lines, inside the rules between rows.
const DIAGNOSTIC_PAD_Y: i8 = 8;

/// The producer of the compiler's own findings. Its detail names the stage
/// that found a finding, which the message's lead already says ("Semantic
/// error: …"), and where, which the row's last line says: it explains
/// nothing, so the row shows none.
const COMPILER_PRODUCER: &str = "rspice.veriloga.compiler";

/// A finding as one row: its mark and message, what it explains beyond the
/// message when it explains anything, and where it is with the producer's
/// code. `ruled` rows are ruled off the row above, across the section's full
/// width; nothing follows the last. A finding that names a line is a button
/// that takes the editor's caret there. Returns true when it was activated.
fn diagnostic_row(
    ui: &mut Ui,
    diagnostic: &SourceEditorDiagnostic,
    ruled: bool,
    files: FindingFiles<'_>,
    messages: MessageCatalog,
) -> bool {
    /// The side of the kit's problem mark, so a row's mark matches the one in
    /// the section header above it.
    use crate::ui::widgets::PROBLEM_MARK_SIDE as MARK_SIDE;

    let t = Tokens::get(ui.ctx());
    let place = diagnostic_place(diagnostic, files);
    // Painted under the row once its height is known: the hover wash.
    let wash = ui.painter().add(egui::Shape::Noop);
    // On the panel inset: the body has set it already, so the row adds none.
    let inset = panel_inset(ui) as i8;
    let shown = egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(inset, DIAGNOSTIC_PAD_Y))
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 7.0;
                let (icon, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                let mark = egui::Rect::from_center_size(icon.center(), Vec2::splat(MARK_SIDE));
                match diagnostic.severity {
                    SourceEditorSeverity::Error => {
                        paint_problem_mark(ui.painter(), mark, Problem::Failure);
                    }
                    SourceEditorSeverity::Warning => {
                        paint_problem_mark(ui.painter(), mark, Problem::Warning);
                    }
                    // Advice is the kit's info mark in ink, not a status in
                    // a colour: only a warning or an error earns colour.
                    SourceEditorSeverity::Info => {
                        paint_status_mark(ui.painter(), mark, StatusMark::Info, t.color.text_dim);
                    }
                    SourceEditorSeverity::Hint => {
                        paint_status_mark(ui.painter(), mark, StatusMark::Info, t.color.text_faint);
                    }
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(diagnostic.message.as_ref())
                                .font(theme::sans(tokens::FS_0, FontWeight::Medium))
                                .color(t.color.text),
                        )
                        .wrap(),
                    );
                    // An explanation is prose, set as prose.
                    if let Some(explanation) = explanation(diagnostic) {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(explanation)
                                    .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                                    .color(t.color.text_dim),
                            )
                            .wrap(),
                        );
                    }
                    place_and_code(ui, place.as_deref(), diagnostic.code(), &t);
                });
            });
        });
    let rect = shown.response.rect;
    // The row reaches the section's edges, as its rule does: the wash, the
    // press and the focus ring all take the whole width.
    let row = panel_bleed(ui, rect);
    if ruled {
        rule_over_row(ui, rect);
    }
    let severity = super::severity_title(diagnostic.severity, messages);
    let label = match (diagnostic.line, diagnostic.column) {
        (Some(line), Some(column)) => messages.format(
            MessageId::SourceDiagnosticAtColumn,
            &[
                ("severity", &severity),
                ("line", &line.to_string()),
                ("column", &column.to_string()),
                ("message", &diagnostic.message),
            ],
        ),
        (Some(line), None) => messages.format(
            MessageId::SourceDiagnosticAtLine,
            &[
                ("severity", &severity),
                ("line", &line.to_string()),
                ("message", &diagnostic.message),
            ],
        ),
        (None, _) => messages.format(
            MessageId::SourceDiagnosticUnplaced,
            &[("severity", &severity), ("message", &diagnostic.message)],
        ),
    };
    // Registered after the row's text, so a press on the text reaches it.
    let sense = if place.is_some() {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui.interact(
        row,
        ui.id()
            .with(("diagnostic-row", diagnostic.canonical.diagnostic_id)),
        sense,
    );
    let widget = if place.is_some() {
        egui::WidgetType::Button
    } else {
        egui::WidgetType::Label
    };
    response.widget_info(|| egui::WidgetInfo::labeled(widget, ui.is_enabled(), &label));
    if place.is_some() && response.hovered() {
        ui.painter()
            .set(wash, egui::Shape::rect_filled(row, 0.0, t.color.bg_hover));
    }
    theme::paint_focus_ring(ui, &response, row);
    place.is_some() && response.clicked()
}

/// What a finding says beyond its message, when it says anything.
fn explanation(diagnostic: &SourceEditorDiagnostic) -> Option<&str> {
    let detail = diagnostic.detail.trim();
    (!detail.is_empty() && diagnostic.canonical.source.as_ref() != COMPILER_PRODUCER)
        .then_some(detail)
}

/// The row's last line: where the finding is, then the producer's code at
/// its end, on their own baseline. A code is identity, not prose: sharing a
/// line with the message or the explanation would squeeze whichever of them
/// the reader came for. When the two do not fit one line, the code takes a
/// line of its own rather than lying over the place.
fn place_and_code(ui: &mut Ui, place: Option<&str>, code: &str, t: &Tokens) {
    const GAP: f32 = 12.0;
    let font = theme::mono(tokens::FS_MICRO, FontWeight::Regular);
    let place_label = |text: &str| {
        egui::Label::new(
            egui::RichText::new(text)
                .font(font.clone())
                .color(t.color.text_dim),
        )
    };
    let code_label = egui::Label::new(
        egui::RichText::new(code)
            .font(font.clone())
            .color(t.color.text_faint),
    );
    let width = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), Color32::PLACEHOLDER)
            .size()
            .x
    };
    let fits = place.is_none_or(|place| width(place) + GAP + width(code) <= ui.available_width());
    if fits {
        ui.horizontal(|ui| {
            if let Some(place) = place {
                ui.add(place_label(place));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(code_label);
            });
        });
    } else {
        if let Some(place) = place {
            ui.add(place_label(place).wrap());
        }
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(code_label);
            });
        });
    }
}

/// Where a finding is, as the row shows it: "21:29", or "21" when it names
/// no column. A finding in a file other than the one the editor shows is
/// named with its file, "child.va:4:12": the file the editor shows is named
/// above it already.
fn diagnostic_place(
    diagnostic: &SourceEditorDiagnostic,
    files: FindingFiles<'_>,
) -> Option<String> {
    let line = diagnostic.line?;
    let at = match diagnostic.column {
        Some(column) => format!("{line}:{column}"),
        None => line.to_string(),
    };
    let file = diagnostic.source_path.as_deref().unwrap_or(files.root);
    Some(if file == files.shown {
        at
    } else {
        format!("{file}:{at}")
    })
}
