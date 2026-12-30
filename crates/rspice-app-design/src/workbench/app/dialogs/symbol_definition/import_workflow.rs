//! Import LTspice symbol: a form in the style of Create hierarchy. Source,
//! Cell name, Library, the Model the symbol names, and a drawing of the
//! symbol as it will be placed; Import makes the cell and opens its symbol.
//! A model file the project does not have yet is found or chosen here, and
//! added with the symbol.

use egui::Context;
use rspice_design::foreign_schematic::{
    ForeignSymbolDefinition, looks_like_file, ltspice_symbol, parse_asy,
};

use super::source_picker;
use super::{SymbolImportDialogState, SymbolModelFile};
use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::{CellViewRef, ModelBoundSymbolDefinition};
use crate::ui::widgets::{CommandForm, DialogChoice};
use crate::workbench::app::dialogs::subcircuit_symbol::{SubcircuitChoice, subcircuit_definition};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::publish_symbol_with_model_file;
use crate::workbench::framework::requests::OpenInDesign;
use crate::workbench::state::WorkbenchSession;

pub const TITLE: &str = "Import LTspice symbol";
pub const IMPORT: &str = "Import";
pub const BROWSE: &str = "Browse\u{2026}";
const DESCRIPTION: &str =
    "Make a cell from a vendor's LTspice symbol, bound to the subcircuit it names.";
/// How tall the drawing of the symbol stands in the form.
const PREVIEW_HEIGHT: f32 = 200.0;

/// What Import would make of the draft: the definition, and the subcircuit
/// it binds.
pub struct ImportPreview {
    pub definition: ModelBoundSymbolDefinition,
    pub subcircuit: SubcircuitChoice,
}

pub(super) fn render_symbol_import_dialog(
    draft: &mut SymbolImportDialogState,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    ctx: &Context,
) {
    if !draft.open {
        return;
    }
    source_picker::take_symbol_source(draft, ctx);
    draft.follow_model_file(model, ctx);
    let preview = (!draft.source_text.is_empty()).then(|| import_candidate(draft, model));
    let reading = draft.model_file.reading();
    let refusal = draft
        .source_error
        .clone()
        .or_else(|| draft.validation_error.clone())
        .or_else(|| {
            preview
                .as_ref()
                .filter(|_| reading.is_none())
                .and_then(|preview| preview.as_ref().err().cloned())
        });
    let note = match &preview {
        None => Some("Choose the .asy file the vendor ships with the model.".to_owned()),
        Some(Ok(preview)) => Some(format!(
            "{} pins, matched to {}'s terminals in order.",
            preview.definition.pins.len(),
            preview.subcircuit.name
        )),
        Some(Err(_)) => reading,
    };
    let source = if draft.source_name.is_empty() {
        "None chosen".to_owned()
    } else {
        draft.source_name.clone()
    };
    let bound = preview
        .as_ref()
        .and_then(|preview| preview.as_ref().ok())
        .map_or_else(
            || "\u{2014}".to_owned(),
            |preview| {
                format!(
                    "{} / {}",
                    preview.subcircuit.library, preview.subcircuit.name
                )
            },
        );
    let drawn = preview
        .as_ref()
        .and_then(|preview| preview.as_ref().ok())
        .map(|preview| {
            let document = crate::state::materialize_symbol_document(&preview.definition);
            let ports = preview
                .definition
                .pins
                .iter()
                .map(crate::state::SymbolPinDefinition::port_spec)
                .collect::<Vec<_>>();
            (document, ports)
        });

    let mut browse = false;
    let mut browse_model_file = false;
    let mut edited = false;
    let mut library_pick = None;
    let choice = CommandForm::new(TITLE, IMPORT)
        .wide()
        .describe(DESCRIPTION)
        .primary_enabled(refusal.is_none() && matches!(preview, Some(Ok(_))))
        .status(match (&refusal, &note) {
            (Some(refusal), _) => Err(refusal.as_str()),
            (None, note) => Ok(note.as_deref()),
        })
        .show(ctx, |rows| {
            browse = rows.value_action("Source", &source, BROWSE);
            browse_model_file = draft.model_file.show(rows);
            let cell = egui::Id::new("import-ltspice-symbol-cell");
            edited |= rows
                .text("Cell name", cell, &mut draft.cell_name, "")
                .changed();
            library_pick = rows.select(
                "Library",
                "import-ltspice-symbol-library",
                &draft.library,
                &draft.libraries,
            );
            rows.value_mono("Model", &bound);
            let spoken = match &drawn {
                Some((document, _)) => format!("the symbol, {} pins", document.pins.len()),
                None => "nothing to draw yet".to_owned(),
            };
            rows.drawing("Preview", PREVIEW_HEIGHT, &spoken, |painter, rect| {
                if let Some((document, ports)) = &drawn {
                    let t = crate::ui::tokens::Tokens::get(painter.ctx());
                    rspice_schematic_editor::symbol_editor::draw_document_preview(
                        painter,
                        rect,
                        document,
                        ports,
                        &draft.cell_name,
                        t.color.symbol,
                    );
                }
            });
            Some(cell)
        });
    if browse {
        source_picker::pick_symbol_source(ctx);
    }
    if browse_model_file {
        draft.choose_model_file(model, ctx);
    }
    if let Some(library) = library_pick
        .and_then(|index| draft.libraries.get(index))
        .cloned()
    {
        draft.library = library;
        edited = true;
    }
    if edited {
        draft.validation_error = None;
    }
    match choice {
        DialogChoice::Primary => commit_symbol_import(draft, model, workbench),
        DialogChoice::Ghost | DialogChoice::Cancelled => draft.close_and_discard(),
        DialogChoice::Secondary | DialogChoice::None => {}
    }
    if !draft.open {
        source_picker::discard_symbol_source(ctx);
    }
}

