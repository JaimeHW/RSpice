//! New Verilog-A device…: a cell whose module the reader writes next.
//!
//! The form asks which library, what the cell is called, and which ports the
//! module starts with: a table of a row each, a name and a direction. A bus
//! is a name too, `d[7:0]`. Every port is electrical. The module declares
//! them in the table's order, and the generated symbol's pins follow. They
//! are a starting point only: once the module compiles, it defines them, so
//! the table may be left empty, and a row left without a name declares
//! nothing; nothing is invented in its place.
//!
//! A port name the module could not declare is refused on its own row, and
//! Create is off while any row is. The cell name is refused as New cell
//! refuses one: when Create is pressed, in the footer, with the field marked
//! invalid, until the name is edited. The footer says nothing else but a
//! failure that belongs to no field: a library that cannot be written, or a
//! create that the project refused.
//!
//! Nothing is created unless all of it is. The cell, its `veriloga` view, the
//! view's source bundle and the generated `symbol` view are made on copies of
//! the catalog and the source registry and published as one library
//! transaction. The draft is measured against the live catalog every frame,
//! so a catalog that moves while the form is open is judged as it is now
//! rather than refused for having moved.
//!
//! The schematic the form was opened from is remembered. Once the reader's
//! own compile gives the module a port, the compile result offers to place
//! the device there.

mod port_table;

use std::collections::HashSet;

use egui::Context;

use crate::state::workspace::{VERILOGA_LIBRARY_NAME, VERILOGA_VIEW, verilog_port_declaration};
use crate::state::{Cell, CellViewRef, PortDirection, PortSpec, ViewType};
use crate::state::{VerilogACompileReceipt, VerilogAPlacementHandoff};
use crate::ui::widgets::{CommandForm, DialogChoice};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::model::seed_veriloga_view;
use crate::workbench::documents::source_editing::persist_global_veriloga_library;
use crate::workbench::documents::source_editing::{VerilogAWorkbenchState, writable_libraries};
use crate::workbench::{MessageCatalog, MessageId};

/// Draft for New Verilog-A device….
#[derive(Debug, Clone, Default)]
pub struct NewVerilogADeviceFormState {
    pub open: bool,
    pub library: String,
    pub name: String,
    /// The ports, a row each, in the module's port order.
    pub ports: Vec<PortDraft>,
    /// Why the last create was refused. Any edit clears it.
    pub error: Option<String>,
    /// The schematic the form was opened from: where the device is offered
    /// for placement once its module compiles with a port.
    pub(crate) origin: Option<crate::state::CellViewRef>,
    /// The row whose name takes the keyboard on the next frame.
    pub(crate) caret: Option<usize>,
}

/// One port of the starter module, as its row holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortDraft {
    /// The name as typed: `inp`, or a bus `d[7:0]`.
    pub name: String,
    pub direction: PortDirection,
}

impl PortDraft {
    pub fn new(name: &str, direction: PortDirection) -> Self {
        Self {
            name: name.to_owned(),
            direction,
        }
    }
}

/// Why a row's name is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortProblem {
    StartsWithDigit,
    /// A character no Verilog-A name holds.
    Characters,
    /// A name with a square range that is no bus a module declares.
    NotBus,
    Keyword,
    /// A name an earlier row already declares, in any case.
    Taken,
}

impl PortProblem {
    fn message(self) -> MessageId {
        match self {
            Self::StartsWithDigit => MessageId::VerilogADevicePortStartsWithDigit,
            Self::Characters => MessageId::VerilogADevicePortCharacters,
            Self::NotBus => MessageId::VerilogADevicePortNotBus,
            Self::Keyword => MessageId::VerilogADevicePortKeyword,
            Self::Taken => MessageId::VerilogADevicePortTaken,
        }
    }
}

/// What is wrong with each row's name, by row. A name is one a Verilog-A
/// module can declare, a scalar or a bus like `d[7:0]`, that is no keyword,
/// and is declared once: typed again, in any case, the later row is refused
/// and the first stands. A bus is declared by its base name. A row with no
/// name declares nothing and is not refused.
pub fn port_problems(ports: &[PortDraft]) -> Vec<Option<PortProblem>> {
    let mut declared = HashSet::new();
    ports
        .iter()
        .map(|port| {
            let name = port.name.trim();
            if name.is_empty() {
                return None;
            }
            let Some((base, _)) = verilog_port_declaration(name) else {
                return Some(undeclarable(name));
            };
            if rspice_veriloga::TokenKind::keyword(base).is_some() {
                return Some(PortProblem::Keyword);
            }
            (!declared.insert(base.to_ascii_lowercase())).then_some(PortProblem::Taken)
        })
        .collect()
}

