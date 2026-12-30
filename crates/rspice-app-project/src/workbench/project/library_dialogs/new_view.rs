//! New View: a command form stating the target library and cell, asking for
//! a view name and the view type.

use egui::Context;

use crate::state::workspace::{starter_hdl_source, verilog_module_name, verilog_port_declaration};
use crate::ui::widgets::{CommandForm, DialogChoice};
use crate::workbench::app::dialogs::library::{LIBRARY_CATALOG_STALE_MESSAGE, validate_lcv_name};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::project::ProjectFeature;
use crate::workbench::project::commands::{ProjectRequest, ReservedLibraryRevision};
use crate::workbench::slots::ProjectState;
use crate::workbench::state::WorkbenchSession;
use rspice_design::symbol::generated::{GENERATED_SYMBOL_VIEW, store_generated_symbol};

/// Cell-view kinds backed by a complete, editable production surface.
///
/// Other persisted `ViewType` variants remain valid for project interchange,
/// but must not be offered by the creation workflow until their editor and
/// storage contract are implemented end to end.
pub const CREATABLE_VIEW_TYPES: [crate::state::ViewType; 6] = [
    crate::state::ViewType::Schematic,
    crate::state::ViewType::Testbench,
    crate::state::ViewType::Symbol,
    crate::state::ViewType::VerilogA,
    crate::state::ViewType::VerilogAms,
    crate::state::ViewType::Verilog,
];

/// What the Type list says: the view type in sentence case, a language by
/// its own name. The view keeps its lowercase name in the library and the
/// project: "schematic testbench symbol veriloga verilogams verilog"
/// beside capitalised labels.
pub const fn view_type_label(view_type: crate::state::ViewType) -> &'static str {
    match view_type {
        crate::state::ViewType::Schematic => "Schematic",
        crate::state::ViewType::Testbench => "Testbench",
        crate::state::ViewType::Symbol => "Symbol",
        crate::state::ViewType::VerilogA => "Verilog-A",
        crate::state::ViewType::VerilogAms => "Verilog-AMS",
        crate::state::ViewType::Verilog => "Verilog",
        _ => "Other",
    }
}

const fn is_creatable_view_type(view_type: crate::state::ViewType) -> bool {
    matches!(
        view_type,
        crate::state::ViewType::Schematic
            | crate::state::ViewType::Testbench
            | crate::state::ViewType::Symbol
            | crate::state::ViewType::VerilogA
            | crate::state::ViewType::VerilogAms
            | crate::state::ViewType::Verilog
    )
}

/// The cell New View adds a view to when it is invoked as a command: the cell
/// selected in the library, else the cell of the active document, while its
/// library can be written.
pub(crate) fn new_view_target(model: &Model) -> Option<(String, String)> {
    let selected = model
        .library_manager
        .selected_library
        .as_deref()
        .zip(model.library_manager.selected_cell.as_deref());
    let active = &model.workspace.content.active_view;
    selected
        .into_iter()
        .chain([(active.library.as_str(), active.cell.as_str())])
        .find(|(library, cell)| {
            model
                .library_manager
                .get_library(library)
                .is_some_and(|library| !library.read_only && library.get_cell(cell).is_some())
        })
        .map(|(library, cell)| (library.to_owned(), cell.to_owned()))
}

impl ProjectState {
    /// Open New View on the exact cell `library`/`cell`, against the library
    /// revision `model` holds now, preset to `view_type`, or for `None` to
    /// the first type the cell does not have yet.
    ///
    /// The target is resolved before any dialog state changes. This keeps a
    /// stale row click from opening an apparently valid transaction against a
    /// different or read-only object.
    pub fn open_new_view_dialog(
        &mut self,
        model: &Model,
        library: &str,
        cell: &str,
    ) -> Result<(), String> {
        let view_type = new_view_opening(model, library, cell)?;
        self.new_view_library = library.to_owned();
        self.new_view_cell = cell.to_owned();
        self.new_view_name = view_type.display_name().to_owned();
        self.new_view_name_edited = false;
        self.new_view_type = view_type;
        self.new_view_error = None;
        self.new_view_library_revision = model.library_manager.revision();
        self.new_view_dialog = true;
        Ok(())
    }
}

/// The symbol view the cell `library`/`cell` already has, the one named
/// `symbol` first, which Create symbol opens rather than offering a second.
pub fn existing_symbol_view(
    model: &Model,
    library: &str,
    cell: &str,
) -> Option<crate::state::CellViewRef> {
    let cell_target = model.library_manager.get_library(library)?.get_cell(cell)?;
    let mut symbols = cell_target
        .views_sorted()
        .into_iter()
        .filter(|view| view.view_type == crate::state::ViewType::Symbol)
        .collect::<Vec<_>>();
    symbols.sort_by_key(|view| view.name != crate::state::ViewType::Symbol.display_name());
    symbols
        .first()
        .map(|view| crate::state::CellViewRef::new(library, cell, &view.name))
}

