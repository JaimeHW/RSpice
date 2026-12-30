//! The properties several selected instances share, which the inspector's
//! panel for the selection edits in place, as Virtuoso's Edit Properties
//! applies to all selected and KiCad's and Altium's Properties panel edits
//! a selection's common fields.
//!
//! Only a property every selected instance's kind owns is offered. A field
//! whose value agrees across the selection shows it; one that differs shows
//! "Mixed", and is left as each instance has it until something is set
//! there. A change is one undo step, and nothing changes unless every
//! instance accepts its new value.

use std::collections::{HashMap, HashSet};

use egui::Context;

use crate::properties::PropertyEditorSchema;
use crate::state::{CellViewRef, Component, ComponentType};
use crate::workbench::app::actions::property_edit::{FieldReader, component_property_sheet};
use crate::workbench::app::actions::workspace::sync_active_schematic;
use crate::workbench::app::schematic::instance_catalog::instance_catalog;
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;
use rspice_app_state::workbench::app_state::parts_index::{PartUser, by_drawing};
use rspice_app_workbench::workbench::app::parts_table::keep_library_folders_read;
use rspice_design::properties::component::get_primary_property_name;
use rspice_design::properties::field_edit::{FieldEdit, field_text};
use rspice_vocabulary::quantity::UiNumberLocale;

/// Use the compiled contract of the selected cell, never a cached sheet
/// from the last instance edited in the modal.
pub(crate) fn shared_sheet<'a>(
    registry: &'a PropertyEditorSchema,
    model: &Model,
    component: &Component,
) -> Option<std::borrow::Cow<'a, crate::state::PropertySheet>> {
    if component.kind == ComponentType::CellInstance {
        crate::workbench::app::authoritative_component_property_sheet(registry, model, component)
            .ok()
            .flatten()
            .map(std::borrow::Cow::Owned)
    } else {
        component_property_sheet(registry, model, component).map(std::borrow::Cow::Borrowed)
    }
}

/// What a field shows when the selected instances disagree.
pub(crate) const MIXED: &str = "Mixed";

/// One property every selected instance's kind owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedField {
    pub key: String,
    /// The value every instance holds (empty when none sets it), or `None`
    /// when they differ.
    pub common: Option<String>,
    pub text: String,
}

impl SharedField {
    /// Whether the reader changed the field: set a mixed one, or changed an
    /// agreed one.
    pub(crate) fn edited(&self) -> bool {
        match &self.common {
            Some(common) => self.text != *common,
            None => !self.text.is_empty(),
        }
    }
}

/// The selected instances, when there are several the inspector can edit
/// together: every selected object an instance, and every one of a kind
/// with a property schema.
pub(crate) fn selected_instances(
    registry: &PropertyEditorSchema,
    model: &Model,
) -> Option<Vec<u64>> {
    let selection = &model.schematic.session.editor.selection;
    let parts: Vec<_> = model
        .schematic
        .document()
        .components
        .iter()
        .filter(|component| selection.has_component(component.id))
        .collect();
    if parts.len() < 2 || parts.len() != selection.components.len() {
        return None;
    }
    // Only instances of the same compiled view share a declaration. Binding
    // a model card changes which declarations an instance can override.
    if parts
        .iter()
        .any(|part| part.kind == ComponentType::CellInstance)
    {
        let first = parts[0].library_cell.as_ref()?;
        if !parts.iter().all(|part| {
            model.has_compiled_parameter_sheet(part)
                && part.library_cell.as_ref().is_some_and(|binding| {
                    binding.library == first.library
                        && binding.cell == first.cell
                        && binding.view == first.view
                        && binding.model_card.is_some() == first.model_card.is_some()
                })
        }) {
            return None;
        }
    } else if parts.iter().any(|part| registry.get(part.kind).is_none()) {
        return None;
    }
    Some(parts.iter().map(|part| part.id).collect())
}

/// Whether Properties can take the reader to what the selection shares:
/// the schematic is editable and the selection is several instances the
/// inspector edits together, read through the property schema.
pub(crate) fn shared_properties_available(registry: &PropertyEditorSchema, model: &Model) -> bool {
    !model.schematic_edit_read_only() && selected_instances(registry, model).is_some()
}

