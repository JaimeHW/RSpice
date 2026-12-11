//! Symbol for subcircuit: a cell of its own for one loaded `.subckt`, with a
//! symbol the reader can redraw and a SPICE view bound to the subcircuit.
//!
//! The pins are the subcircuit's formals, in its own order and under its own
//! names, as Virtuoso takes a terminal order from the subcircuit and never
//! from the symbol generator; the form only names the cell and its library.
//! A foundry transistor's `d g s b` is drawn as the four-terminal MOSFET,
//! its width, length and fingers shown on the placed part. A model card has
//! no such form: the shelf places it on its family's own device.

use std::collections::BTreeMap;
use std::path::PathBuf;

use egui::Context;
use rspice_design::symbol_generation::Channel;
use rspice_design_model::port::PinRole;

use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::{
    CellViewRef, ModelBoundSymbolDefinition, ParameterInheritance, PortDirection, PropertyType,
    SymbolElectricalType, SymbolGraphicTemplate, SymbolIdentity, SymbolImplementationView,
    SymbolModelReference, SymbolNetlistBinding, SymbolParameterConstraints, SymbolParameterDefault,
    SymbolParameterField, SymbolParameterForm, SymbolParameterSection, SymbolParameterVisibility,
    SymbolPinDefinition, SymbolPinSide, SymbolSourceContract, ViewType,
};
use crate::ui::widgets::{CommandForm, DialogChoice, SelectGroup};
use crate::workbench::app_state::{Model, publish_symbol_definition_candidate};
use crate::workbench::framework::requests::OpenInDesign;
use crate::workbench::state::WorkbenchSession;

pub const TITLE: &str = "Symbol for subcircuit";
/// The primary from a drawing: the new part ends on the cursor there.
pub const PLACE: &str = "Create and place";
/// The primary with no drawing in front.
pub const CREATE: &str = "Create";
pub const OPEN: &str = "Create and open symbol";
const DESCRIPTION: &str =
    "Make a cell with a symbol for a loaded subcircuit, its pins the subcircuit's own.";
/// What a cell name may be, said once wherever one is refused.
const CELL_NAME_RULE: &str =
    "A cell name is letters, digits and underscores, starting with a letter.";

/// One subcircuit a symbol can be made for, as its model library read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubcircuitChoice {
    pub library: String,
    pub name: String,
    pub source_path: PathBuf,
    pub section: Option<String>,
    /// The formals, in the definition's own order.
    pub ports: Vec<String>,
    /// The comment above the definition, which can name each node's role.
    pub description: Option<String>,
    /// `PARAMS:` defaults by name.
    pub parameters: BTreeMap<String, String>,
}

/// The form's draft: which subcircuit, and the cell it becomes. Nothing is
/// written until Create.
#[derive(Debug, Clone, Default)]
pub struct SubcircuitSymbolDialogState {
    pub open: bool,
    /// Every subcircuit the project's model libraries hold, by library and
    /// then by name.
    pub choices: Vec<SubcircuitChoice>,
    pub chosen: usize,
    /// What the Subcircuit row's list is narrowed to.
    pub(crate) query: String,
    pub cell_name: String,
    pub library: String,
    /// The libraries the reader may write, the choices for `library`.
    pub(crate) libraries: Vec<String>,
    /// The drawing the form was started from, which the new part is placed
    /// on, ready on the cursor, once the cell is made.
    pub place_in: Option<CellViewRef>,
    /// Why the last Create was refused, until the form is edited.
    pub validation_error: Option<String>,
}

impl SubcircuitChoice {
    /// The subcircuit `interface` of the model library `library`, when it
    /// has ports and a file to bind.
    pub(crate) fn of(
        library: &crate::state::model_library::ModelLibrary,
        interface: &rspice_model_library::ModelSubcircuitInterface,
    ) -> Option<Self> {
        let source_path = interface
            .file_path
            .clone()
            .or_else(|| library.root_path.clone())?;
        (!interface.ports.is_empty()).then(|| Self {
            library: library.name.clone(),
            name: interface.name.clone(),
            source_path,
            section: interface.section.clone(),
            ports: interface.ports.clone(),
            description: interface.description.clone(),
            parameters: interface.parameter_defaults.clone(),
        })
    }
}

impl SubcircuitSymbolDialogState {
    fn close(&mut self) {
        *self = Self::default();
    }

