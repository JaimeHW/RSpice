//! A compiled Verilog-A module's parameters as an instance's typed properties.
//!
//! A clean compile states its module's parameters as the view's
//! `veriloga.parameter_contract`. This turns that contract into the property
//! sheet the instance editor and the inspector's rows share, and names the
//! values an instance still carries for parameters its module no longer
//! declares, which the netlister refuses rather than emits.
//!
//! Every module parameter is an instance property, whatever scope the module
//! gives it: an instance of a module takes all of them on its own line. A
//! bound that names another parameter is stated in the description and left
//! to the compiled module, which checks it once a run binds the values.

use rspice_design::library::metadata::{
    CellParameter, ParameterDeclaration, ParameterRange, ParameterScope, ParameterValueType,
    RangeBound, RangeValue, cell_parameter_contract, declares_parameter_contract,
};

use super::Model;
use crate::state::{
    Cell, Component, ComponentType, InstanceMultiplicity, MODEL_BOUND_SYMBOL_METADATA_KEY,
    PropertyDefinition, PropertySheet, PropertyType, PropertyValue, View,
};

/// What an empty field of a parameter whose module derives its default from
/// other parameters stands for.
const COMPUTED_DEFAULT: &str = "computed";

/// Whether `view` of `cell` is a Verilog-A view whose own compile states the
/// parameters an instance takes. A cell that publishes a model-bound symbol
/// presents that symbol's form instead.
pub fn states_compiled_parameters(cell: &Cell, view: &View) -> bool {
    view.view_type.is_hdl_source()
        && !cell.metadata.contains_key(MODEL_BOUND_SYMBOL_METADATA_KEY)
        && declares_parameter_contract(cell, Some(view))
}

impl Model {
    /// The library view `component` is an instance of, when it is a project
    /// cell.
    fn bound_view(&self, component: &Component) -> Option<(&Cell, &View)> {
        if component.kind != ComponentType::CellInstance {
            return None;
        }
        let binding = component
            .library_cell
            .as_ref()
            .filter(|binding| !binding.is_executable_builtin())?;
        let cell = self
            .library_manager
            .get_library(&binding.library)?
            .get_cell(&binding.cell)?;
        Some((cell, cell.get_view(&binding.view)?))
    }

    /// Whether `component` is an instance of a Verilog-A view, compiled or not.
    ///
    /// Such an instance has no SPICE instance temperature: `temp` reaches it only
    /// as a parameter its module declares, which its own row then offers.
    pub fn instantiates_veriloga_view(&self, component: &Component) -> bool {
        self.bound_view(component)
            .is_some_and(|(_, view)| view.view_type.is_hdl_source())
    }

    /// Each instance the design binds a cell at, by its path as a run names
    /// it, its segments joined by `.` and folded to lower case (`x1`,
    /// `x1.x2`): the cell, and whether the view it binds there is a
    /// Verilog-family source, a module's instance. With the digest of the
    /// design read, which says when it must be read again; `None` with
    /// nothing when the design does not project.
    pub fn occurrence_cells(
        &self,
    ) -> (
        Option<crate::product::ContentDigest>,
        std::collections::HashMap<String, (String, bool)>,
    ) {
        let Ok(projection) = self.plan_inspect_design_projection() else {
            return (None, std::collections::HashMap::new());
        };
        let cells = projection
            .plan()
            .bindings()
            .map(|binding| {
                let reference = binding.resolved_reference();
                let module = self
                    .library_manager
                    .get_library(&reference.library)
                    .and_then(|library| library.get_cell(&reference.cell))
                    .and_then(|cell| cell.get_view(&reference.view))
                    .is_some_and(|view| view.view_type.is_hdl_source());
                (
                    binding
                        .instance_path()
                        .segments()
                        .join(".")
                        .to_ascii_lowercase(),
                    (reference.cell.clone(), module),
                )
            })
            .collect();
        (projection.design_digest(), cells)
    }

    /// Whether the design the open test runs places an instance of a Verilog
    /// or Verilog-AMS view on the open drawing or at any level below the
    /// design's top: a design whose signals a run may record inside it.
    pub fn design_holds_hdl(&self) -> bool {
        let hdl = |component: &Component| {
            self.bound_view(component).is_some_and(|(_, view)| {
                matches!(
                    view.view_type,
                    crate::state::ViewType::Verilog | crate::state::ViewType::VerilogAms
                )
            })
        };
        self.schematic.document().components.iter().any(hdl)
            || self
                .plan_inspect_design_projection()
                .is_ok_and(|projection| {
                    projection
                        .schematic_buffers()
                        .values()
                        .any(|schematic| schematic.document().components.iter().any(hdl))
                })
    }