/// The placed instances `ids` names, in its order, found in one walk of the
/// sheet.
pub(crate) fn instances<'a>(model: &'a Model, ids: &[u64]) -> Vec<&'a Component> {
    let wanted = ids.iter().copied().collect::<HashSet<_>>();
    let placed = model
        .schematic
        .document()
        .components
        .iter()
        .filter(|component| wanted.contains(&component.id))
        .map(|component| (component.id, component))
        .collect::<HashMap<_, _>>();
    ids.iter()
        .filter_map(|id| placed.get(id).copied())
        .collect()
}

/// The properties every instance in `ids` owns with the same meaning, in the
/// first one's sheet order, each with the value they agree on if they do.
///
/// One key means different things on different kinds: `l` is a resistor's
/// Length and an inductor's inductance, `ic` a capacitor's initial voltage
/// and an inductor's initial current. A field is shared only where every
/// instance's sheet gives the key the same name, unit and type, and it is
/// the primary value on all of them or on none, as KiCad and Altium share
/// only fields of the same name and meaning.
pub(crate) fn shared_fields(
    registry: &PropertyEditorSchema,
    model: &Model,
    ids: &[u64],
) -> Vec<SharedField> {
    // A follower's values are its stimulus's, read as the canvas and the
    // netlist read them.
    let library = &model.workspace.content.stimulus_library;
    let driven = instances(model, ids)
        .into_iter()
        .map(|component| library.driven(component).into_owned())
        .collect::<Vec<_>>();
    let components = driven.iter().collect::<Vec<_>>();
    let Some(sheets) = components
        .iter()
        .map(|part| shared_sheet(registry, model, part))
        .collect::<Option<Vec<_>>>()
    else {
        return Vec::new();
    };
    let Some(sheet) = sheets.first() else {
        return Vec::new();
    };
    sheet
        .iter()
        .filter(|definition| {
            definition.name != "name"
                && (definition.name != "symbol"
                    || components[0].kind == ComponentType::CellInstance)
        })
        .filter(|definition| {
            let primary = |kind| get_primary_property_name(kind) == definition.name;
            let first_primary = components.first().is_some_and(|first| primary(first.kind));
            components.iter().zip(&sheets).all(|(component, sheet)| {
                sheet.get(&definition.name).is_some_and(|other| {
                    other.display_name == definition.display_name
                        && other.unit == definition.unit
                        && other.prop_type == definition.prop_type
                        && other.verilog_numbers == definition.verilog_numbers
                }) && primary(component.kind) == first_primary
            })
        })
        .map(|definition| {
            let texts: Vec<String> = components
                .iter()
                .map(|component| field_text(component, &definition.name))
                .collect();
            let common = texts
                .iter()
                .all(|text| *text == texts[0])
                .then(|| texts[0].clone());
            SharedField {
                key: definition.name.clone(),
                text: common.clone().unwrap_or_default(),
                common,
            }
        })
        .collect()
}

/// What the edited fields of `fields` make of every instance in `ids`: each
/// one as it stands and as they leave it, or which one refuses and why.
pub(crate) fn shared_edits(
    ids: &[u64],
    fields: &[SharedField],
    registry: &PropertyEditorSchema,
    model: &Model,
    workbench: &WorkbenchSession,
) -> Result<Vec<(Component, Component)>, String> {
    let typed: Vec<FieldEdit> = fields
        .iter()
        .filter(|field| field.edited())
        .map(|field| FieldEdit::new(&field.key, &field.text))
        .collect();
    if typed.is_empty() {
        return Ok(Vec::new());
    }
    let reader = FieldReader {
        registry,
        locale: workbench.number_locale,
    };
    let edits = instances(model, ids)
        .into_iter()
        .map(|expected| {
            let candidate = reader
                .edited(model, expected, &typed)
                .map_err(|error| format!("{}: {error}", expected.name))?;
            Ok((expected.clone(), candidate))
        })
        .collect::<Result<Vec<_>, String>>()?;
    if edits.len() != ids.len() {
        return Err("A selected instance no longer exists.".to_owned());
    }
    Ok(edits)
}

