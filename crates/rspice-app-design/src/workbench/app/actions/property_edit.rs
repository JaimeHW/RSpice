//! Opening the property editor for a schematic component.

use crate::properties::{PropertyEditorSchema, TabbedPropertyDialogState};
use crate::simulation::stimulus_realize::PreviewTiming;
use crate::state::{
    Component, ComponentType, MODEL_BOUND_SYMBOL_METADATA_KEY, ModelBoundSymbolDefinition,
    PropertyDefinition, PropertySheet, PropertyType, PropertyValue, SymbolSourceContract,
};
use crate::workbench::app::actions::workspace::{
    commit_pending_inspector_edit, deny_read_only_edit, sync_active_schematic,
};
use crate::workbench::app::dialogs::object_properties::ObjectPropertiesDialogState;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::model::{
    binds_model_card, cell_instance_identity_sheet, compiled_parameter_sheet,
    instance_multiplicity_definition, states_compiled_parameters,
};
use crate::workbench::state::WorkbenchSession;
use rspice_app_state::veriloga_library::{builtin_parameter_meaning, builtin_parameter_range};
use rspice_app_state::workbench::app_state::parts_index::card_number;
use rspice_design::library::metadata::CellParameter;
use rspice_design::properties::field_edit::{
    FieldEdit, NumberInput, edited_part, part_with_parameters, refused_field,
};
use rspice_design::schematic::functional_catalog::{project_card, set_functional_device};
use rspice_vocabulary::quantity::UiNumberLocale;
use std::borrow::Cow;

/// Resolve the exact persistent parameter contract owned by a placed cell's
/// library master. Returning `None` is intentional for legacy and explicitly
/// unbound cells: they must not inherit whichever dynamic sheet was opened
/// most recently.
fn authoritative_cell_instance_sheet(
    model: &Model,
    component: &Component,
) -> Result<Option<PropertySheet>, String> {
    if component.kind != ComponentType::CellInstance {
        return Ok(None);
    }
    let Some(binding) = component.library_cell.as_ref() else {
        return Ok(None);
    };
    if binding.is_builtin_functional() {
        // Where a run reads the project's own card of the device, its values
        // are the ones the placement leaves in force.
        return match model.project_card(component) {
            Some(card) => {
                let mut read = binding.clone();
                if let Some(contract) = read.builtin_functional.as_mut() {
                    contract.card = Some(project_card(&card));
                }
                functional_property_sheet(&read)
            }
            None => functional_property_sheet(binding),
        }
        .map(Some);
    }
    if binding.is_builtin_converter() {
        return converter_property_sheet(binding).map(Some);
    }
    if binding.is_builtin_nport() {
        return Ok(Some(nport_property_sheet()));
    }
    if binding.is_generated_veriloga() {
        return generated_veriloga_property_sheet(binding).map(Some);
    }
    if model.placed_from_a_model_file(binding) {
        return Ok(Some(model_file_part_sheet(model, component, binding)));
    }
    let Some(cell) = model
        .library_manager
        .get_library(&binding.library)
        .and_then(|library| library.get_cell(&binding.cell))
    else {
        return Ok(None);
    };
    let bound_view = cell.get_view(&binding.view);
    // A Verilog-A view whose compile stated its module's parameters: one
    // typed field each, read from the contract the netlister binds.
    if let Some(view) = bound_view.filter(|view| states_compiled_parameters(cell, view)) {
        return compiled_parameter_sheet(cell, view, binds_model_card(component)).map(Some);
    }

    // Current publications keep the definition at cell scope. The view scan
    // is a deterministic compatibility path for early versioned documents;
    // conflicting view copies fail closed instead of guessing.
    let definition = if let Some(encoded) = cell.metadata.get(MODEL_BOUND_SYMBOL_METADATA_KEY) {
        Some(
            ModelBoundSymbolDefinition::from_json_bytes(encoded.as_bytes(), &cell.name)
                .map_err(|error| error.to_string())?,
        )
    } else {
        let mut found = None;
        for view in cell.views_sorted() {
            let Some(candidate) =
                crate::state::load_model_bound_symbol(view).map_err(|error| error.to_string())?
            else {
                continue;
            };
            if found
                .as_ref()
                .is_some_and(|current: &ModelBoundSymbolDefinition| current != &candidate)
            {
                return Err(format!(
                    "{}/{} contains conflicting versioned symbol definitions",
                    binding.library, binding.cell
                ));
            }
            found = Some(candidate);
        }
        found
    };
    let Some(definition) = definition else {
        return cell_contract_property_sheet(cell, bound_view).map(Some);
    };
    if definition.identity.library != binding.library || definition.identity.cell != binding.cell {
        return Ok(None);
    }
    let SymbolSourceContract::Model { model, .. } = &definition.source;
    if binding.view != model.implementation_view.view_name() {
        return Ok(None);
    }

    let mut sheet = definition
        .parameter_form
        .to_property_sheet()
        .map_err(|error| error.to_string())?;
    sheet.add(
        PropertyDefinition::new("name")
            .with_display_name("Reference designator")
            .with_description("Unique instance name emitted at the start of the netlist line.")
            .with_type(PropertyType::String)
            .with_default(PropertyValue::string(""))
            .with_max_length(128)
            .with_order(-10_000)
            .with_category("Identity")
            .required(),
    );
    sheet.add(instance_multiplicity_definition());
    Ok(Some(sheet))
}

/// Property contract for a placed cell whose master publishes no versioned
/// symbol definition: the parameters the cellview declares, plus the
/// multiplicity the instance line carries.
///
/// The multiplicity row is unconditional. `m` on an X line is the flattener's
/// physical multiplier rather than a subcircuit parameter, so leaving it to
/// free-text parameter entry is the one spelling mistake that silently stops
/// multiplying anything. A cell that declares nothing still owns it.
fn cell_contract_property_sheet(
    cell: &crate::state::Cell,
    view: Option<&crate::state::View>,
) -> Result<PropertySheet, String> {
    let mut sheet = cell_instance_identity_sheet();
    sheet.add(instance_multiplicity_definition());
    for (index, parameter) in rspice_design::library::metadata::cell_parameter_contract(cell, view)?
        .into_iter()
        .enumerate()
    {
        sheet.add(declared_parameter_definition(&parameter, index));
    }
    Ok(sheet)
}