    /// Whether `component` is an instance of a schematic view: a block whose
    /// netlist is its own drawing, with no model or value of its own.
    pub fn instantiates_schematic_view(&self, component: &Component) -> bool {
        self.bound_view(component)
            .is_some_and(|(_, view)| view.view_type == crate::state::ViewType::Schematic)
    }

    /// Whether `component`'s property sheet is its module's compiled contract.
    pub fn has_compiled_parameter_sheet(&self, component: &Component) -> bool {
        self.bound_view(component)
            .is_some_and(|(cell, view)| states_compiled_parameters(cell, view))
    }

    /// Values `component` sets for parameters its compiled module does not
    /// declare, as `(key, value)` in key order.
    ///
    /// The netlister refuses each one, so none is ever emitted; the design check
    /// reports them and the inspector offers to remove them, so none is ever
    /// dropped without the reader seeing it either.
    pub fn undeclared_instance_parameters(&self, component: &Component) -> Vec<(String, String)> {
        let Some((cell, view)) = self
            .bound_view(component)
            .filter(|(cell, view)| states_compiled_parameters(cell, view))
        else {
            return Vec::new();
        };
        let Ok(contract) = cell_parameter_contract(cell, Some(view)) else {
            return Vec::new();
        };
        // `m` written as text is refused by name as the instance's multiplicity,
        // which is a different repair from this one.
        let on_a_card = binds_model_card(component);
        let mut undeclared = crate::state::parse_params_string(&component.params)
            .into_iter()
            .filter(|(key, _)| {
                !is_instance_multiplicity(component, key)
                    && !contract.iter().any(|parameter| {
                        parameter.name.eq_ignore_ascii_case(key)
                            && (!on_a_card || is_instance_parameter(parameter))
                    })
            })
            .collect::<Vec<_>>();
        undeclared.sort();
        undeclared
    }

    /// The cell `component` is an instance of, the library holding it, and
    /// its view as the reader names it (`Verilog-A`), when the view is a
    /// Verilog-family source.
    pub fn module_instance_cell<'a>(
        &'a self,
        component: &'a Component,
    ) -> Option<(&'a str, &'a str, &'a str)> {
        let binding = component.library_cell.as_ref()?;
        let (cell, view) = self
            .bound_view(component)
            .filter(|(_, view)| view.view_type.is_hdl_source())?;
        Some((
            cell.name.as_str(),
            binding.library.as_str(),
            view.view_type.caption_for(&view.name),
        ))
    }

    /// Each parameter of `component`'s compiled module the instance may set
    /// on its own line, as its row in the inspector presents it, in the
    /// module's order. Empty for any other part.
    pub fn module_parameter_facts(&self, component: &Component) -> Vec<ModuleParameterFacts> {
        let Some((cell, view)) = self
            .bound_view(component)
            .filter(|(cell, view)| states_compiled_parameters(cell, view))
        else {
            return Vec::new();
        };
        let on_a_card = binds_model_card(component);
        cell_parameter_contract(cell, Some(view))
            .unwrap_or_default()
            .iter()
            .filter(|parameter| !on_a_card || is_instance_parameter(parameter))
            .map(ModuleParameterFacts::of)
            .collect()
    }

    /// Set `key` of instance `component_id` back to its module's default, as
    /// one step of Undo: the instance stops writing it. Returns whether the
    /// design changed.
    pub fn reset_module_parameter(&mut self, component_id: u64, key: &str) -> Result<bool, String> {
        let component = self
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == component_id)
            .cloned()
            .ok_or_else(|| "The selected instance no longer exists.".to_owned())?;
        let mut candidate = component.clone();
        candidate.params =
            crate::state::params_string::set_parameter_value(&component.params, key, "")?;
        if candidate.params == component.params {
            return Ok(false);
        }
        self.edit_component_transaction(&component, candidate, &format!("reset {key}"))
    }

    /// Each parameter of `component`'s compiled module that the instance may
    /// set on its own line and whose module gives it a number for a default,
    /// with that default as the module states it: where a sweep of a
    /// parameter the instance leaves at its default starts.
    pub fn module_parameter_defaults(&self, component: &Component) -> Vec<(String, String)> {
        let Some((cell, view)) = self
            .bound_view(component)
            .filter(|(cell, view)| states_compiled_parameters(cell, view))
        else {
            return Vec::new();
        };
        let Ok(contract) = cell_parameter_contract(cell, Some(view)) else {
            return Vec::new();
        };
        let on_a_card = binds_model_card(component);
        contract
            .into_iter()
            .filter(|parameter| !on_a_card || is_instance_parameter(parameter))
            .filter_map(|parameter| {
                let default = parameter.default_value?;
                rspice_vocabulary::quantity::engineering::parse_engineering_value(&default)
                    .is_ok_and(f64::is_finite)
                    .then_some((parameter.name.to_ascii_lowercase(), default))
            })
            .collect()
    }

    /// Whether `key` is a model parameter the instance's model card owns, so
    /// the instance may not set it.
    pub fn model_card_owns_parameter(&self, component: &Component, key: &str) -> bool {
        binds_model_card(component)
            && self
                .bound_view(component)
                .and_then(|(cell, view)| cell_parameter_contract(cell, Some(view)).ok())
                .is_some_and(|contract| {
                    contract.iter().any(|parameter| {
                        parameter.name.eq_ignore_ascii_case(key)
                            && !is_instance_parameter(parameter)
                    })
                })
    }

    /// Take the value instance `component_id` sets for `key`, a parameter its
    /// module no longer declares, off the instance as one undoable edit. A key
    /// the module still declares is refused here: that one is edited, not
    /// removed. Returns whether the design changed.
    pub fn remove_undeclared_instance_parameter(
        &mut self,
        component_id: u64,
        key: &str,
    ) -> Result<bool, String> {
        let component = self
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == component_id)
            .cloned()
            .ok_or_else(|| "The selected instance no longer exists.".to_owned())?;
        if !self
            .undeclared_instance_parameters(&component)
            .iter()
            .any(|(undeclared, _)| undeclared.eq_ignore_ascii_case(key))
        {
            return Err(format!("{key} is a parameter its module declares"));
        }
        let mut candidate = component.clone();
        candidate.params =
            crate::state::params_string::set_parameter_value(&component.params, key, "")?;
        self.edit_component_transaction(&component, candidate, &format!("remove {key}"))
    }
}