/// The view type New View opens on for the exact cell `library`/`cell`:
/// the first type it creates that the cell does not have yet. A cell that
/// no longer exists, or whose library is read-only, is refused.
pub(crate) fn new_view_opening(
    model: &Model,
    library: &str,
    cell: &str,
) -> Result<crate::state::ViewType, String> {
    let target = model
        .library_manager
        .get_library(library)
        .ok_or_else(|| format!("Library '{library}' no longer exists."))?;
    if target.read_only {
        return Err(format!(
            "Library '{library}' is read-only; a new view cannot be created."
        ));
    }
    let cell_target = target
        .get_cell(cell)
        .ok_or_else(|| format!("Cell '{library}/{cell}' no longer exists."))?;
    Ok(CREATABLE_VIEW_TYPES
        .into_iter()
        .find(|view_type| {
            !cell_target
                .views
                .values()
                .any(|view| view.view_type == *view_type)
        })
        .unwrap_or(crate::state::ViewType::Schematic))
}

/// The view types New View offers on cell `library`/`cell`: every type it
/// creates, less Symbol on a cell that has one. A placed instance draws the
/// cell's one symbol, so a second could never be placed.
pub fn offered_view_types(model: &Model, library: &str, cell: &str) -> Vec<crate::state::ViewType> {
    let has_symbol = existing_symbol_view(model, library, cell).is_some();
    CREATABLE_VIEW_TYPES
        .into_iter()
        .filter(|view_type| !(has_symbol && *view_type == crate::state::ViewType::Symbol))
        .collect()
}

/// Why Create is waiting while the view has no name.
pub const NEW_VIEW_NAME_MISSING: &str = "Enter a name for the view.";

/// What the footer says about the view name when Create cannot run on it.
pub enum NameLine {
    /// Nothing typed yet: what Create waits for, not a refusal.
    Missing,
    /// A name the library would refuse, and why.
    Refused(String),
}

pub fn new_view_name_line(name: &str) -> Option<NameLine> {
    let name = name.trim();
    if name.is_empty() {
        return Some(NameLine::Missing);
    }
    validate_lcv_name(name, "View name").map(NameLine::Refused)
}

impl ProjectFeature {
    /// Draw New View. What a created view leaves outside its catalog change
    /// goes to the shell, which carries it out as the dialog returns.
    pub fn process_new_view_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        if !cx.state.new_view_dialog {
            return;
        }

        let mut should_close = false;
        let mut should_create = false;

        let catalog_current =
            cx.model.library_manager.revision() == cx.state.new_view_library_revision;
        if !catalog_current {
            cx.state.new_view_error = Some(LIBRARY_CATALOG_STALE_MESSAGE.to_owned());
        }
        let dialogs = &mut *cx.state;
        let name_refusal = new_view_name_line(&dialogs.new_view_name);
        let can_create = name_refusal.is_none()
            && !dialogs.new_view_library.is_empty()
            && !dialogs.new_view_cell.is_empty()
            && is_creatable_view_type(dialogs.new_view_type)
            && catalog_current;
        let error = dialogs.new_view_error.clone();
        let name_id = egui::Id::new("library.new-view.name");
        let offered =
            offered_view_types(cx.model, &dialogs.new_view_library, &dialogs.new_view_cell);
        let type_names = offered
            .iter()
            .map(|view_type| view_type_label(*view_type).to_owned())
            .collect::<Vec<_>>();

        // Six types are more than one row of segments holds, so Type is
        // one list, as Virtuoso's New File form offers its types; the form
        // keeps the card its option rows set.
        let choice = CommandForm::new("New view", "Create")
            .option_columns()
            .describe("Create a named view of the selected type in this library cell.")
            .primary_enabled(can_create)
            // What Create waits for, or why it refuses the name, stands in
            // the footer beside it, as New cell's does, so the rows keep one
            // pitch and the body ends at its last row.
            .status(match (&error, &name_refusal) {
                (Some(error), _) => Err(error.as_str()),
                (None, Some(NameLine::Missing)) => Ok(Some(NEW_VIEW_NAME_MISSING)),
                (None, Some(NameLine::Refused(refusal))) => Err(refusal.as_str()),
                (None, None) => Ok(None),
            })
            .show(ctx, |rows| {
                rows.value("Library", &dialogs.new_view_library);
                rows.value("Cell", &dialogs.new_view_cell);
                if rows
                    .text_sans("View name", name_id, &mut dialogs.new_view_name, "")
                    .changed()
                {
                    dialogs.new_view_name_edited = true;
                }
                let picked = rows.select(
                    "Type",
                    "library.new-view.type",
                    view_type_label(dialogs.new_view_type),
                    &type_names,
                );
                if let Some(&view_type) = picked.and_then(|index| offered.get(index)) {
                    dialogs.new_view_type = view_type;
                    // The name the dialog offered follows the type until the
                    // reader types one of their own.
                    if !dialogs.new_view_name_edited {
                        dialogs.new_view_name = dialogs.new_view_type.display_name().to_owned();
                    }
                }
                Some(name_id)
            });

