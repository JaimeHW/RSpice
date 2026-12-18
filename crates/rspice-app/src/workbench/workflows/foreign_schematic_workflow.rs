//! Importing an LTspice (`.asc`), QSPICE (`.qsch`) or KiCad (`.kicad_sch`)
//! schematic into the open project, or into a new one named after the file
//! when none is open.
//!
//! The drawing becomes a cell of the active library with a schematic view.
//! A symbol RSpice draws no part for becomes a cell of its own, and a block's
//! schematic becomes its cell's schematic view. The directives become project
//! content: the analyses, options and temperature a simulation plan named
//! after the cell, constant parameters its design variables, the drawing's
//! model text and the source program's own cards for the models its parts
//! name a model library of the project, and every file the drawing includes
//! a model library bound in place. Any other card the netlist can carry is a
//! SPICE directive note where its block stood. A card with no project place
//! stays on the sheet as text. Every notice is written to the log.

use rspice_app_state::diagnostics::display_source_path;
mod plan;
mod sheet;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use rspice_design::foreign_schematic::ForeignTitleBlock;
use rspice_design::foreign_schematic::{
    ForeignCard, ForeignCardRole, ForeignLibrary, ForeignNoticeSeverity, ForeignSymbolCell,
    ForeignTool, InstalledForeignLibrary, bind_instances_to_sources, decode_foreign_text,
    foreign_directive_cards, import_foreign_schematic, parse_asc, parse_kicad_sch,
    parse_kicad_sch_at, parse_qsch,
};
use rspice_design::schematic::document::SchematicDocument;
use rspice_design_model::design_management::{DesignManagementCatalog, DrawingSheetTitleFieldId};
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;
use rspice_simulation_contract::run_set::RunSetState;

use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;
use rspice_app_project::workbench::workflows::file_workflow::SchematicLoadOrigin;
use rspice_app_services::io::native_window::{
    FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel,
};
use rspice_app_services::workbench::slots::platform::foreign_import_refusal_in;
use rspice_app_state::diagnostics::{LogSeverity, LogSource};
use rspice_app_state::state::model_library::ModelFileChoice;
use rspice_app_state::state::{Cell, CellViewRef, SchematicState, View, ViewType};
use rspice_app_state::workbench::app_state::import_report::ImportRefusal;

use plan::{ForeignPlan, plan_from_cards};
use sheet::{OwnSheet, StatedSheet, drawing_centre, sheet_for};

/// The file-picker filter and the gesture's name, per source program.
const fn picker(tool: ForeignTool) -> (&'static str, &'static str, &'static str) {
    match tool {
        ForeignTool::Ltspice => ("LTspice Schematic", "asc", "Import LTspice Schematic"),
        ForeignTool::Qspice => ("QSPICE Schematic", "qsch", "Import QSPICE Schematic"),
        ForeignTool::Kicad => ("KiCad Schematic", "kicad_sch", "Import KiCad Schematic"),
    }
}

/// Asks for a schematic file and imports it.
pub(crate) fn import_foreign_schematic_with_dialog(app: &mut RSpiceApp, tool: ForeignTool) {
    let (filter, extension, title) = picker(tool);
    let Some(path) = FileDialog::new()
        .add_filter(filter, &[extension])
        .add_filter("All Files", &["*"])
        .set_title(title)
        .pick_file()
    else {
        return;
    };
    if let Err(error) = import_foreign_schematic_file(app, &path, tool, &mut ask_natively) {
        app.state.report_failure("Schematic not imported", error);
    }
}

/// Asks the plan question in a native dialog. Closing it keeps the plan the
/// project runs, which changes nothing the reader has not agreed to.
fn ask_natively(question: &PlanQuestion) -> PlanAnswer {
    let replace = "Replace";
    let answer = MessageDialog::new()
        .set_level(MessageLevel::Info)
        .set_title(&question.title)
        .set_description(&question.description)
        .set_buttons(MessageButtons::OkCancelCustom(
            replace.to_owned(),
            question.keep.clone(),
        ))
        .show();
    match answer {
        MessageDialogResult::Ok => PlanAnswer::Replace,
        MessageDialogResult::Custom(label) if label == replace => PlanAnswer::Replace,
        _ => PlanAnswer::Keep,
    }
}

/// What an import asks before the drawing's analyses replace the plan the
/// project runs: what would be replaced, and the two ways to answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlanQuestion {
    pub(crate) title: String,
    pub(crate) description: String,
    /// The label of the answer that keeps the active plan.
    pub(crate) keep: String,
}

/// The answer to a [`PlanQuestion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlanAnswer {
    /// The drawing's analyses become the active plan.
    Replace,
    /// The active plan stays; the drawing's analyses are a plan beside it.
    Keep,
}

/// The reason the import cannot run now, if any.
pub(crate) fn foreign_import_refusal(state: &AppState) -> Option<&'static str> {
    foreign_import_refusal_in(&state.model, &state.platform)
}

/// Where the object `id` of `document` stands, with the part to select
/// there; `None` for an object the drawing does not hold.
fn object_place(
    document: &SchematicDocument,
    id: u64,
) -> Option<(rspice_design_model::Point, Option<u64>)> {
    document
        .components
        .iter()
        .find(|component| component.id == id)
        .map(|component| (component.pos, Some(id)))
        .or_else(|| {
            document
                .design_notes
                .iter()
                .find(|note| note.id == id)
                .map(|note| (note.pos, None))
        })
}

/// A drawing and everything under it, imported.
struct ImportedTree {
    document: SchematicDocument,
    /// The paper and title block the drawing states.
    stated: StatedSheet,
    /// Symbol cells, with the schematic of each block and what it states.
    cells: Vec<(ForeignSymbolCell, Option<(SchematicDocument, StatedSheet)>)>,
    cards: Vec<ForeignCard>,
    model_cards: Vec<String>,
    notices: Vec<(ForeignNoticeSeverity, String)>,
    /// What each of the top drawing's own notices, the first of `notices`,
    /// is about in `document`.
    objects: Vec<Option<u64>>,
    /// The top drawing's directive blocks: the note each is drawn as, when
    /// it was drawn, where the block stands, and the text of each of its
    /// cards.
    directive_blocks: Vec<(Option<u64>, rspice_design_model::Point, Vec<String>)>,
}