/// The field a placed copy sets `parameter` in, with the unit and the
/// description the cell gives it.
pub(crate) fn declared_parameter_definition(
    parameter: &CellParameter,
    index: usize,
) -> PropertyDefinition {
    let mut description = parameter
        .description
        .clone()
        .unwrap_or_else(|| format!("Instance override for the {} parameter.", parameter.name));
    if !parameter.aliases.is_empty() {
        description.push_str(&format!(" Aliases: {}.", parameter.aliases.join(", ")));
    }
    let mut definition = cell_parameter_definition(
        &parameter.name,
        parameter.default_value.as_deref().unwrap_or_default(),
        index,
    )
    .with_description(description);
    if let Some(unit) = parameter.units.as_deref() {
        definition = definition.with_unit(unit);
    }
    if parameter.required {
        definition = definition.required();
    }
    definition
}

/// Property contract for a part placed from a model file: its multiplicity
/// and the parameters its subcircuit declares, each with the default the
/// subcircuit gives it, where the test reads the file.
fn model_file_part_sheet(
    model: &Model,
    component: &Component,
    binding: &crate::state::LibraryCellInstance,
) -> PropertySheet {
    let definition = model.part_definition(component);
    let subcircuit = definition
        .as_ref()
        .and_then(|definition| model.subcircuit_defining(definition));
    let mut sheet = cell_instance_identity_sheet();
    sheet.add(instance_multiplicity_definition());
    for (index, name) in binding.parameter_order.iter().enumerate() {
        let default = subcircuit
            .and_then(|subcircuit| subcircuit.parameter_defaults.get(name))
            .map_or("", String::as_str);
        sheet.add(
            cell_parameter_definition(name, default, index)
                .with_description(format!("The parameter {name} of {}.", binding.cell))
                .with_category("Parameters"),
        );
    }
    sheet
}

/// The field of one parameter a placed cell or subcircuit declares, the
/// `index`th it declares.
fn cell_parameter_definition(name: &str, default: &str, index: usize) -> PropertyDefinition {
    PropertyDefinition::new(name)
        .with_type(PropertyType::Expression)
        .with_default(PropertyValue::expression(default))
        .with_max_length(512)
        .with_order(index as i32)
        .with_category("Cell parameters")
}

/// Exact property contract used by both the modal editor and inline
/// inspector. Dynamic catalog/library cells must never fall back to the
/// generic `CellInstance` registry sheet.
pub fn authoritative_component_property_sheet(
    registry: &crate::properties::PropertyEditorSchema,
    model: &Model,
    component: &Component,
) -> Result<Option<PropertySheet>, String> {
    if component.kind == ComponentType::CellInstance {
        authoritative_cell_instance_sheet(model, component)
    } else {
        Ok(component_property_sheet(registry, model, component).cloned())
    }
}

/// The sheet a part's fields are read by, lent where the catalog holds it.
fn sheet_of<'a>(
    registry: &'a PropertyEditorSchema,
    model: &Model,
    part: &Component,
) -> Result<Option<Cow<'a, PropertySheet>>, String> {
    Ok(if part.kind == ComponentType::CellInstance {
        authoritative_cell_instance_sheet(model, part)?.map(Cow::Owned)
    } else {
        component_property_sheet(registry, model, part).map(Cow::Borrowed)
    })
}

/// What reads text typed into a part's fields: the property sheets, and how
/// the reader's computer writes numbers. Every field, form and entry that
/// changes a placed part goes through here.
#[derive(Clone, Copy)]
pub struct FieldReader<'a> {
    pub registry: &'a PropertyEditorSchema,
    pub locale: UiNumberLocale,
}

impl FieldReader<'_> {
    /// `part` once `edits` are typed into its fields, or why it cannot be.
    pub fn edited(
        self,
        model: &Model,
        part: &Component,
        edits: &[FieldEdit],
    ) -> Result<Component, String> {
        let sheet = sheet_of(self.registry, model, part)?;
        let mut edited = edited_part(part, sheet.as_deref(), edits, self.input(model))?;
        model.read_nport_ports(&mut edited)?;
        // A device the project defines is drawn as its card asks.
        if let Some(card) = model.project_card(&edited) {
            let name = (edited.library_cell.as_ref())
                .and_then(|binding| binding.functional_device())
                .map(str::to_owned);
            set_functional_device(&mut edited, name.as_deref(), Some(project_card(&card)))?;
        }
        Ok(edited)
    }

    /// The field of `part`'s form that [`Self::edited`] refuses `edits` in
    /// for what the fields hold together, with the reason.
    pub fn refused_field(
        self,
        model: &Model,
        part: &Component,
        edits: &[FieldEdit],
    ) -> Option<(PropertyDefinition, String)> {
        let sheet = sheet_of(self.registry, model, part).ok()??;
        let (field, reason) = refused_field(part, &sheet, edits, self.input(model))?;
        Some((sheet.get(field)?.clone(), reason))
    }

    fn input(self, model: &Model) -> NumberInput {
        NumberInput {
            policy: model.preferences.quantity_presentation_policy(),
            locale: self.locale,
        }
    }
}

/// `part` with `line` as its whole parameter text, or why it cannot be.
pub(crate) fn typed_parameters(
    registry: &PropertyEditorSchema,
    model: &Model,
    part: &Component,
    line: &str,
) -> Result<Component, String> {
    let sheet = sheet_of(registry, model, part)?;
    let mut edited = part_with_parameters(part, sheet.as_deref(), line)?;
    model.read_nport_ports(&mut edited)?;
    Ok(edited)
}

/// The form `component` is edited in, for every part but a cell instance,
/// whose form is its cell's.
pub(crate) fn component_property_sheet<'a>(
    registry: &'a PropertyEditorSchema,
    model: &Model,
    component: &Component,
) -> Option<&'a PropertySheet> {
    registry.get_modeled(component.kind, model.is_kit_transistor(component))
}