/// Why a module cannot declare `name`.
fn undeclarable(name: &str) -> PortProblem {
    if name.starts_with(|character: char| character.is_ascii_digit()) {
        return PortProblem::StartsWithDigit;
    }
    let base = name.split_once('[').map_or(name, |(base, _)| base);
    let named = verilog_port_declaration(base).is_some_and(|(_, range)| range.is_none());
    if named && name.contains(['[', ']']) {
        PortProblem::NotBus
    } else {
        PortProblem::Characters
    }
}

/// The ports the starter module declares: every named row, in the table's
/// order, while no row is refused.
fn ready_ports(form: &NewVerilogADeviceFormState) -> Result<Vec<PortSpec>, (String, PortProblem)> {
    let problems = port_problems(&form.ports);
    if let Some((port, problem)) = form
        .ports
        .iter()
        .zip(&problems)
        .find_map(|(port, problem)| problem.map(|problem| (port, problem)))
    {
        return Err((port.name.trim().to_owned(), problem));
    }
    Ok(form
        .ports
        .iter()
        .filter(|port| !port.name.trim().is_empty())
        .map(|port| PortSpec {
            name: port.name.trim().to_owned(),
            direction: port.direction,
        })
        .collect())
}

/// The shell's `open_new_veriloga_device_form`, over the model and the form alone.
pub fn open_new_veriloga_device_form_in(model: &Model, form: &mut NewVerilogADeviceFormState) {
    let libraries = writable_libraries(&model.library_manager);
    let active = &model.workspace.content.active_view;
    let library = libraries
        .iter()
        .find(|name| **name == active.library)
        .or_else(|| libraries.first())
        .cloned()
        .unwrap_or_default();
    let origin = matches!(
        model.workspace.content.active_view_type(),
        Some(ViewType::Schematic | ViewType::Testbench)
    )
    .then(|| active.clone());
    *form = NewVerilogADeviceFormState {
        open: true,
        library,
        origin,
        ..NewVerilogADeviceFormState::default()
    };
}

/// Whether New Verilog-A device… can make anything at all: it needs a
/// library it can write.
pub fn new_veriloga_device_available_in(model: &Model) -> bool {
    !writable_libraries(&model.library_manager).is_empty()
}

/// What the typed draft is, measured against the live catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Draft {
    /// No cell name yet. Create is off.
    Empty,
    /// A refusal the reader has to fix.
    Refused(String),
    /// A cell ready to create, with the ports its starter module declares.
    Ready { cell: String, ports: Vec<PortSpec> },
}

/// The form's draft, measured against the model's catalog and stated in
/// the reader's messages.
pub fn draft_in(
    form: &NewVerilogADeviceFormState,
    model: &Model,
    messages: &MessageCatalog,
) -> Draft {
    if !writable_libraries(&model.library_manager).contains(&form.library) {
        return Draft::Refused(messages.text(MessageId::VerilogADeviceNoLibrary));
    }
    match typed_cell(form, model, messages) {
        None => Draft::Empty,
        Some(Err(refusal)) => Draft::Refused(refusal),
        Some(Ok(cell)) => match ready_ports(form) {
            Ok(ports) => Draft::Ready { cell, ports },
            Err((name, problem)) => {
                Draft::Refused(format!("{name} {}.", messages.text(problem.message())))
            }
        },
    }
}

/// The cell the Cell name field names: none yet, one the library can take,
/// or why it cannot. A cell name is letters, digits and underscores, as New
/// Cell's is; the module it is named after is made from it by
/// [`crate::state::workspace::verilog_module_name`].
fn typed_cell(
    form: &NewVerilogADeviceFormState,
    model: &Model,
    messages: &MessageCatalog,
) -> Option<Result<String, String>> {
    let cell = form.name.trim();
    if cell.is_empty() {
        return None;
    }
    if !cell
        .chars()
        .all(|character| character.is_alphanumeric() || character == '_')
    {
        return Some(Err(messages.text(MessageId::VerilogADeviceCellInvalid)));
    }
    let requested = crate::state::canonical_cell_view_owner_key(&form.library, cell, "");
    let taken = model
        .library_manager
        .get_library(&form.library)
        .is_some_and(|library| {
            library.cells.values().any(|existing| {
                crate::state::canonical_cell_view_owner_key(&form.library, &existing.name, "")
                    == requested
            })
        });
    if taken {
        return Some(Err(messages.format(
            MessageId::VerilogADeviceCellExists,
            &[("library", &form.library), ("cell", cell)],
        )));
    }
    Some(Ok(cell.to_owned()))
}