/// Make the cell the draft describes and open its symbol, so the reader
/// sees the imported drawing at once.
fn commit_symbol_import(
    draft: &mut SymbolImportDialogState,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
) {
    let ImportPreview {
        definition,
        subcircuit,
    } = match import_candidate(draft, model) {
        Ok(preview) => preview,
        Err(error) => {
            draft.validation_error = Some(error);
            return;
        }
    };
    let library = definition.identity.library.clone();
    let cell = definition.identity.cell.clone();
    let model_file = draft.model_file.added().cloned();
    let with_file = match &draft.model_file {
        SymbolModelFile::Read { name, add, .. } if *add => {
            format!(" Added {name} to the project.")
        }
        _ => String::new(),
    };
    let mut candidate = model.library_manager.clone();
    let result = candidate
        .edit_library(&library)
        .ok_or_else(|| format!("{library} no longer exists."))
        .and_then(|mut target| {
            target
                .construct_symbol(&definition)
                .map_err(|error| error.to_string())
        })
        .and_then(|_| {
            publish_symbol_with_model_file(
                model,
                candidate,
                &library,
                &cell,
                model_file,
                format!("Import LTspice symbol {cell}"),
            )
        });
    if let Err(error) = result {
        draft.validation_error = Some(error);
        return;
    }
    model.library_manager.select_view(&library, &cell, "symbol");
    workbench
        .outbox
        .push(OpenInDesign(CellViewRef::new(&library, &cell, "symbol")));
    let made = format!(
        "Imported {library}/{cell} from {} ({} pins, bound to {}).{with_file}",
        draft.source_name,
        definition.pins.len(),
        subcircuit.name
    );
    model.record(LogSeverity::Info, LogSource::Studio, made.clone());
    workbench.prompt(made);
    draft.close_and_discard();
}

/// What Import makes of the draft, or why it cannot: the `.asy` read, bound
/// through its own attributes to a subcircuit of the project or of the model
/// file added with it, as cell `cell_name` of `library`, a cell that library
/// does not hold yet.
pub fn import_candidate(
    draft: &SymbolImportDialogState,
    model: &Model,
) -> Result<ImportPreview, String> {
    if draft.source_text.is_empty() {
        return Err("Choose an LTspice symbol.".to_owned());
    }
    let cell = draft.cell_name.trim();
    if !valid_cell_name(cell) {
        return Err(
            "A cell name is letters, digits and underscores, starting with a letter.".to_owned(),
        );
    }
    if model
        .library_manager
        .get_library(&draft.library)
        .and_then(|library| library.get_cell(cell))
        .is_some()
    {
        return Err(format!(
            "{} already has a cell {cell}: choose another name.",
            draft.library
        ));
    }
    let symbol =
        parse_asy(&draft.source_text).map_err(|error| format!("{}: {error}", draft.source_name))?;
    let (definition, subcircuit) = symbol_attribute_definition(model, &symbol, draft, cell)?;
    let imported =
        crate::state::with_ltspice_drawing(&draft.source_text, &draft.source_name, definition)
            .map_err(|error| error.to_string())?;
    Ok(ImportPreview {
        definition: imported,
        subcircuit,
    })
}

