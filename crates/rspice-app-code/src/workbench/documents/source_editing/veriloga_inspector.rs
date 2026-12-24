//! What the compiler knows about the Verilog-A source in front of the reader.
//!
//! The Design workspace's inspector dock draws this body, and the editor reads
//! its compile status and diagnostics from here too, so it sits below both the
//! docks and the surfaces. Everything here is derived from the exact compile
//! receipt or failure whose token matches the selected bundle: a receipt from
//! another cell view, or from an earlier revision of this one, never reads as
//! current.

use std::sync::Arc;

use egui::Ui;

use crate::ui::tokens::Tokens;
use crate::workbench::design_system::{
    FACT_MARK_ROOM, Fact, Problem, code_inspector_section, fact_label_width, fact_row_wrapped_on,
    fact_rows_on, problem_line,
};
use crate::workbench::{MessageCatalog, MessageId};

use rspice_app_state::workbench::app_state::model::compiled_parameters;
use rspice_design::library::metadata::{CellParameter, ParameterValueType};
use rspice_design::schematic::component::InstanceMultiplicity;
use rspice_ui_kit::widgets::table::{Align, Cell, Column, DataTable, TableState};

use super::page::VerilogAWorkbenchState;
use super::{SelectedVerilogASource, VerilogAModuleKey, VerilogAModuleStanding};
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
/// 2 info". `None` when it found nothing.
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

/// The inspector body: the module, where it stands with the compiler and the
/// line endings of the file in front, and the parameters an instance of it
/// takes. What the compiler found is listed in Problems and marked in the
/// editor, so the inspector only counts it.
pub fn show_veriloga_inspector(
    ui: &mut Ui,
    state: &VerilogAWorkbenchState,
    model: &Model,
    selected: &SelectedVerilogASource,
    messages: MessageCatalog,
) {
    ui.set_width(ui.available_width());
    let receipt = veriloga_receipt(state, selected);
    module_section(ui, state, selected, receipt, messages);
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
    let revision = egui::Id::new((
        selected.bundle().id(),
        selected.bundle().revision().get(),
        selected.selected_module(),
    ));
    parameters_section(ui, parameters, messages, revision);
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

/// The parameters an instance of the compiled module takes, one row
/// each: name, type, default, range and units, with the module's description
/// of the parameter on hover. These are exactly what the compile writes as the
/// view's parameter contract, so the table and an instance's property sheet
/// cannot disagree.
fn parameters_section(
    ui: &mut Ui,
    parameters: Option<Vec<CellParameter>>,
    messages: MessageCatalog,
    revision: egui::Id,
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
            Some(parameters) => {
                parameter_table(ui, parameters, messages, revision);
                if parameters.iter().any(|parameter| {
                    std::iter::once(&parameter.name)
                        .chain(&parameter.aliases)
                        .any(|name| name.eq_ignore_ascii_case(InstanceMultiplicity::PARAMETER_NAME))
                }) {
                    rspice_ui_kit::panels::inspector::toned_inspector_copy(
                        ui,
                        InstanceMultiplicity::RESERVED_GUIDANCE,
                        Tokens::get(ui.ctx()).color.warn,
                    );
                }
            }
        },
    );
}