    /// The subcircuit chosen.
    pub fn choice(&self) -> Option<&SubcircuitChoice> {
        self.choices.get(self.chosen)
    }

    /// Choose the subcircuit `name` (of `library`, when one is named), and
    /// name the cell after it. Whether it is among the choices.
    pub fn choose(&mut self, library: Option<&str>, name: &str) -> bool {
        let Some(index) = self.choices.iter().position(|choice| {
            choice.name.eq_ignore_ascii_case(name)
                && library.is_none_or(|library| choice.library == library)
        }) else {
            return false;
        };
        self.choose_index(index);
        true
    }

    fn choose_index(&mut self, index: usize) {
        self.chosen = index;
        if let Some(choice) = self.choices.get(index) {
            self.cell_name = default_cell_name(&choice.name);
        }
        self.validation_error = None;
    }
}

/// Every subcircuit the project's model libraries hold, by library and then
/// by name. A subcircuit in a section the open test does not read of its
/// library, or with no ports or no file to bind, is left out: no symbol could
/// be made for it.
fn subcircuit_choices(model: &Model) -> Vec<SubcircuitChoice> {
    let mut choices = Vec::new();
    for library in model.model_library_manager.libraries_sorted() {
        let sections = model.sections_read(library);
        let mut held = library
            .subcircuits
            .values()
            .filter(|interface| {
                crate::state::model_library::ModelLibrary::reads_section(
                    interface.section.as_deref(),
                    &sections,
                )
            })
            .filter_map(|interface| SubcircuitChoice::of(library, interface))
            .collect::<Vec<_>>();
        held.sort_by_cached_key(|choice| choice.name.to_ascii_lowercase());
        choices.extend(held);
    }
    choices
}

/// Open Symbol for subcircuit on the subcircuit `name` of `library` when
/// the project holds it, else on the first. `extra` is a subcircuit the
/// caller read itself, offered when the libraries' list lacks it. From a
/// drawing (`place_in`), Create and place ends with the part on the cursor
/// there.
pub fn open_subcircuit_symbol_dialog(
    dialog: &mut SubcircuitSymbolDialogState,
    model: &Model,
    wb: &mut WorkbenchSession,
    (library, name): (Option<&str>, Option<&str>),
    extra: Option<SubcircuitChoice>,
    place_in: Option<CellViewRef>,
) {
    let libraries = model
        .library_manager
        .libraries_sorted()
        .into_iter()
        .filter(|library| !library.read_only)
        .map(|library| library.name.clone())
        .collect::<Vec<_>>();
    let Some(first) = libraries.first().cloned() else {
        wb.prompt("Symbol for subcircuit needs a library it can write to.");
        return;
    };
    let mut choices = subcircuit_choices(model);
    if let Some(extra) = extra
        && !choices
            .iter()
            .any(|choice| choice.library == extra.library && choice.name == extra.name)
    {
        choices.push(extra);
    }
    if choices.is_empty() {
        wb.prompt("This project holds no subcircuit to make a symbol for.");
        return;
    }
    // The drawing's library, as Create hierarchy starts.
    let target = [
        place_in.as_ref().map(|drawing| drawing.library.clone()),
        model.library_manager.selected_library.clone(),
    ]
    .into_iter()
    .flatten()
    .find(|library| libraries.contains(library))
    .unwrap_or(first);
    *dialog = SubcircuitSymbolDialogState {
        open: true,
        choices,
        library: target,
        libraries,
        place_in,
        ..SubcircuitSymbolDialogState::default()
    };
    if !name.is_some_and(|name| dialog.choose(library, name)) {
        dialog.choose_index(0);
    }
}

/// The cell's first name: the subcircuit's, lower-cased, with anything a
/// cell name cannot hold as an underscore.
fn default_cell_name(subcircuit: &str) -> String {
    let mut name = subcircuit
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect::<String>();
    while name.contains("__") {
        name = name.replace("__", "_");
    }
    let name = name.trim_matches('_');
    if name.starts_with(|character: char| character.is_ascii_alphabetic()) {
        name.to_owned()
    } else {
        format!("x{name}")
    }
}