/// Choose model…, opened for one part or for several: the one model chosen
/// there goes to every one of them.
#[derive(Debug, Clone, Default)]
pub struct SelectionModelState {
    pub picker: rspice_app_workbench::workbench::app::dialogs::choose_model::ChooseModelState,
    parts: Vec<DrawnParts>,
    /// What the parts are called: "D1", or "12 zener diodes".
    named: String,
    /// The choice is a step of the project's history, as it has to be where
    /// the parts are in several drawings, and not of the drawing's own.
    project_step: bool,
}

/// The parts Choose model… was opened for in one drawing.
#[derive(Debug, Clone)]
struct DrawnParts {
    cell_view: CellViewRef,
    /// What a message calls the drawing, unless it is the one in front.
    called: Option<String>,
    /// The drawing's stamp when Choose model… was opened: an edit since
    /// refuses the choice.
    stamp: u64,
    ids: Vec<u64>,
}

impl DrawnParts {
    /// The parts `ids` of the drawing of `cell_view` as it stands, which a
    /// message calls `called`. `None` where the project has no such drawing.
    fn of(
        model: &Model,
        cell_view: &CellViewRef,
        called: Option<&String>,
        ids: Vec<u64>,
    ) -> Option<Self> {
        Some(Self {
            cell_view: cell_view.clone(),
            called: called.cloned(),
            stamp: model.drawing(cell_view)?.stamp,
            ids,
        })
    }
}

impl SelectionModelState {
    /// Open Choose model… for the model the instances `ids` of the drawing
    /// in front, of `kind`, run with. `parts` is what it calls them, "D1" or
    /// "12 zener diodes"; `current` is the model and library they all name,
    /// where they agree.
    pub(crate) fn open_for(
        &mut self,
        model: &Model,
        ids: &[u64],
        kind: ComponentType,
        parts: &str,
        current: Option<(String, Option<String>)>,
    ) {
        let (current, library) =
            current.map_or((None, None), |(name, library)| (Some(name), library));
        self.picker.open_for(parts, kind, current, library);
        self.named = parts.to_owned();
        let cell_view = model.workspace.content.active_schematic_reference();
        self.parts = DrawnParts::of(model, &cell_view, None, ids.to_vec())
            .into_iter()
            .collect();
        self.project_step = false;
    }

    /// How many parts it was opened for.
    fn count(&self) -> usize {
        self.parts.iter().map(|drawn| drawn.ids.len()).sum()
    }
}

/// Open Choose model… for `parts`, all of one kind: called by the one
/// part's name, or by how many there are, and showing the model and library
/// they all name, where they agree.
pub(crate) fn open_choose_model_for(
    state: &mut SelectionModelState,
    model: &Model,
    parts: &[&Component],
) {
    use rspice_design::schematic::component::UnchosenModel;
    let Some(first) = parts.first() else {
        return;
    };
    let named = match parts {
        [one] => one.name.clone(),
        _ => match first.unchosen_model() {
            Some(UnchosenModel::MustBeChosen(requirement))
                if parts.iter().all(|part| {
                    part.unchosen_model() == Some(UnchosenModel::MustBeChosen(requirement))
                }) =>
            {
                requirement.counted(parts.len())
            }
            _ => format!("{} selected instances", parts.len()),
        },
    };
    let ids = parts.iter().map(|part| part.id).collect::<Vec<_>>();
    state.open_for(model, &ids, first.kind, &named, model_in_common(parts));
    state.picker.of_functional_part(functional_part_of(parts));
    state.picker.sized(
        parts
            .iter()
            .map(|part| drawn_part_size(part, part.name.clone()))
            .collect(),
    );
}