/// One parameter of a compiled module as its instance's row presents it.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleParameterFacts {
    /// The parameter's name as the module spells it.
    pub name: String,
    /// The lower-case key an instance's parameter text stores it under.
    pub key: String,
    /// The default as the module states it; `None` when the module computes
    /// it from other parameters.
    pub default: Option<String>,
    /// The default's number, which a value equal to it is no change from.
    pub default_number: Option<f64>,
    /// The units the module states, if any.
    pub units: Option<String>,
    /// Its type, whether a model card or the instance holds it, and its
    /// declared range: `real model parameter, (0:inf)`.
    pub kind: String,
    /// What else a reader must know to set it, a sentence each: a range that
    /// depends on other parameters, and the other names it answers to.
    pub notes: Vec<String>,
    /// What the module says the parameter is.
    pub description: Option<String>,
    /// It takes one number, a real or an integer, not a string or a list.
    pub numeric: bool,
}

impl ModuleParameterFacts {
    fn of(parameter: &CellParameter) -> Self {
        let declaration = parameter.declaration.as_ref();
        let kind = declaration.map_or_else(String::new, |declaration| {
            let value_type = match declaration.value_type {
                ParameterValueType::Real => "real",
                ParameterValueType::Integer => "integer",
                ParameterValueType::String => "string",
            };
            let scope = match declaration.scope {
                ParameterScope::Instance => "instance",
                ParameterScope::Model => "model",
            };
            let value_type = format!("{value_type} {scope} parameter");
            match declaration.range.as_ref() {
                Some(range) if !range.intervals.is_empty() => {
                    format!("{value_type}, {}", range.summary())
                }
                Some(range) => {
                    let range = range.source_text();
                    let range = range.strip_prefix("from ").unwrap_or(&range);
                    format!("{value_type}, {range}")
                }
                None => value_type,
            }
        });
        let depends = declaration
            .and_then(|declaration| declaration.range.as_ref())
            .is_some_and(ParameterRange::has_dependent_terms);
        let mut notes = Vec::new();
        if depends {
            notes.push(DEPENDENT_RANGE.to_owned());
        }
        if !parameter.aliases.is_empty() {
            notes.push(format!("Aliases: {}.", parameter.aliases.join(", ")));
        }
        let text = |value: Option<&String>| {
            value
                .map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty())
        };
        Self {
            name: parameter.name.clone(),
            key: parameter.name.to_ascii_lowercase(),
            default: parameter.default_display(),
            default_number: parameter
                .default_value
                .as_deref()
                .and_then(|text| text.parse::<f64>().ok())
                .filter(|value| value.is_finite()),
            units: text(parameter.units.as_ref()),
            kind,
            notes,
            description: text(parameter.description.as_ref()),
            numeric: declaration.is_none_or(|declaration| {
                declaration.value_type != ParameterValueType::String && !declaration.is_array
            }),
        }
    }
}