        match choice {
            DialogChoice::Primary => should_create = true,
            DialogChoice::Ghost | DialogChoice::Cancelled => should_close = true,
            DialogChoice::Secondary | DialogChoice::None => {}
        }

        if should_create {
            should_close |= create_new_view(cx);
        }

        if should_close {
            cx.state.new_view_dialog = false;
            cx.state.new_view_name.clear();
            cx.state.new_view_name_edited = false;
            cx.state.new_view_error = None;
        }
    }
}

/// Create the view the dialog names, and whether it was created. A refusal
/// is stated in the dialog and changes nothing.
pub fn create_new_view(cx: &mut Cx<'_, ProjectFeature>) -> bool {
    let view_name = cx.state.new_view_name.trim().to_string();
    let library = cx.state.new_view_library.clone();
    let cell = cx.state.new_view_cell.clone();

    if cx.model.library_manager.revision() != cx.state.new_view_library_revision {
        cx.state.new_view_error = Some(LIBRARY_CATALOG_STALE_MESSAGE.to_owned());
        return false;
    }
    if let Some(error) = validate_lcv_name(&view_name, "View name") {
        cx.state.new_view_error = Some(error);
        return false;
    }
    if library.is_empty() {
        cx.state.new_view_error = Some("Library cannot be empty".to_string());
        return false;
    }
    if cell.is_empty() {
        cx.state.new_view_error = Some("Cell cannot be empty".to_string());
        return false;
    }
    let view_type = cx.state.new_view_type;
    if !is_creatable_view_type(view_type) {
        cx.state.new_view_error = Some(format!(
            "{} views cannot be created until their production editor and storage workflow are available",
            view_type.display_name()
        ));
        return false;
    }

    let Some(lib_ro) = cx.model.library_manager.get_library(&library) else {
        cx.state.new_view_error = Some(format!("Library '{}' not found", library));
        return false;
    };
    if lib_ro.read_only {
        cx.state.new_view_error = Some(format!(
            "Library '{library}' is read only; create the view in an editable library"
        ));
        return false;
    }
    let Some(cell_ro) = lib_ro.get_cell(&cell) else {
        cx.state.new_view_error = Some(format!(
            "Cell '{}' not found in library '{}'",
            cell, library
        ));
        return false;
    };
    let requested_identity =
        crate::state::canonical_cell_view_owner_key(&library, &cell, &view_name);
    if cell_ro.views.values().any(|view| {
        crate::state::canonical_cell_view_owner_key(&library, &cell, &view.name)
            == requested_identity
    }) {
        cx.state.new_view_error = Some(format!(
            "View '{}' clashes with an existing view in cell '{}' (view names ignore letter case)",
            view_name, cell
        ));
        return false;
    }
    if view_type == crate::state::ViewType::Symbol
        && let Some(symbol) = existing_symbol_view(cx.model, &library, &cell)
    {
        cx.state.new_view_error = Some(format!("{cell} has a symbol already: {}.", symbol.view));
        return false;
    }

    if view_type.is_hdl_source() {
        return create_hdl_cell_view(cx, &library, &cell, &view_name, view_type);
    }

    let seeded_view = if view_type == crate::state::ViewType::Symbol {
        let drawing = drawing_interface(cx.model, &library, &cell);
        seeded_symbol_view(
            &view_name,
            &drawing.map(|(ports, _)| ports).unwrap_or_default(),
        )
    } else {
        Ok(crate::state::View::new(&view_name, view_type))
    };
    match seeded_view.and_then(|view| add_created_view(cx.model, cx.wb, (&library, &cell), view)) {
        Ok(()) => {
            cx.state.new_view_error = None;
            true
        }
        Err(error) => {
            cx.state.new_view_error = Some(error);
            false
        }
    }
}