/// Open Choose model… for `users`, in whichever cell views they are drawn,
/// listing only the models that fit every one.
pub(crate) fn open_choose_model_across(
    state: &mut SelectionModelState,
    model: &Model,
    users: &[PartUser],
) {
    let mut components = Vec::new();
    let mut parts = Vec::new();
    for group in by_drawing(users) {
        let drawn_in = &group[0].drawn_in;
        let Some(drawing) = model.drawing(&drawn_in.cell_view) else {
            continue;
        };
        let drawn = drawing
            .document
            .components
            .iter()
            .map(|component| (component.id, component))
            .collect::<std::collections::HashMap<_, _>>();
        components.extend(
            group
                .iter()
                .filter_map(|user| Some((user, *drawn.get(&user.id)?))),
        );
        let ids = group.iter().map(|user| user.id).collect();
        let called = drawn_in.called.as_ref();
        parts.extend(DrawnParts::of(model, &drawn_in.cell_view, called, ids));
    }
    let Some((_, first)) = components.first() else {
        return;
    };
    let called = match components.as_slice() {
        [(user, _)] => user.spoken(),
        several => format!("{} parts", several.len()),
    };
    let bare = components.iter().map(|(_, part)| *part).collect::<Vec<_>>();
    let (current, library) =
        model_in_common(&bare).map_or((None, None), |(name, library)| (Some(name), library));
    state.picker.open_for(&called, first.kind, current, library);
    state
        .picker
        .of_kinds(bare.iter().map(|part| part.kind).collect());
    state.picker.of_functional_part(functional_part_of(&bare));
    state.picker.sized(
        components
            .iter()
            .map(|(user, part)| drawn_part_size(part, user.spoken()))
            .collect(),
    );
    state.named = called;
    state.parts = parts;
    state.project_step = true;
}

/// The functional part that every one of `parts` places, where they are
/// placements of one.
fn functional_part_of(
    parts: &[&Component],
) -> Option<&'static crate::state::FunctionalPartDescriptor> {
    let placed = |part: &Component| {
        let contract = part.library_cell.as_ref()?.builtin_functional.as_ref()?;
        crate::state::functional_part(&contract.stable_id)
    };
    let first = placed(parts.first()?)?;
    (parts.iter())
        .all(|part| placed(part).is_some_and(|part| part.stable_id == first.stable_id))
        .then_some(first)
}

/// The model every one of `parts` names, with the library it names it from,
/// where they agree.
fn model_in_common(parts: &[&Component]) -> Option<(String, Option<String>)> {
    let bound = |part: &Component| {
        crate::state::explicit_component_model(part).map(|name| {
            let library = crate::state::parse_params_string(&part.params)
                .remove("model_library")
                .filter(|library| !library.is_empty());
            (name.trim().to_owned(), library)
        })
    };
    let (first, rest) = parts.split_first()?;
    bound(first).filter(|current| {
        rest.iter()
            .all(|part| bound(part).as_ref() == Some(current))
    })
}

/// The size `part` is drawn at, for Choose model…, which calls it `named`.
fn drawn_part_size(
    part: &Component,
    named: String,
) -> rspice_app_workbench::workbench::app::dialogs::choose_model::PartSize {
    let params = crate::state::parse_params_string(&part.params);
    let dimension = |name: &str| params.get(name).and_then(|text| drawn_size(text));
    rspice_app_workbench::workbench::app::dialogs::choose_model::PartSize {
        part: named,
        length: dimension("l"),
        width: dimension("w"),
    }
}

/// A drawn size written as a number, `1u` or `{500n}`, in metres. An
/// expression of design variables is not evaluated here, and is `None`.
pub(crate) fn drawn_size(text: &str) -> Option<f64> {
    let text = text.trim();
    let literal = text
        .strip_prefix('{')
        .and_then(|text| text.strip_suffix('}'))
        .unwrap_or(text);
    crate::quantity::parse_engineering_value(literal.trim()).ok()
}