/// The property sheet of an instance of a compiled Verilog-A view: its
/// identity, its multiplicity, which a module reads as `$mfactor`, and one
/// typed field per module parameter. An instance bound to a model card takes
/// its model parameters from the card, so `on_a_card` leaves their fields out.
pub fn compiled_parameter_sheet(
    cell: &Cell,
    view: &View,
    on_a_card: bool,
) -> Result<PropertySheet, String> {
    let mut sheet = cell_instance_identity_sheet();
    sheet.add(instance_multiplicity_definition());
    for (index, parameter) in cell_parameter_contract(cell, Some(view))?
        .iter()
        .filter(|parameter| !on_a_card || is_instance_parameter(parameter))
        .enumerate()
    {
        sheet.add(parameter_property(
            parameter,
            i32::try_from(index).unwrap_or(i32::MAX),
        ));
    }
    Ok(sheet)
}

/// Whether the instance names a model card rather than its module.
pub fn binds_model_card(component: &Component) -> bool {
    component
        .library_cell
        .as_ref()
        .is_some_and(|binding| binding.model_card.is_some())
}

/// Whether an instance line may set `parameter` when a model card sets the
/// module's model parameters.
fn is_instance_parameter(parameter: &CellParameter) -> bool {
    parameter
        .declaration
        .as_ref()
        .is_none_or(|declaration| declaration.scope == ParameterScope::Instance)
}

/// Identity-only contract for legacy and hierarchical cell instances whose
/// master does not publish an executable typed parameter form. The editor
/// remains fully functional for the one property the instance itself owns
/// and preserves every opaque master parameter without presenting guessed
/// controls.
pub fn cell_instance_identity_sheet() -> PropertySheet {
    let mut sheet = PropertySheet::new();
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
    sheet
}

/// The one editable control for `m`, typed so the engine's rule — finite and
/// strictly positive — is enforced before the value can reach a deck.
pub fn instance_multiplicity_definition() -> PropertyDefinition {
    let mut definition = PropertyDefinition::new(InstanceMultiplicity::PARAMETER_NAME)
        .with_display_name("Multiplicity (m)")
        .with_description(
            "m= sets the number of identical copies in parallel. Verilog-A reads this value through $mfactor. Rename any source parameter called M before placing the model on a schematic.",
        )
        .with_type(PropertyType::Number)
        .with_default(PropertyValue::number(1.0))
        .with_order(-9_000)
        .with_category("Identity");
    definition.min_value = Some(f64::MIN_POSITIVE);
    definition
}