fn parameter_table(
    ui: &mut Ui,
    parameters: &[CellParameter],
    messages: MessageCatalog,
    revision: egui::Id,
) {
    const TABLE: &str = "veriloga-inspector-parameters";
    // Fit all five heads in the narrow inspector. Range takes the remaining
    // width and the shared table shows the full value when it cuts one short.
    let columns = [
        Column::name(messages.text(MessageId::VerilogAParameterName), 58.0).unsortable(),
        Column::name(messages.text(MessageId::VerilogAParameterType), 44.0).unsortable(),
        Column::name(messages.text(MessageId::VerilogAParameterDefault), 58.0)
            .align(Align::Right)
            .unsortable(),
        Column::reading(messages.text(MessageId::VerilogAParameterRange), 50.0).unsortable(),
        Column::name(messages.text(MessageId::VerilogAParameterUnits), 48.0).unsortable(),
    ];
    // Keep keyboard selection and copy local to this version of the module.
    let id = ui.id().with(TABLE);
    let mut state = ui
        .data(|data| data.get_temp::<(egui::Id, TableState)>(id))
        .filter(|(shown, _)| *shown == revision)
        .map(|(_, state)| state)
        .unwrap_or_default();
    // The inspector scrolls the panel. DataTable requests only rows in view.
    DataTable::new(TABLE, &columns, parameters.len())
        .state(&mut state)
        .revision(revision.value())
        .standard_rows()
        .without_head_rules()
        .freeze(1)
        .show(ui, |index| parameter_row(&parameters[index], messages));
    ui.data_mut(|data| data.insert_temp(id, (revision, state)));
}

fn parameter_row(parameter: &CellParameter, messages: MessageCatalog) -> Vec<Cell> {
    let declaration = parameter.declaration.as_ref();
    let kind = match declaration.map(|declaration| declaration.value_type) {
        Some(ParameterValueType::Integer) => MessageId::VerilogAParameterTypeInteger,
        Some(ParameterValueType::String) => MessageId::VerilogAParameterTypeString,
        _ => MessageId::VerilogAParameterTypeReal,
    };
    let default = parameter.default_display().map_or_else(
        || Cell::faint(messages.text(MessageId::VerilogAParameterComputed)),
        Cell::number,
    );
    let mut range = declaration
        .and_then(|declaration| declaration.range.as_ref())
        .map(|range| {
            let mut text = range.summary();
            if text.starts_with("from ") {
                text.drain(.."from ".len());
            }
            Cell::text(text).secondary()
        })
        .unwrap_or_else(|| Cell::faint(messages.text(MessageId::VerilogAParameterAnyValue)));
    let mut name = Cell::identifier(&parameter.name);
    if let Some(description) = declaration
        .and_then(|declaration| declaration.description.as_deref())
        .filter(|description| !description.trim().is_empty())
    {
        name = name.hint(description);
        range = range.hint(description);
    }
    let units = declaration.and_then(|declaration| declaration.units.as_deref());
    vec![
        name,
        Cell::text(messages.text(kind)).secondary(),
        default,
        range,
        units.map_or_else(Cell::empty, |units| Cell::text(units).secondary()),
    ]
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
    let undeclared = state.undeclared_module.offered(selected).is_some();
    let module = if undeclared {
        messages.format(
            MessageId::VerilogAModuleNotDeclaredRow,
            &[("module", &module)],
        )
    } else {
        module
    };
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
    code_inspector_section(
        ui,
        &messages.text(MessageId::VerilogAModuleSection),
        None,
        None,
        |ui| {
            let module_label = messages.text(MessageId::VerilogAModuleRow);
            let compile_label = messages.text(MessageId::SourceCompile);
            // The Compile row wraps: its count of what was found is at its
            // end, where eliding would cut it.
            let compile = compile
                .as_ref()
                .map(|(status, problem)| (counts_kept_whole(status), *problem));
            let compile = compile
                .as_ref()
                .map(|(status, problem)| Fact::new(&compile_label, status).marked(*problem));
            let label_width =
                fact_label_width(
                    ui,
                    [Some(&module_label), compile.map(|_| &compile_label)]
                        .into_iter()
                        .flatten()
                        .map(String::as_str),
                ) + if undeclared || compile.is_some_and(|fact| fact.problem.is_some()) {
                    FACT_MARK_ROOM
                } else {
                    0.0
                };
            let declared =
                Fact::new(&module_label, &module).marked(undeclared.then_some(Problem::Warning));
            let _ = fact_rows_on(ui, &[declared], label_width);
            if let Some(compile) = &compile {
                fact_row_wrapped_on(ui, compile, label_width);
            }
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

fn muted_row(ui: &mut Ui, text: &str) {
    crate::workbench::design_system::inspector::muted_inspector_copy(ui, text);
}