/// A functional part's sheet: how many inputs it draws and its preset first,
/// where it has them, then one row per parameter of the text the placement
/// runs, labelled in words, with its unit and that text's own default. A
/// selector offers its named settings. A placement that keeps older text
/// lists that text's parameters, and a preset only where the text takes every
/// value it fills in.
fn functional_property_sheet(
    binding: &crate::state::LibraryCellInstance,
) -> Result<PropertySheet, String> {
    use rspice_vocabulary::property::VisibilityCondition;
    let descriptor = crate::state::validate_builtin_functional_binding(binding)?;
    let mut sheet = cell_instance_identity_sheet();
    sheet.add(
        PropertyDefinition::new("model")
            .with_display_name("Model")
            .with_description(
                "The named device this part is. Its values are shown below. Leave it empty to \
                 use the part's own settings.",
            )
            .with_type(PropertyType::String)
            .with_default(PropertyValue::string(""))
            .with_default_hint(rspice_schematic_editor::property_values::OWN_SETTINGS)
            .with_order(-3)
            .with_category("Model"),
    );
    if let Some(inputs) = descriptor.inputs {
        let counts = (inputs.fewest..=inputs.most)
            .map(|count| count.to_string())
            .collect::<Vec<_>>();
        sheet.add(
            PropertyDefinition::new(crate::state::FUNCTIONAL_INPUTS_SETTING)
                .with_display_name("Inputs")
                .with_description(
                    "How many inputs the gate draws. Inputs it leaves off are tied to ground, which the gate ignores.",
                )
                .with_type(PropertyType::Enum)
                .with_default(PropertyValue::enumeration(counts[0].clone(), counts))
                .with_order(-2)
                .with_category("Parameters"),
        );
    }
    let parameters = crate::state::placement_parameters(descriptor, binding);
    let takes = |name: &str| {
        parameters
            .iter()
            .any(|parameter| parameter.name.eq_ignore_ascii_case(name))
    };
    if let Some(preset) = descriptor.preset.filter(|preset| {
        preset
            .choices
            .iter()
            .flat_map(|choice| choice.values)
            .all(|(name, _)| takes(name))
    }) {
        let labels = preset
            .choices
            .iter()
            .map(|choice| choice.label.to_owned())
            .collect::<Vec<_>>();
        let presets = preset
            .choices
            .iter()
            .map(|choice| {
                let values = choice
                    .values
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), PropertyValue::expression(*value)))
                    .collect();
                (choice.label.to_owned(), values)
            })
            .collect();
        sheet.add(
            PropertyDefinition::new(preset.name)
                .with_display_name(preset.label)
                .with_description(preset.description)
                .with_type(PropertyType::Enum)
                .with_default(PropertyValue::enumeration(labels[0].clone(), labels))
                .with_presets(presets)
                .with_order(-1)
                .with_category("Parameters"),
        );
    }
    for (index, mut parameter) in parameters.into_iter().enumerate() {
        // A card may write its number with an exponent, which a field does
        // not show.
        if parameter.default.contains(['e', 'E'])
            && let Ok(number) = parameter.default.parse::<f64>()
        {
            parameter.default = card_number(number);
        }
        let choices = parameter
            .described
            .map_or(&[][..], |described| described.choices)
            .iter()
            .map(|choice| choice.label.to_owned())
            .collect::<Vec<_>>();
        let (property_type, default) = if choices.contains(&parameter.default) {
            (
                PropertyType::Enum,
                PropertyValue::enumeration(parameter.default, choices),
            )
        } else {
            (
                PropertyType::Expression,
                PropertyValue::expression(parameter.default),
            )
        };
        let label = parameter.described.map_or_else(
            || parameter.name.clone(),
            |described| described.label.to_owned(),
        );
        let mut definition = PropertyDefinition::new(parameter.name)
            .with_display_name(label)
            .with_type(property_type)
            .with_default(default)
            .with_max_length(512)
            .with_order(index as i32)
            .with_category("Parameters");
        if let Some(described) = parameter.described {
            definition = definition.with_description(described.description);
            if !described.unit.is_empty() {
                definition = definition.with_unit(described.unit);
            }
            if let Some((property, labels)) = described.shown_when {
                definition = definition.with_visibility(VisibilityCondition::WhenAny(
                    labels
                        .iter()
                        .map(|label| VisibilityCondition::WhenPropertyEquals {
                            property: property.to_owned(),
                            value: (*label).to_owned(),
                        })
                        .collect(),
                ));
            }
        }
        sheet.add(definition);
    }
    Ok(sheet)
}

/// A converter's sheet: its settings in words, in the order and categories
/// its catalog gives them, each mode's own fields shown only in that mode.
fn converter_property_sheet(
    binding: &crate::state::LibraryCellInstance,
) -> Result<PropertySheet, String> {
    use rspice_design::schematic::converter_catalog::{
        SettingForm, converter_settings, validate_converter_binding,
    };
    use rspice_vocabulary::property::VisibilityCondition;
    let (descriptor, _) = validate_converter_binding(binding)?;
    let mut sheet = cell_instance_identity_sheet();
    for (index, setting) in converter_settings(descriptor.kind).iter().enumerate() {
        let definition = PropertyDefinition::new(setting.name)
            .with_display_name(setting.label)
            .with_description(setting.description)
            .with_order(index as i32)
            .with_category(setting.category);
        let mut definition =
            match setting.form {
                // The part refuses a count it cannot draw, in its own words.
                SettingForm::Bits => definition
                    .with_type(PropertyType::Number)
                    .with_default(PropertyValue::number(8.0)),
                SettingForm::Choice(labels) => definition
                    .with_type(PropertyType::Enum)
                    .with_default(PropertyValue::enumeration(
                        labels[0],
                        labels.iter().map(|label| (*label).to_owned()).collect(),
                    )),
                SettingForm::Number {
                    unit,
                    default,
                    blank,
                    ..
                } => {
                    let mut definition = definition
                        .with_type(PropertyType::Expression)
                        .with_default(PropertyValue::expression(default))
                        .with_max_length(512)
                        .with_unit(unit);
                    if let Some(blank) = blank {
                        definition = definition.with_default_hint(blank);
                    }
                    definition
                }
            };
        if let Some((property, value)) = setting.shown_when {
            definition = definition.with_visibility(VisibilityCondition::WhenPropertyEquals {
                property: property.to_owned(),
                value: value.to_owned(),
            });
        }
        sheet.add(definition);
    }
    Ok(sheet)
}