/// Imports the schematic at `path` into the open project, or into a new one
/// named after the file when none is open, and opens it,
/// saying on the status line what came across and how much did not; when
/// something did not, the Problems page opens on a row for each. Returns
/// that sentence.
///
/// When the project goes on simulating another design, `ask` is asked
/// whether the drawing's analyses replace the active plan.
pub(crate) fn import_foreign_schematic_file(
    app: &mut RSpiceApp,
    path: &Path,
    tool: ForeignTool,
    ask: &mut dyn FnMut(&PlanQuestion) -> PlanAnswer,
) -> Result<String, String> {
    if let Some(refusal) = foreign_import_refusal(&app.state) {
        return Err(format!("The schematic cannot be imported: {refusal}."));
    }
    let source = path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    if !app.state.platform.project_lifecycle.is_open() {
        // As a netlist opened with no project open is: a project named after
        // the file, made only once the file reads as a drawing, so a file
        // that does not leaves the landing as it was.
        read_drawing(tool, path, None)?;
        app.state
            .create_imported_schematic_project(&source)
            .map_err(|refusal| format!("The schematic cannot be imported: {refusal}"))?;
    }
    let library = app
        .state
        .model
        .workspace
        .content
        .active_view
        .library
        .clone();
    let access = InstalledForeignLibrary::for_drawing(tool, path);
    let mut within = HashSet::from([path.to_path_buf()]);
    let mut tree = import_tree(tool, path, None, &access, &library, &mut within, true)?;
    rename_taken_cells(&app.state, &library, &mut tree);
    let mut plan = plan_from_cards(
        std::mem::take(&mut tree.cards),
        tool,
        &tree.document,
        |draft| {
            app.state
                .model
                .sim_setup
                .analysis_draft_validation_error(draft)
        },
    );
    plan.options.source_simulator = match tool {
        ForeignTool::Ltspice => rspice_simulation_contract::options::SourceSimulator::Ltspice,
        ForeignTool::Qspice => rspice_simulation_contract::options::SourceSimulator::Qspice,
        ForeignTool::Kicad => rspice_simulation_contract::options::SourceSimulator::Native,
    };
    // KiCad simulates with ngspice; its drawing runs as ngspice runs it.
    if tool == ForeignTool::Kicad {
        plan.options.compatibility =
            rspice_simulation_contract::options::SimulationCompatibility::Ngspice;
    }
    let mut notices = std::mem::take(&mut tree.notices);
    notices.extend(
        plan.notices
            .drain(..)
            .map(|notice| (ForeignNoticeSeverity::Notice, notice)),
    );
    // Words left out of a card did not come across, as a card nothing runs
    // did not: both are counted and listed in Problems.
    notices.extend(
        plan.dropped
            .drain(..)
            .map(|dropped| (ForeignNoticeSeverity::Refusal, dropped)),
    );

    let mut includes = resolve_includes(&access, &mut plan, &mut notices);
    bind_model_files(&mut tree, &library, &mut includes);
    draw_directive_notes(&mut tree, &mut plan, &mut notices);
    note_cards_with_no_place(&plan, &mut notices);

    let mut own_sheets = add_symbol_cells(&mut app.state, &library, &mut tree.cells)?;
    let top_sheet = sheet_for(&app.state.model, &mut tree.document, &tree.stated);
    let parts = tree.document.components.len();
    let centre = drawing_centre(&app.state.model, &tree.document);
    // Where each of the drawing's own notices leads: the part it names, or
    // the note standing where a part was left out.
    let places = tree
        .objects
        .iter()
        .map(|object| object.and_then(|id| object_place(&tree.document, id)))
        .collect::<Vec<_>>();
    // The drawing opens framed whole, its lettering with it, as a file
    // opened is.
    let mut schematic = SchematicState::from_document(std::mem::take(&mut tree.document));
    schematic.session.editor.needs_fit = true;
    let reference = app.state.import_loaded_schematic_as_cell_view(
        schematic,
        SchematicLoadOrigin::PersistentPath(path),
    )?;
    own_sheets.extend(top_sheet.map(|sheet| (reference.clone(), sheet)));
    give_own_sheets(
        &mut app.state,
        own_sheets,
        tree.stated.title_block.as_ref(),
        &mut notices,
    );
    let adopted = adopt_as_top_cell(&mut app.state, &reference);
    let model_files = add_model_libraries(
        &mut app.state,
        &reference.cell,
        model_cards(&plan, &tree.model_cards),
        &includes,
        &mut notices,
    );
    let asking = (!adopted).then(|| Asking {
        title: format!("Import {} Schematic", tool.label()),
        source: &source,
        drawing: &reference,
        ask,
    });
    let (plan, replaced) = commit_plan(
        app,
        &reference.cell,
        &plan,
        model_files,
        asking,
        &mut notices,
    );
    if !adopted {
        simulate_on_replace(&mut app.state, &reference, replaced, &mut notices);
    }

    let refusals = notices
        .iter()
        .enumerate()
        .filter(|(_, (severity, _))| *severity == ForeignNoticeSeverity::Refusal)
        .map(|(index, (_, message))| {
            let (at, component) = places
                .get(index)
                .copied()
                .flatten()
                .unwrap_or((centre, None));
            ImportRefusal {
                message: message.clone(),
                at,
                component,
            }
        })
        .collect::<Vec<_>>();
    for (severity, message) in &notices {
        let severity = match severity {
            ForeignNoticeSeverity::Notice => LogSeverity::Info,
            ForeignNoticeSeverity::Refusal => LogSeverity::Warning,
        };
        app.state
            .record(severity, LogSource::Studio, message.clone());
    }
    let facts = app.state.slot_facts();
    app.state
        .model
        .publish_import_refusals(&reference, &source, &refusals, facts);
    let summary = import_summary(
        &format!("{} schematic {source}", tool.label()),
        &reference,
        parts,
        plan.as_deref(),
        refusals.len(),
    );
    app.state
        .record(LogSeverity::Info, LogSource::Studio, summary.clone());
    app.state.prompt(summary.clone());
    if !refusals.is_empty() {
        app.state.workbench.show_problem_findings();
    }
    app.invalidate_simulation_preflight();
    Ok(summary)
}

/// What an import says it did: the drawing and the plan that came across,
/// and how much did not, which the Problems page lists.
fn import_summary(
    source: &str,
    reference: &CellViewRef,
    parts: usize,
    plan: Option<&str>,
    refusals: usize,
) -> String {
    use rspice_ui_kit::accessibility::counted;

    let mut summary = format!(
        "Imported {source} as {}: {}",
        reference.display_path(),
        counted(parts, "part", "parts")
    );
    if let Some(plan) = plan {
        summary.push_str("; ");
        summary.push_str(plan);
    }
    summary.push('.');
    if refusals > 0 {
        summary.push_str(&format!(
            " {} did not come across; Problems lists {}.",
            counted(refusals, "item", "items"),
            if refusals == 1 { "it" } else { "them" }
        ));
    }
    summary
}

/// Reads the drawing at `path`; a KiCad sheet as the copy at hierarchical
/// path `sheet_path` shows it, when it is one.
fn read_drawing(
    tool: ForeignTool,
    path: &Path,
    sheet_path: Option<&str>,
) -> Result<rspice_design::foreign_schematic::ForeignSchematic, String> {
    let bytes = std::fs::read(path)
        .map_err(|error| format!("{} cannot be read: {error}", path.display()))?;
    match (tool, sheet_path) {
        (ForeignTool::Ltspice, _) => parse_asc(&decode_foreign_text(&bytes)),
        (ForeignTool::Qspice, _) => parse_qsch(&bytes),
        (ForeignTool::Kicad, None) => parse_kicad_sch(&decode_foreign_text(&bytes)),
        (ForeignTool::Kicad, Some(sheet)) => {
            parse_kicad_sch_at(&decode_foreign_text(&bytes), sheet)
        }
    }
    .map_err(|error| {
        format!(
            "{} is not a {} schematic: {error}",
            path.display(),
            tool.label()
        )
    })
}