/// Draw Choose model…, and give every part it was opened for the model
/// chosen in it, as one undo step.
pub(in crate::workbench) fn render_selection_model_browser(
    state: &mut SelectionModelState,
    registry: &PropertyEditorSchema,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    ctx: &Context,
) {
    use rspice_app_workbench::workbench::app::dialogs::choose_model::{
        ChooseModelResult, render_choose_model,
    };
    if !state.picker.open {
        return;
    }
    keep_library_folders_read(ctx, model, "workbench.choose_model");
    let index = model.parts_index();
    let (library, chosen, receipt) =
        match render_choose_model(ctx, &mut state.picker, &index, &model.model_library_manager) {
            ChooseModelResult::Chosen {
                library,
                model: chosen,
            } => (library, chosen, None),
            ChooseModelResult::ChosenInFolder { key } => match copied_into_project(model, &key) {
                Ok((library, chosen, receipt)) => (library, chosen, Some(receipt)),
                Err(refusal) => return state.picker.refuse(refusal),
            },
            ChooseModelResult::AddModelFile => {
                workbench
                    .outbox
                    .push(crate::workbench::framework::feature::Execute(
                        crate::workbench::framework::command_registry::ids::ADD_MODEL_FILE,
                    ));
                return;
            }
            ChooseModelResult::Cancelled | ChooseModelResult::None => return,
        };
    if opened_for_op_amps(state, model) {
        match swap_op_amps(state, registry, model, workbench, &library, &chosen) {
            Ok(swapped) => {
                let done = match swapped {
                    1 if state.count() == 1 => format!(
                        "{chosen} took the place of {}. Its supply pins are not connected yet.",
                        state.named
                    ),
                    count => format!(
                        "{chosen} took the place of {count} op-amps. Their supply pins are not \
                         connected yet."
                    ),
                };
                workbench.prompt(match receipt {
                    Some(receipt) => format!("{receipt} {done}"),
                    None => done,
                });
            }
            Err(error) => state.picker.refuse(error),
        }
        return;
    }
    match apply_model_to_instances(state, registry, model, workbench, &library, &chosen) {
        Ok(changed) => {
            let done = match changed {
                0 => format!("Every part already uses {chosen}."),
                1 if state.count() == 1 => format!("{} now uses {chosen}.", state.named),
                1 => format!("1 part now uses {chosen}."),
                count => format!("{count} parts now use {chosen}."),
            };
            workbench.prompt(match receipt {
                Some(receipt) => format!("{receipt} {done}"),
                None => done,
            });
        }
        // Found only on the choice: Choose model… opens again on the model
        // chosen, with why in its footer.
        Err(error) => state.picker.refuse(error),
    }
}

/// Whether Choose model… was opened for ideal op-amps alone, which take no
/// model: a subcircuit chosen for them takes their place.
fn opened_for_op_amps(state: &SelectionModelState, model: &Model) -> bool {
    state.count() > 0
        && state.parts.iter().all(|drawn| {
            model.drawing(&drawn.cell_view).is_some_and(|drawing| {
                drawn.ids.iter().all(|id| {
                    drawing.document.components.iter().any(|component| {
                        component.id == *id && component.kind == ComponentType::OpAmp
                    })
                })
            })
        })
}

/// Put the op-amp subcircuit `chosen` from `library` in the place of every
/// ideal op-amp `state` was opened for, as one undo step, and count them.
///
/// The ideal op-amp writes an `E` card, which cannot run a subcircuit. Each
/// becomes an instance of the subcircuit's own cell, drawn as RSpice's
/// amplifier, placed to fit its wires; its inputs and its output keep
/// those, and the supply pins are left for the engineer to
/// connect, which the floating-pin check names until they are.
fn swap_op_amps(
    state: &SelectionModelState,
    registry: &PropertyEditorSchema,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    library: &str,
    chosen: &str,
) -> Result<usize, String> {
    const CHANGED: &str =
        "The drawing changed while Choose model was open, so no op-amp was replaced.";
    let [drawn] = state.parts.as_slice() else {
        return Err(CHANGED.to_owned());
    };
    if drawn.cell_view != model.workspace.content.active_schematic_reference()
        || model
            .drawing(&drawn.cell_view)
            .is_none_or(|drawing| drawing.stamp != drawn.stamp)
    {
        return Err(CHANGED.to_owned());
    }
    let placement = model
        .parts_index()
        .part_named(library, chosen)
        .and_then(|part| part.placement(&model.model_library_manager));
    let Some(Ok(crate::state::part_placement::PartPlacement::CellInstance(binding))) = placement
    else {
        return Err(format!(
            "{chosen} is not a subcircuit RSpice can place, so no op-amp was replaced."
        ));
    };
    let target = in_place_of_op_amp(*binding, chosen);
    let catalog = instance_catalog(registry, model);
    let sheets = model.sheet_documents();
    let mut parts = Vec::with_capacity(drawn.ids.len());
    for id in &drawn.ids {
        let part = (model.schematic.document().components.iter())
            .find(|component| component.id == *id)
            .ok_or("A selected instance no longer exists.")?;
        let authority = crate::workbench::app::dialogs::replace_instance::authored_source_spec(
            &catalog, model, part,
        )
        .and_then(|spec| {
            (model
                .schematic
                .replacement_authority_for(*id, spec, &sheets))
            .map_err(|error| error.to_string())
        })
        .map_err(|error| format!("{}: {error}", part.name))?;
        parts.push((authority, target.clone()));
    }
    let symbols = crate::state::SymbolResolver::new(
        &model.library_manager,
        &model.workspace.content.schematic_buffers,
    );
    let sheets = model.open_sheet_membership();
    let swapped = model
        .schematic
        .replace_instances(&parts, &sheets, &|cell| symbols.resolve_binding(cell))
        .map_err(|error| error.to_string())?;
    sync_active_schematic(model, workbench);
    Ok(swapped.len())
}