fn valid_cell_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// What Create does with the draft: refused, with the reason; or allowed,
/// with a note when the cell exists already and Create updates it.
pub fn check(draft: &SubcircuitSymbolDialogState, model: &Model) -> Result<Option<String>, String> {
    let name = draft.cell_name.trim();
    if !valid_cell_name(name) {
        return Err(CELL_NAME_RULE.to_owned());
    }
    let library = model
        .library_manager
        .get_library(&draft.library)
        .filter(|library| !library.read_only)
        .ok_or_else(|| format!("{} cannot be written to.", draft.library))?;
    let Some(cell) = library.get_cell(name) else {
        return Ok(None);
    };
    // A cell of the name that holds only a symbol and a SPICE view is one an
    // earlier run made, or a symbol drawn first: Create updates it. Anything
    // else is another design.
    let updatable = cell.views_sorted().into_iter().all(|view| {
        matches!(
            (view.name.as_str(), view.view_type),
            ("symbol", ViewType::Symbol) | ("spice", ViewType::Spice)
        )
    });
    if updatable {
        Ok(Some(format!(
            "{} already has {}: Create updates its symbol.",
            draft.library, cell.name
        )))
    } else {
        Err(format!(
            "{} already has a cell {}: choose another name.",
            draft.library, cell.name
        ))
    }
}

/// The electrical type, direction and side a pin of `role` is drawn with:
/// inputs left, outputs right, the positive supply on top and the negative
/// supply or ground below. A pin whose role is unknown alternates sides by
/// its place in the interface, so a long port list stays balanced.
fn role_pin(role: PinRole, index: usize) -> (SymbolElectricalType, PortDirection, SymbolPinSide) {
    match role {
        PinRole::NonInvertingInput | PinRole::InvertingInput | PinRole::Input => (
            SymbolElectricalType::Analog,
            PortDirection::In,
            SymbolPinSide::Left,
        ),
        PinRole::Output => (
            SymbolElectricalType::Analog,
            PortDirection::Out,
            SymbolPinSide::Right,
        ),
        PinRole::PositiveSupply => (
            SymbolElectricalType::Power,
            PortDirection::Supply,
            SymbolPinSide::Top,
        ),
        PinRole::NegativeSupply => (
            SymbolElectricalType::Power,
            PortDirection::Supply,
            SymbolPinSide::Bottom,
        ),
        PinRole::Ground => (
            SymbolElectricalType::Ground,
            PortDirection::Supply,
            SymbolPinSide::Bottom,
        ),
        PinRole::Bidirectional => (
            SymbolElectricalType::Analog,
            PortDirection::InOut,
            if index.is_multiple_of(2) {
                SymbolPinSide::Left
            } else {
                SymbolPinSide::Right
            },
        ),
        PinRole::Gate => (
            SymbolElectricalType::Analog,
            PortDirection::In,
            SymbolPinSide::Left,
        ),
        PinRole::Drain => (
            SymbolElectricalType::Analog,
            PortDirection::InOut,
            SymbolPinSide::Top,
        ),
        PinRole::Source => (
            SymbolElectricalType::Analog,
            PortDirection::InOut,
            SymbolPinSide::Bottom,
        ),
        PinRole::Bulk => (
            SymbolElectricalType::Analog,
            PortDirection::InOut,
            SymbolPinSide::Right,
        ),
    }
}

/// The parameters a foundry transistor's form shows without opening its
/// advanced fields: its width, length and fingers, which GF180 and SKY130
/// call `nf` and IHP calls `ng`.
const TRANSISTOR_SIZE_PARAMETERS: [&str; 4] = ["w", "l", "nf", "ng"];

/// One `PARAMS:` default of subcircuit `subcircuit` as an instance
/// parameter of the symbol: a number, an expression in braces, or a quoted
/// string.
fn parameter_field(
    subcircuit: &str,
    key: &str,
    raw: &str,
    visibility: SymbolParameterVisibility,
) -> SymbolParameterField {
    let trimmed = raw.trim();
    let (property_type, default) = if crate::quantity::parse_engineering_value(trimmed).is_ok() {
        (
            PropertyType::Number,
            SymbolParameterDefault::Number {
                engineering: trimmed.to_owned(),
                unit: None,
            },
        )
    } else if let Some(value) = trimmed
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
        })
    {
        (
            PropertyType::String,
            SymbolParameterDefault::String {
                value: value.to_owned(),
            },
        )
    } else {
        let value = trimmed
            .strip_prefix('{')
            .and_then(|value| value.strip_suffix('}'))
            .unwrap_or(trimmed);
        (
            PropertyType::Expression,
            SymbolParameterDefault::Expression {
                value: value.trim().to_owned(),
            },
        )
    };
    SymbolParameterField {
        key: key.to_owned(),
        label: key.to_owned(),
        help: format!("{subcircuit}'s {key}; its default is {}.", raw.trim()),
        property_type,
        default,
        unit: None,
        constraints: SymbolParameterConstraints::default(),
        inheritance: ParameterInheritance::InstanceOverride,
        visibility,
        required: false,
        aliases: Vec::new(),
    }
}