/// Imports a drawing and, depth first, the schematic of every block it
/// places, `within` holding the drawings it is inside, which it does not
/// place again. A block's own model text, parameters and includes come with
/// it; its analyses do not, as the source program ignores them too. A
/// KiCad sheet is read as its first copy, at `sheet_path`, shows it.
fn import_tree(
    tool: ForeignTool,
    path: &Path,
    sheet_path: Option<&str>,
    access: &InstalledForeignLibrary,
    library: &str,
    within: &mut HashSet<PathBuf>,
    top: bool,
) -> Result<ImportedTree, String> {
    let drawing = read_drawing(tool, path, sheet_path)?;
    let imported = import_foreign_schematic(&drawing, library, access);
    let stated = StatedSheet {
        paper: drawing.paper,
        title_block: drawing.title_block,
    };
    let mut cards = foreign_directive_cards(&imported.directives);
    if !top {
        cards.retain(|card| {
            matches!(
                card.role,
                ForeignCardRole::ModelText | ForeignCardRole::Parameter | ForeignCardRole::Include
            )
        });
    }
    let directive_blocks = if top {
        imported
            .directives
            .iter()
            .map(|directive| {
                let cards = foreign_directive_cards(std::slice::from_ref(directive));
                (
                    directive.note,
                    directive.position,
                    cards.into_iter().map(|card| card.text).collect(),
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut tree = ImportedTree {
        document: imported.document,
        stated,
        cells: Vec::new(),
        cards,
        directive_blocks,
        model_cards: imported.model_cards,
        objects: imported
            .notices
            .iter()
            .map(|notice| notice.object)
            .collect(),
        notices: imported
            .notices
            .into_iter()
            .map(|notice| (notice.severity, notice.message))
            .collect(),
    };
    for cell in imported.cells {
        let schematic = match &cell.schematic {
            Some(block) if within.insert(block.clone()) => {
                let child = import_tree(
                    tool,
                    block,
                    cell.sheet_paths.first().map(|(_, path)| path.as_str()),
                    &access.for_another_drawing(block),
                    library,
                    within,
                    false,
                );
                within.remove(block);
                let child = child?;
                tree.notices
                    .extend(copies_named_by_path(tool, block, &cell));
                tree.cards.extend(child.cards);
                tree.model_cards.extend(child.model_cards);
                tree.notices.extend(child.notices);
                tree.cells.extend(child.cells);
                let mut document = child.document;
                cell.order_block_ports(&mut document);
                Some((document, child.stated))
            }
            _ => None,
        };
        tree.cells.push((cell, schematic));
    }
    Ok(tree)
}

/// What RSpice calls the parts of each further copy of a KiCad sheet that
/// KiCad letters otherwise: one cell holds the sheet, lettered as its first
/// copy is, and a part of another copy is named by that copy's path, as a
/// part inside any block placed twice is.
fn copies_named_by_path(
    tool: ForeignTool,
    block: &Path,
    cell: &ForeignSymbolCell,
) -> Vec<(ForeignNoticeSeverity, String)> {
    let designators = |path: &str| {
        read_drawing(tool, block, Some(path))
            .map(|drawing| {
                drawing
                    .symbols
                    .iter()
                    .map(|symbol| symbol.attribute("InstName").unwrap_or_default().to_owned())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let Some(((_, first), others)) = cell.sheet_paths.split_first() else {
        return Vec::new();
    };
    let lettered = designators(first);
    let file = block
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    others
        .iter()
        .filter_map(|(copy, path)| {
            let (ours, theirs): (Vec<_>, Vec<_>) = lettered
                .iter()
                .zip(designators(path))
                .filter(|(ours, theirs)| **ours != *theirs && !ours.starts_with('#'))
                .map(|(ours, theirs)| (format!("{copy}/{ours}"), theirs))
                .unzip();
            (!ours.is_empty()).then(|| {
                (
                    ForeignNoticeSeverity::Notice,
                    format!(
                        "Sheet {copy} places {file} again, so RSpice names its parts {}, where KiCad letters {}.",
                        ours.join(", "),
                        theirs.join(", ")
                    ),
                )
            })
        })
        .collect()
}

/// Gives each imported cell a name its library does not hold yet, and
/// points every placed instance of it at that name.
fn rename_taken_cells(state: &AppState, library: &str, tree: &mut ImportedTree) {
    let Some(existing) = state.model.library_manager.get_library(library) else {
        return;
    };
    let mut taken = existing
        .cells
        .values()
        .map(|cell| cell.name.to_ascii_lowercase())
        .collect::<HashSet<_>>();
    let mut renamed = BTreeMap::new();
    let mut unique = Vec::new();
    for (cell, schematic) in std::mem::take(&mut tree.cells) {
        if unique
            .iter()
            .any(|(kept, _): &(ForeignSymbolCell, _)| kept.cell.eq_ignore_ascii_case(&cell.cell))
        {
            continue;
        }
        let mut name = cell.cell.clone();
        let mut suffix = 2;
        while !taken.insert(name.to_ascii_lowercase()) {
            name = format!("{}_{suffix}", cell.cell);
            suffix += 1;
        }
        if name != cell.cell {
            renamed.insert(cell.cell.clone(), name.clone());
        }
        let mut cell = cell;
        cell.cell = name;
        unique.push((cell, schematic));
    }
    let rebind = |document: &mut SchematicDocument| {
        for component in &mut document.components {
            if let Some(binding) = component.library_cell.as_mut()
                && binding.library == library
                && let Some(name) = renamed.get(&binding.cell)
            {
                binding.cell.clone_from(name);
            }
        }
    };
    rebind(&mut tree.document);
    for (_, schematic) in &mut unique {
        if let Some((document, _)) = schematic.as_mut() {
            rebind(document);
        }
    }
    tree.cells = unique;
}

/// The model files the drawing's `.include` and `.lib` cards name, found
/// where the source program looks. A file not found, or one only its vendor
/// can read, leaves its card on the sheet.
/// Binds each cell whose model an included file defines to that file, so
/// the cell runs through a `spice` view over it, and adds every cell's file
/// to the files the project binds as model libraries. A file is named as
/// the model library that reads it names it, so the two agree.
fn bind_model_files(
    tree: &mut ImportedTree,
    library: &str,
    includes: &mut Vec<(PathBuf, Option<String>)>,
) {
    // Each file is bound once, however many cards and parts name it: a
    // second binding of it changes nothing and is refused as such.
    for (path, _) in includes.iter_mut() {
        if let Ok(canonical) = std::fs::canonicalize(&*path) {
            *path = canonical;
        }
    }
    let mut seen = HashSet::new();
    includes.retain(|file| seen.insert(file.clone()));
    let files = includes
        .iter()
        .filter_map(|(path, section)| {
            let bytes = std::fs::read(path).ok()?;
            Some((
                path.clone(),
                section.clone(),
                String::from_utf8_lossy(&bytes).into_owned(),
            ))
        })
        .collect::<Vec<_>>();
    for (cell, _) in &mut tree.cells {
        cell.find_source(&files);
        if let Some(source) = cell.source.as_mut() {
            if let Ok(path) = std::fs::canonicalize(&source.path) {
                source.path = path;
            }
            let file = (source.path.clone(), source.section.clone());
            if seen.insert(file.clone()) {
                includes.push(file);
            }
        }
    }
    let cells = tree
        .cells
        .iter()
        .map(|(cell, _)| cell.clone())
        .collect::<Vec<_>>();
    bind_instances_to_sources(&mut tree.document, library, &cells);
    for (document, _) in tree
        .cells
        .iter_mut()
        .filter_map(|(_, block)| block.as_mut())
    {
        bind_instances_to_sources(document, library, &cells);
    }
}

fn resolve_includes(
    access: &InstalledForeignLibrary,
    plan: &mut ForeignPlan,
    notices: &mut Vec<(ForeignNoticeSeverity, String)>,
) -> Vec<(PathBuf, Option<String>)> {
    let mut found = Vec::new();
    for card in std::mem::take(&mut plan.includes) {
        let Some(file) = card.tokens.get(1) else {
            plan.kept.push((card, "it names no file".to_owned()));
            continue;
        };
        match access.model_file(file) {
            Some(model) if model.encrypted => {
                notices.push((
                    ForeignNoticeSeverity::Refusal,
                    format!(
                        "\u{201c}{}\u{201d} is encrypted, so only its vendor's simulator can read it; the models it holds are unresolved.",
                        model.path.display()
                    ),
                ));
                plan.kept
                    .push((card, "the file it names is encrypted".to_owned()));
            }
            Some(model) => {
                let section = (card.keyword() == ".lib")
                    .then(|| card.tokens.get(2).cloned())
                    .flatten();
                found.push((model.path, section));
            }
            None => {
                notices.push((
                    ForeignNoticeSeverity::Refusal,
                    format!(
                        "\u{201c}{file}\u{201d} was not found beside the schematic or in the source program's library; the models it holds are unresolved."
                    ),
                ));
                plan.kept
                    .push((card, "the file it names was not found".to_owned()));
            }
        }
    }
    found
}

/// Makes each directive block of the drawing a SPICE directive note of the
/// cards the netlist carries that no project place took, so editing the
/// note on the sheet edits what runs, as editing the block did in the source
/// program. A carried card belongs to the block standing where it was drawn,
/// so a card the plan rewrote, as a steady-state option with no transient to
/// hold it, stays with its block; a block the drawing could not draw gets a
/// note of its own there. Cards the plan or the model libraries took leave
/// the sheet, which would otherwise show a second, inert copy of them. Cards
/// nothing runs stay as plain text, below the directive's lines. A card no
/// note can hold, or no block stands for, did not come across, and the log
/// says why.
fn draw_directive_notes(
    tree: &mut ImportedTree,
    plan: &mut ForeignPlan,
    notices: &mut Vec<(ForeignNoticeSeverity, String)>,
) {
    use rspice_design::schematic::design_note::{
        DesignNote, DesignNoteKind, lettered_note_line_advance, normalize_design_note_text,
        validate_kind_text,
    };
    use rspice_design::schematic::identity::SchematicIdentity;

    let first_line = |card: &ForeignCard| card.text.lines().next().unwrap_or_default().to_owned();
    let did_not_come_across = |card: &ForeignCard, error: &dyn std::fmt::Display| {
        (
            ForeignNoticeSeverity::Refusal,
            format!("`{}` did not come across: {error}", first_line(card)),
        )
    };
    let mut identity = SchematicIdentity::with_cursor(
        tree.document
            .design_notes
            .iter()
            .map(|note| note.id)
            .max()
            .unwrap_or(0)
            + 1,
    );
    for (drawn, position, texts) in &tree.directive_blocks {
        let (carried, others): (Vec<_>, Vec<_>) = std::mem::take(&mut plan.directive_cards)
            .into_iter()
            .partition(|card| card.position == *position);
        plan.directive_cards = others;
        let kept = plan
            .kept
            .iter()
            .filter(|(card, _)| card.position == *position && texts.contains(&card.text))
            .map(|(card, _)| card.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let mut carried_cards = Vec::new();
        for card in carried {
            match normalize_design_note_text(&card.text)
                .and_then(|text| validate_kind_text(DesignNoteKind::SpiceDirective, &text))
            {
                Ok(()) => carried_cards.push(card),
                Err(error) => notices.push(did_not_come_across(&card, &error)),
            }
        }
        let notes = &mut tree.document.design_notes;
        let index = drawn.and_then(|id| notes.iter().position(|note| note.id == id));
        if carried_cards.is_empty() {
            match index {
                Some(index) if kept.is_empty() => {
                    notes.remove(index);
                }
                Some(index) => {
                    let _ = notes[index].update(DesignNoteKind::PlainText, kept);
                }
                None => {}
            }
            continue;
        }
        let directive = carried_cards
            .iter()
            .map(|card| card.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let written = match index {
            Some(index) => notes[index]
                .update(DesignNoteKind::SpiceDirective, directive.clone())
                .map(|()| index),
            None => {
                let id = identity.allocate(&tree.document);
                DesignNote::new(
                    id,
                    *position,
                    DesignNoteKind::SpiceDirective,
                    directive.clone(),
                )
                .map(|note| {
                    tree.document.design_notes.push(note);
                    tree.document.design_notes.len() - 1
                })
            }
        };
        let index = match written {
            Ok(index) => index,
            Err(error) => {
                notices.extend(
                    carried_cards
                        .iter()
                        .map(|card| did_not_come_across(card, &error)),
                );
                continue;
            }
        };
        for card in &carried_cards {
            notices.push((
                ForeignNoticeSeverity::Notice,
                format!(
                    "`{}` runs from the SPICE directive on the sheet.",
                    first_line(card)
                ),
            ));
        }
        if kept.is_empty() {
            continue;
        }
        let mut plain = tree.document.design_notes[index].clone();
        let advance = lettered_note_line_advance(plain.text_size_percent);
        let lines = directive.lines().count() as f32;
        plain.pos.y += (advance * lines).round() as i32;
        plain.id = identity.allocate(&tree.document);
        if plain.update(DesignNoteKind::PlainText, kept).is_ok() {
            tree.document.design_notes.push(plain);
        }
    }
    // A carried card stands with a block of the drawing; one that does not
    // is said not to have come across rather than lost.
    for card in std::mem::take(&mut plan.directive_cards) {
        notices.push(did_not_come_across(
            &card,
            &"it has no directive block on the sheet to go on.",
        ));
    }
}

/// Says which cards found no project place: the sheet shows them as text,
/// but nothing runs them, so each is one of what did not come across.
fn note_cards_with_no_place(
    plan: &ForeignPlan,
    notices: &mut Vec<(ForeignNoticeSeverity, String)>,
) {
    for (card, reason) in &plan.kept {
        let first = card.text.lines().next().unwrap_or_default().trim();
        // A control block is named by the lines that open and close it.
        let named = match (card.role, card.text.lines().last()) {
            (ForeignCardRole::Control, Some(last)) if last.trim() != first => {
                format!("{first} … {}", last.trim())
            }
            _ => first.to_owned(),
        };
        notices.push((
            ForeignNoticeSeverity::Refusal,
            format!("`{named}` stays on the sheet as text: {reason}."),
        ));
    }
}

/// Adds the symbol cells, and each block's schematic, to the library, each
/// schematic placed on its sheet. Returns the sheets the schematics need
/// in place of the project's.
fn add_symbol_cells(
    state: &mut AppState,
    library: &str,
    cells: &mut Vec<(ForeignSymbolCell, Option<(SchematicDocument, StatedSheet)>)>,
) -> Result<Vec<(CellViewRef, OwnSheet)>, String> {
    let Some((first, _)) = cells.first() else {
        return Ok(Vec::new());
    };
    let first = first.cell.clone();
    let mut candidate = state.model.library_manager.clone();
    let mut edit = candidate
        .edit_library(library)
        .ok_or_else(|| format!("library \u{201c}{library}\u{201d} is not in this project"))?;
    let mut blocks = Vec::new();
    for (cell, schematic) in cells.drain(..) {
        let mut entry = Cell::new(&cell.cell);
        let mut symbol = View::new("symbol", ViewType::Symbol);
        cell.symbol.store_in_view(&mut symbol)?;
        entry.add_view(symbol);
        if let (Some(source), Some(model)) = (&cell.source, &cell.model) {
            entry.add_view(spice_view(&cell, source, model)?);
        }
        if let Some((document, stated)) = schematic {
            entry.add_view(View::new("schematic", ViewType::Schematic));
            blocks.push((
                CellViewRef::new(library, &cell.cell, "schematic"),
                document,
                stated,
            ));
        }
        edit.add_cell(entry);
    }
    let mutation = state.model.preflight_project_library_mutation(
        rspice_app_state::state::ProjectLibraryMutation::CreateCell {
            library: library.to_owned(),
            cell: first,
        },
    )?;
    state.model.library_manager = candidate;
    let mut own_sheets = Vec::new();
    for (reference, mut document, stated) in blocks {
        if let Some(sheet) = sheet_for(&state.model, &mut document, &stated) {
            own_sheets.push((reference.clone(), sheet));
        }
        let mut schematic = SchematicState::from_document(document);
        schematic.session.is_dirty = true;
        schematic.session.editor.snap_engine = state.design.schematic_snap.clone();
        schematic.reconcile_grid_pitch_runtime();
        state
            .model
            .workspace
            .insert_schematic_editor(reference.key(), schematic);
    }
    state.model.publish_project_library_mutation(mutation);
    Ok(own_sheets)
}

/// Gives each schematic too large for the project's sheet its own, and each
/// that states its paper that paper and its title, as one project
/// transaction. The revision, date and organization of `title_block` are the
/// project's, which take them where it has none of its own.
fn give_own_sheets(
    state: &mut AppState,
    sheets: Vec<(CellViewRef, OwnSheet)>,
    title_block: Option<&ForeignTitleBlock>,
    notices: &mut Vec<(ForeignNoticeSeverity, String)>,
) {
    if sheets.is_empty() {
        return;
    }
    let before = (*state.model.workspace.content.design_management).clone();
    let mut candidate = before.clone();
    if let Some(block) = title_block {
        take_title_block_values(&mut candidate, block, notices);
    }
    let mut given = Vec::new();
    for (
        reference,
        OwnSheet {
            format,
            objects,
            stated_title,
        },
    ) in sheets
    {
        let key = reference.key();
        let label = format!(
            "{} {}",
            format.authored_size.label(),
            format.orientation.label()
        );
        let outcome = candidate
            .bootstrap_for_cell_view(&key, "Sheet 1", objects)
            .and_then(|sheet| {
                let catalog = candidate.sheet_catalog_mut(&key).ok_or_else(|| {
                    rspice_design_model::design_management::DesignManagementError::MissingReference {
                        domain: "sheet catalog",
                        identity: key.clone(),
                    }
                })?;
                // The new size keeps the sheet's own title fields, and the
                // title the drawing states.
                let (revision, mut format) =
                    catalog.find(sheet).map_or((0, format.clone()), |held| {
                        (
                            held.revision(),
                            format.with_target_sheet_title_fields(held.page_format()),
                        )
                    });
                if let Some(title) = stated_title.as_ref().filter(|title| !title.is_empty())
                    && let Some(field) = format
                        .title_block
                        .fields
                        .get_mut(&DrawingSheetTitleFieldId::SheetTitle)
                {
                    field.value.clone_from(title);
                }
                catalog.update_sheet_page_format(sheet, revision, format)
            });
        match outcome {
            Ok(_) if stated_title.is_some() => given.push(format!(
                "{} is drawn on {label}, the paper its drawing states.",
                reference.display_path()
            )),
            Ok(_) => given.push(format!(
                "{} is drawn on {label}: the project's sheet does not hold it.",
                reference.display_path()
            )),
            Err(error) => notices.push((
                ForeignNoticeSeverity::Notice,
                format!(
                    "{} keeps the project's sheet, which does not hold it: {error}.",
                    reference.display_path()
                ),
            )),
        }
    }
    match state
        .model
        .commit_sheet_catalog("import drawing sheets", before, candidate)
    {
        Ok(()) => notices.extend(
            given
                .into_iter()
                .map(|message| (ForeignNoticeSeverity::Notice, message)),
        ),
        Err(error) => notices.push((
            ForeignNoticeSeverity::Notice,
            format!(
                "The imported drawings keep the project's sheet, which does not hold them: {error}."
            ),
        )),
    }
}

/// Gives the project the revision, date and organization a source drawing's
/// title block states where it has none of its own. A value the project's
/// own stands in for, a date RSpice cannot read and the block's comments,
/// which RSpice's block has no lines for, did not come across.
fn take_title_block_values(
    candidate: &mut DesignManagementCatalog,
    block: &ForeignTitleBlock,
    notices: &mut Vec<(ForeignNoticeSeverity, String)>,
) {
    let mut settings = candidate.drawing_sheet_settings().clone();
    let mut kept = Vec::new();
    let mut refuse = |message: String| notices.push((ForeignNoticeSeverity::Refusal, message));
    let revision = block.revision.trim();
    if !revision.is_empty() && revision != settings.document_control.revision {
        let mut control = settings.document_control.clone();
        control.revision = revision.to_owned();
        if !settings.document_control.revision.is_empty() {
            kept.push(format!("revision {revision}"));
        } else if control.validate().is_ok() {
            settings.document_control = control;
        } else {
            refuse(format!(
                "The title block's revision {revision} did not come across: it is longer than a revision index."
            ));
        }
    }
    let date = block.date.trim();
    if !date.is_empty() {
        let mut control = settings.document_control.clone();
        control.revision_date_utc = iso_date(date).unwrap_or_default();
        if control.revision_date_utc.is_empty() || control.validate().is_err() {
            refuse(format!(
                "The title block's date \u{201c}{date}\u{201d} did not come across: RSpice dates a document YYYY-MM-DD."
            ));
        } else if settings.document_control.revision_date_utc.is_empty() {
            settings.document_control = control;
        } else if settings.document_control.revision_date_utc != control.revision_date_utc {
            kept.push(format!("date {date}"));
        }
    }
    let company = block.company.trim();
    if !company.is_empty() {
        let held = settings
            .title_block_field_values
            .entry(DrawingSheetTitleFieldId::Organization)
            .or_default();
        if held.trim().is_empty() {
            company.clone_into(held);
        } else if held != company {
            kept.push(format!("company {company}"));
        }
    }
    if !kept.is_empty() {
        refuse(format!(
            "The title block's {} did not come across: the project keeps its own.",
            kept.join(", ")
        ));
    }
    if block
        .comments
        .iter()
        .any(|(_, text)| !text.trim().is_empty())
    {
        refuse(
            "The title block's comments did not come across: RSpice's title block has no comment lines."
                .to_owned(),
        );
    }
    if settings != *candidate.drawing_sheet_settings() {
        let revision = candidate.revision();
        if let Err(error) = candidate.update_drawing_sheet_settings(revision, settings) {
            refuse(format!(
                "The title block's revision, date and company did not come across: {error}."
            ));
        }
    }
}

/// A date as RSpice writes one, `YYYY-MM-DD`, from KiCad's: already so, or
/// lettered with the month's name, as `Sun 22 Mar 2015`.
fn iso_date(text: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let words = text
        .split(|c: char| c.is_whitespace() || c == ',' || c == '.')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    if let [word] = words.as_slice()
        && let [year, month, day] = word.split('-').collect::<Vec<_>>()[..]
    {
        let number = |text: &str| text.parse::<u32>().ok();
        return Some(format!(
            "{:04}-{:02}-{:02}",
            number(year)?,
            number(month)?,
            number(day)?
        ));
    }
    let month = words.iter().find_map(|word| {
        let word = word.to_ascii_lowercase();
        MONTHS
            .iter()
            .position(|month| word.starts_with(month))
            .map(|index| index + 1)
    })?;
    let numbers = words
        .iter()
        .filter_map(|word| word.parse::<u32>().ok())
        .collect::<Vec<_>>();
    let year = numbers.iter().find(|number| **number >= 1000)?;
    let day = numbers.iter().find(|number| (1..=31).contains(*number))?;
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

/// The executable view of a cell whose model a file defines: the file, the
/// model it names, its ports in instance-line order and, for a device letter
/// other than `X`, its instance line.
fn spice_view(
    cell: &ForeignSymbolCell,
    source: &rspice_design::foreign_schematic::ForeignModelSource,
    model: &str,
) -> Result<View, String> {
    let mut view = View::new("spice", ViewType::Spice).with_path(source.path.clone());
    let ports = serde_json::to_string(
        &cell
            .ports
            .iter()
            .map(|port| port.name.as_str())
            .collect::<Vec<_>>(),
    )
    .map_err(|error| format!("the ports of cell {} cannot be stated: {error}", cell.cell))?;
    view.metadata.insert("netlist.ports".to_owned(), ports);
    view.metadata
        .insert("netlist.model".to_owned(), model.to_owned());
    if let Some(template) = &cell.template {
        view.metadata
            .insert("netlist.template".to_owned(), template.clone());
    }
    Ok(view)
}

/// A project whose top cell draws nothing simulates the imported cell; any
/// other keeps its top cell until the plan question is answered. Says
/// whether the project now simulates the imported cell.
fn adopt_as_top_cell(state: &mut AppState, reference: &CellViewRef) -> bool {
    let content = &state.model.workspace.content;
    let top_is_empty = state
        .model
        .workspace
        .simulation_root_schematic(&content.active_view, &state.model.schematic)
        .is_none_or(|schematic| schematic.design.document().components.is_empty());
    if content.configuration_sets.active().is_none() && top_is_empty {
        let project = &mut state.model.workspace.content.project;
        project.root_library.clone_from(&reference.library);
        project.top_cell.clone_from(&reference.cell);
        project.top_view.clone_from(&reference.view);
        true
    } else {
        false
    }
}

/// After the plan question, for a drawing the project did not adopt: a
/// replaced plan simulates the imported cell, which becomes the project's
/// top cell, as an ADE test runs the design it names; a kept one leaves the
/// project on its design, and the log says how to simulate the import.
fn simulate_on_replace(
    state: &mut AppState,
    reference: &CellViewRef,
    replaced: bool,
    notices: &mut Vec<(ForeignNoticeSeverity, String)>,
) {
    let top = state.model.workspace.content.simulation_root_reference();
    if !replaced {
        notices.push((
            ForeignNoticeSeverity::Notice,
            format!(
                "The project simulates {}; make {} its top cell to simulate the imported schematic.",
                top.display_path(),
                reference.display_path()
            ),
        ));
        return;
    }
    if let Err(error) = state
        .model
        .set_project_top(&reference.library, &reference.cell)
    {
        notices.push((
            ForeignNoticeSeverity::Refusal,
            format!(
                "The project still simulates {}: {} could not become its top cell: {error}",
                top.display_path(),
                reference.display_path()
            ),
        ));
    }
}

/// The model-library text: the drawing's own model cards and parameter
/// expressions, then the source program's cards for the models its parts
/// name.
fn model_cards(plan: &ForeignPlan, library_cards: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    plan.model_text
        .iter()
        .chain(library_cards)
        .filter(|card| seen.insert(card.to_ascii_lowercase()))
        .cloned()
        .collect()
}

/// The model library whose text holds `card` word for word, on lines of its
/// own.
fn library_holding(state: &AppState, card: &str) -> Option<String> {
    let card = format!("\n{card}\n");
    state
        .model
        .model_library_manager
        .libraries_sorted()
        .into_iter()
        .find(|library| {
            library.source_contents.iter().any(|source| {
                format!("\n{}\n", String::from_utf8_lossy(&source.bytes)).contains(&card)
            })
        })
        .map(|library| library.name.clone())
}

/// Adds the drawing's model text as a model file of the project and each
/// included file as a model file read in place, and returns what a test
/// running the drawing reads of each: the file, with the section the drawing
/// names of it where it names one. Every test reads every model file of the
/// project unless it has turned the file off. A card a file already holds is
/// read from that file rather than written a second time.
fn add_model_libraries(
    state: &mut AppState,
    cell: &str,
    cards: Vec<String>,
    includes: &[(PathBuf, Option<String>)],
    notices: &mut Vec<(ForeignNoticeSeverity, String)>,
) -> Vec<ModelFileChoice> {
    use rspice_app_state::workbench::app_state::design_history::publish_model_library_candidate;

    let mut libraries = Vec::new();
    let mut text = String::new();
    for card in &cards {
        match library_holding(state, card) {
            Some(library) => libraries.push(library),
            None => {
                text.push_str(card);
                text.push('\n');
            }
        }
    }
    if !text.is_empty() {
        let file = format!("{cell}.lib");
        let mut candidate = state.model.model_library_manager.clone();
        let loaded = candidate
            .load_library_bundle_from_root(
                &file,
                &file,
                vec![(file.clone(), text.into_bytes())],
                None,
            )
            .and_then(|name| {
                publish_model_library_candidate(
                    &mut state.model,
                    candidate,
                    &name,
                    format!("import the model text of schematic {cell}"),
                )
                .map(|_| name)
            });
        match loaded {
            Ok(name) => {
                notices.push((
                    ForeignNoticeSeverity::Notice,
                    format!("The schematic's model text is the project's model file \u{201c}{name}\u{201d}."),
                ));
                libraries.push(name);
            }
            Err(error) => notices.push((
                ForeignNoticeSeverity::Refusal,
                format!("The schematic's model text could not be added as a model file: {error}"),
            )),
        }
    }
    let mut sections = BTreeMap::<String, String>::new();
    for (path, section) in includes {
        let mut candidate = state.model.model_library_manager.clone();
        let loaded = candidate
            .load_library_file(path, section.as_deref())
            .and_then(|name| {
                publish_model_library_candidate(
                    &mut state.model,
                    candidate,
                    &name,
                    format!("bind {} for schematic {cell}", path.display()),
                )
                .map(|_| name)
            });
        match loaded {
            Ok(name) => {
                if let Some(section) = section {
                    sections.insert(name.to_ascii_lowercase(), section.clone());
                }
                libraries.push(name);
            }
            Err(error) if error.contains("already exists") => {
                libraries.extend(
                    state
                        .model
                        .model_library_manager
                        .libraries_sorted()
                        .into_iter()
                        .find(|library| library.root_path.as_deref() == Some(path.as_path()))
                        .map(|library| library.name.clone()),
                );
            }
            Err(error) => notices.push((
                ForeignNoticeSeverity::Refusal,
                format!(
                    "{} could not be added as a model file: {error}",
                    display_source_path(path)
                ),
            )),
        }
    }
    let mut seen = HashSet::new();
    libraries
        .into_iter()
        .filter(|name| seen.insert(name.to_ascii_lowercase()))
        .map(|name| ModelFileChoice {
            sections: sections
                .get(&name.to_ascii_lowercase())
                .cloned()
                .into_iter()
                .collect(),
            file: name,
            enabled: true,
        })
        .collect()
}

/// A drawing with no analysis leaves the active test's analyses as they are,
/// but a run of that test still has to read the models the drawing's parts
/// name, so a file of the drawing's that the test has turned off is turned on,
/// and a file it holds no choice for is read at the section the drawing names.
fn read_in_active_test(
    app: &mut RSpiceApp,
    files: Vec<ModelFileChoice>,
    notices: &mut Vec<(ForeignNoticeSeverity, String)>,
) {
    let mut candidate = app.state.model.sim_setup.clone();
    let mut turned_on = false;
    for file in files {
        match candidate
            .model_file_choices
            .iter_mut()
            .find(|choice| choice.file.eq_ignore_ascii_case(&file.file))
        {
            Some(choice) if !choice.enabled => {
                choice.enabled = true;
                turned_on = true;
            }
            Some(_) => {}
            None if !file.sections.is_empty() => {
                candidate.model_file_choices.push(file);
                turned_on = true;
            }
            None => {}
        }
    }
    if !turned_on {
        return;
    }
    match candidate
        .commit_active_plan_configuration_change("The test reads the schematic's model files.")
    {
        Ok(_) => app.state.model.sim_setup = candidate,
        Err(error) => notices.push((
            ForeignNoticeSeverity::Refusal,
            format!("The active test could not read the schematic's model files: {error}"),
        )),
    }
}

/// Whom an import asks before its analyses replace the active plan, and
/// what it names in the question.
struct Asking<'a> {
    /// The gesture's name, the question's title.
    title: String,
    /// The file imported, as the question names it.
    source: &'a str,
    /// The imported cell, which a replaced plan simulates.
    drawing: &'a CellViewRef,
    ask: &'a mut dyn FnMut(&PlanQuestion) -> PlanAnswer,
}

/// Activates a simulation plan named after the cell holding the drawing's
/// analyses, options, temperature, design variables, run-set axes and
/// measurements. A drawing with no analysis leaves the active plan as it is.
/// With `asking`, the active plan is replaced only when the answer says so;
/// otherwise the drawing's plan joins the project beside it. Returns what the
/// import's summary says of the plan, if it made one, and whether the
/// answer replaced the active plan.
fn commit_plan(
    app: &mut RSpiceApp,
    cell: &str,
    plan: &ForeignPlan,
    model_files: Vec<ModelFileChoice>,
    asking: Option<Asking<'_>>,
    notices: &mut Vec<(ForeignNoticeSeverity, String)>,
) -> (Option<String>, bool) {
    let mut analyses = rspice_simulation_contract::plan_model::SimulationPlan::empty();
    for (card, draft) in &plan.analyses {
        let id = rspice_vocabulary::product::AnalysisInstanceId::new();
        let position = analyses.instances().len();
        if let Err(error) = analyses.insert_draft_with_id(id, draft.clone(), true, position) {
            notices.push((
                ForeignNoticeSeverity::Refusal,
                format!("`{}` could not join the test: {error}", card.text),
            ));
        }
    }
    if analyses.instances().is_empty() {
        notices.push((
            ForeignNoticeSeverity::Notice,
            "The schematic states no analysis RSpice runs; the active test's analyses are unchanged."
                .to_owned(),
        ));
        read_in_active_test(app, model_files, notices);
        return (None, false);
    }
    let stated = analyses.instances().len();
    let name = free_plan_name(app, cell);
    let active = app.state.model.sim_setup.active_plan_name().to_string();
    let asked = asking.is_some();
    let replace = asking.is_none_or(|asking| {
        let question = plan_question(app, &asking, &analyses, &name);
        (asking.ask)(&question) == PlanAnswer::Replace
    });
    // A replaced plan runs the imported cell, which becomes the top cell;
    // with a configuration marked for runs it runs the top cell regardless.
    let design = if asked
        && replace
        && app
            .state
            .model
            .workspace
            .content
            .configuration_sets
            .active()
            .is_some()
    {
        rspice_simulation_contract::design_configuration::DesignConfiguration::BuiltIn
    } else {
        rspice_simulation_contract::design_configuration::DesignConfiguration::UsedForRuns
    };
    let mut variables = Vec::new();
    for (name, value) in &plan.variables {
        match DesignVariable::new(
            name.clone(),
            value.clone(),
            DesignVariableQuantity::Dimensionless,
            String::new(),
            None,
            true,
        ) {
            Ok(variable) => variables.push(variable),
            Err(error) => notices.push((
                ForeignNoticeSeverity::Refusal,
                format!("`.param {name}={value}` is not a design variable: {error}"),
            )),
        }
    }
    let options = plan.options.clone();
    let mut reference_pvt =
        rspice_app_state::workbench::app_state::sim_setup::ReferencePvtPoint::default();
    if let Some(temperature) = plan.temperature {
        reference_pvt.temperature_celsius = temperature;
    }
    let payload = rspice_app_state::state::SimulationPlanPayload {
        design_variables: variables,
        specs: plan
            .measurements
            .iter()
            .map(|(_, definition)| definition.projected_entry())
            .collect(),
        specification_definitions: plan
            .measurements
            .iter()
            .map(|(_, definition)| definition.clone())
            .collect(),
        ..rspice_app_state::state::SimulationPlanPayload::default()
    };
    match commit_plan_document(
        app,
        &name,
        analyses,
        reference_pvt,
        options,
        run_set(plan),
        &payload,
        model_files
            .into_iter()
            .filter(|file| !file.sections.is_empty())
            .collect(),
        design,
        replace,
    ) {
        Ok(()) => {
            let (role, stays) = if replace {
                ("the active test", String::new())
            } else {
                (
                    "the test",
                    format!(", and \u{201c}{active}\u{201d} stays active"),
                )
            };
            notices.push((
                ForeignNoticeSeverity::Notice,
                format!(
                    "The schematic's analyses are {role} \u{201c}{name}\u{201d}, with {} in its run set and {}{stays}.",
                    rspice_ui_kit::accessibility::counted(
                        plan.sweeps.len(),
                        "stepped axis",
                        "stepped axes"
                    ),
                    rspice_ui_kit::accessibility::counted(
                        plan.measurements.len(),
                        "measurement",
                        "measurements"
                    )
                ),
            ));
            (
                Some(format!(
                    "its {} {} {role} \u{201c}{name}\u{201d}{stays}",
                    rspice_ui_kit::accessibility::counted(stated, "analysis", "analyses"),
                    if stated == 1 { "is" } else { "are" }
                )),
                replace,
            )
        }
        Err(error) => {
            notices.push((
                ForeignNoticeSeverity::Refusal,
                format!("The schematic's analyses could not become a test: {error}"),
            ));
            (None, false)
        }
    }
}

/// The plan's run set: its reference point alone, crossed with every axis
/// the drawing steps.
fn run_set(plan: &ForeignPlan) -> RunSetState {
    let mut run_set = RunSetState::default();
    run_set
        .dimensions
        .extend(plan.sweeps.iter().map(|(_, sweep)| sweep.clone()));
    run_set
}

/// The name the drawing's plan takes: the cell's, numbered past any plan of
/// the project that has it.
fn free_plan_name(app: &RSpiceApp, cell: &str) -> String {
    let setup = &app.state.model.sim_setup;
    let taken = |name: &str| {
        setup.active_plan_name().as_str().eq_ignore_ascii_case(name)
            || setup
                .inactive_plans()
                .iter()
                .any(|plan| plan.name().as_str().eq_ignore_ascii_case(name))
    };
    std::iter::once(cell.to_owned())
        .chain((2..).map(|suffix| format!("{cell} {suffix}")))
        .find(|name| !taken(name))
        .expect("an unbounded suffix range finds a free name")
}

/// What the import asks before the drawing's `analyses` replace the active
/// plan: both plans' analyses, and where the drawing's go when it is kept.
fn plan_question(
    app: &RSpiceApp,
    asking: &Asking<'_>,
    analyses: &rspice_simulation_contract::plan_model::SimulationPlan,
    name: &str,
) -> PlanQuestion {
    let listed = |plan: &rspice_simulation_contract::plan_model::SimulationPlan| {
        let names = (0..plan.instances().len())
            .filter_map(|index| plan.instance_list_label(index))
            .collect::<Vec<_>>();
        if names.is_empty() {
            "no analyses".to_owned()
        } else {
            names.join(", ")
        }
    };
    let setup = &app.state.model.sim_setup;
    let active = setup.active_plan_name().to_string();
    let theirs = listed(analyses);
    let ours = setup
        .stable_analysis_plan()
        .map_or_else(|_| "its analyses".to_owned(), listed);
    let top = app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    PlanQuestion {
        title: asking.title.clone(),
        description: format!(
            "The analyses of {} ({theirs}) would replace the active test \u{201c}{active}\u{201d} \
             ({ours}), and the project would simulate {} in place of {}. Replace them, or keep \
             them and add the analyses as the test \u{201c}{name}\u{201d}?",
            asking.source,
            asking.drawing.display_path(),
            top.display_path()
        ),
        keep: format!("Keep \u{201c}{active}\u{201d}"),
    }
}

/// Imports the drawing's plan under `name`, making it the active plan when
/// `activate` says so; otherwise it joins the project beside the active
/// plan, which stays.
fn commit_plan_document(
    app: &mut RSpiceApp,
    name: &str,
    analysis_plan: rspice_simulation_contract::plan_model::SimulationPlan,
    reference_pvt: rspice_app_state::workbench::app_state::sim_setup::ReferencePvtPoint,
    options: rspice_simulation_contract::options::SimulationOptions,
    run_set: RunSetState,
    payload: &rspice_app_state::state::SimulationPlanPayload,
    model_file_choices: Vec<ModelFileChoice>,
    design_configuration: rspice_simulation_contract::design_configuration::DesignConfiguration,
    activate: bool,
) -> Result<(), String> {
    use rspice_app_state::workbench::app_state::sim_setup::plan_catalog::SimulationPlanName;
    use rspice_simulation_contract::plan_catalog::SimulationPlanImportDocument;

    let document = SimulationPlanImportDocument {
        source_plan_id: analysis_plan.id(),
        source_revision: analysis_plan.revision(),
        name: SimulationPlanName::new(name).map_err(|error| error.to_string())?,
        analysis_plan,
        reference_pvt,
        run_set,
        // Every model file of the project serves a new test, the drawing's
        // own among them, each file at the section the drawing names of it.
        model_file_choices,
        design_configuration,
        // A deck's `.save` and `.probe` cards are not carried over, so the
        // plan keeps every waveform the run produces.
        save_policy: rspice_app_state::workbench::app_state::sim_setup::SimulationSavePolicy {
            output_selection_mode: rspice_app_state::state::OutputSelectionMode::SaveAll,
            ..rspice_app_state::workbench::app_state::sim_setup::SimulationSavePolicy::default()
        },
        options,
        soa_checks: None,
    };
    let mut setup = app.state.model.sim_setup.clone();
    let mut workspace = app.state.model.workspace.clone();
    let current_id = setup.stable_analysis_plan()?.id();
    workspace.content.migrate_active_plan_data(current_id);
    let outcome = setup
        .import_plan(document)
        .map_err(|error| error.to_string())?;
    workspace
        .content
        .import_plan_data(
            outcome.cloned_plan_id,
            payload,
            &outcome.analysis_identity_map,
        )
        .map_err(|error| error.to_string())?;
    if !activate {
        // Opened back as the plan manager opens a plan: the imported plan's
        // payload moves out with it, and the kept plan's comes back.
        workspace
            .content
            .migrate_active_plan_data(outcome.cloned_plan_id);
        workspace.content.migrate_inactive_plan_data(current_id);
        setup
            .activate_plan(current_id)
            .map_err(|error| error.to_string())?;
        workspace.content.sync_legacy_specs_projection(current_id);
    }
    workspace
        .content
        .validate_simulation_configuration()
        .map_err(|error| error.to_string())?;
    rspice_app_services::io::capture_execution_context(
        &setup,
        &app.state.model.model_library_manager,
    )?;
    let first = setup
        .stable_analysis_plan()?
        .instances()
        .first()
        .map(|instance| instance.id());
    app.state.model.sim_setup = setup;
    app.state.model.workspace = workspace;
    if activate {
        app.state.simulate.active_analysis_instance = first;
    }
    Ok(())
}