/// Create symbol on the schematic `drawing` in front: its cell's symbol,
/// drawn from that schematic's ports, made and opened in one step. A cell
/// that has a symbol has it opened instead.
pub fn create_symbol_for_drawing(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    drawing: &crate::state::CellViewRef,
) -> Result<(), String> {
    if let Some(symbol) = existing_symbol_view(model, &drawing.library, &drawing.cell) {
        wb.outbox.push(ProjectRequest::OpenView(
            symbol,
            crate::state::ViewType::Symbol,
        ));
        return Ok(());
    }
    new_view_opening(model, &drawing.library, &drawing.cell)?;
    let ports = schematic_ports(model, drawing);
    let view = seeded_symbol_view(crate::state::ViewType::Symbol.display_name(), &ports)?;
    add_created_view(model, wb, (&drawing.library, &drawing.cell), view)
}

/// Add `view` to cell `library`/`cell`, and hand the shell what it leaves:
/// a schematic's document, the revision, the line in the log, and the view
/// opened when an editor draws it.
fn add_created_view(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    (library, cell): (&str, &str),
    view: crate::state::View,
) -> Result<(), String> {
    let view_name = view.name.clone();
    let view_type = view.view_type;
    let project_mutation = model.preflight_project_library_mutation(
        crate::state::ProjectLibraryMutation::CreateView {
            library: library.to_owned(),
            cell: cell.to_owned(),
            view: view_name.clone(),
        },
    )?;
    let Some(mut lib) = model.library_manager.edit_library(library) else {
        return Err(format!("Library '{library}' not found"));
    };
    if lib.add_view(cell, view).is_none() {
        return Err(format!("Cell '{cell}' not found in library '{library}'"));
    }
    let reference = crate::state::CellViewRef::new(library, cell, &view_name);
    let draws_schematic = matches!(
        view_type,
        crate::state::ViewType::Schematic | crate::state::ViewType::Testbench
    );
    let opens = draws_schematic || view_type == crate::state::ViewType::Symbol;
    wb.outbox.push(ProjectRequest::CellViewsCreated {
        schematics: draws_schematic
            .then(|| reference.clone())
            .into_iter()
            .collect(),
        mutation: ReservedLibraryRevision::new(project_mutation),
        notice: format!("Created view '{view_name}' in cell '{cell}'."),
        open: opens.then_some(reference),
    });
    Ok(())
}

/// Create a Verilog, Verilog-A or Verilog-AMS view. A view refused leaves
/// nothing in the project's folder: the source's file, when one was written,
/// goes again.
fn create_hdl_cell_view(
    cx: &mut Cx<'_, ProjectFeature>,
    library: &str,
    cell: &str,
    view_name: &str,
    view_type: crate::state::ViewType,
) -> bool {
    let mut written = None;
    let created = make_hdl_cell_view(cx, library, cell, view_name, view_type, &mut written);
    if let (Err(_), Some(file)) = (&created, written)
        && let Err(error) = std::fs::remove_file(&file)
    {
        log::warn!("{} could not be removed: {error}", file.display());
    }
    cx.state.new_view_error = created.err();
    cx.state.new_view_error.is_none()
}

