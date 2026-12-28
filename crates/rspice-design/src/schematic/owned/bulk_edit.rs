//! Typed bulk component edits, validation and document-local commit.

use super::super::tolerance::{
    DISTRIBUTION_KEY, TOLERANCE_KEY, ToleranceDistribution, supports_tolerance,
};
use super::super::{
    component::{Component, ComponentDisplayMode},
    replacement::{parse_replacement_parameters_strict, valid_replacement_parameter_name},
};
use super::{DocumentEdit, Schematic};
use crate::properties::PropertyCatalog;
use crate::properties::component::{get_primary_property_name, parameter_field};
use crate::properties::field_edit::{FieldEdit, PartEditor};
use crate::schematic::component_type::ComponentType;
use std::sync::LazyLock;

/// Replace each expected instance by its candidate, as one undo step, after
/// proving every expected instance unchanged and every candidate the same
/// instance under the same name. Returns how many instances changed.
pub fn replace_components(
    schematic: &mut Schematic,
    edits: Vec<(Component, Component)>,
    description: &str,
) -> Result<DocumentEdit<usize>, String> {
    let replacements = planned_replacements(schematic, edits)?;
    if replacements.is_empty() {
        return Ok(DocumentEdit {
            value: 0,
            committed: false,
        });
    }
    schematic.begin_operation(description);
    let changed = replacements.len();
    for (index, component) in replacements {
        schematic.document.components[index] = component;
    }
    let committed = schematic.end_operation();
    Ok(DocumentEdit {
        value: changed,
        committed,
    })
}

impl Schematic {
    /// The document `edits` leave, as the candidate of a step that spans
    /// several cell views: each expected instance replaced by its
    /// candidate, checked as [`replace_components`] checks them. Returns the
    /// candidate and how many instances changed.
    pub fn replaced_components_candidate(
        &self,
        edits: Vec<(Component, Component)>,
    ) -> Result<(Self, usize), String> {
        let replacements = planned_replacements(self, edits)?;
        let changed = replacements.len();
        let mut candidate = self.clone();
        for (index, component) in replacements {
            candidate.document.components[index] = component;
        }
        candidate.invalidate_topology();
        Ok((candidate, changed))
    }
}