/// The definition Create stores: the chosen subcircuit's formals as the
/// pins, in its order, drawn by role.
pub fn build_definition(
    draft: &SubcircuitSymbolDialogState,
    model: &Model,
) -> Result<ModelBoundSymbolDefinition, String> {
    let choice = draft
        .choice()
        .ok_or_else(|| "Choose a subcircuit.".to_owned())?;
    let roles =
        rspice_design::pin_roles::infer_pin_roles(&choice.ports, choice.description.as_deref());
    subcircuit_definition(
        model,
        (&draft.library, draft.cell_name.trim()),
        choice,
        &choice.ports,
        roles,
    )
}

/// The definition a symbol for `choice` stores as cell `cell` of `library`:
/// a pin for each of `names`, the subcircuit's terminals in its own order,
/// drawn by its role in `roles`; the subcircuit's `PARAMS:` as the instance
/// parameters; an `X` line naming it. A cell an earlier run made keeps its
/// binding and takes the next revision.
pub(crate) fn subcircuit_definition(
    model: &Model,
    (library_name, cell_name): (&str, &str),
    choice: &SubcircuitChoice,
    names: &[String],
    roles: Vec<PinRole>,
) -> Result<ModelBoundSymbolDefinition, String> {
    if names.len() != choice.ports.len() {
        return Err(format!(
            "{} has {} pins; the symbol has {}.",
            choice.name,
            choice.ports.len(),
            names.len()
        ));
    }
    let library = model
        .library_manager
        .get_library(library_name)
        .ok_or_else(|| format!("{library_name} no longer exists."))?;
    let current = library
        .get_cell(cell_name)
        .and_then(|cell| cell.get_view("symbol"))
        .map(crate::state::load_model_bound_symbol)
        .transpose()
        .map_err(|error| error.to_string())?
        .flatten();
    let revision = current.as_ref().map_or(1, |definition| {
        definition.identity.revision.saturating_add(1)
    });
    let binding_id = current.map_or_else(
        || {
            rspice_design::model_bound_symbol::model_bound_binding_id(
                model.workspace.content.project.id(),
                library_name,
                cell_name,
            )
        },
        |definition| definition.identity.binding_id,
    );

    let transistor = rspice_design::symbol_generation::is_transistor_pin_set(&roles);
    let template = if transistor {
        match rspice_design::pin_roles::transistor_channel(&choice.name) {
            Channel::N => SymbolGraphicTemplate::NChannelMosfet,
            Channel::P => SymbolGraphicTemplate::PChannelMosfet,
        }
    } else if rspice_design::symbol_generation::is_amplifier_pin_set(&roles) {
        SymbolGraphicTemplate::OperationalAmplifier5Pin
    } else {
        SymbolGraphicTemplate::RectangularIc
    };
    let pins = names
        .iter()
        .zip(roles)
        .enumerate()
        .map(|(index, (name, role))| {
            let (electrical_type, direction, side) = role_pin(role, index);
            SymbolPinDefinition::new(name, electrical_type, direction, side, index + 1)
                .with_role(role)
        })
        .collect::<Vec<_>>();

    let mut reference = SymbolModelReference::new(&choice.library, &choice.name)
        .with_source_path(choice.source_path.to_string_lossy())
        .with_implementation_view(SymbolImplementationView::Spice)
        .with_module_name(&choice.name);
    reference.section.clone_from(&choice.section);
    // `m` is the instance's own multiplicity, which every placed instance
    // carries and writes on its `X` line, so it is no field of the form.
    let fields = choice
        .parameters
        .iter()
        .filter(|(key, _)| !key.eq_ignore_ascii_case("m"))
        .map(|(key, raw)| {
            let size = transistor
                && TRANSISTOR_SIZE_PARAMETERS
                    .iter()
                    .any(|size| key.eq_ignore_ascii_case(size));
            let visibility = if size {
                SymbolParameterVisibility::Visible
            } else {
                SymbolParameterVisibility::Advanced
            };
            parameter_field(&choice.name, key, raw, visibility)
        })
        .collect::<Vec<_>>();
    let parameter_order = fields.iter().map(|field| field.key.clone()).collect();
    let parameter_form = SymbolParameterForm {
        revision,
        sections: (!fields.is_empty())
            .then(|| SymbolParameterSection {
                key: "model_parameters".to_owned(),
                label: "Parameters".to_owned(),
                help: format!("The parameters {} takes on its PARAMS: line.", choice.name),
                fields,
            })
            .into_iter()
            .collect(),
    };
    let ports = pins.iter().map(SymbolPinDefinition::port_spec).collect();
    let netlist = SymbolNetlistBinding {
        device_prefix: "X".to_owned(),
        model: Some(reference.clone()),
        template: "X{name} {nodes} {model} {params}".to_owned(),
        parameter_order,
    };
    let definition = ModelBoundSymbolDefinition::new(
        SymbolIdentity::new(library_name, cell_name, revision, binding_id),
        SymbolSourceContract::model(reference, ports),
        pins,
        template,
        parameter_form,
        netlist,
    );
    definition.validate().map_err(|error| error.to_string())?;
    Ok(definition)
}