/// A project source seeded with a starter module for the cell's interface,
/// compiled before anything is kept, so the view opens with the symbol its
/// module's ports draw. All three languages take this one path; only the
/// root file's extension and the starter's dialect differ. `written` is the
/// file the source is kept in, once it is on the disk.
fn make_hdl_cell_view(
    cx: &mut Cx<'_, ProjectFeature>,
    library: &str,
    cell: &str,
    view_name: &str,
    view_type: crate::state::ViewType,
    written: &mut Option<std::path::PathBuf>,
) -> Result<(), String> {
    let language = view_type.caption();
    let reference = crate::state::CellViewRef::new(library, cell, view_name);
    let project_mutation = cx.model.preflight_project_library_mutation(
        crate::state::ProjectLibraryMutation::CreateView {
            library: library.to_owned(),
            cell: cell.to_owned(),
            view: view_name.to_owned(),
        },
    )?;
    let ports = cell_interface(cx.model, library, cell)?;
    let module_name = verilog_module_name(cell);
    if let Some(invalid) = ports
        .iter()
        .find(|port| verilog_port_declaration(&port.name).is_none())
    {
        return Err(format!(
            "Interface port '{}' is not a valid {language} identifier; rename the cell port before creating this view",
            invalid.name
        ));
    }
    let source = starter_hdl_source(view_type, &module_name, &ports);
    let root_path = format!(
        "{module_name}{}",
        view_type.hdl_root_extension().unwrap_or(".va")
    );
    let mut bundle = crate::state::ProjectSourceBundle::try_new(
        crate::state::ProjectSourceOwner::cell_view(reference.clone()),
        root_path,
        source,
        [],
        [],
    )
    .map_err(|error| format!("The {language} source bundle could not be created: {error}"))?;
    // The source is kept in a file in the project's folder, written before
    // the compile, whose record names the source as it is kept. A library in
    // a folder of its own keeps its sources in its own files.
    #[cfg(target_arch = "wasm32")]
    let _ = written;
    #[cfg(not(target_arch = "wasm32"))]
    if !cx.model.library_manager.is_referenced(library) {
        let folder = cx.model.workspace.content.project.data_root();
        crate::state::workspace::keep_bundle_in_file(&mut bundle, None, folder)?;
        *written = bundle.file_path(folder);
    }
    let receipt = crate::workbench::app_state::model::compile_project_bundle_receipt(
        cx.model.workspace.content.project.id(),
        &bundle,
        Some(&module_name),
    )
    .map_err(|diagnostics| {
        let detail = diagnostics
            .first()
            .map(|diagnostic| format!("{}: {}", diagnostic.message, diagnostic.detail))
            .unwrap_or_else(|| "the compiler returned no diagnostic".to_owned());
        format!("The {language} starter module did not compile: {detail}")
    })?;
    bundle.mark_validated().map_err(|error| {
        format!(
            "RSpice could not record that the {language} source compiled: {error}. Create the view again."
        )
    })?;
    crate::workbench::app_state::model::record_starter_compile(&mut bundle, &receipt).map_err(
        |error| format!("The {language} starter module's compile could not be kept: {error}"),
    )?;

    // Prepare both durable stores on clones. No live project mutation is
    // visible until the complete view/source transaction has succeeded.
    let mut candidate_sources = cx.model.workspace.content.project_sources.clone();
    candidate_sources.insert_bundle(bundle).map_err(|error| {
        format!(
            "The {language} source could not be added to the project: {error}. Create the view again."
        )
    })?;
    // The ports with their directions, as the module's compile declares
    // them: a list of names alone reads back as every port inout, and a
    // hand-drawn symbol's input and output pins then look turned.
    let interface = crate::workbench::app_state::model::compiled_interface_metadata(
        receipt.compilation.report(),
    )
    .map_err(|error| {
        format!(
            "The {language} module's pins could not be saved with the view: {error}. Create the view again."
        )
    })?;
    let mut view = crate::state::View::new(view_name, view_type);
    view.metadata
        .insert("veriloga.module".to_owned(), module_name);
    for (key, value) in interface {
        view.metadata.insert(key.to_owned(), value);
    }
    let mut candidate_libraries = cx.model.library_manager.clone();
    candidate_libraries
        .edit_library(library)
        .ok_or_else(|| format!("Library '{library}' not found"))?
        .add_view(cell, view)
        .ok_or_else(|| format!("Cell '{cell}' not found in library '{library}'"))?;

    cx.model.workspace.content.project_sources = candidate_sources;
    cx.model.workspace.content.project_sources_dirty = true;
    cx.model.library_manager = candidate_libraries;
    // The new view is a cell view, so it opens as a Design document.
    cx.wb.outbox.push(ProjectRequest::ViewOpened {
        mutation: ReservedLibraryRevision::new(project_mutation),
        view: reference,
        veriloga: Some(Box::new(receipt)),
        notice: format!(
            "Created {language} view '{view_name}' for cell '{cell}' and opened its source."
        ),
    });
    Ok(())
}

/// A symbol view seeded from a cell's interface `ports`.
///
/// [`GENERATED_SYMBOL_VIEW`] additionally carries the `generated` marker, so
/// the schematic keeps the symbol in step as ports come and go until the
/// first hand edit takes ownership by clearing the marker.
pub fn seeded_symbol_view(
    view_name: &str,
    ports: &[crate::state::PortSpec],
) -> Result<crate::state::View, String> {
    let mut view = crate::state::View::new(view_name, crate::state::ViewType::Symbol);
    let stored = if view_name == GENERATED_SYMBOL_VIEW {
        store_generated_symbol(&mut view, ports, |_| None)
    } else {
        crate::state::SymbolDocument::generated_from_ports(ports).store_in_view(&mut view)
    };
    stored.map_err(|error| format!("The generated symbol could not be encoded: {error}"))?;
    Ok(view)
}

/// The interface the schematic `reference` declares right now: the working
/// copy of an open document outranks its stored buffer.
fn schematic_ports(
    model: &Model,
    reference: &crate::state::CellViewRef,
) -> Vec<crate::state::PortSpec> {
    if model.workspace.content.active_view == *reference {
        return model.schematic.document().interface_ports();
    }
    model
        .workspace
        .content
        .schematic_buffers
        .get(&reference.key())
        .map(|schematic| schematic.document().interface_ports())
        .unwrap_or_default()
}