/// Where each candidate of `edits` goes in `schematic`, once every expected
/// instance is proved unchanged and every candidate the same instance under
/// the same name. A candidate equal to its instance is left out.
fn planned_replacements(
    schematic: &Schematic,
    edits: Vec<(Component, Component)>,
) -> Result<Vec<(usize, Component)>, String> {
    let mut replacements = Vec::new();
    for (expected, candidate) in edits {
        let index = schematic
            .document
            .components
            .iter()
            .position(|component| component.id == expected.id)
            .ok_or("A selected instance no longer exists.")?;
        if schematic.document.components[index] != expected {
            return Err(format!(
                "{} changed before the edit applied.",
                expected.name
            ));
        }
        if candidate.id != expected.id
            || candidate.kind != expected.kind
            || candidate.name != expected.name
        {
            return Err(format!(
                "An edit of {} cannot change its identity, type or name.",
                expected.name
            ));
        }
        if candidate != expected {
            replacements.push((index, candidate));
        }
    }
    Ok(replacements)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SelectionBulkProperty {
    /// The part's value text: `10k`, `1N4148`, `{R*2}`.
    #[default]
    Value,
    Temperature,
    Tolerance,
    ToleranceDistribution,
    Display,
    ParameterOverride,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SelectionBulkUnsetBehavior {
    #[default]
    SetExplicitValue,
    RestoreInheritedValue,
}

/// Whether an instance of `kind` may take a `temp` instance parameter: its
/// property sheet declares one. The passives and the semiconductor devices
/// do; sources, switches, controlled sources and ground do not, and the
/// netlist refuses `temp=` on a source. A library cell has no built-in
/// sheet; what its own card takes is left to it.
pub fn takes_instance_temperature(kind: ComponentType) -> bool {
    static CATALOG: LazyLock<PropertyCatalog> = LazyLock::new(PropertyCatalog::new);
    CATALOG
        .get(kind)
        .is_none_or(|sheet| sheet.get("temp").is_some())
}

/// Why clearing to the inherited default cannot apply to a part's value.
const VALUE_HAS_NO_INHERITANCE: &str = "A part's value has nothing to inherit; type the new value.";

/// Make a bulk edit's change to one part: `normalized` as
/// [`validate_bulk_value`] returned it, typed into the part's field by `edit`.
/// Returns whether the part changed.
pub fn mutate_component(
    component: &mut Component,
    property: SelectionBulkProperty,
    normalized: &str,
    unset: SelectionBulkUnsetBehavior,
    parameter_key_override: Option<&str>,
    edit: &PartEditor<'_>,
) -> Result<bool, String> {
    let restore = unset == SelectionBulkUnsetBehavior::RestoreInheritedValue
        || normalized.eq_ignore_ascii_case("inherit");
    match property {
        SelectionBulkProperty::Value => {
            if restore {
                return Err(VALUE_HAS_NO_INHERITANCE.to_owned());
            }
            let field = get_primary_property_name(component.kind);
            type_into(component, field, normalized, edit)
        }
        SelectionBulkProperty::Temperature => {
            if !takes_instance_temperature(component.kind) {
                return Err(format!("{} takes no temperature.", component.name));
            }
            mutate_parameter(component, "temp", normalized, restore, edit)
        }
        SelectionBulkProperty::Tolerance | SelectionBulkProperty::ToleranceDistribution => {
            if !supports_tolerance(component.kind) {
                return Err(format!(
                    "{} has no value a tolerance applies to.",
                    component.name
                ));
            }
            let key = if property == SelectionBulkProperty::Tolerance {
                TOLERANCE_KEY
            } else {
                DISTRIBUTION_KEY
            };
            mutate_parameter(component, key, normalized, restore, edit)
        }
        SelectionBulkProperty::Display => {
            let next = if restore {
                ComponentDisplayMode::Inherit
            } else {
                ComponentDisplayMode::parse(normalized).ok_or_else(|| {
                    "Display must be name and value, name only, value only, hidden, or inherit."
                        .to_owned()
                })?
            };
            if component.display_mode == next {
                return Ok(false);
            }
            component.display_mode = next;
            Ok(true)
        }
        SelectionBulkProperty::ParameterOverride => {
            let (key, explicit_value) = normalized
                .split_once('=')
                .ok_or_else(|| "Parameter override must use name=value syntax.".to_owned())?;
            let key = parameter_key_override
                .unwrap_or(key)
                .trim()
                .to_ascii_lowercase();
            mutate_parameter(component, &key, explicit_value.trim(), restore, edit)
        }
    }
}

fn mutate_parameter(
    component: &mut Component,
    key: &str,
    value: &str,
    restore: bool,
    edit: &PartEditor<'_>,
) -> Result<bool, String> {
    parse_replacement_parameters_strict(&component.params)
        .map_err(|error| format!("{} has invalid parameters: {error}", component.name))?;
    let field = parameter_field(component.kind, key).to_owned();
    type_into(component, &field, if restore { "" } else { value }, edit)
}

/// Type `text` into `field` of `component`. Returns whether that changed it.
fn type_into(
    component: &mut Component,
    field: &str,
    text: &str,
    edit: &PartEditor<'_>,
) -> Result<bool, String> {
    let edited = edit(component, &[FieldEdit::new(field, text)])?;
    let changed = edited != *component;
    *component = edited;
    Ok(changed)
}

pub fn validate_bulk_value(
    property: SelectionBulkProperty,
    value: &str,
    unset: SelectionBulkUnsetBehavior,
    current_property: Option<&str>,
) -> Result<String, String> {
    let value = value.trim();
    if unset == SelectionBulkUnsetBehavior::RestoreInheritedValue
        && property == SelectionBulkProperty::Value
    {
        return Err(VALUE_HAS_NO_INHERITANCE.to_owned());
    }
    if unset == SelectionBulkUnsetBehavior::RestoreInheritedValue {
        return if property == SelectionBulkProperty::ParameterOverride {
            parameter_key_from_filter(value, current_property).map(|key| format!("{key}=inherit"))
        } else {
            Ok("inherit".to_owned())
        };
    }
    if value.is_empty() {
        return Err("A new value is required.".to_owned());
    }
    match property {
        // What the value may be depends on the part it goes to.
        SelectionBulkProperty::Value => Ok(value.to_owned()),
        SelectionBulkProperty::Temperature => {
            let parsed = value
                .parse::<f64>()
                .map_err(|_| "Temperature must be a finite Celsius value.".to_owned())?;
            if !parsed.is_finite() || parsed < -273.15 {
                return Err("Temperature must be finite and no lower than -273.15 °C.".to_owned());
            }
            Ok(value.to_owned())
        }
        SelectionBulkProperty::Tolerance => {
            crate::schematic::tolerance::parse_tolerance_percent(value)?;
            Ok(value.to_owned())
        }
        SelectionBulkProperty::ToleranceDistribution => ToleranceDistribution::parse(value)
            .map(|distribution| distribution.keyword().to_owned())
            .ok_or_else(|| "Distribution must be gauss or uniform.".to_owned()),
        SelectionBulkProperty::Display => ComponentDisplayMode::parse(value)
            .map(|mode| mode.label().to_owned())
            .ok_or_else(|| {
                "Display must be name and value, name only, value only, hidden, or inherit."
                    .to_owned()
            }),
        SelectionBulkProperty::ParameterOverride => {
            let key = parameter_key_from_filter(value, current_property)?;
            let explicit_value = value
                .split_once('=')
                .map(|(_, value)| value)
                .unwrap_or(value)
                .trim();
            if !valid_replacement_parameter_name(&key) {
                return Err("Parameter override has an invalid parameter name.".to_owned());
            }
            // `value=12k` would add a parameter named value to the card and
            // leave the part's value as it was.
            if key == "value" {
                return Err("A part's value is set with the Value property.".to_owned());
            }
            if explicit_value.is_empty() {
                return Err("Parameter override requires a value after '='.".to_owned());
            }
            Ok(format!("{key}={explicit_value}"))
        }
    }
}

pub fn parameter_key_from_filter(
    new_value: &str,
    current_property: Option<&str>,
) -> Result<String, String> {
    let key = new_value
        .split_once('=')
        .map(|(key, _)| key)
        .or_else(|| {
            current_property.and_then(|expression| {
                expression
                    .split_once('=')
                    .map(|(key, _)| key)
                    .or(Some(expression))
            })
        })
        .unwrap_or_default()
        .trim();
    if !valid_replacement_parameter_name(key) {
        return Err("Parameter override requires a valid name=value property.".to_owned());
    }
    Ok(key.to_ascii_lowercase())
}