/// One module parameter as a typed property. The key is the parameter's
/// lower-case spelling, which is how an instance's parameter text stores it,
/// and the label is the module's own spelling.
fn parameter_property(parameter: &CellParameter, order: i32) -> PropertyDefinition {
    let definition =
        PropertyDefinition::new(rspice_design::properties::component::parameter_field(
            ComponentType::CellInstance,
            &parameter.name.to_ascii_lowercase(),
        ))
        .with_display_name(&parameter.name)
        .with_max_length(512)
        .with_order(order);
    let Some(declaration) = parameter.declaration.as_ref() else {
        // An authored entry beside the compiled ones states a name and a
        // default, and nothing a typed field could enforce.
        let mut definition = definition
            .with_type(PropertyType::Expression)
            .with_default(PropertyValue::expression(
                parameter.default_value.clone().unwrap_or_default(),
            ))
            .with_description(format!(
                "Instance override for the {} parameter.",
                parameter.name
            ))
            .with_category("Cell parameters");
        if let Some(units) = stated(&parameter.units) {
            definition = definition.with_unit(units);
        }
        if let Some(description) = stated(&parameter.description) {
            definition = definition.with_description(description);
        }
        if parameter.required {
            definition = definition.required();
        }
        return definition;
    };
    let mut definition = definition
        .with_category(match declaration.scope {
            ParameterScope::Instance => "Instance parameters",
            ParameterScope::Model => "Model parameters",
        })
        .with_description(parameter_description(parameter, declaration));
    if let Some(units) = stated(&parameter.units) {
        definition = definition.with_unit(units);
    }
    let default = parameter.default_value.as_deref();
    let shown_default = parameter.default_display();
    if declaration.is_array {
        return definition
            .with_type(PropertyType::String)
            .with_default(PropertyValue::string(""))
            .with_default_hint(shown_default.unwrap_or_else(|| COMPUTED_DEFAULT.to_owned()))
            .with_value_list(declaration.array_length);
    }
    definition = match declaration.value_type {
        ParameterValueType::String => definition
            .with_type(PropertyType::String)
            .with_default(PropertyValue::string(default.unwrap_or_default())),
        ParameterValueType::Real | ParameterValueType::Integer => {
            match default.and_then(|text| text.parse::<f64>().ok()) {
                Some(value) => definition
                    .with_type(PropertyType::Number)
                    .with_default(PropertyValue::number(value))
                    .with_verilog_numbers()
                    .with_default_hint(shown_default.unwrap_or_default()),
                // No number a field could hold stands for a computed default,
                // so the field is an optional expression and its empty state
                // says what it means.
                None => definition
                    .with_type(PropertyType::Expression)
                    .with_default(PropertyValue::expression(""))
                    .with_verilog_numbers()
                    .with_default_hint(COMPUTED_DEFAULT),
            }
        }
    };
    if declaration.value_type == ParameterValueType::Integer {
        definition = definition.integer();
    }
    let Some(range) = declaration.range.as_ref() else {
        return definition;
    };
    if !range.intervals.is_empty() {
        definition.parameter_intervals =
            Some(Box::new(rspice_vocabulary::property::ParameterIntervals {
                intervals: range.intervals.clone(),
                summary: range.summary(),
            }));
    }
    let constant = |bound: &RangeBound| match bound {
        RangeBound::Inclusive(RangeValue::Constant(value)) => Some((*value, false)),
        RangeBound::Exclusive(RangeValue::Constant(value)) => Some((*value, true)),
        _ => None,
    };
    if let Some((min, exclusive)) = constant(&range.lower) {
        definition = definition.with_min(min, exclusive);
    }
    if let Some((max, exclusive)) = constant(&range.upper) {
        definition = definition.with_max(max, exclusive);
    }
    for excluded in &range.exclude {
        if let RangeValue::Constant(value) = excluded {
            definition = definition.excluding(*value);
        }
    }
    definition
}

/// What a parameter whose range names other parameters says of it.
const DEPENDENT_RANGE: &str = "Terms that name other parameters are checked by the compiled module when a run binds their values.";

fn stated(text: &Option<String>) -> Option<&str> {
    text.as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// The module's own description, then what the field cannot show: the
/// parameter's type and scope, its default, and its declared range, with the
/// terms only the compiled module can check called out as such.
fn parameter_description(parameter: &CellParameter, declaration: &ParameterDeclaration) -> String {
    let mut text = String::new();
    if let Some(described) = stated(&parameter.description) {
        text.push_str(described);
        if !described.ends_with('.') {
            text.push('.');
        }
        text.push(' ');
    }
    let kind = match declaration.value_type {
        ParameterValueType::Real => "Real",
        ParameterValueType::Integer => "Integer",
        ParameterValueType::String => "String",
    };
    let scope = match declaration.scope {
        ParameterScope::Instance => "instance",
        ParameterScope::Model => "model",
    };
    match parameter.default_display() {
        Some(default) => text.push_str(&format!("{kind} {scope} parameter, default {default}.")),
        None => text.push_str(&format!(
            "{kind} {scope} parameter; its module computes the default from other parameters."
        )),
    }
    if let Some(range) = declaration.range.as_ref() {
        if range.intervals.is_empty() {
            text.push_str(&format!(" Declared {}.", range.source_text()));
        } else {
            text.push_str(&format!(" Choose a value in {}.", range.summary()));
        }
        if range.has_dependent_terms() {
            text.push(' ');
            text.push_str(DEPENDENT_RANGE);
        }
    }
    if !parameter.aliases.is_empty() {
        text.push_str(&format!(" Aliases: {}.", parameter.aliases.join(", ")));
    }
    text
}

/// Whether `key` is the multiplicity a cell instance carries as a typed
/// field rather than as parameter text.
pub fn is_instance_multiplicity(component: &Component, key: &str) -> bool {
    component.kind == ComponentType::CellInstance
        && key.eq_ignore_ascii_case(InstanceMultiplicity::PARAMETER_NAME)
}
