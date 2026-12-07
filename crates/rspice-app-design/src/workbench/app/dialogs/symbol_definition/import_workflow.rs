//! Import LTspice symbol: a form in the style of Create hierarchy. Source,
//! Cell name, Library, the Model the symbol names, and a drawing of the
//! symbol as it will be placed; Import makes the cell and opens its symbol.

use egui::Context;

use super::SymbolImportDialogState;
use super::source_picker;
use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::{CellViewRef, ModelBoundSymbolDefinition};
use crate::ui::widgets::{CommandForm, DialogChoice};
use crate::workbench::app::dialogs::subcircuit_symbol::{SubcircuitChoice, subcircuit_definition};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::publish_symbol_definition_candidate;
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
    let preview = (!draft.source_text.is_empty()).then(|| import_candidate(draft, model));
    let refusal = draft
        .source_error
        .clone()
        .or_else(|| draft.validation_error.clone())
        .or_else(|| {
            preview
                .as_ref()
                .and_then(|preview| preview.as_ref().err().cloned())
        });
    let note = match &preview {
        None => Some("Choose the .asy file the vendor ships with the model.".to_owned()),
        Some(Ok(preview)) => Some(format!(
            "{} pins, matched to {}'s terminals in order.",
            preview.definition.pins.len(),
            preview.subcircuit.name
        )),
        Some(Err(_)) => None,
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
        source_picker::pick_symbol_source(draft);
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
            publish_symbol_definition_candidate(
                model,
                candidate,
                &library,
                &cell,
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
        "Imported {library}/{cell} from {} ({} pins, bound to {}).",
        draft.source_name,
        definition.pins.len(),
        subcircuit.name
    );
    model.record(LogSeverity::Info, LogSource::Studio, made.clone());
    workbench.prompt(made);
    draft.close_and_discard();
}

/// What Import makes of the draft, or why it cannot: the `.asy` read, bound
/// through its own attributes to a loaded subcircuit, as cell `cell_name` of
/// `library`, a cell that library does not hold yet.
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
    let graphic = rspice_model_library::symbol::ImportedGraphicSource::from_bytes(
        rspice_model_library::symbol::ImportedGraphicFormat::LtspiceAsy,
        &draft.source_name,
        draft.source_text.as_bytes(),
    )
    .map_err(|error| error.to_string())?;
    let (definition, subcircuit) =
        symbol_attribute_definition(model, &graphic, &draft.library, cell)?;
    let imported = crate::state::with_ltspice_drawing(
        draft.source_text.as_bytes(),
        &draft.source_name,
        definition,
    )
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

/// The definition an LTspice symbol binds by its own attributes:
/// `SpiceModel` (or `Value`, which LTspice falls back to) names the
/// subcircuit, `ModelFile` picks the model library imported from that file
/// when several hold the name, and the symbol's pin names, in `SpiceOrder`,
/// are the terminals it binds. A symbol whose `Prefix` names a device
/// rather than `X` is refused: a model card places from the shelf as its
/// family's own device.
fn symbol_attribute_definition(
    model: &Model,
    graphic: &rspice_model_library::symbol::ImportedGraphicSource,
    target_library: &str,
    cell: &str,
) -> Result<(ModelBoundSymbolDefinition, SubcircuitChoice), String> {
    let attribute = |key: &str| {
        graphic
            .attributes
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.trim().trim_matches('"'))
            .filter(|value| !value.is_empty())
    };
    let source_name = &graphic.source_name;
    let model_name = attribute("SpiceModel")
        .or_else(|| attribute("Value"))
        .ok_or_else(|| format!("{source_name} names no subcircuit to bind."))?;
    if let Some(prefix) = attribute("Prefix").filter(|prefix| !prefix.eq_ignore_ascii_case("X")) {
        return Err(format!(
            "{source_name} is a symbol for a {prefix} device; {model_name} places from the shelf."
        ));
    }
    let model_file = attribute("ModelFile")
        .map(|file| file.rsplit(['/', '\\']).next().unwrap_or(file).to_owned());
    // A definition read from the file `ModelFile` names is preferred; any
    // other library holding the name binds when none was read from it.
    let from_model_file = |path: Option<&std::path::Path>| {
        model_file.as_deref().is_none_or(|file| {
            path.and_then(std::path::Path::file_name)
                .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(file))
        })
    };
    let find = |preferred: bool| {
        model
            .model_library_manager
            .catalog()
            .libraries()
            .find_map(|library| {
                library
                    .subcircuits
                    .values()
                    .find(|interface| {
                        interface.name.eq_ignore_ascii_case(model_name)
                            && (!preferred
                                || from_model_file(
                                    interface
                                        .file_path
                                        .as_deref()
                                        .or(library.root_path.as_deref()),
                                ))
                    })
                    .and_then(|interface| SubcircuitChoice::of(library, interface))
            })
    };
    let choice = find(true).or_else(|| find(false)).ok_or_else(|| match &model_file {
        Some(file) => format!(
            "{source_name} binds {model_name} from {file}, which is not loaded; add {file} on the Models page."
        ),
        None => format!(
            "{source_name} binds {model_name}, which is not loaded; add its model file on the Models page."
        ),
    })?;
    let mut anchors = graphic.pin_anchors.iter().collect::<Vec<_>>();
    anchors.sort_by_key(|anchor| anchor.spice_order);
    let names = anchors
        .iter()
        .map(|anchor| anchor.name.clone())
        .collect::<Vec<_>>();
    // Roles read the symbol's own names (`In+`, `V-`); the terminals carry
    // their portable spelling (`In_p`, `V_n`).
    let roles = rspice_design::pin_roles::infer_pin_roles(&names, choice.description.as_deref());
    let terminals = names
        .iter()
        .map(|name| rspice_model_library::symbol::portable_terminal_name(name))
        .collect::<Vec<_>>();
    let definition =
        subcircuit_definition(model, (target_library, cell), &choice, &terminals, roles)?;
    Ok((definition, choice))
}
