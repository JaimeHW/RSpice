//! Importing an LTspice (`.asc`), QSPICE (`.qsch`) or KiCad (`.kicad_sch`)
//! schematic into the open project, or into a new one named after the file
//! when none is open.
//!
//! The drawing becomes a cell of the active library with a schematic view.
//! A symbol RSpice draws no part for becomes a cell of its own, and a block's
//! schematic becomes its cell's schematic view. The directives become project
//! content: the analyses, options and temperature a simulation plan named
//! after the cell, constant parameters its design variables, the source
//! program's own cards for the models its parts name a model library of the
//! project, and every file the drawing includes a model library bound in
//! place. Any other card the netlist can carry, the drawing's own models
//! among them, is a SPICE directive note where its block stood, so it serves
//! that drawing alone. A block's own cards stay on the block's sheet. A card
//! with no project place stays on the sheet as text. Every notice is written
//! to the log.

use rspice_app_state::diagnostics::display_source_path;
mod plan;
pub(in crate::workbench) mod question;
mod sheet;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use rspice_design::foreign_schematic::ForeignTitleBlock;
use rspice_design::foreign_schematic::{
    ForeignCard, ForeignCardRole, ForeignLibrary, ForeignNoticeSeverity, ForeignSymbolCell,
    ForeignTool, InstalledForeignLibrary, KicadDesign, bind_instances_to_sources,
    decode_foreign_text, foreign_directive_cards, import_foreign_schematic, parse_asc,
    parse_kicad_sch, parse_qsch,
};
use rspice_design::parameters::set_parameter_value;
use rspice_design::schematic::document::SchematicDocument;
use rspice_design_model::design_management::{DesignManagementCatalog, DrawingSheetTitleFieldId};
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;
use rspice_simulation_contract::plan_model::SimulationPlan;
use rspice_simulation_contract::run_set::RunSetState;
use rspice_vocabulary::product::ModelSections;

use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;
use rspice_app_project::workbench::workflows::file_workflow::{
    SchematicLoadOrigin, cell_name_from_file,
};
use rspice_app_services::io::native_window::FileDialog;
use rspice_app_services::workbench::slots::platform::foreign_import_refusal_in;
use rspice_app_state::diagnostics::{LogSeverity, LogSource};
use rspice_app_state::state::model_library::{ModelFileChoice, ModelLibraryManager, ModelSource};
use rspice_app_state::state::{Cell, CellViewRef, SchematicState, View, ViewType};
use rspice_app_state::workbench::app_state::import_report::ImportRefusal;
use rspice_app_state::workbench::app_state::model::definitions_on_sheet;

use plan::{ForeignPlan, block_directive_cards, plan_from_cards};
pub(crate) use question::ImportAnswer;
use question::{ImportForm, ImportQuestion, ImportTopic};
use sheet::{OwnSheet, StatedSheet, drawing_centre, sheet_for};

/// The file-picker filter and the gesture's name, per source program.
const fn picker(tool: ForeignTool) -> (&'static str, &'static str, &'static str) {
    match tool {
        ForeignTool::Ltspice => ("LTspice Schematic", "asc", "Import LTspice Schematic"),
        ForeignTool::Qspice => ("QSPICE Schematic", "qsch", "Import QSPICE Schematic"),
        ForeignTool::Kicad => ("KiCad Schematic", "kicad_sch", "Import KiCad Schematic"),
    }
}

/// Asks for a schematic file and imports it, asking first what the drawing
/// leaves open.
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
    if let Err(error) = import_or_ask(app, path, tool) {
        app.state.report_failure("Schematic not imported", error);
    }
}

/// Imports the schematic at `path`, or opens the form that asks what it
/// leaves open, which imports it once it is answered.
pub(crate) fn import_or_ask(
    app: &mut RSpiceApp,
    path: PathBuf,
    tool: ForeignTool,
) -> Result<(), String> {
    let drawing = read_whole_drawing(app, &path, tool)?;
    if drawing.questions.is_empty() {
        join_project(app, &path, tool, drawing, &mut |_| ImportAnswer::Schematic)?;
    } else {
        app.state.shell.import_form = Some(ImportForm::new(path, tool, drawing.questions));
    }
    Ok(())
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

/// A symbol cell, with the insides of a block.
type ImportedCell = (ForeignSymbolCell, Option<BlockDrawing>);

/// The schematic of a block.
struct BlockDrawing {
    document: SchematicDocument,
    /// The paper and title block it states.
    stated: StatedSheet,
    /// The model files its own cards name.
    files: Vec<PathBuf>,
}

/// The cells the drawings of one tree place. Two drawings may each call a
/// cell of their own by one name, so a cell is known by what it is.
struct PlacedCells<'a> {
    library: &'a str,
    /// The source program's library as the top drawing reads it: the program
    /// looks for the model files of every block beside the top drawing.
    top: &'a InstalledForeignLibrary,
    /// The names the library and these cells hold, in lower case.
    taken: HashSet<String>,
    cells: Vec<ImportedCell>,
    /// The sheets of a KiCad design, its parts in several units joined.
    sheets: Option<KicadDesign>,
}