/// Make the cell, then open its symbol (`open_symbol`), or place it on the
/// drawing the form was started from, or, with none, only say so.
pub fn commit(
    draft: &mut SubcircuitSymbolDialogState,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    open_symbol: bool,
) -> Result<(), String> {
    check(draft, model)?;
    let definition = build_definition(draft, model)?;
    let library = definition.identity.library.clone();
    let cell = definition.identity.cell.clone();
    let subcircuit = draft
        .choice()
        .map(|choice| choice.name.clone())
        .unwrap_or_default();
    let mut candidate = model.library_manager.clone();
    candidate
        .edit_library(&library)
        .ok_or_else(|| format!("{library} no longer exists."))?
        .construct_symbol(&definition)
        .map_err(|error| error.to_string())?;
    publish_symbol_definition_candidate(
        model,
        candidate,
        &library,
        &cell,
        format!("Symbol for subcircuit {subcircuit}"),
    )?;
    let place_in = draft.place_in.take();
    draft.close();
    let made = format!("Created {library}/{cell} from {subcircuit}.");
    model.record(LogSeverity::Info, LogSource::Studio, made.clone());
    if open_symbol {
        workbench
            .outbox
            .push(OpenInDesign(CellViewRef::new(&library, &cell, "symbol")));
        workbench.prompt(made);
        return Ok(());
    }
    let Some(drawing) = place_in else {
        workbench.prompt(made);
        return Ok(());
    };
    match placement_on(model, &library, &cell, &drawing) {
        Ok(binding) => {
            rspice_app_state::workbench::app::schematic::placement::arm_cell_instance(
                model, binding,
            );
            workbench.prompt(format!(
                "Placing {library}/{cell}: click to place, Esc to stop."
            ));
        }
        // The symbol was made; placing it was asked for too, and is found
        // to fail only after making it.
        Err(reason) => model.report_warning(
            "Symbol not placed",
            format!("{made} It cannot be placed: {reason}."),
        ),
    }
    Ok(())
}

/// Cell `cell` of `library` as a shelf row places it on `drawing`, which is
/// still in front, or why it cannot be.
fn placement_on(
    model: &Model,
    library: &str,
    cell: &str,
    drawing: &CellViewRef,
) -> Result<crate::state::LibraryCellInstance, String> {
    if model.workspace.content.active_view != *drawing {
        return Err(format!("{} is no longer in front", drawing.display_path()));
    }
    let candidate =
        crate::state::library_cell_placement_candidates(&model.library_manager, &model.workspace)
            .into_iter()
            .find(|candidate| candidate.library == library && candidate.cell == cell)
            .ok_or_else(|| "it has no view a drawing can place".to_owned())?;
    if candidate.ready {
        Ok(candidate.binding)
    } else {
        Err(candidate.unavailable_reason)
    }
}