/// The cell's views, the ones that declare its interface first: a drawing
/// before a symbol, and of each kind the one named as its type is before the
/// others.
fn views_by_interface<'a>(
    model: &'a Model,
    library: &str,
    cell: &str,
) -> Vec<&'a crate::state::View> {
    let record = model
        .library_manager
        .get_library(library)
        .and_then(|found| found.get_cell(cell));
    let mut views = record
        .map(|record| record.views.values().collect::<Vec<_>>())
        .unwrap_or_default();
    views.sort_by(|left, right| {
        interface_view_rank(left)
            .cmp(&interface_view_rank(right))
            .then_with(|| left.name.cmp(&right.name))
    });
    views
}

/// The ports, in their order, of the cell's first drawing that declares any,
/// and that drawing.
fn drawing_interface(
    model: &Model,
    library: &str,
    cell: &str,
) -> Option<(Vec<crate::state::PortSpec>, crate::state::CellViewRef)> {
    views_by_interface(model, library, cell)
        .into_iter()
        .filter(|view| {
            matches!(
                view.view_type,
                crate::state::ViewType::Schematic | crate::state::ViewType::Testbench
            )
        })
        .map(|view| crate::state::CellViewRef::new(library, cell, &view.name))
        .map(|reference| (schematic_ports(model, &reference), reference))
        .find(|(ports, _)| !ports.is_empty())
}

/// The interface a new source view of the cell takes: its drawing's; where no
/// drawing declares one, the pins of its symbol. A cell that declares no
/// interface yet has none, and the first compile of a module made for it is
/// what defines the ports.
///
/// Instances are wired by pin name, so a symbol may hold the pins in another
/// order than the drawing. One that holds other pins is refused, each named.
fn cell_interface(
    model: &Model,
    library: &str,
    cell: &str,
) -> Result<Vec<crate::state::PortSpec>, String> {
    let mut symbol = None;
    for view in views_by_interface(model, library, cell) {
        if view.view_type != crate::state::ViewType::Symbol {
            continue;
        }
        let document = crate::state::SymbolDocument::load_from_view(view).map_err(|error| {
            format!(
                "The symbol interface in {library}/{cell}/{} is invalid: {error}",
                view.name
            )
        })?;
        if document.pins.is_empty() {
            continue;
        }
        let ports = document
            .pins
            .into_iter()
            .map(|pin| crate::state::PortSpec {
                name: pin.name,
                direction: pin.direction,
            })
            .collect::<Vec<_>>();
        let reference = crate::state::CellViewRef::new(library, cell, &view.name);
        validate_unique_ports(&reference.display_path(), &ports)?;
        symbol = Some((ports, reference));
        break;
    }
    let Some((ports, drawing)) = drawing_interface(model, library, cell) else {
        return Ok(symbol.map(|(ports, _)| ports).unwrap_or_default());
    };
    validate_unique_ports(&drawing.display_path(), &ports)?;
    if let Some((pins, symbol)) = symbol {
        let differing = differing_pins(&ports, &pins);
        if !differing.is_empty() {
            return Err(format!(
                "The pins of {} and {} differ: {}. Make them agree, then create the view.",
                drawing.display_path(),
                symbol.display_path(),
                differing.join("; ")
            ));
        }
    }
    Ok(ports)
}

/// Each pin a drawing's `ports` and its symbol's `pins` do not share, or
/// give another direction, in words.
fn differing_pins(
    ports: &[crate::state::PortSpec],
    pins: &[crate::state::PortSpec],
) -> Vec<String> {
    let named = |of: &[crate::state::PortSpec], name: &str| {
        of.iter()
            .find(|port| port.name.eq_ignore_ascii_case(name))
            .map(|port| port.direction)
    };
    let mut differing = ports
        .iter()
        .filter_map(|port| match named(pins, &port.name) {
            None => Some(format!("{} is not on the symbol", port.name)),
            Some(direction) if direction != port.direction => Some(format!(
                "{} is {} in the drawing and {} on the symbol",
                port.name,
                direction_in_words(port.direction),
                direction_in_words(direction)
            )),
            Some(_) => None,
        })
        .collect::<Vec<_>>();
    differing.extend(
        pins.iter()
            .filter(|pin| named(ports, &pin.name).is_none())
            .map(|pin| format!("{} is only on the symbol", pin.name)),
    );
    differing
}

const fn direction_in_words(direction: crate::state::PortDirection) -> &'static str {
    match direction {
        crate::state::PortDirection::In => "an input",
        crate::state::PortDirection::Out => "an output",
        crate::state::PortDirection::InOut => "bidirectional",
        crate::state::PortDirection::Supply => "a supply",
    }
}