/// An S-parameter block's sheet, in the order and groups its catalog gives
/// its settings.
fn nport_property_sheet() -> PropertySheet {
    use rspice_design::schematic::nport_catalog::{NPortForm, nport_settings};
    let mut sheet = cell_instance_identity_sheet();
    for (index, setting) in nport_settings().iter().enumerate() {
        let mut definition = PropertyDefinition::new(setting.name)
            .with_display_name(setting.label)
            .with_description(setting.description)
            .with_order(index as i32)
            .with_category(setting.category);
        definition =
            match setting.form {
                NPortForm::File => definition
                    .with_type(PropertyType::String)
                    .with_default(PropertyValue::String(String::new()))
                    .required()
                    .wide(),
                NPortForm::Choice(labels) => definition.with_type(PropertyType::Enum).with_default(
                    PropertyValue::enumeration(
                        labels[0].0,
                        labels
                            .iter()
                            .map(|(label, _)| (*label).to_owned())
                            .collect(),
                    ),
                ),
                NPortForm::Switch => definition
                    .with_type(PropertyType::Boolean)
                    .with_default(PropertyValue::Boolean(true)),
                NPortForm::Number {
                    unit,
                    default,
                    blank,
                    ..
                } => {
                    let mut definition = definition
                        .with_type(PropertyType::Expression)
                        .with_default(PropertyValue::expression(default))
                        .with_max_length(512);
                    if !unit.is_empty() {
                        definition = definition.with_unit(unit);
                    }
                    if let Some(blank) = blank {
                        definition = definition.with_default_hint(blank);
                    }
                    definition
                }
            };
        if setting.advanced {
            definition = definition.advanced();
        }
        sheet.add(definition);
    }
    sheet
}

fn generated_veriloga_property_sheet(
    binding: &crate::state::LibraryCellInstance,
) -> Result<PropertySheet, String> {
    let descriptor = crate::state::validate_generated_veriloga_binding(binding)?;
    let mut sheet = cell_instance_identity_sheet();
    for (index, parameter) in descriptor.parameters.iter().enumerate() {
        sheet.add(generated_veriloga_parameter_definition(
            parameter,
            index,
            descriptor.model_name,
        ));
    }
    Ok(sheet)
}

/// One built-in Verilog-A parameter's row, with the units and description its
/// source declares.
fn generated_veriloga_parameter_definition(
    parameter: &rspice_core::device::veriloga_builtins::GeneratedVerilogAParameterDescriptor,
    index: usize,
    model_name: &str,
) -> PropertyDefinition {
    let scope = generated_veriloga_parameter_scope_label(parameter.scope);
    let default = parameter
        .default
        .map(|value| {
            if parameter.is_integer {
                PropertyValue::expression((value as i64).to_string())
            } else {
                PropertyValue::expression(value.to_string())
            }
        })
        .unwrap_or_else(|| PropertyValue::expression(""));
    // The source's own `desc` where it gives one.
    let meaning = builtin_parameter_meaning(model_name, parameter);
    let mut description = if meaning.is_empty() {
        format!("Built-in Verilog-A {scope} parameter of {model_name}.")
    } else {
        meaning.to_owned()
    };
    let range = builtin_parameter_range(parameter);
    if !range.is_empty() {
        description.push_str(&format!(" Range {range}."));
    }
    if parameter.has_dynamic_constraints {
        description.push_str(
            " Its final range depends on other parameters; the compiled model validates the complete set.",
        );
    }
    if !parameter.aliases.is_empty() {
        description.push_str(&format!(" Aliases: {}.", parameter.aliases.join(", ")));
    }
    // As with code models, the compiled Verilog-A parameter key is the
    // name the deck and the compiled module both use.
    let mut definition = PropertyDefinition::new(parameter.name)
        .with_description(description)
        .with_type(PropertyType::Expression)
        .with_default(default)
        .with_max_length(512)
        .with_order(index as i32)
        .with_category(if scope == "model" {
            "Model parameters"
        } else {
            "Instance parameters"
        });
    if !parameter.units.is_empty() {
        definition.unit = Some(parameter.units.to_owned());
    }
    // Only literal endpoints reach these fields. The compiled model checks
    // the rest once all instance and model parameters have been bound.
    if let Some(bound) = parameter.minimum {
        definition.min_value = Some(bound.value);
        definition.min_exclusive = bound.exclusive;
    }
    if let Some(bound) = parameter.maximum {
        definition.max_value = Some(bound.value);
        definition.max_exclusive = bound.exclusive;
    }
    definition.excluded_values = parameter.excluded_values.to_vec();
    definition
}

const fn generated_veriloga_parameter_scope_label(
    scope: rspice_core::device::veriloga_builtins::GeneratedVerilogAParameterScope,
) -> &'static str {
    match scope {
        rspice_core::device::veriloga_builtins::GeneratedVerilogAParameterScope::Model => "model",
        rspice_core::device::veriloga_builtins::GeneratedVerilogAParameterScope::Instance => {
            "instance"
        }
        rspice_core::device::veriloga_builtins::GeneratedVerilogAParameterScope::Dual => {
            "model/instance"
        }
    }
}