impl<'a> PlacedCells<'a> {
    fn new(
        state: &AppState,
        library: &'a str,
        top: &'a InstalledForeignLibrary,
        sheets: Option<KicadDesign>,
    ) -> Self {
        Self {
            sheets,
            library,
            top,
            taken: state
                .model
                .library_manager
                .get_library(library)
                .into_iter()
                .flat_map(|library| library.cells.values())
                .map(|cell| cell.name.to_ascii_lowercase())
                .collect(),
            cells: Vec::new(),
        }
    }

    /// Where the cell a drawing places is among these, and whether it is new
    /// here. One that another drawing places alike is that cell; any other
    /// takes a name neither the library nor another of these has.
    fn place(&mut self, mut cell: ForeignSymbolCell) -> (usize, bool) {
        let alike = |other: &ForeignSymbolCell| {
            other
                .source_symbol
                .eq_ignore_ascii_case(&cell.source_symbol)
                && other.schematic == cell.schematic
                && other.model == cell.model
                && other.template == cell.template
                && other.source == cell.source
                && other.ports == cell.ports
                && other.symbol == cell.symbol
        };
        if let Some(index) = self.cells.iter().position(|(other, _)| alike(other)) {
            return (index, false);
        }
        let mut name = cell.cell.clone();
        let mut suffix = 2;
        while !self.taken.insert(name.to_ascii_lowercase()) {
            name = format!("{}_{suffix}", cell.cell);
            suffix += 1;
        }
        cell.cell = name;
        self.cells.push((cell, None));
        (self.cells.len() - 1, true)
    }
}

/// Points every instance `document` places of a cell of `library` that
/// `renamed` holds at the name it gives.
fn rebind_cells(
    document: &mut SchematicDocument,
    library: &str,
    renamed: &BTreeMap<String, String>,
) {
    for component in &mut document.components {
        if let Some(binding) = component.library_cell.as_mut()
            && binding.library == library
            && let Some(name) = renamed.get(&binding.cell)
        {
            binding.cell.clone_from(name);
        }
    }
}

/// A drawing and everything under it, imported.
struct ImportedTree {
    document: SchematicDocument,
    /// The paper and title block the drawing states.
    stated: StatedSheet,
    /// The model files the drawing's own cards name.
    files: Vec<PathBuf>,
    /// The cells the whole tree places, given once all of it is read.
    cells: Vec<ImportedCell>,
    cards: Vec<ForeignCard>,
    model_cards: Vec<String>,
    notices: Vec<(ForeignNoticeSeverity, String)>,
    /// What each of the top drawing's own notices, the first of `notices`,
    /// is about in `document`.
    objects: Vec<Option<u64>>,
    /// The top drawing's directive blocks.
    directive_blocks: Vec<DirectiveBlock>,
    /// The cards of the KiCad sheets under this one: KiCad reads the text of
    /// every sheet for the whole design, so they go on the top sheet.
    sheet_cards: Vec<Vec<ForeignCard>>,
}

/// A directive block of a drawing.
struct DirectiveBlock {
    /// The note it is drawn as, when it was drawn.
    note: Option<u64>,
    /// Where it stands.
    position: rspice_design_model::Point,
    /// The text of each of its cards.
    cards: Vec<String>,
}

/// A schematic file read whole and what it brings worked out, with nothing of
/// it in the project yet.
struct WholeDrawing {
    /// The file, as sentences name it.
    source: String,
    /// The library its cells join.
    library: String,
    tree: ImportedTree,
    plan: ForeignPlan,
    analyses: SimulationPlan,
    models: DrawingModels,
    /// The definitions of the drawing's own model files a part must name,
    /// because the project looks in another file first.
    definitions: Vec<OwnDefinition>,
    notices: Vec<(ForeignNoticeSeverity, String)>,
    /// The project's top cell draws nothing, so the project simulates the
    /// drawing without being asked.
    adopted: bool,
    questions: Vec<ImportQuestion>,
}

/// Imports the schematic at `path` into the open project, or into a new one
/// named after the file when none is open, and opens it,
/// saying on the status line what came across and how much did not; when
/// something did not, the Problems page opens on a row for each. Returns
/// that sentence.
///
/// `ask` answers what the drawing leaves open: which definition its parts use
/// of a name that both it and the project define, and, when the project goes
/// on simulating another design, whether its analyses become the active test.
pub(crate) fn import_foreign_schematic_file(
    app: &mut RSpiceApp,
    path: &Path,
    tool: ForeignTool,
    ask: &mut dyn FnMut(&ImportQuestion) -> ImportAnswer,
) -> Result<String, String> {
    let drawing = read_whole_drawing(app, path, tool)?;
    join_project(app, path, tool, drawing, ask)
}