/// Whether Create is on, as New cell's is: a library to write, a cell name,
/// and no row refused. A cell name that cannot be taken is said when Create
/// is pressed.
pub fn create_enabled_in(form: &NewVerilogADeviceFormState, model: &Model) -> bool {
    writable_libraries(&model.library_manager).contains(&form.library)
        && !form.name.trim().is_empty()
        && port_problems(&form.ports).iter().all(Option::is_none)
}

/// What the footer says, which is only ever why Create was refused: the
/// create the project or the cell name refused, or a library that cannot
/// be written.
pub fn refusal_in(
    form: &NewVerilogADeviceFormState,
    model: &Model,
    messages: &MessageCatalog,
) -> Option<String> {
    if let Some(error) = &form.error {
        return Some(error.clone());
    }
    (!writable_libraries(&model.library_manager).contains(&form.library))
        .then(|| messages.text(MessageId::VerilogADeviceNoLibrary))
}

/// Draw New Verilog-A device… while it is open, over the form, the model and
/// the reader's messages. Returns whether the reader asked to create a draft
/// on this frame's edits.
pub fn render_new_veriloga_device_form(
    form: &mut NewVerilogADeviceFormState,
    model: &Model,
    messages: &MessageCatalog,
    ctx: &Context,
) -> bool {
    if !form.open {
        return false;
    }
    let libraries = writable_libraries(&model.library_manager);
    let refusal = refusal_in(form, model, messages);
    let reasons: Vec<Option<String>> = port_problems(&form.ports)
        .into_iter()
        .map(|problem| problem.map(|problem| messages.text(problem.message())))
        .collect();
    let title = messages.text(MessageId::VerilogADeviceTitle);
    let primary = messages.text(MessageId::VerilogADevicePrimary);
    let description = messages.text(MessageId::VerilogADeviceDescription);
    let library_label = messages.text(MessageId::VerilogADeviceLibrary);
    let cell_label = messages.text(MessageId::VerilogADeviceCell);
    let name_id = egui::Id::new("workbench.new-veriloga-device.name");

    let name_before = form.name.clone();
    let mut picked = None;
    let mut ports_changed = false;
    let choice = CommandForm::new(&title, &primary)
        .option_columns()
        .describe(&description)
        .primary_enabled(create_enabled_in(form, model))
        .fields_enabled(!libraries.is_empty())
        .status(match &refusal {
            Some(refusal) => Err(refusal.as_str()),
            None => Ok(None),
        })
        .show_over(
            ctx,
            |rows| {
                picked = rows.select(
                    &library_label,
                    "workbench.new-veriloga-device.library",
                    &form.library,
                    &libraries,
                );
                rows.text(&cell_label, name_id, &mut form.name, "");
                Some(name_id)
            },
            |ui| {
                ports_changed =
                    port_table::show(ui, &mut form.ports, &mut form.caret, &reasons, messages);
            },
        );
    if let Some(index) = picked
        && let Some(library) = libraries.get(index)
    {
        form.library = library.clone();
        form.error = None;
    }
    if form.name != name_before || ports_changed {
        form.error = None;
    }
    match choice {
        // Revalidate the post-edit frame: Enter must never create a cell
        // the same frame's keystroke just made invalid.
        DialogChoice::Primary => create_enabled_in(form, model),
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            *form = NewVerilogADeviceFormState::default();
            false
        }
        DialogChoice::None | DialogChoice::Secondary => false,
    }
}

/// What New Verilog-A device… made: the module's cell view, which opens in
/// Design, the receipt of its starter compile, and the line the log records.
pub struct CreatedVerilogADevice {
    pub reference: CellViewRef,
    pub receipt: VerilogACompileReceipt,
    pub record: String,
}