/// Single authority for the schematic Object properties command, over the
/// property schema and the model. Availability requires a live target that the
/// matching editor can actually open.
pub fn selected_object_properties_available_in(
    registry: &PropertyEditorSchema,
    model: &Model,
) -> bool {
    if let Some(id) = model.schematic.session.editor.selection.single_probe() {
        return model
            .schematic
            .document()
            .probes
            .iter()
            .any(|probe| probe.id == id);
    }
    // A part's properties open on a read-only view too, every field
    // read-only, so its values can be read where they cannot be changed.
    if let Some(id) = model.schematic.session.editor.selection.single_component() {
        return model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .is_some_and(|component| {
                if component.kind == ComponentType::CellInstance {
                    authoritative_cell_instance_sheet(model, component).is_ok()
                } else {
                    registry.get(component.kind).is_some()
                }
            });
    }
    if model.schematic_edit_read_only() {
        return false;
    }
    if let Some(id) = model.schematic.session.editor.selection.single_net_label() {
        return model
            .schematic
            .document()
            .net_labels
            .iter()
            .any(|label| label.id == id);
    }
    if let Some(id) = model
        .schematic
        .session
        .editor
        .selection
        .single_design_note()
    {
        return model
            .schematic
            .document()
            .design_notes
            .iter()
            .any(|note| note.id == id);
    }
    if let Some(id) = model
        .schematic
        .session
        .editor
        .selection
        .single_documentation_shape()
    {
        return model
            .schematic
            .document()
            .documentation_shapes
            .iter()
            .any(|shape| shape.id == id);
    }
    if let Some(id) = model.schematic.session.editor.selection.single_bus_tap() {
        return model
            .schematic
            .document()
            .bus_taps
            .iter()
            .any(|tap| tap.id == id);
    }
    if let Some(id) = model.schematic.session.editor.selection.single_bus() {
        return model
            .schematic
            .document()
            .buses
            .iter()
            .any(|bus| bus.id == id);
    }
    if model
        .schematic
        .session
        .editor
        .selection
        .has_any_wire_selection()
    {
        return crate::workbench::app::selected_named_net_target(model).is_some();
    }
    false
}

/// What opening a properties form reads and writes of the design feature's
/// state: the component editor, the generic form, the schema they draw
/// from, and whether the rename form holds the selection.
pub struct PropertyFormParts<'a> {
    pub(crate) tabbed_property_dialog: &'a mut TabbedPropertyDialogState,
    pub(crate) object_properties: &'a mut ObjectPropertiesDialogState,
    pub(crate) rename_open: bool,
    pub(crate) property_registry: &'a mut PropertyEditorSchema,
}

/// Open the schematic component editor for `component_id`, populated from the
/// component's registry sheet and current values, over the forms, the model
/// and the session. Refused on read-only views — the editor is an edit path.
pub fn open_property_editor_in(
    parts: &mut PropertyFormParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    component_id: u64,
) {
    if parts.tabbed_property_dialog.open || parts.object_properties.open || parts.rename_open {
        return;
    }
    if !commit_pending_inspector_edit(model, wb) {
        return;
    }
    // An edit made in this frame reaches the project before the editor notes
    // the source it opens on, or the next frame would end the session.
    sync_active_schematic(model, wb);
    let Some(component) = model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)
        .cloned()
    else {
        return;
    };
    // A follower is shown as it drives: its stimulus's values, beside its own.
    let component = model
        .workspace
        .content
        .stimulus_library
        .driven(&component)
        .into_owned();
    let component_type = component.kind;
    if component_type == ComponentType::CellInstance {
        match authoritative_cell_instance_sheet(model, &component) {
            Ok(Some(sheet)) => {
                if let Err(error) = parts.property_registry.install_cell_instance_sheet(sheet) {
                    parts.property_registry.clear_cell_instance_sheet();
                    log::warn!("Cannot open model-bound instance properties: {error}");
                    return;
                }
            }
            Ok(None) => {
                if let Err(error) = parts
                    .property_registry
                    .install_cell_instance_sheet(cell_instance_identity_sheet())
                {
                    parts.property_registry.clear_cell_instance_sheet();
                    log::warn!("Cannot open cell-instance identity properties: {error}");
                    return;
                }
            }
            Err(error) => {
                parts.property_registry.clear_cell_instance_sheet();
                log::warn!("Cannot load model-bound instance properties: {error}");
                return;
            }
        }
    } else {
        parts.property_registry.clear_cell_instance_sheet();
    }
    let properties = crate::properties::property_bridge::collect_properties_from_component(
        &component,
        parts.property_registry,
    );
    let component_name = component.name.clone();
    // An empty Model field says what the device runs without a model, as the
    // inspector's Model row says it.
    let empty_readings = component
        .unchosen_model()
        .map(|unchosen| {
            use crate::workbench::design::inspector::component::{
                CHOOSE_A_MODEL, STANDARD_SPICE_DEFAULTS,
            };
            let reading = match unchosen {
                rspice_design::schematic::component::UnchosenModel::StandardDefaults(_) => {
                    STANDARD_SPICE_DEFAULTS
                }
                rspice_design::schematic::component::UnchosenModel::MustBeChosen(_) => {
                    CHOOSE_A_MODEL
                }
            };
            ("model".to_owned(), reading.to_owned())
        })
        .into_iter()
        .collect();
    let model_reads =
        crate::workbench::design::inspector::component::level_supported_instance_parameters(
            model, &component,
        );
    if let Some(sheet) = component_property_sheet(parts.property_registry, model, &component) {
        parts.tabbed_property_dialog.open_for_component(
            component_id,
            component_name,
            component_type,
            sheet,
            properties,
            crate::properties::ComponentPropertySession::new(
                component,
                crate::workbench::app::schematic_editor_request_source(&*model),
                model.workspace.content.active_view.display_path(),
            )
            .with_data_root(
                model
                    .workspace
                    .content
                    .project
                    .data_root()
                    .map(std::path::Path::to_path_buf),
            )
            .with_preview_timing(stimulus_preview_timing(model))
            .with_preview_variables(stimulus_preview_variables(model))
            .with_preview_occurrence(model.workspace.content.occurrence_path())
            .with_model_reads(model_reads),
        );
        parts.tabbed_property_dialog.draft.empty_readings = empty_readings;
    } else {
        log::warn!("No property sheet found for {:?}", component_type);
    }
}

/// The transient the component editor's stimulus preview evaluates against.
///
/// Every omitted waveform field resolves against a stop time, so a preview has
/// to name one. The plan's first enabled transient is that one; a plan without
/// a transient yet gets the setup's own defaults, which is what a run would use
/// if the user added one and changed nothing, and the card says the numbers came
/// from there rather than from an analysis. The plan's compatibility dialect
/// and the program a drawing came from decide whose defaults fill the fields a
/// card leaves out, as they do for the run.
pub(in crate::workbench) fn stimulus_preview_timing(model: &Model) -> PreviewTiming {
    model.stimulus_preview_timing()
}