/// Reads the schematic at `path` with every file it names, for the open
/// project or for a new one named after the file when none is open.
fn read_whole_drawing(
    app: &mut RSpiceApp,
    path: &Path,
    tool: ForeignTool,
) -> Result<WholeDrawing, String> {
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
        read_drawing(tool, path)?;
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
    let sheets = (tool == ForeignTool::Kicad).then(|| {
        KicadDesign::read(
            path,
            |sheet, file| access.for_another_drawing(sheet).block_schematic(file),
            |sheet| Some(decode_foreign_text(&std::fs::read(sheet).ok()?)),
        )
    });
    let mut placed = PlacedCells::new(&app.state, &library, &access, sheets);
    let mut tree = import_tree(tool, path, None, &access, &mut placed, true)?;
    tree.cells = placed.cells;
    place_sheet_cards(&app.state.model, &mut tree);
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
    draw_directive_notes(
        &mut tree.document,
        &tree.directive_blocks,
        std::mem::take(&mut plan.directive_cards),
        &plan.kept.iter().map(|(card, _)| card).collect::<Vec<_>>(),
        "the sheet",
        &mut notices,
    );
    note_cards_with_no_place(&plan, &mut notices);
    let models = read_model_libraries(
        &app.state,
        &cell_name_from_file(&path.file_stem().unwrap_or_default().to_string_lossy()),
        std::mem::take(&mut tree.model_cards),
        &includes,
        &mut notices,
    );
    let definitions = own_definitions(&models, &tree);
    let mut analyses = SimulationPlan::empty();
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
    let adopted = simulates_nothing(&app.state);
    let mut questions = Vec::new();
    questions.extend(definitions_question(&definitions));
    if !adopted && !analyses.instances().is_empty() {
        questions.push(active_test_question(app, &analyses));
    }
    Ok(WholeDrawing {
        source,
        library,
        tree,
        plan,
        analyses,
        models,
        definitions,
        notices,
        adopted,
        questions,
    })
}