fn valid_cell_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// The subcircuit an LTspice symbol names by its own attributes.
pub(super) struct NamedSubcircuit {
    /// `SpiceModel`, or `Value`, which LTspice falls back to. Where
    /// `SpiceModel` is a library file, `Value2` is the subcircuit in it.
    pub(super) name: String,
    /// The model file `ModelFile` or `SpiceModel` names, without its folder.
    pub(super) file: Option<String>,
}

impl NamedSubcircuit {
    /// What `symbol`, read from `source_name`, names. A symbol whose `Prefix`
    /// names a device rather than `X` is refused: a model card places from
    /// the shelf as its family's own device.
    fn of(symbol: &ForeignSymbolDefinition, source_name: &str) -> Result<Self, String> {
        let attribute = |key: &str| {
            symbol
                .attribute(key)
                .map(|value| value.trim().trim_matches('"'))
                .filter(|value| !value.is_empty())
        };
        let spice_model = attribute("SpiceModel");
        let library = spice_model.filter(|model| looks_like_file(model));
        let model = match library {
            // The subcircuit's own parameters may follow its name.
            Some(_) => attribute("Value2").and_then(|line| line.split_whitespace().next()),
            None => spice_model,
        };
        let name = model
            .or_else(|| attribute("Value"))
            .ok_or_else(|| format!("{source_name} names no subcircuit to bind."))?;
        if let Some(prefix) = attribute("Prefix").filter(|prefix| !prefix.eq_ignore_ascii_case("X"))
        {
            return Err(format!(
                "{source_name} is a symbol for a {prefix} device; {name} places from the shelf."
            ));
        }
        let file = attribute("ModelFile")
            .or(library)
            .map(|file| file.rsplit(['/', '\\']).next().unwrap_or(file).to_owned())
            .filter(|file| !file.is_empty());
        Ok(Self {
            name: name.to_owned(),
            file,
        })
    }

    /// What the symbol of `draft` names, when no model file of the project
    /// defines it.
    pub(super) fn not_in_project(draft: &SymbolImportDialogState, model: &Model) -> Option<Self> {
        let symbol = parse_asy(&draft.source_text).ok()?;
        let named = Self::of(&symbol, &draft.source_name).ok()?;
        named.in_project(model).is_none().then_some(named)
    }

    /// The subcircuit as the project defines it. A definition read from the
    /// file the symbol names is preferred; any other library holding the name
    /// binds when none was read from it. Of those several sections of a file
    /// define, the open test's is taken.
    fn in_project(&self, model: &Model) -> Option<SubcircuitChoice> {
        let from_named_file = |choice: &SubcircuitChoice| {
            self.file.as_deref().is_none_or(|file| {
                let name = choice.source_path.file_name();
                name.is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(file))
            })
        };
        let mut other = None;
        for library in model.model_library_manager.catalog().libraries() {
            let Some(choice) = self.in_library(library, model) else {
                continue;
            };
            if from_named_file(&choice) {
                return Some(choice);
            }
            other.get_or_insert(choice);
        }
        other
    }
}

/// The definition an LTspice symbol binds by its own attributes: the
/// subcircuit it names, from the project or the model file `draft` adds with
/// it, and the symbol's pin names, in `SpiceOrder`, as the terminals it binds.
fn symbol_attribute_definition(
    model: &Model,
    symbol: &ForeignSymbolDefinition,
    draft: &SymbolImportDialogState,
    cell: &str,
) -> Result<(ModelBoundSymbolDefinition, SubcircuitChoice), String> {
    let source_name = &draft.source_name;
    let named = NamedSubcircuit::of(symbol, source_name)?;
    let added = draft.model_file.added();
    let choice = named
        .in_project(model)
        .or_else(|| added.and_then(|library| named.in_library(library, model)))
        .ok_or_else(|| named.missing(source_name, &draft.model_file, draft.folder.is_some()))?;
    let (_, names) = ltspice_symbol(symbol);
    // Roles read the symbol's own names (`In+`, `V-`); the terminals carry
    // their portable spelling (`In_p`, `V_n`).
    let roles = rspice_design::pin_roles::infer_pin_roles(&names, choice.description.as_deref());
    let terminals = names
        .iter()
        .map(|name| rspice_model_library::symbol::portable_terminal_name(name))
        .collect::<Vec<_>>();
    let definition =
        subcircuit_definition(model, (&draft.library, cell), &choice, &terminals, roles)?;
    Ok((definition, choice))
}