/// The active test's variables, as its run resolves them: what every preview
/// of a source reads a field holding a design variable with.
pub(crate) fn stimulus_preview_variables(
    model: &Model,
) -> crate::simulation::stimulus_realize::PreviewVariables {
    model.stimulus_preview_variables()
}

/// Open the canonical properties workflow for the one selected editable
/// schematic object, over the forms, the model and the session. Component
/// instances retain their schema-driven editor; buses, taps, and wire-resolved
/// named nets use the topology-aware generic transaction specified by the
/// workbench mockup.
pub fn open_selected_object_properties_in(
    parts: &mut PropertyFormParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) -> bool {
    if parts.tabbed_property_dialog.open || parts.object_properties.open || parts.rename_open {
        return false;
    }
    if let Some(id) = model.schematic.session.editor.selection.single_probe() {
        if model
            .schematic
            .document()
            .probes
            .iter()
            .all(|probe| probe.id != id)
        {
            return false;
        }
        wb.inspector_visible = true;
        wb.drawer = Some(crate::workbench::state::Drawer::Inspector);
        return true;
    }
    if let Some(component_id) = model.schematic.session.editor.selection.single_component()
        && selected_object_properties_available_in(parts.property_registry, model)
    {
        open_property_editor_in(parts, model, wb, component_id);
        return parts.tabbed_property_dialog.open;
    }
    if deny_read_only_edit(model, wb)
        || !selected_object_properties_available_in(parts.property_registry, model)
    {
        return false;
    }
    let source = crate::workbench::app::schematic_editor_request_source(&*model);
    if let Some(label_id) = model.schematic.session.editor.selection.single_net_label()
        && let Some(label) = model
            .schematic
            .document()
            .net_labels
            .iter()
            .find(|label| label.id == label_id)
    {
        let view_path = model.workspace.content.active_view.display_path();
        // The name of an off-sheet connector is that of the net it carries.
        match crate::workbench::app::selected_named_net_target(model) {
            Some(net) => parts
                .object_properties
                .open_named_net(net, source, view_path),
            None => (parts.object_properties).open_net_label(label, source, view_path),
        }
        return true;
    }
    if model
        .schematic
        .session
        .editor
        .selection
        .has_any_wire_selection()
        && let Some(target) = crate::workbench::app::selected_named_net_target(model)
    {
        parts.object_properties.open_named_net(
            target,
            source,
            model.workspace.content.active_view.display_path(),
        );
        return true;
    }
    if let Some(note_id) = model
        .schematic
        .session
        .editor
        .selection
        .single_design_note()
        && let Some(note) = model
            .schematic
            .document()
            .design_notes
            .iter()
            .find(|note| note.id == note_id)
    {
        parts.object_properties.open_design_note(
            note,
            source,
            model.workspace.content.active_view.display_path(),
        );
        return true;
    }
    if let Some(shape_id) = model
        .schematic
        .session
        .editor
        .selection
        .single_documentation_shape()
        && let Some(shape) = model
            .schematic
            .document()
            .documentation_shapes
            .iter()
            .find(|shape| shape.id == shape_id)
    {
        parts.object_properties.open_documentation_shape(
            shape,
            source,
            model.workspace.content.active_view.display_path(),
        );
        return true;
    }
    if let Some(tap_id) = model.schematic.session.editor.selection.single_bus_tap()
        && let Some(tap) = model
            .schematic
            .document()
            .bus_taps
            .iter()
            .find(|tap| tap.id == tap_id)
    {
        parts.object_properties.open_bus_tap(
            tap,
            source,
            model.workspace.content.active_view.display_path(),
        );
        return true;
    }
    if let Some(bus_id) = model.schematic.session.editor.selection.single_bus()
        && let Some(bus) = model
            .schematic
            .document()
            .buses
            .iter()
            .find(|bus| bus.id == bus_id)
    {
        parts.object_properties.open_bus(
            bus,
            source,
            model.workspace.content.active_view.display_path(),
        );
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        Bus, BusDeclaration, BusSlice, BusTap, BusTapOrientation, Component, DesignNote,
        DesignNoteKind, NetLabel, Point, SchematicProbe, Wire,
    };
    use crate::workbench::design::test_host::DesignTestHost;

    /// The preview's fallback timing names the plan's default transient, and
    /// the type that owns that default lives above the layer the preview does,
    /// so the two numbers are pinned together here — where both are in scope.
    #[test]
    fn the_preview_fallback_is_the_plans_own_default_transient() {
        let setup = crate::workbench::app_state::TranSetup::default();
        let default = PreviewTiming::default();

        assert_eq!(
            crate::quantity::parse_engineering_value(&setup.step).ok(),
            Some(default.tstep)
        );
        assert_eq!(
            crate::quantity::parse_engineering_value(&setup.stop).ok(),
            Some(default.tstop)
        );
        assert!(!default.from_analysis);
    }

    #[test]
    fn the_preview_reads_the_plans_transient_and_falls_back_when_there_is_none() {
        let mut state = DesignTestHost::default();
        let planned = stimulus_preview_timing(&state.model);
        assert!(
            planned.from_analysis,
            "a new project's plan opens with a transient in it"
        );

        state.model.sim_setup.analysis_plan = None;
        let fallback = stimulus_preview_timing(&state.model);
        assert_eq!(fallback, PreviewTiming::default());
        assert!(!fallback.from_analysis);
    }

    /// A stop the preview cannot read is drawn with the default's, and the
    /// caption says so rather than naming the default the test's.
    #[test]
    fn a_stop_the_preview_cannot_read_is_never_captioned_as_the_tests() {
        use crate::simulation::plan::AnalysisDraft;
        let mut state = DesignTestHost::default();
        let plan = state
            .model
            .sim_setup
            .stable_analysis_plan_mut()
            .expect("the plan resolves");
        let transient = plan
            .instances()
            .iter()
            .find(|instance| matches!(instance.draft(), AnalysisDraft::Transient(_)))
            .expect("a new project's plan holds a transient")
            .id();
        plan.edit(transient, |draft| {
            if let AnalysisDraft::Transient(setup) = draft {
                "{tstop}".clone_into(&mut setup.stop);
            }
        })
        .expect("the transient takes a parameter for its stop");

        let timing = stimulus_preview_timing(&state.model);
        assert!(timing.unread_stop && !timing.unread_step);
        assert!(!timing.stop_is_the_tests());
        assert_eq!(timing.tstop, PreviewTiming::default().tstop);
        let caption = timing.caption();
        assert!(
            caption.starts_with("TSTEP ")
                && caption
                    .ends_with(" \u{b7} drawn to 1 ms: the preview cannot read the test's stop"),
            "{caption}"
        );
        assert_eq!(timing.short_caption(), "Drawn to 1 ms");
    }

    /// The preview reads omitted source fields as the plan's run will: under
    /// its compatibility dialect, with the defaults of the program a drawing
    /// came from.
    #[test]
    fn the_preview_reads_sources_by_the_plans_compatibility_and_source_program() {
        use rspice_simulation_contract::options::{SimulationCompatibility, SourceSimulator};
        let mut state = DesignTestHost::default();
        assert_eq!(
            stimulus_preview_timing(&state.model).rules,
            rspice_core::netlist::SourceRules::default()
        );
        state.model.sim_setup.options.compatibility = SimulationCompatibility::Ngspice;
        state.model.sim_setup.options.source_simulator = SourceSimulator::Ltspice;
        assert_eq!(
            stimulus_preview_timing(&state.model).rules,
            rspice_core::netlist::SourceRules::new(
                rspice_core::config::SpiceDialect::Ngspice,
                Some(rspice_core::netlist::SourceSimulator::Ltspice),
            )
        );
    }

    /// A built-in Verilog-A parameter's row carries the units and description
    /// its source declares.
    #[test]
    fn a_generated_veriloga_parameter_row_reads_its_source_units_and_description() {
        use rspice_core::device::veriloga_builtins::GeneratedVerilogAParameterDescriptor;

        let described = GeneratedVerilogAParameterDescriptor::model("rth", None)
            .described("K/W", "Thermal resistance");
        let row = generated_veriloga_parameter_definition(&described, 0, "bjt505t_va");
        assert_eq!(row.description, "Thermal resistance");
        assert_eq!(row.unit.as_deref(), Some("K/W"));

        let bare = GeneratedVerilogAParameterDescriptor::instance("w", None);
        let row = generated_veriloga_parameter_definition(&bare, 1, "bjt505t_va");
        assert_eq!(
            row.description,
            "Built-in Verilog-A instance parameter of bjt505t_va."
        );
        assert_eq!(row.unit, None);
    }

    #[test]
    fn generated_veriloga_fields_check_literal_bounds_and_point_exclusions() {
        use rspice_core::device::veriloga_builtins::{
            GeneratedVerilogAParameterBound as Bound, GeneratedVerilogAParameterDescriptor as Param,
        };

        let gain = Param::instance("gain", Some(1.0))
            .minimum(Bound::exclusive(0.0))
            .maximum(Bound::inclusive(4.0))
            .excluded_values(&[0.5])
            .dynamic_constraints();
        let row = generated_veriloga_parameter_definition(&gain, 0, "test");
        assert!(row.description.contains("above 0 to 4 exclude 0.5"));
        for (value, allowed) in [(0.0, false), (0.5, false), (4.0, true), (5.0, false)] {
            assert_eq!(row.validate(&PropertyValue::number(value)).is_ok(), allowed);
        }

        let mode = Param::model("mode", None)
            .intervals("from [0:1] from [3:4]")
            .excluded_values(&[3.5]);
        let row = generated_veriloga_parameter_definition(&mode, 0, "test");
        assert!(
            row.description
                .contains("from [0:1] from [3:4] exclude 3.5")
        );
        assert!(row.validate(&PropertyValue::number(3.5)).is_err());

        let m = Param::instance("M", Some(1.0)).described("", "Model factor");
        let row = generated_veriloga_parameter_definition(&m, 0, "ekv_va");
        assert!(row.description.contains("LEVEL=260"));
        let other = generated_veriloga_parameter_definition(&m, 0, "other");
        assert_eq!(other.description, "Model factor");
    }

    #[test]
    fn selected_bus_and_tap_open_the_generic_transaction() {
        let mut state = DesignTestHost::default();
        let bus = Bus::segment(
            41,
            Point::new(0, 0),
            Point::new(10, 0),
            Some(BusDeclaration::parse("DATA[7:0]").unwrap()),
        )
        .unwrap();
        let tap = BusTap::new(
            42,
            &bus,
            Point::new(5, 0),
            Point::new(5, 5),
            BusSlice::parse("DATA[3]").unwrap(),
            BusTapOrientation::Down,
        )
        .unwrap();
        state
            .model
            .schematic
            .document_mut_for_test()
            .buses
            .push(bus);
        state
            .model
            .schematic
            .document_mut_for_test()
            .bus_taps
            .push(tap);

        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_bus(41);
        assert!(open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));
        assert_eq!(
            state.design.object_properties.source,
            Some(crate::workbench::app::schematic_editor_request_source(
                &state
            ))
        );
        assert!(matches!(
            state.design.object_properties.draft,
            Some(rspice_schematic_editor::object_properties::ObjectPropertiesDraft::Bus(_))
        ));
        state.design.object_properties.close();

        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_bus_tap(42);
        assert!(open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));
        assert_eq!(
            state.design.object_properties.source,
            Some(crate::workbench::app::schematic_editor_request_source(
                &state
            ))
        );
        assert!(matches!(
            state.design.object_properties.draft,
            Some(rspice_schematic_editor::object_properties::ObjectPropertiesDraft::BusTap(_))
        ));
    }

    #[test]
    fn selected_net_label_opens_the_guarded_object_properties_transaction() {
        let mut state = DesignTestHost::default();
        let label = NetLabel::new(43, Point::new(-12, 34), "afe.out");
        state
            .model
            .schematic
            .document_mut_for_test()
            .net_labels
            .push(label.clone());
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_net_label(label.id);

        assert!(open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));
        assert_eq!(
            state.design.object_properties.source,
            Some(crate::workbench::app::schematic_editor_request_source(
                &state
            ))
        );
        assert!(matches!(
            state.design.object_properties.draft,
            Some(rspice_schematic_editor::object_properties::ObjectPropertiesDraft::NetLabel(ref draft))
                if draft.original == label
                    && draft.name == "afe.out"
                    && draft.x == "-12"
                    && draft.y == "34"
        ));
    }

    #[test]
    fn selected_named_wire_opens_net_scoped_properties_and_unnamed_wire_fails_closed() {
        let mut state = DesignTestHost::default();
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(Wire::new(71, vec![Point::new(0, 0), Point::new(40, 0)]));
        state
            .model
            .schematic
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(72, Point::new(20, 0), "sense"));
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_wire(71);

        assert!(selected_object_properties_available_in(
            &state.design.property_registry,
            &state.model
        ));
        assert!(open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));
        assert_eq!(
            state.design.object_properties.source,
            Some(crate::workbench::app::schematic_editor_request_source(
                &state
            ))
        );
        assert!(matches!(
            state.design.object_properties.draft,
            Some(rspice_schematic_editor::object_properties::ObjectPropertiesDraft::NamedNet(ref draft))
                if draft.original.name == "sense"
                    && draft.original.labels.iter().map(|label| label.id).collect::<Vec<_>>() == [72]
                    && draft.name == "sense"
        ));

        state.design.object_properties.close();
        state
            .model
            .schematic
            .document_mut_for_test()
            .net_labels
            .clear();
        assert!(!selected_object_properties_available_in(
            &state.design.property_registry,
            &state.model
        ));
        assert!(!open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));
    }

    #[test]
    fn interface_port_object_properties_preserve_the_full_typed_editor() {
        let mut state = DesignTestHost::default();
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(
                Component::new(73, ComponentType::Port, Point::origin())
                    .with_name_value("P73", "VIN"),
            );
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(73);

        assert!(selected_object_properties_available_in(
            &state.design.property_registry,
            &state.model
        ));
        assert!(open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));
        assert!(state.design.tabbed_property_dialog.open);
        assert!(!state.design.object_properties.open);
        assert_eq!(
            state.design.tabbed_property_dialog.draft.component_type,
            Some(ComponentType::Port)
        );
    }

    #[test]
    fn selected_design_note_opens_the_guarded_object_properties_transaction() {
        let mut state = DesignTestHost::default();
        let note = DesignNote::new(
            44,
            Point::new(-12, 34),
            DesignNoteKind::PlainText,
            "Check bias path",
        )
        .unwrap();
        state
            .model
            .schematic
            .document_mut_for_test()
            .design_notes
            .push(note.clone());
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_design_note(note.id);

        assert!(open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));
        assert_eq!(
            state.design.object_properties.source,
            Some(crate::workbench::app::schematic_editor_request_source(
                &state
            ))
        );
        assert!(matches!(
            state.design.object_properties.draft,
            Some(rspice_schematic_editor::object_properties::ObjectPropertiesDraft::DesignNote(ref draft))
                if draft.original == note
                    && draft.kind == DesignNoteKind::PlainText
                    && draft.text == "Check bias path"
        ));
    }

    #[test]
    fn generic_properties_refuses_read_only_schematics() {
        let mut state = DesignTestHost::default();
        state
            .model
            .schematic
            .document_mut_for_test()
            .buses
            .push(Bus::segment(1, Point::new(0, 0), Point::new(10, 0), None).unwrap());
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_bus(1);
        state.model.schematic.session.read_only = true;

        assert!(!open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));
        assert!(!state.design.object_properties.open);
    }

    #[test]
    fn selected_probe_routes_to_the_inspector_even_in_read_only_mode() {
        let mut state = DesignTestHost::default();
        state.model.schematic.document_mut_for_test().probes.push(
            SchematicProbe::new(74, Point::new(10, 20), "V(out)", Some("V(out)".to_owned()))
                .unwrap(),
        );
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_probe(74);
        state.model.schematic.session.read_only = true;

        assert!(selected_object_properties_available_in(
            &state.design.property_registry,
            &state.model
        ));
        assert!(open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));
        assert!(state.workbench.inspector_visible);
        assert_eq!(
            state.workbench.drawer,
            Some(crate::workbench::state::Drawer::Inspector)
        );
        assert!(!state.design.object_properties.open);
        assert!(!state.design.tabbed_property_dialog.open);
    }

    #[test]
    fn stale_selected_object_ids_fail_closed_without_opening_a_dialog() {
        let mut state = DesignTestHost::default();
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_bus(9001);
        assert!(!open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));
        assert!(!state.design.object_properties.open);

        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_bus_tap(9002);
        assert!(!open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));
        assert!(!state.design.object_properties.open);

        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_net_label(9003);
        assert!(!open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));
        assert!(!state.design.object_properties.open);

        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_design_note(9004);
        assert!(!open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));
        assert!(!state.design.object_properties.open);
    }

    #[test]
    fn a_retained_property_transaction_cannot_be_overwritten_by_another_owner() {
        let mut state = DesignTestHost::default();
        let bus = Bus::segment(
            1,
            Point::new(0, 0),
            Point::new(10, 0),
            Some(BusDeclaration::parse("DATA[7:0]").unwrap()),
        )
        .unwrap();
        state
            .model
            .schematic
            .document_mut_for_test()
            .buses
            .push(bus);
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_bus(1);
        assert!(open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));

        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_bus(999);
        assert!(!open_selected_object_properties_in(
            &mut state.design.property_form_parts(),
            &mut state.model,
            &mut state.workbench,
        ));
        assert!(matches!(
            state.design.object_properties.draft,
            Some(rspice_schematic_editor::object_properties::ObjectPropertiesDraft::Bus(ref draft)) if draft.original.id == 1
        ));
    }
}