/// Create the drafted cell in one library transaction, and remember the
/// schematic the form came from for the placement offer. The shell opens the
/// module in Design (commands/veriloga_commits.rs).
pub fn publish_new_veriloga_device(
    model: &mut Model,
    form: &mut NewVerilogADeviceFormState,
    veriloga: &mut VerilogAWorkbenchState,
    messages: &MessageCatalog,
) -> Result<CreatedVerilogADevice, String> {
    let (cell, ports) = match draft_in(form, model, messages) {
        Draft::Ready { cell, ports } => (cell, ports),
        Draft::Refused(refusal) => return Err(refusal),
        Draft::Empty => {
            return Err(messages.text(MessageId::VerilogADeviceCellInvalid));
        }
    };
    let library = form.library.clone();
    let reference = CellViewRef::new(&library, &cell, VERILOGA_VIEW);

    let mut libraries = model.library_manager.clone();
    libraries
        .edit_library(&library)
        .ok_or_else(|| format!("Library '{library}' not found"))?
        .add_cell(Cell::new(&cell));
    let mut sources = model.workspace.content.project_sources.clone();
    let receipt = seed_veriloga_view(model, &mut libraries, &mut sources, &reference, &ports)?;
    let prepared = model.preflight_project_library_mutation(
        crate::state::ProjectLibraryMutation::CreateCell {
            library: library.clone(),
            cell: cell.clone(),
        },
    )?;

    model.workspace.content.project_sources = sources;
    model.workspace.content.project_sources_dirty = true;
    model.library_manager = libraries;
    model.publish_project_library_mutation(prepared);
    let form = std::mem::take(form);
    // The starter compile above is not the reader's: the device is offered
    // for placement after the first compile they start leaves it a port.
    let handoffs = &mut veriloga.placement_handoffs;
    handoffs.retain(|handoff| handoff.view != reference);
    handoffs.push(VerilogAPlacementHandoff {
        view: reference.clone(),
        schematic: form.origin,
    });
    if library == VERILOGA_LIBRARY_NAME {
        persist_global_veriloga_library(model);
    }
    let record = format!(
        "Created {} with a starter module and the symbol generated from its ports. Write the module and compile it.",
        reference.display_path()
    );
    Ok(CreatedVerilogADevice {
        reference,
        receipt,
        record,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(ports: &[(&str, PortDirection)]) -> NewVerilogADeviceFormState {
        NewVerilogADeviceFormState {
            ports: ports
                .iter()
                .map(|(name, direction)| PortDraft::new(name, *direction))
                .collect(),
            ..NewVerilogADeviceFormState::default()
        }
    }

    fn problems(names: &[&str]) -> Vec<Option<PortProblem>> {
        port_problems(
            &names
                .iter()
                .map(|name| PortDraft::new(name, PortDirection::In))
                .collect::<Vec<_>>(),
        )
    }

    /// A row's name is refused on its own row for the first thing wrong with
    /// it; a bus is a name, and a row with no name is not refused.
    #[test]
    fn a_name_the_module_cannot_declare_is_refused_on_its_row() {
        use PortProblem::{Characters, Keyword, NotBus, StartsWithDigit, Taken};
        assert_eq!(
            problems(&["inp", "d[7:0]", "", "  ", "_x1"]),
            [None, None, None, None, None]
        );
        assert_eq!(
            problems(&["2x", "inp:in", "a b", "d[7]", "d[3:3]", "a<3:0>", "9[1:0]"]),
            [
                Some(StartsWithDigit),
                Some(Characters),
                Some(Characters),
                Some(NotBus),
                Some(NotBus),
                Some(Characters),
                Some(StartsWithDigit),
            ]
        );
        assert_eq!(
            problems(&["module", "input", "inputs"]),
            [Some(Keyword), Some(Keyword), None]
        );
        // The later of two rows naming one port is refused, in any case and
        // whether either is a bus.
        assert_eq!(
            problems(&["out", "OUT", "d", "d[3:0]"]),
            [None, Some(Taken), None, Some(Taken)]
        );
    }

    /// The module declares the named rows in the table's order, each with its
    /// row's direction; a row left empty declares nothing, and while any row
    /// is refused nothing is ready.
    #[test]
    fn the_module_declares_the_named_rows_in_order() {
        use PortDirection::{In, InOut, Out};
        let ready = ready_ports(&form(&[
            ("zeta", Out),
            ("", In),
            (" d[7:0] ", In),
            ("vdd", InOut),
        ]))
        .expect("every row reads");
        assert_eq!(
            ready
                .iter()
                .map(|port| (port.name.as_str(), port.direction))
                .collect::<Vec<_>>(),
            [("zeta", Out), ("d[7:0]", In), ("vdd", InOut)]
        );
        assert_eq!(
            ready_ports(&form(&[("a", In), ("2x", In)])),
            Err(("2x".to_owned(), PortProblem::StartsWithDigit))
        );
        assert_eq!(ready_ports(&form(&[])), Ok(Vec::new()));
    }
}