/// The cell `binding` of the op-amp subcircuit `chosen`, as what an ideal
/// op-amp is replaced with: its inputs and its output answer to the names of
/// the ideal op-amp's pins, so their wires follow them.
fn in_place_of_op_amp(
    binding: crate::state::LibraryCellInstance,
    chosen: &str,
) -> crate::state::SchematicReplacementTargetSpec {
    use crate::state::part_placement::PinRole;
    let ideal = ComponentType::OpAmp.terminal_offsets().iter().zip([
        PinRole::NonInvertingInput,
        PinRole::InvertingInput,
        PinRole::Output,
    ]);
    let role_of = |name: &str| {
        let index = (binding.terminal_order.iter())
            .position(|terminal| terminal.eq_ignore_ascii_case(name))?;
        binding.terminal_roles.get(index).copied()
    };
    let target = crate::state::SchematicReplacementTargetSpec::library_cell(binding.clone())
        .with_value(chosen);
    let terminals = (target.terminals().iter().cloned())
        .map(|terminal| {
            let alias = ideal
                .clone()
                .find(|(_, role)| role_of(terminal.name()) == Some(*role))
                .map(|((name, _), _)| *name)
                .filter(|name| !name.eq_ignore_ascii_case(terminal.name()));
            match alias {
                Some(alias) => terminal.with_aliases([alias]),
                None => terminal,
            }
        })
        .collect();
    target.with_terminals(terminals)
}

/// Copy the file of the library folder's part `key` names into the project:
/// the project's copy of the part, as a component names it, its library
/// first, and a sentence that says what was done.
pub(in crate::workbench) fn copied_into_project(
    model: &mut Model,
    key: &str,
) -> Result<(String, String, String), String> {
    let index = model.parts_index();
    let part = index
        .part(key)
        .ok_or_else(|| "The library folder no longer holds this model.".to_owned())?;
    let copied = model.copy_folder_part_into_project(part)?;
    let library = copied.part.library.unwrap_or_default();
    Ok((library, copied.part.name, copied.receipt))
}

/// Give every instance `state` was opened for `chosen` from `library`, as
/// one undo step, whichever drawings they are in, the way the component
/// editor binds a model picked in its browser: the model, the library it
/// came from, and no process corner of its own. Returns how many instances
/// changed, or which one refused and why.
pub fn apply_model_to_instances(
    state: &SelectionModelState,
    registry: &PropertyEditorSchema,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    library: &str,
    chosen: &str,
) -> Result<usize, String> {
    let mut edits = Vec::new();
    for drawn in &state.parts {
        let drawing = model
            .drawing(&drawn.cell_view)
            .filter(|drawing| drawing.stamp == drawn.stamp)
            .ok_or("The drawing changed while Choose model was open, so no model was given.")?;
        let mut pairs = Vec::new();
        for id in &drawn.ids {
            let expected = drawing
                .document
                .components
                .iter()
                .find(|component| component.id == *id)
                .ok_or("A selected instance no longer exists.")?;
            let candidate =
                with_model(expected, registry, model, library, chosen).map_err(|error| {
                    let drawn_in = drawn.called.as_ref();
                    let drawn_in = drawn_in.map_or_else(String::new, |cell| format!(" in {cell}"));
                    format!("{}{drawn_in}{error}", expected.name)
                })?;
            pairs.push((expected.clone(), candidate));
        }
        edits.push((drawn.cell_view.clone(), pairs));
    }
    let changed = if state.project_step {
        for (cell_view, _) in &edits {
            if let Some(refusal) = model.drawing_edit_refusal(cell_view) {
                return Err(format!("{refusal} No part was changed."));
            }
        }
        model.replace_components_across_cell_views(&edits, &format!("Replace with {chosen}"))?
    } else {
        model.replace_components(
            edits.into_iter().flat_map(|(_, pairs)| pairs).collect(),
            "choose a model for the selected instances",
        )?
    };
    if changed > 0 {
        sync_active_schematic(model, workbench);
    }
    Ok(changed)
}