fn interface_view_rank(view: &crate::state::View) -> (u8, u8) {
    let kind = match view.view_type {
        crate::state::ViewType::Schematic => 0,
        crate::state::ViewType::Testbench => 1,
        crate::state::ViewType::Symbol => 2,
        _ => 3,
    };
    let canonical_name = u8::from(!matches!(
        view.name.as_str(),
        "schematic" | "testbench" | "symbol"
    ));
    (kind, canonical_name)
}

fn validate_unique_ports(source: &str, ports: &[crate::state::PortSpec]) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    for port in ports {
        let key = port.name.to_ascii_lowercase();
        if !names.insert(key) {
            return Err(format!(
                "The interface in '{source}' declares port '{}' more than once",
                port.name
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Cell, CellViewRef, Library, View, ViewType};
    use crate::workbench::project::commands::ProjectCommand;
    use crate::workbench::project::tests::harness;

    #[test]
    fn new_view_entry_point_resolves_exact_writable_cell_before_opening() {
        let mut harness = harness();
        let mut library = Library::new("entry_point_test");
        let mut cell = Cell::new("filter");
        cell.add_view(View::new("symbol", ViewType::Symbol));
        library.add_cell(cell);
        harness.model.library_manager.add_library(library);

        harness
            .state
            .open_new_view_dialog(&harness.model, "entry_point_test", "filter")
            .expect("writable exact target should open");

        assert!(harness.state.new_view_dialog);
        assert_eq!(harness.state.new_view_library, "entry_point_test");
        assert_eq!(harness.state.new_view_cell, "filter");
        assert_eq!(harness.state.new_view_type, ViewType::Schematic);
        assert_eq!(harness.state.new_view_name, "schematic");
        assert!(harness.state.new_view_error.is_none());
        assert_eq!(
            harness.state.new_view_library_revision,
            harness.model.library_manager.revision()
        );
    }

    /// New view opens on the first type the cell lacks.
    #[test]
    fn new_view_opens_on_the_first_type_the_cell_lacks() {
        let mut harness = harness();
        let mut library = Library::new("preset_test");
        let mut cell = Cell::new("amp");
        cell.add_view(View::new("schematic", ViewType::Schematic));
        library.add_cell(cell);
        harness.model.library_manager.add_library(library);

        harness
            .state
            .open_new_view_dialog(&harness.model, "preset_test", "amp")
            .expect("writable target");
        assert_eq!(harness.state.new_view_type, ViewType::Testbench);
        assert_eq!(harness.state.new_view_name, "testbench");
    }

    /// A cell has one symbol, the one its placed instances draw: New view
    /// offers no second, and a Symbol asked for anyway is refused with the
    /// library unchanged.
    #[test]
    fn new_view_offers_no_second_symbol() {
        let mut harness = harness();
        let mut library = Library::new("one_symbol");
        let mut cell = Cell::new("amp");
        cell.add_view(View::new("schematic", ViewType::Schematic));
        cell.add_view(View::new("symbol", ViewType::Symbol));
        library.add_cell(cell);
        harness.model.library_manager.add_library(library);
        let mut bare = Library::new("bare");
        bare.add_cell(Cell::new("amp"));
        harness.model.library_manager.add_library(bare);

        assert!(
            !offered_view_types(&harness.model, "one_symbol", "amp").contains(&ViewType::Symbol)
        );
        assert!(offered_view_types(&harness.model, "bare", "amp").contains(&ViewType::Symbol));

        harness
            .state
            .open_new_view_dialog(&harness.model, "one_symbol", "amp")
            .expect("writable target");
        harness.state.new_view_type = ViewType::Symbol;
        harness.state.new_view_name = "symbol_alt".to_owned();
        let revision = harness.model.library_manager.revision();
        assert!(!create_new_view(&mut harness.cx()));
        assert_eq!(
            harness.state.new_view_error.as_deref(),
            Some("amp has a symbol already: symbol.")
        );
        assert_eq!(harness.model.library_manager.revision(), revision);
    }

    /// Create symbol on a cell that already has a symbol opens that symbol
    /// and offers no second one.
    #[test]
    fn create_symbol_opens_the_symbol_a_cell_already_has() {
        let mut harness = harness();
        let top = harness.model.workspace.content.active_view.clone();
        harness
            .model
            .library_manager
            .edit_library(&top.library)
            .expect("the project library")
            .add_view(&top.cell, View::new("alt", ViewType::Symbol))
            .expect("the top cell");
        harness
            .model
            .library_manager
            .edit_library(&top.library)
            .expect("the project library")
            .add_view(&top.cell, View::new("symbol", ViewType::Symbol))
            .expect("the top cell");

        harness.execute(ProjectCommand::CreateSymbol.key());

        assert!(!harness.state.new_view_dialog);
        assert!(matches!(
            harness.wb.outbox.take::<ProjectRequest>(),
            Some(ProjectRequest::OpenView(reference, ViewType::Symbol))
                if reference == CellViewRef::new(&top.library, &top.cell, "symbol")
        ));
    }

    #[test]
    fn new_view_entry_point_rejects_read_only_or_stale_target_without_mutation() {
        let mut harness = harness();
        let mut library = Library::new("entry_point_read_only");
        library.read_only = true;
        library.add_cell(Cell::new("filter"));
        harness.model.library_manager.add_library(library);
        harness.state.new_view_library = "sentinel".to_owned();

        let read_only_error = harness
            .state
            .open_new_view_dialog(&harness.model, "entry_point_read_only", "filter")
            .expect_err("read-only target must fail closed");
        let stale_error = harness
            .state
            .open_new_view_dialog(&harness.model, "missing", "filter")
            .expect_err("stale target must fail closed");

        assert!(read_only_error.contains("read-only"));
        assert!(stale_error.contains("no longer exists"));
        assert!(!harness.state.new_view_dialog);
        assert_eq!(harness.state.new_view_library, "sentinel");
    }

    /// New view makes a Verilog or a Verilog-AMS view by the path it makes a
    /// Verilog-A one: a project source seeded with a module for the cell's
    /// ports, under the root file its language names, compiled before it is
    /// kept and opened with that compile's receipt. A Verilog starter is
    /// IEEE 1364 alone, its ports discrete nets.
    #[test]
    fn new_view_creates_verilog_and_verilog_ams_views_on_the_verilog_a_path() {
        use crate::state::{PortDirection, PortSpec, ProjectSourceOwner};

        for (view_type, root, header, discipline) in [
            (ViewType::Verilog, "amp.v", false, "wire"),
            (ViewType::VerilogAms, "amp.vams", true, "electrical"),
        ] {
            let mut harness = harness();
            harness.open_project_session();
            let mut library = Library::new("hdl_test");
            let mut cell = Cell::new("amp");
            let ports = [
                PortSpec {
                    name: "a".to_owned(),
                    direction: PortDirection::In,
                },
                PortSpec {
                    name: "y".to_owned(),
                    direction: PortDirection::Out,
                },
            ];
            cell.add_view(seeded_symbol_view("symbol", &ports).expect("a symbol"));
            library.add_cell(cell);
            harness.model.library_manager.add_library(library);
            harness
                .state
                .open_new_view_dialog(&harness.model, "hdl_test", "amp")
                .expect("a writable cell");
            harness.state.new_view_type = view_type;
            harness.state.new_view_name = view_type.display_name().to_owned();

            assert!(
                create_new_view(&mut harness.cx()),
                "{view_type:?}: {:?}",
                harness.state.new_view_error
            );

            let reference = CellViewRef::new("hdl_test", "amp", view_type.display_name());
            let view = harness
                .model
                .library_manager
                .get_library("hdl_test")
                .and_then(|library| library.get_cell("amp"))
                .and_then(|cell| cell.get_view(view_type.display_name()))
                .expect("the view is kept");
            assert_eq!(view.view_type, view_type);
            assert_eq!(
                view.metadata.get("veriloga.module").map(String::as_str),
                Some("amp")
            );
            let bundle = harness
                .model
                .workspace
                .content
                .project_sources
                .bundle_for_owner(&ProjectSourceOwner::cell_view(reference.clone()))
                .expect("the view owns its source");
            assert_eq!(bundle.root().logical_path(), root);
            let source = bundle.root().content();
            assert_eq!(source.contains("`include"), header, "{source}");
            assert!(
                source.contains(&format!("    {discipline} a, y;")),
                "{source}"
            );
            match harness.wb.outbox.take::<ProjectRequest>() {
                Some(ProjectRequest::ViewOpened { view, veriloga, .. }) => {
                    assert_eq!(view, reference);
                    let receipt = veriloga.expect("the compile's receipt");
                    let abi = &receipt.compilation.report().abi;
                    assert_eq!(abi.module_name.as_str(), "amp");
                    assert_eq!(
                        abi.formal_ports
                            .iter()
                            .map(|port| port.name.as_str())
                            .collect::<Vec<_>>(),
                        ["a", "y"]
                    );
                }
                _ => panic!("{view_type:?} opens with its receipt"),
            }
        }
    }

    #[test]
    fn creation_catalog_contains_only_views_with_production_editors() {
        assert!(CREATABLE_VIEW_TYPES.into_iter().all(is_creatable_view_type));
        assert!(
            crate::state::ViewType::ALL
                .into_iter()
                .filter(|view_type| !is_creatable_view_type(*view_type))
                .all(|view_type| !CREATABLE_VIEW_TYPES.contains(&view_type))
        );
    }
}