/// Makes a drawing part of the open project and opens it, `ask` answering
/// each of its questions.
fn join_project(
    app: &mut RSpiceApp,
    path: &Path,
    tool: ForeignTool,
    drawing: WholeDrawing,
    ask: &mut dyn FnMut(&ImportQuestion) -> ImportAnswer,
) -> Result<String, String> {
    let WholeDrawing {
        source,
        library,
        mut tree,
        plan,
        analyses,
        models,
        definitions,
        mut notices,
        adopted,
        questions,
    } = drawing;
    let keeps_the_projects = questions
        .iter()
        .filter(|question| ask(question) == ImportAnswer::Project)
        .map(|question| question.topic)
        .collect::<Vec<_>>();
    name_own_definitions(
        &definitions,
        keeps_the_projects.contains(&ImportTopic::Definitions),
        &mut tree,
        &mut notices,
    );
    share_cells_of_the_project(&app.state, &library, &mut tree)?;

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
    if adopted {
        let project = &mut app.state.model.workspace.content.project;
        project.root_library.clone_from(&reference.library);
        project.top_cell.clone_from(&reference.cell);
        project.top_view.clone_from(&reference.view);
    }
    let model_files = models.add_to(&mut app.state, &mut notices);
    let (plan, replaced) = commit_plan(
        app,
        &reference.cell,
        &plan,
        analyses,
        model_files,
        adopted || !keeps_the_projects.contains(&ImportTopic::ActiveTest),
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

/// Reads the drawing at `path`.
fn read_drawing(
    tool: ForeignTool,
    path: &Path,
) -> Result<rspice_design::foreign_schematic::ForeignSchematic, String> {
    let bytes = std::fs::read(path)
        .map_err(|error| format!("{} cannot be read: {error}", path.display()))?;
    match tool {
        ForeignTool::Ltspice => parse_asc(&decode_foreign_text(&bytes)),
        ForeignTool::Qspice => parse_qsch(&bytes),
        ForeignTool::Kicad => parse_kicad_sch(&decode_foreign_text(&bytes)),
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
/// places, each block once for all the drawings that place it; `placed` takes
/// the cells. A block's own model text, parameters and includes come with
/// it; its analyses do not, as the source program ignores them too. They stay
/// on the block's sheet, inside its subcircuit; KiCad's serve the whole
/// design. A KiCad sheet is read as its first copy, at `sheet_path`, shows it.
fn import_tree(
    tool: ForeignTool,
    path: &Path,
    sheet_path: Option<&str>,
    access: &InstalledForeignLibrary,
    placed: &mut PlacedCells<'_>,
    top: bool,
) -> Result<ImportedTree, String> {
    // A sheet the design could not take is read by itself, to say why.
    let sheet = placed.sheets.as_ref();
    let drawing = match sheet.and_then(|design| design.drawing(path, sheet_path)) {
        Some(drawing) => drawing,
        None => read_drawing(tool, path)?,
    };
    let imported = import_foreign_schematic(&drawing, placed.library, access);
    let stated = StatedSheet {
        paper: drawing.paper,
        title_block: drawing.title_block,
    };
    let mut document = imported.document;
    let mut cards = foreign_directive_cards(&imported.directives);
    let files = files_of_the_drawing(&cards, placed.top);
    let mut directive_blocks = imported
        .directives
        .iter()
        .map(|directive| DirectiveBlock {
            note: directive.note,
            position: directive.position,
            cards: foreign_directive_cards(std::slice::from_ref(directive))
                .into_iter()
                .map(|card| card.text)
                .collect(),
        })
        .collect::<Vec<_>>();
    let mut notices = imported
        .notices
        .into_iter()
        .map(|notice| (notice.severity, notice.message, notice.object))
        .collect::<Vec<_>>();
    if !top {
        if tool != ForeignTool::Kicad {
            let carried = block_directive_cards(&cards);
            let kept = cards
                .iter()
                .filter(|card| match card.role {
                    ForeignCardRole::SourceOnly => false,
                    ForeignCardRole::Include => card
                        .tokens
                        .get(1)
                        .and_then(|file| placed.top.model_file(file))
                        .is_none_or(|model| model.encrypted),
                    _ => block_directive_cards(std::slice::from_ref(card)).is_empty(),
                })
                .collect::<Vec<_>>();
            if !carried.is_empty() {
                let mut said = Vec::new();
                draw_directive_notes(
                    &mut document,
                    &directive_blocks,
                    carried,
                    &kept,
                    &format!(
                        "the sheet of \u{201c}{}\u{201d}",
                        path.file_stem()
                            .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
                    ),
                    &mut said,
                );
                notices.extend(
                    said.into_iter()
                        .map(|(severity, message)| (severity, message, None)),
                );
            }
        }
        directive_blocks.clear();
        cards.retain(|card| match card.role {
            ForeignCardRole::Include => true,
            ForeignCardRole::ModelText | ForeignCardRole::Parameter => tool == ForeignTool::Kicad,
            _ => false,
        });
    }
    let mut tree = ImportedTree {
        document,
        stated,
        files: files.iter().map(|(path, _, _)| path.clone()).collect(),
        cells: Vec::new(),
        cards,
        directive_blocks,
        sheet_cards: Vec::new(),
        model_cards: imported.model_cards,
        objects: notices.iter().map(|(_, _, object)| *object).collect(),
        notices: notices
            .into_iter()
            .map(|(severity, message, _)| (severity, message))
            .collect(),
    };
    let mut renamed = BTreeMap::new();
    for mut cell in imported.cells {
        cell.find_source(&files);
        if let Some(source) = cell.source.as_mut() {
            source.path = canonical(&source.path);
        }
        let name = cell.cell.clone();
        let copies = cell.sheet_paths.clone();
        let (index, new) = placed.place(cell);
        let cell = &mut placed.cells[index].0;
        if cell.cell != name {
            renamed.insert(name, cell.cell.clone());
        }
        let Some(block) = cell.schematic.clone() else {
            continue;
        };
        if !new {
            cell.sheet_paths.extend(copies.iter().cloned());
        }
        if let Some(((_, first), sheets)) = cell.sheet_paths.first().zip(placed.sheets.as_ref()) {
            let further = if new {
                copies.get(1..)
            } else {
                Some(&copies[..])
            };
            tree.notices.extend(copies_named_by_path(
                sheets,
                &block,
                first,
                further.unwrap_or_default(),
            ));
        }
        if !new {
            continue;
        }
        let child = import_tree(
            tool,
            &block,
            copies.first().map(|(_, path)| path.as_str()),
            &access.for_another_drawing(&block),
            placed,
            false,
        )?;
        if tool == ForeignTool::Kicad {
            tree.sheet_cards.push(child.cards);
            tree.sheet_cards.extend(child.sheet_cards);
        } else {
            tree.cards.extend(child.cards);
        }
        tree.model_cards.extend(child.model_cards);
        tree.notices.extend(child.notices);
        let mut document = child.document;
        let (cell, schematic) = &mut placed.cells[index];
        cell.order_block_ports(&mut document);
        *schematic = Some(BlockDrawing {
            document,
            stated: child.stated,
            files: child.files,
        });
    }
    rebind_cells(&mut tree.document, placed.library, &renamed);
    Ok(tree)
}

/// The model files a drawing's own cards name, with the text of each. A part
/// of the drawing reads its model from these before any other drawing's.
fn files_of_the_drawing(
    cards: &[ForeignCard],
    access: &InstalledForeignLibrary,
) -> Vec<(PathBuf, Option<String>, String)> {
    cards
        .iter()
        .filter(|card| card.role == ForeignCardRole::Include)
        .filter_map(|card| {
            let file = access.model_file(card.tokens.get(1)?)?;
            let bytes = (!file.encrypted)
                .then(|| std::fs::read(&file.path).ok())
                .flatten()?;
            Some((
                canonical(&file.path),
                included_section(card),
                String::from_utf8_lossy(&bytes).into_owned(),
            ))
        })
        .collect()
}

/// `path` as the model library that reads the file names it, so that one file
/// has one name.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The section of the file a `.lib` card names, where it names one.
fn included_section(card: &ForeignCard) -> Option<String> {
    (card.keyword() == ".lib")
        .then(|| card.tokens.get(2).cloned())
        .flatten()
}

/// Gives the cards of the sheets under a KiCad drawing a place on its own
/// sheet, below what is drawn there: a directive block for each sheet.
fn place_sheet_cards(
    model: &rspice_app_state::workbench::app_state::model::Model,
    tree: &mut ImportedTree,
) {
    let sheets = std::mem::take(&mut tree.sheet_cards);
    if sheets.iter().all(Vec::is_empty) {
        return;
    }
    let mut position = sheet::below_drawing(model, &tree.document);
    for mut cards in sheets.into_iter().filter(|cards| !cards.is_empty()) {
        let lines = cards
            .iter()
            .map(|card| card.text.lines().count())
            .sum::<usize>();
        for card in &mut cards {
            card.position = position;
        }
        tree.directive_blocks.push(DirectiveBlock {
            note: None,
            position,
            cards: cards.iter().map(|card| card.text.clone()).collect(),
        });
        tree.cards.extend(cards);
        position.y += sheet::note_line() * (lines as i32 + 1);
    }
}

/// What RSpice calls the parts of each further copy of a KiCad sheet that
/// KiCad letters otherwise: one cell holds the sheet, lettered as its first
/// copy is, and a part of another copy is named by that copy's path, as a
/// part inside any block placed twice is. `first` is the path of the first
/// copy and `others` are the name and the path of the further ones.
fn copies_named_by_path(
    sheets: &KicadDesign,
    block: &Path,
    first: &str,
    others: &[(String, String)],
) -> Vec<(ForeignNoticeSeverity, String)> {
    let designators = |path: &str| {
        sheets
            .drawing(block, Some(path))
            .map(|drawing| {
                drawing
                    .symbols
                    .iter()
                    .map(|symbol| symbol.attribute("InstName").unwrap_or_default().to_owned())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    if others.is_empty() {
        return Vec::new();
    }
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

/// Has the drawing place the cells an earlier import left in the library,
/// where they are as it draws them, in place of a second copy of each. A
/// block is compared once the cells it places are, so a drawing imported
/// again shares everything under it that nothing has changed since.
fn share_cells_of_the_project(
    state: &AppState,
    library: &str,
    tree: &mut ImportedTree,
) -> Result<(), String> {
    let Some(existing) = state.model.library_manager.get_library(library) else {
        return Ok(());
    };
    loop {
        let mut shared = BTreeMap::new();
        let mut own = Vec::new();
        for (cell, schematic) in std::mem::take(&mut tree.cells) {
            let views = library_views(&cell, schematic.is_some())?;
            let drawn = schematic.as_ref().map(|block| {
                let mut document = block.document.clone();
                let _ = sheet_for(&state.model, &mut document, &block.stated);
                serde_json::to_value(&document).ok()
            });
            let alike =
                |held: &&Cell| {
                    held.views.len() == views.len()
                        && views.iter().all(|view| {
                            held.views.get(&view.name).is_some_and(|held| {
                                held.view_type == view.view_type
                                    && held.file_path == view.file_path
                                    && (view.view_type == ViewType::Schematic
                                        || held.metadata == view.metadata)
                            })
                        })
                        && drawn.as_ref().is_none_or(|drawn| {
                            let key = CellViewRef::new(library, &held.name, "schematic").key();
                            drawn.is_some()
                                && state.model.workspace.schematic_editor(&key).is_some_and(
                                    |held| serde_json::to_value(held.document()).ok() == *drawn,
                                )
                        })
                };
            let held = existing
                .cells
                .values()
                .filter(alike)
                .min_by_key(|held| &held.name);
            match held {
                Some(held) => {
                    shared.insert(cell.cell, held.name.clone());
                }
                None => own.push((cell, schematic)),
            }
        }
        tree.cells = own;
        if shared.is_empty() {
            return Ok(());
        }
        rebind_cells(&mut tree.document, library, &shared);
        for block in tree
            .cells
            .iter_mut()
            .filter_map(|(_, block)| block.as_mut())
        {
            rebind_cells(&mut block.document, library, &shared);
        }
    }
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
        *path = canonical(path);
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
            source.path = canonical(&source.path);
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
    for block in tree
        .cells
        .iter_mut()
        .filter_map(|(_, block)| block.as_mut())
    {
        bind_instances_to_sources(&mut block.document, library, &cells);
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
                let section = included_section(&card);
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

/// Makes each directive block of a drawing a SPICE directive note of the
/// cards the netlist carries that no project place took, so editing the
/// note on the sheet edits what runs, as editing the block did in the source
/// program. A carried card belongs to the block standing where it was drawn,
/// so a card the plan rewrote, as a steady-state option with no transient to
/// hold it, stays with its block; a block the drawing could not draw gets a
/// note of its own there. Cards the plan or the model files took leave the
/// sheet, which would otherwise show a second, inert copy of them. The `kept`
/// cards, which nothing runs, stay as plain text, below the directive's
/// lines. A card no note can hold, or no block stands for, did not come
/// across, and the log says why. `sheet` is what the log calls the sheet.
fn draw_directive_notes(
    document: &mut SchematicDocument,
    blocks: &[DirectiveBlock],
    mut directive_cards: Vec<ForeignCard>,
    kept: &[&ForeignCard],
    sheet: &str,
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
        document
            .design_notes
            .iter()
            .map(|note| note.id)
            .max()
            .unwrap_or(0)
            + 1,
    );
    for DirectiveBlock {
        note: drawn,
        position,
        cards: texts,
    } in blocks
    {
        let (carried, others): (Vec<_>, Vec<_>) = directive_cards
            .into_iter()
            .partition(|card| card.position == *position);
        directive_cards = others;
        let kept = kept
            .iter()
            .filter(|card| card.position == *position && texts.contains(&card.text))
            .map(|card| card.text.as_str())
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
        let notes = &mut document.design_notes;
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
                let id = identity.allocate(&*document);
                DesignNote::new(
                    id,
                    *position,
                    DesignNoteKind::SpiceDirective,
                    directive.clone(),
                )
                .map(|note| {
                    document.design_notes.push(note);
                    document.design_notes.len() - 1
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
                    "`{}` runs from the SPICE directive on {sheet}.",
                    first_line(card)
                ),
            ));
        }
        if kept.is_empty() {
            continue;
        }
        let mut plain = document.design_notes[index].clone();
        let advance = lettered_note_line_advance(plain.text_size_percent);
        let lines = directive.lines().count() as f32;
        plain.pos.y += (advance * lines).round() as i32;
        plain.id = identity.allocate(&*document);
        if plain.update(DesignNoteKind::PlainText, kept).is_ok() {
            document.design_notes.push(plain);
        }
    }
    // A carried card stands with a block of the drawing; one that does not
    // is said not to have come across rather than lost.
    for card in directive_cards {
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
    cells: &mut Vec<ImportedCell>,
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
        for view in library_views(&cell, schematic.is_some())? {
            entry.add_view(view);
        }
        if let Some(block) = schematic {
            blocks.push((CellViewRef::new(library, &cell.cell, "schematic"), block));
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
    for (reference, block) in blocks {
        let mut document = block.document;
        if let Some(sheet) = sheet_for(&state.model, &mut document, &block.stated) {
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

/// The views the library holds an imported cell by: its symbol, the file
/// that defines its model, and its schematic when it is `drawn`.
fn library_views(cell: &ForeignSymbolCell, drawn: bool) -> Result<Vec<View>, String> {
    let mut symbol = View::new("symbol", ViewType::Symbol);
    cell.symbol.store_in_view(&mut symbol)?;
    let mut views = vec![symbol];
    if let (Some(source), Some(model)) = (&cell.source, &cell.model) {
        views.push(spice_view(cell, source, model)?);
    }
    if drawn {
        views.push(View::new("schematic", ViewType::Schematic));
    }
    Ok(views)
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

/// Whether the project's top cell draws nothing. The project then simulates
/// the imported cell; any other keeps its top cell until the reader says
/// which test runs.
fn simulates_nothing(state: &AppState) -> bool {
    let content = &state.model.workspace.content;
    content.configuration_sets.active().is_none()
        && state
            .model
            .workspace
            .simulation_root_schematic(&content.active_view, &state.model.schematic)
            .is_none_or(|schematic| schematic.design.document().components.is_empty())
}

/// For a drawing the project did not adopt: a replaced plan simulates the
/// imported cell, which becomes the project's top cell, as an ADE test runs
/// the design it names; a kept one leaves the project on its design, and the
/// log says how to simulate the import.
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

/// The model files a drawing brings, read before its sheets join the project,
/// so a part can name the one it reads.
struct DrawingModels {
    /// The project's model files with the drawing's among them.
    files: ModelLibraryManager,
    /// Each file as it joins the project: its name, and what the step is
    /// called in the history.
    added: Vec<(String, String)>,
    /// What a test running the drawing reads of each file, in the order the
    /// drawing names them.
    choices: Vec<ModelFileChoice>,
    /// What the project calls each file the drawings' cards name.
    names: BTreeMap<PathBuf, String>,
}

impl DrawingModels {
    /// Adds the files to the project, a step of the history each, and returns
    /// what a test running the drawing reads of them.
    fn add_to(
        self,
        state: &mut AppState,
        notices: &mut Vec<(ForeignNoticeSeverity, String)>,
    ) -> Vec<ModelFileChoice> {
        use rspice_app_state::workbench::app_state::design_history::publish_model_library_candidate;
        for (name, step) in self.added {
            let Some(library) = self.files.get_library(&name) else {
                continue;
            };
            let mut candidate = state.model.model_library_manager.clone();
            candidate.add_library(library.clone());
            if let Err(error) =
                publish_model_library_candidate(&mut state.model, candidate, &name, step)
            {
                notices.push((
                    ForeignNoticeSeverity::Refusal,
                    format!("The model file \u{201c}{name}\u{201d} could not be added: {error}"),
                ));
            }
        }
        self.choices
    }
}

/// Reads the source program's own cards for the models the drawing's parts
/// name as a model file of the project, and each included file as a model
/// file read in place. A test running the drawing reads of each the section
/// the drawing names, where it names one. Every test reads every model file of
/// the project unless it has turned the file off. A card a file already holds
/// is read from that file rather than written a second time, and a file the
/// project already reads joins it once.
fn read_model_libraries(
    state: &AppState,
    cell: &str,
    cards: Vec<String>,
    includes: &[(PathBuf, Option<String>)],
    notices: &mut Vec<(ForeignNoticeSeverity, String)>,
) -> DrawingModels {
    let mut files = state.model.model_library_manager.clone();
    let mut added = Vec::new();
    let mut names = BTreeMap::new();
    let mut read = Vec::<(String, Option<String>)>::new();
    let mut text = String::new();
    let mut seen = HashSet::new();
    for card in cards
        .iter()
        .filter(|card| seen.insert(card.to_ascii_lowercase()))
    {
        match library_holding(state, card) {
            Some(library) => read.push((library, None)),
            None => {
                text.push_str(card);
                text.push('\n');
            }
        }
    }
    if !text.is_empty() {
        let name = free_model_file_name(&files, cell);
        let file = format!("{name}.lib");
        match files.load_library_bundle_from_root(
            &file,
            &file,
            vec![(file.clone(), text.into_bytes())],
            None,
        ) {
            Ok(name) => {
                notices.push((
                    ForeignNoticeSeverity::Notice,
                    format!("The models the schematic's parts name in the source program's library are the project's model file \u{201c}{name}\u{201d}."),
                ));
                added.push((
                    name.clone(),
                    format!("import the models of schematic {cell}'s parts"),
                ));
                read.push((name, None));
            }
            Err(error) => notices.push((
                ForeignNoticeSeverity::Refusal,
                format!("The models the schematic's parts name could not be added as a model file: {error}"),
            )),
        }
    }
    for (path, section) in includes {
        let held = files
            .libraries_sorted()
            .into_iter()
            .find(|library| library.root_path.as_deref() == Some(path.as_path()))
            .cloned();
        let name = held.as_ref().map_or_else(
            || {
                let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                free_model_file_name(&files, &stem)
            },
            |held| held.name.clone(),
        );
        match files.read_library_file_as(&name, path, section.as_deref()) {
            Ok(()) => {
                if files.get_library(&name) != held.as_ref() {
                    added.push((
                        name.clone(),
                        format!("bind {} for schematic {cell}", path.display()),
                    ));
                }
                names.insert(path.clone(), name.clone());
                read.push((name, section.clone()));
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
    let mut choices = Vec::<ModelFileChoice>::new();
    for (file, section) in read {
        match choices
            .iter_mut()
            .find(|choice| choice.file.eq_ignore_ascii_case(&file))
        {
            Some(choice) => {
                if let Some(section) = section {
                    choice.sections = vec![section];
                }
            }
            None => choices.push(ModelFileChoice {
                file,
                sections: section.into_iter().collect(),
                enabled: true,
            }),
        }
    }
    DrawingModels {
        files,
        added,
        choices,
        names,
    }
}

/// `wanted`, or the first of `wanted_2`, `wanted_3`, … no model file of the
/// project is called.
fn free_model_file_name(files: &ModelLibraryManager, wanted: &str) -> String {
    std::iter::once(wanted.to_owned())
        .chain((2..).map(|suffix| format!("{wanted}_{suffix}")))
        .find(|name| files.get_library(name).is_none())
        .expect("an unbounded suffix range finds a free name")
}

/// A name a part of the drawing takes from a model file of the drawing's,
/// where a file the project looks in before it defines the same name
/// otherwise.
struct OwnDefinition {
    /// The part, by the place of its drawing in the tree, the top one first,
    /// and its id there.
    part: (usize, u64),
    name: String,
    /// The drawing's file, and the one the project looks in first.
    own: String,
    first: String,
    /// The drawing itself names the first file too, for another of its sheets,
    /// so there is nothing to ask.
    both_the_drawings: bool,
}

/// Every part that has to name the model file its drawing takes a definition
/// from. The files the part's own sheet names come before those of the other
/// sheets. A part whose definition stands on its sheet or on the top one, or
/// that reads its file through its cell, needs no name.
fn own_definitions(models: &DrawingModels, tree: &ImportedTree) -> Vec<OwnDefinition> {
    let files = &models.files;
    let lookup = files.model_lookup(&models.choices, &ModelSections::chosen());
    let alike = |kind, name: &str, one: &ModelSource, other: &ModelSource| {
        let text = |source: &ModelSource| {
            files.get_library(source.name())?.definition_text(
                kind,
                name,
                lookup.sections_read(source),
            )
        };
        let own = text(one);
        own.is_some() && own == text(other)
    };
    let on_top = definitions_on_sheet(&tree.document);
    let blocks = tree
        .cells
        .iter()
        .filter_map(|(_, block)| block.as_ref())
        .map(|block| (&block.document, &block.files));
    let mut definitions = Vec::new();
    for (place, (document, own_files)) in std::iter::once((&tree.document, &tree.files))
        .chain(blocks)
        .enumerate()
    {
        let on_sheet = definitions_on_sheet(document);
        let in_order = own_files
            .iter()
            .filter_map(|path| models.names.get(path))
            .chain(models.choices.iter().map(|choice| &choice.file))
            .collect::<Vec<_>>();
        for component in &document.components {
            let through_its_cell = component
                .library_cell
                .as_ref()
                .is_some_and(|binding| binding.source_path.is_some());
            let Some(definition) = component.named_definition().filter(|_| !through_its_cell)
            else {
                continue;
            };
            let upper = definition.name.to_ascii_uppercase();
            if on_top.contains(&upper) || on_sheet.contains(&upper) {
                continue;
            }
            let own = in_order.iter().find_map(|file| {
                let (kind, own) = lookup.find_as(definition.named_as, &definition.name, Some(file));
                let own = own.found?;
                (own.name().eq_ignore_ascii_case(file)).then_some((kind, own))
            });
            let first = lookup
                .find_as(definition.named_as, &definition.name, None)
                .1
                .found;
            let (Some((kind, own)), Some(first)) = (own, first) else {
                continue;
            };
            if own != first && !alike(kind, &definition.name, &own, &first) {
                definitions.push(OwnDefinition {
                    part: (place, component.id),
                    both_the_drawings: in_order
                        .iter()
                        .any(|file| file.eq_ignore_ascii_case(first.name())),
                    name: definition.name,
                    own: own.name().to_owned(),
                    first: first.name().to_owned(),
                });
            }
        }
    }
    definitions
}

/// The names of `definitions` by the two files that define each.
fn names_by_files<'a>(
    definitions: impl Iterator<Item = &'a OwnDefinition>,
) -> impl Iterator<Item = (&'a str, &'a str, String)> {
    let mut pairs = BTreeMap::<(&str, &str), BTreeSet<&str>>::new();
    for definition in definitions {
        pairs
            .entry((&definition.own, &definition.first))
            .or_default()
            .insert(&definition.name);
    }
    pairs.into_iter().map(|((own, first), names)| {
        let names = names.into_iter().collect::<Vec<_>>().join(", ");
        (own, first, names)
    })
}

/// Which definition the drawing's parts use, of each name that a file of the
/// project's own defines otherwise than the drawing's; none where no name is.
fn definitions_question(definitions: &[OwnDefinition]) -> Option<ImportQuestion> {
    let facts = names_by_files(definitions.iter().filter(|one| !one.both_the_drawings))
        .map(|(own, first, names)| {
            format!(
                "The schematic's model file \u{201c}{own}\u{201d} and the project's \
                 \u{201c}{first}\u{201d} define {names} differently."
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    (!facts.is_empty()).then(|| ImportQuestion {
        topic: ImportTopic::Definitions,
        label: "Its parts use",
        answers: [
            "The schematic's definitions".to_owned(),
            "The project's definitions".to_owned(),
        ],
        facts,
    })
}

/// Has each part of `definitions` name the drawing's own model file, so it
/// runs as its drawing says and every other part as it did. With
/// `the_projects`, the parts take the definitions the project has.
fn name_own_definitions(
    definitions: &[OwnDefinition],
    the_projects: bool,
    tree: &mut ImportedTree,
    notices: &mut Vec<(ForeignNoticeSeverity, String)>,
) {
    let named = |one: &&OwnDefinition| one.both_the_drawings || !the_projects;
    let blocks = tree
        .cells
        .iter_mut()
        .filter_map(|(_, block)| block.as_mut())
        .map(|block| &mut block.document);
    for (place, document) in std::iter::once(&mut tree.document)
        .chain(blocks)
        .enumerate()
    {
        for definition in definitions
            .iter()
            .filter(named)
            .filter(|one| one.part.0 == place)
        {
            let Some(component) = document
                .components
                .iter_mut()
                .find(|component| component.id == definition.part.1)
            else {
                continue;
            };
            match set_parameter_value(&component.params, "model_library", &definition.own) {
                Ok(params) => component.params = params,
                Err(error) => notices.push((
                    ForeignNoticeSeverity::Refusal,
                    format!(
                        "{} cannot name the model file \u{201c}{}\u{201d}: {error}",
                        component.name, definition.own
                    ),
                )),
            }
        }
    }
    for (own, first, names) in names_by_files(definitions.iter().filter(named)) {
        notices.push((
            ForeignNoticeSeverity::Notice,
            format!(
                "The model files \u{201c}{first}\u{201d} and \u{201c}{own}\u{201d} define {names} differently. The schematic's parts name \u{201c}{own}\u{201d}, which came with it; every other part runs as before."
            ),
        ));
    }
    for (own, first, names) in names_by_files(definitions.iter().filter(|one| !named(one))) {
        notices.push((
            ForeignNoticeSeverity::Notice,
            format!(
                "The model files \u{201c}{first}\u{201d} and \u{201c}{own}\u{201d} define {names} differently. The schematic's parts run what the project's \u{201c}{first}\u{201d} says, not what came with the schematic."
            ),
        ));
    }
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

/// Makes a simulation plan named after the cell, holding the drawing's
/// `analyses`, options, temperature, design variables, run-set axes and
/// measurements. A drawing with no analysis leaves the active plan as it is.
/// The new plan is the active one when `replace` says so; otherwise it joins
/// the project beside it. Returns what the import's summary says of the plan,
/// if it made one, and whether it is the active plan.
fn commit_plan(
    app: &mut RSpiceApp,
    cell: &str,
    plan: &ForeignPlan,
    analyses: SimulationPlan,
    model_files: Vec<ModelFileChoice>,
    replace: bool,
    notices: &mut Vec<(ForeignNoticeSeverity, String)>,
) -> (Option<String>, bool) {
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
    // An active plan runs the imported cell, which becomes the top cell; with
    // a configuration marked for runs it runs the top cell regardless.
    let design = if replace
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

/// Whether the drawing's `analyses` become the test the project runs, which
/// then simulates the drawing, or join it as another test.
fn active_test_question(app: &RSpiceApp, analyses: &SimulationPlan) -> ImportQuestion {
    let listed = |plan: &SimulationPlan| {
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
    let active = setup.active_plan_name();
    let ours = setup
        .stable_analysis_plan()
        .map_or_else(|_| "its analyses".to_owned(), listed);
    let top = app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    ImportQuestion {
        topic: ImportTopic::ActiveTest,
        label: "The project runs",
        answers: [
            "The schematic's test".to_owned(),
            format!("\u{201c}{active}\u{201d}, as it does now"),
        ],
        facts: format!(
            "The schematic's test runs {} on the schematic. \u{201c}{active}\u{201d} runs {ours} \
             on {}. The project keeps both tests.",
            listed(analyses),
            top.display_path()
        ),
    }
}

/// Imports the drawing's plan under `name`, making it the active plan when
/// `activate` says so; otherwise it joins the project beside the active
/// plan, which stays.
fn commit_plan_document(
    app: &mut RSpiceApp,
    name: &str,
    analysis_plan: SimulationPlan,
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