/// The Pins row: the count, then the formals in their own order.
fn pins_line(choice: &SubcircuitChoice) -> String {
    format!("{} \u{00b7} {}", choice.ports.len(), choice.ports.join(" "))
}

/// The Parameters row: each `PARAMS:` default, or none.
fn parameters_line(choice: &SubcircuitChoice) -> Option<String> {
    (!choice.parameters.is_empty()).then(|| {
        choice
            .parameters
            .iter()
            .map(|(key, value)| format!("{key} = {value}"))
            .collect::<Vec<_>>()
            .join(" \u{00b7} ")
    })
}

/// Draw the form over its draft; Create makes the cell.
pub(in crate::workbench) fn render_subcircuit_symbol_dialog(
    draft: &mut SubcircuitSymbolDialogState,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    ctx: &Context,
) {
    if !draft.open {
        return;
    }
    let checked = check(draft, model);
    let refusal = draft
        .validation_error
        .clone()
        .map_or_else(|| checked.clone().err(), Some);
    let note = checked.ok().flatten();
    let primary = if draft.place_in.is_some() {
        PLACE
    } else {
        CREATE
    };

    // The Subcircuit row's list, grouped by model library.
    let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
    for (index, choice) in draft.choices.iter().enumerate() {
        match groups.last_mut() {
            Some((library, members)) if *library == choice.library => members.push(index),
            _ => groups.push((choice.library.as_str(), vec![index])),
        }
    }
    let details = draft
        .choices
        .iter()
        .map(|choice| match choice.ports.len() {
            1 => "1 pin".to_owned(),
            count => format!("{count} pins"),
        })
        .collect::<Vec<_>>();
    let select_groups = groups
        .iter()
        .map(|(library, members)| SelectGroup {
            heading: library,
            options: members
                .iter()
                .map(|&index| (draft.choices[index].name.clone(), details[index].as_str()))
                .collect(),
        })
        .collect::<Vec<_>>();
    let selected = draft
        .choice()
        .map(|choice| choice.name.clone())
        .unwrap_or_default();
    let pins = draft.choice().map(pins_line).unwrap_or_default();
    let parameters = draft.choice().and_then(parameters_line);

    let mut picked = None;
    let mut edited = false;
    let mut library_pick = None;
    let choice = CommandForm::new(TITLE, primary)
        .wide()
        .describe(DESCRIPTION)
        .secondary(OPEN)
        .primary_enabled(refusal.is_none())
        .secondary_enabled(refusal.is_none())
        .status(match (&refusal, &note) {
            (Some(refusal), _) => Err(refusal.as_str()),
            (None, note) => Ok(note.as_deref()),
        })
        .show(ctx, |rows| {
            let first = egui::Id::new("subcircuit-symbol-subcircuit");
            picked = rows.searchable_select(
                "Subcircuit",
                "subcircuit-symbol-subcircuit",
                &selected,
                &select_groups,
                &mut draft.query,
            );
            edited |= rows
                .text(
                    "Cell name",
                    egui::Id::new("subcircuit-symbol-cell"),
                    &mut draft.cell_name,
                    "",
                )
                .changed();
            library_pick = rows.select(
                "Library",
                "subcircuit-symbol-library",
                &draft.library,
                &draft.libraries,
            );
            rows.value_mono("Pins", &pins);
            match &parameters {
                Some(parameters) => rows.value_mono("Parameters", parameters),
                None => rows.value("Parameters", "None"),
            }
            Some(first)
        });
    if let Some(index) =
        picked.and_then(|(group, option)| groups.get(group)?.1.get(option).copied())
    {
        draft.choose_index(index);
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
        DialogChoice::Primary | DialogChoice::Secondary => {
            let open_symbol = choice == DialogChoice::Secondary;
            if let Err(error) = commit(draft, model, workbench, open_symbol) {
                draft.validation_error = Some(error);
            }
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => draft.close(),
        DialogChoice::None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_is_named_after_its_subcircuit() {
        assert_eq!(default_cell_name("OPA_CORE"), "opa_core");
        assert_eq!(default_cell_name("LT1001-A"), "lt1001_a");
        assert_eq!(default_cell_name("741"), "x741");
        assert!(valid_cell_name(&default_cell_name("2N2222")));
    }
}