/// `expected` running `chosen` from `library`, or what stands against it, to
/// be said after its name.
fn with_model(
    expected: &Component,
    registry: &PropertyEditorSchema,
    model: &Model,
    library: &str,
    chosen: &str,
) -> Result<Component, String> {
    // A model's name is no number, so it reads alike however numbers are
    // written.
    let reader = FieldReader {
        registry,
        locale: UiNumberLocale::default(),
    };
    let edits = [
        FieldEdit::new("model", chosen),
        FieldEdit::new("model_library", library),
    ];
    reader
        .edited(model, expected, &edits)
        .map_err(|error| format!(": {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Point;
    use crate::workbench::app::actions::workspace::write_shared_edits;
    use crate::workbench::design::test_host::DesignTestHost;

    fn resistor(id: u64, name: &str, value: &str) -> Component {
        let mut component =
            Component::new(id, ComponentType::Resistor, Point::new(id as i32 * 100, 0));
        component.name = name.to_owned();
        component.value = value.to_owned();
        component
    }

    fn two_resistors() -> DesignTestHost {
        let mut state = DesignTestHost::default();
        let document = state.model.schematic.document_mut_for_test();
        document.components = vec![resistor(1, "R1", "1k"), resistor(2, "R2", "2k")];
        document.wires.clear();
        state.model.schematic.init_undo_history();
        let selection = &mut state.model.schematic.session.editor.selection;
        selection.select_component(1);
        selection.select_component(2);
        state
    }

    /// The selected instances and the fields they share.
    fn shared(state: &DesignTestHost) -> (Vec<u64>, Vec<SharedField>) {
        let registry = &state.design.property_registry;
        let ids = selected_instances(registry, &state.model).expect("several instances");
        let fields = shared_fields(registry, &state.model, &ids);
        (ids, fields)
    }

    fn field<'a>(fields: &'a mut [SharedField], key: &str) -> &'a mut SharedField {
        fields
            .iter_mut()
            .find(|field| field.key == key)
            .unwrap_or_else(|| panic!("the selection shares {key}"))
    }

    /// Write the fields to the instances, as the inspector does.
    fn apply(
        state: &mut DesignTestHost,
        ids: &[u64],
        fields: &[SharedField],
    ) -> Result<usize, String> {
        let edits = shared_edits(
            ids,
            fields,
            &state.design.property_registry,
            &state.model,
            &state.workbench,
        )?;
        write_shared_edits(&mut state.model, &mut state.workbench, edits)
    }

    fn property(state: &DesignTestHost, id: u64, key: &str) -> Option<String> {
        let component = state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .expect("the instance");
        Some(field_text(component, key)).filter(|text| !text.is_empty())
    }

    /// The keys shared by the parts with these ids, selected.
    fn offered_keys(parts: Vec<Component>) -> Vec<String> {
        let mut state = DesignTestHost::default();
        let ids: Vec<u64> = parts.iter().map(|part| part.id).collect();
        state.model.schematic.document_mut_for_test().components = parts;
        shared_fields(&state.design.property_registry, &state.model, &ids)
            .into_iter()
            .map(|field| field.key)
            .collect()
    }

    /// A key that means something different on each kind is not one field:
    /// a resistor's Length is not an inductor's inductance, a capacitor's
    /// initial voltage is not an inductor's initial current, and a
    /// resistor's AC resistance is not a source's AC magnitude.
    #[test]
    fn a_key_shared_in_name_only_is_not_offered() {
        let part = |id: u64, kind: ComponentType| Component::new(id, kind, Point::new(0, 0));
        let resistor_and_inductor = offered_keys(vec![
            part(1, ComponentType::Resistor),
            part(2, ComponentType::Inductor),
        ]);
        assert!(!resistor_and_inductor.contains(&"l".to_owned()));
        let capacitor_and_inductor = offered_keys(vec![
            part(1, ComponentType::Capacitor),
            part(2, ComponentType::Inductor),
        ]);
        assert!(!capacitor_and_inductor.contains(&"ic".to_owned()));
        let resistor_and_source = offered_keys(vec![
            part(1, ComponentType::Resistor),
            part(2, ComponentType::VoltageSource),
        ]);
        assert!(!resistor_and_source.contains(&"ac".to_owned()));

        let two_resistors = offered_keys(vec![
            part(1, ComponentType::Resistor),
            part(2, ComponentType::Resistor),
        ]);
        assert!(two_resistors.contains(&"r".to_owned()));
        assert!(two_resistors.contains(&"l".to_owned()));
    }

    /// The resistances differ, so the field reads "mixed" and stays as each
    /// instance has it; the multiplier, set on neither, is written to both;
    /// one undo takes it back.
    #[test]
    fn a_mixed_field_stays_and_an_edited_one_is_written_in_one_undo_step() {
        let mut state = two_resistors();
        let (ids, mut fields) = shared(&state);
        assert_eq!(field(&mut fields, "r").common, None, "1k and 2k are mixed");
        assert_eq!(field(&mut fields, "r").text, "");
        assert_eq!(field(&mut fields, "m").common.as_deref(), Some(""));
        assert!(
            !fields.iter().any(|field| field.key == "name"),
            "two instances never share one name"
        );
        field(&mut fields, "m").text = "2".to_owned();

        assert_eq!(apply(&mut state, &ids, &fields), Ok(2));
        assert_eq!(state.model.schematic.document().components[0].value, "1k");
        assert_eq!(state.model.schematic.document().components[1].value, "2k");
        assert_eq!(property(&state, 1, "m").as_deref(), Some("2"));
        assert_eq!(property(&state, 2, "m").as_deref(), Some("2"));
        assert!(state.model.schematic.undo(), "the change is one undo step");
        assert_eq!(property(&state, 1, "m"), None);
        assert_eq!(property(&state, 2, "m"), None);
        assert!(!state.model.schematic.can_undo());
    }

    /// A value set in the mixed field goes to every instance.
    #[test]
    fn setting_a_mixed_field_sets_every_instance() {
        let mut state = two_resistors();
        let (ids, mut fields) = shared(&state);
        field(&mut fields, "r").text = "4.7k".to_owned();
        assert_eq!(apply(&mut state, &ids, &fields), Ok(2));
        assert_eq!(state.model.schematic.document().components[0].value, "4.7k");
        assert_eq!(state.model.schematic.document().components[1].value, "4.7k");
    }

    /// A resistor and a capacitor share only what both kinds own: neither
    /// the resistance nor the capacitance is offered.
    #[test]
    fn only_what_every_kind_owns_is_offered() {
        let mut state = two_resistors();
        let document = state.model.schematic.document_mut_for_test();
        document.components[1].kind = ComponentType::Capacitor;
        let (_, fields) = shared(&state);
        let keys: Vec<&str> = fields.iter().map(|field| field.key.as_str()).collect();
        assert!(!keys.contains(&"r") && !keys.contains(&"c"), "{keys:?}");
        assert!(keys.contains(&"m"), "{keys:?}");
    }

    /// One instance is not the selection's: Properties there opens the
    /// single form.
    #[test]
    fn one_instance_is_not_offered() {
        let mut state = two_resistors();
        state.model.schematic.session.editor.selection.clear();
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(1);
        assert!(!shared_properties_available(
            &state.design.property_registry,
            &state.model
        ));
    }
}
