//! Component field mapping and what the fields of a part refuse.

use std::collections::HashMap;

use super::{PropertyCatalog, PropertyDefinition, PropertySheet, PropertyValue};
use crate::parameters::{parse_params_string, set_parameter_value};
use crate::schematic::component::{Component, InstanceMultiplicity, explicit_component_model};
use crate::schematic::component_type::ComponentType;
use crate::schematic::tolerance::TOLERANCE_KEY;
use crate::schematic::transfer;

/// Returns the primary property name for a given component type.
///
/// In SPICE, each component type has a primary parameter:
/// - Resistor: "r" (resistance in Ohms)
/// - Capacitor: "c" (capacitance in Farads)
/// - Inductor: "l" (inductance in Henries)
/// - VoltageSource: "dc" (DC voltage)
/// - CurrentSource: "dc" (DC current)
/// - Diode: "is" (saturation current, but typically just uses model)
/// - MOSFET: "w" (width) or model-dependent
/// - BJT: model-dependent
///
/// This matches Cadence Spectre's component definition format.
pub fn get_primary_property_name(kind: ComponentType) -> &'static str {
    match kind {
        ComponentType::Resistor => "r",
        ComponentType::Capacitor => "c",
        ComponentType::Inductor => "l",
        ComponentType::Transformer => "lp",
        ComponentType::CoupledInductor => "k",
        ComponentType::VoltageSource => "dc",
        ComponentType::VoltageSourceAc => "ac",
        ComponentType::VoltageSourcePulse => "v1",
        ComponentType::VoltageSourceSin => "vo",
        ComponentType::VoltageSourceExp => "v1",
        ComponentType::VoltageSourceSffm => "vo",
        ComponentType::VoltageSourceAm => "vo",
        ComponentType::VoltageSourcePat => "vhi",
        ComponentType::VoltageSourceNoise => "na",
        ComponentType::CurrentSource => "dc",
        ComponentType::CurrentSourceAc => "ac",
        ComponentType::CurrentSourcePulse => "i1",
        ComponentType::CurrentSourceSin => "io",
        ComponentType::CurrentSourceExp => "i1",
        ComponentType::CurrentSourceSffm => "vo",
        ComponentType::CurrentSourceAm => "vo",
        ComponentType::CurrentSourcePat => "vhi",
        ComponentType::VoltageSourcePwl | ComponentType::CurrentSourcePwl => "pwl_data",
        ComponentType::VoltageSourcePwlFile | ComponentType::CurrentSourcePwlFile => "file",
        // TRRANDOM leads its card with TYPE, which is a distribution name
        // rather than a quantity; the sample interval is the number that tells
        // two draws of the same distribution apart, so that is the field the
        // canvas value carries. See `independent_source_parameter_names`, where
        // `ts` is likewise the one field the primary value falls back to.
        ComponentType::VoltageSourceRandom | ComponentType::CurrentSourceRandom => "ts",
        ComponentType::VoltageSourcePrbs | ComponentType::CurrentSourcePrbs => "vlow",
        ComponentType::VoltageSourceMultiTone => "vo",
        ComponentType::CurrentSourceMultiTone => "io",
        ComponentType::Diode
        | ComponentType::Nmos
        | ComponentType::Pmos
        | ComponentType::NVdmos
        | ComponentType::PVdmos
        | ComponentType::NmosSoi
        | ComponentType::PmosSoi
        | ComponentType::NpnBjt
        | ComponentType::PnpBjt
        | ComponentType::NpnBjt4
        | ComponentType::PnpBjt4
        | ComponentType::NpnBjt5
        | ComponentType::PnpBjt5
        | ComponentType::Njfet
        | ComponentType::Pjfet
        | ComponentType::Nmesfet
        | ComponentType::Pmesfet => "model",
        ComponentType::Vcvs => "gain",
        ComponentType::Vccs => "gm",
        ComponentType::Ccvs => "rm",
        ComponentType::Cccs => "gain",
        ComponentType::OpAmp => "gain",
        ComponentType::GenericSwitch => "control",
        ComponentType::CurrentSourceNoise => "na",
        ComponentType::Ground => "name",
        // A cell's caption is not a module argument. Neither this key nor
        // the escaped argument below can be a legal HDL parameter name.
        ComponentType::CellInstance => "$label",
        // Catch-all for any other component types
        _ => "value",
    }
}

/// The field of a part that names its model beside its value.
const MODEL: &str = "model";

/// Give the new `part` the model `name`. A part whose value is its model's
/// name holds it there. Any other holds it in its Model field, and the model
/// then gives a resistor, a capacitor or an inductor its value.
pub fn place_model(part: &mut Component, name: &str) {
    if has_a_model_field(part.kind)
        && let Ok(params) = crate::parameters::set_parameter_value(&part.params, MODEL, name)
    {
        part.params = params;
        if matches!(
            part.kind,
            ComponentType::Resistor | ComponentType::Capacitor | ComponentType::Inductor
        ) {
            part.value.clear();
        }
    } else {
        name.clone_into(&mut part.value);
    }
}

/// Whether a part of `kind` names its model in a field beside its value.
fn has_a_model_field(kind: ComponentType) -> bool {
    get_primary_property_name(kind) != MODEL
        && PropertyCatalog::shared()
            .get(kind)
            .is_some_and(|sheet| sheet.get(MODEL).is_some())
}

/// Move the name of its model out of the value of `part` into its Model
/// field, in a part that has one: another tool's drawing gives a switch its
/// model as its value. Settings written in the name's place stay.
pub fn settle_model_name(part: &mut Component) {
    let name = part.value.trim();
    let is_a_name = !name.is_empty() && !name.contains(|c: char| c.is_whitespace() || c == '=');
    if is_a_name
        && has_a_model_field(part.kind)
        && !parse_params_string(&part.params).contains_key(MODEL)
        && explicit_component_model(part).as_deref() == Some(name)
        && let Ok(params) = set_parameter_value(&part.params, MODEL, name)
    {
        part.params = params;
        part.value.clear();
    }
}

/// Whether the value of a part of `kind` is a field of its sheet. The value
/// of any other part, a line's or a switch's, is what an older drawing left.
pub fn value_is_a_field(kind: ComponentType) -> bool {
    PropertyCatalog::shared()
        .get(kind)
        .is_some_and(|sheet| sheet.get(get_primary_property_name(kind)).is_some())
}

/// Take the value an older drawing left in `part` out of a part that has no
/// value. The voltage of an RF port, which its line states, moves into its DC
/// voltage field, and the name of the part's model into its Model field. A
/// value nothing reads goes.
pub fn settle_leftover_value(part: &mut Component) {
    settle_model_name(part);
    let value = part.value.trim();
    // The value of these is a name: of a net, of a pin, of a cell.
    let is_a_name = matches!(
        part.kind,
        ComponentType::Ground | ComponentType::Port | ComponentType::CellInstance
    );
    if value.is_empty()
        || is_a_name
        || value_is_a_field(part.kind)
        || explicit_component_model(part).as_deref() == Some(value)
    {
        return;
    }
    if part.kind == ComponentType::RfPort {
        const DC: &str = "dc";
        let states_dc = parse_params_string(&part.params)
            .get(DC)
            .is_some_and(|dc| !dc.trim().is_empty());
        if !states_dc {
            // Parameters that cannot be read keep the value where the
            // netlist finds it.
            let Ok(params) = set_parameter_value(&part.params, DC, value) else {
                return;
            };
            part.params = params;
        }
    }
    part.value.clear();
}

/// The property form reserves `name` for the reference designator. Keep
/// a same-named module parameter distinct at the form boundary only.
pub fn parameter_field(kind: ComponentType, key: &str) -> &str {
    if kind == ComponentType::CellInstance && key.eq_ignore_ascii_case("name") {
        "$name"
    } else {
        key
    }
}

pub fn parameter_key(kind: ComponentType, field: &str) -> &str {
    if kind == ComponentType::CellInstance && field == "$name" {
        "name"
    } else {
        field
    }
}

/// What the field `definition` of a `kind` shows in its value's place while
/// it is empty. A resistor, a capacitor or an inductor may leave its value to
/// its model; one that names no model has nothing to take it from.
pub fn empty_reading(
    definition: &PropertyDefinition,
    kind: ComponentType,
    names_model: bool,
) -> String {
    use ComponentType as Kind;
    let waits = matches!(kind, Kind::Resistor | Kind::Capacitor | Kind::Inductor)
        && !names_model
        && definition.name == get_primary_property_name(kind);
    if waits {
        String::new()
    } else {
        definition.empty_reading()
    }
}

/// What the value of `part` is called, when it holds none and nothing it
/// holds stands for one: a model gives a resistor, a capacitor or an inductor
/// its value, a polynomial or a transfer function a controlled source its
/// gain. Such a part is written on no line, so nothing is solved for it.
pub fn missing_value(part: &Component) -> Option<String> {
    use ComponentType as Kind;
    if !part.value.trim().is_empty() {
        return None;
    }
    let params = parse_params_string(&part.params);
    let states = |name: &str| {
        params
            .get(name)
            .is_some_and(|value| !value.trim().is_empty())
    };
    let stands_in = match part.kind {
        // A tolerance spreads the value the part itself states.
        Kind::Resistor | Kind::Capacitor | Kind::Inductor => {
            states("model") && !states(TOLERANCE_KEY)
        }
        Kind::Vcvs | Kind::Vccs => states("poly") || transfer::value_label(part).is_some(),
        Kind::Ccvs | Kind::Cccs => states("poly"),
        Kind::SaturableInductor | Kind::Transformer | Kind::CoupledInductor | Kind::OpAmp => false,
        _ => return None,
    };
    let sheet = PropertyCatalog::shared().get(part.kind)?;
    let value = sheet.get(get_primary_property_name(part.kind))?;
    (!stands_in).then(|| value.display_name.clone())
}

pub fn collect_properties_with_sheet(
    component: &Component,
    sheet: Option<&PropertySheet>,
) -> HashMap<String, PropertyValue> {
    let mut properties = HashMap::new();

    // Always include instance name
    properties.insert(
        "name".to_string(),
        PropertyValue::String(component.name.clone()),
    );

    // The device a functional part is stands in its binding.
    if let Some(device) =
        (component.library_cell.as_ref()).and_then(|binding| binding.functional_device())
    {
        properties.insert("model".to_owned(), PropertyValue::String(device.to_owned()));
    }

    if component.kind != ComponentType::CellInstance
        && let Some(sheet) = sheet
        && let Some(def) = sheet.iter().find(|def| def.name == "symbol")
        && let PropertyValue::Enum { options, .. } = &def.default_value
    {
        let selected = component
            .symbol_variant
            .clone()
            .unwrap_or_else(|| options.first().cloned().unwrap_or_default());
        properties.insert(
            "symbol".to_string(),
            PropertyValue::Enum {
                selected,
                options: options.clone(),
            },
        );
    }

    // Get the primary property name for this component type
    let primary_prop = get_primary_property_name(component.kind);

    // Parse the component value as the primary property. A newly placed PWL
    // source has no authored value yet, so seed its transaction from the CDF
    // default at this bridge boundary. Once inside a transaction, an explicit
    // empty string remains authored input and is rejected by the PWL editor.
    if component.value.trim().is_empty() && primary_prop == "ac" {
        let source = crate::stimulus_library::resolved::ResolvedSource::new(component);
        properties.insert(
            primary_prop.to_owned(),
            PropertyValue::expression(source.primary()),
        );
    } else if component.value.is_empty() && component.kind.is_pwl_source() {
        if let Some(default) = sheet
            .and_then(|sheet| sheet.iter().find(|def| def.name == primary_prop))
            .map(|def| def.default_value.clone())
        {
            properties.insert(primary_prop.to_owned(), default);
        }
    } else if !component.value.is_empty() {
        // A file path is text, never a quantity: routing one through the
        // expression editor would have it parsed for units and a drive letter
        // read as an exponent. A model name is text as well, which the form
        // would otherwise show in an expression's braces.
        let text_property = sheet
            .and_then(|sheet| sheet.iter().find(|def| def.name == primary_prop))
            .is_some_and(|def| matches!(def.default_value, PropertyValue::String(_)));
        let value = if text_property
            || component.kind.is_pwl_source()
            || component.kind.is_pwl_file_source()
            || component.kind == ComponentType::Port
        {
            PropertyValue::String(component.value.clone())
        } else {
            PropertyValue::Expression(component.value.clone())
        };
        properties.insert(primary_prop.to_string(), value);
    }

    // A legacy Port may only carry `dir=`. Materialize the complete typed
    // contract at the property boundary so every schema field is editable and
    // applying the unchanged form upgrades it to the durable representation.
    // Canonical contract values intentionally win over legacy aliases such as
    // `input`, `digital`, or `real`.
    if component.kind == ComponentType::Port
        && let Some(contract) = component.port_contract()
    {
        for (key, value) in [
            ("dir", contract.direction.keyword().to_owned()),
            ("signal_type", contract.signal_type.keyword().to_owned()),
            ("discipline", contract.discipline.keyword().to_owned()),
            ("documentation", contract.documentation),
        ] {
            properties.insert(
                key.to_owned(),
                property_value_from_schema(key, value, sheet),
            );
        }
    }

    // Parse additional parameters from params string
    let parsed_params = parse_params_string(&component.params);
    for (key, value) in parsed_params {
        // Skip if this is the primary property (already handled)
        if key == primary_prop {
            continue;
        }

        if component.kind == ComponentType::Port && is_port_contract_property(&key) {
            continue;
        }

        // Parameter text reads case-insensitively, so a field takes the
        // sheet's own spelling of its name: a functional part's sheet names
        // `INPUTS` and `OUTPUT`, which the parsed text holds in lower case.
        let field = parameter_field(component.kind, &key);
        let field = sheet
            .and_then(|sheet| {
                sheet.get(field).or_else(|| {
                    sheet
                        .iter()
                        .find(|definition| definition.name.eq_ignore_ascii_case(field))
                })
            })
            .map_or(field, |definition| definition.name.as_str());
        let prop_value = property_value_from_schema(field, value, sheet);
        properties.insert(field.to_owned(), prop_value);
    }

    // On a cell instance `m` is the flattener's physical multiplier, which
    // lives in a typed field rather than in parameter text. It is offered here
    // unconditionally, and an instance standing for itself reads as 1, because
    // an editor that hides the reserved name until someone has already set it
    // is an editor that cannot set it.
    if component.kind == ComponentType::CellInstance {
        properties.insert(
            InstanceMultiplicity::PARAMETER_NAME.to_owned(),
            PropertyValue::number(
                component
                    .multiplicity
                    .map_or(1.0, InstanceMultiplicity::value),
            ),
        );
    }

    properties
}

/// Everything the engine will do with this source's fields, at both strengths.
///
/// The rules live in `super::source_contract`; this is the one
/// place a placed component is resolved into the field set they read, so no
/// surface can assemble a different view of the same instance. A component that
/// is not an independent source resolves to an empty list.
pub fn component_source_contract(
    component: &Component,
    values: &HashMap<String, PropertyValue>,
    sheet: &crate::properties::PropertySheet,
) -> Vec<crate::properties::SourceContractFinding> {
    let params = parse_params_string(&component.params);
    let primary = get_primary_property_name(component.kind);
    let fields = crate::properties::SourceFields::new(values, sheet, &params)
        .with_primary(primary, &component.value);
    crate::properties::source_contract_findings(component.kind, &fields)
}

/// A reason a part's fields may not be committed to the design, and the
/// fields it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldRefusal {
    pub fields: Vec<&'static str>,
    pub message: String,
}

/// Why this part's fields may not be committed to the design: what the engine
/// refuses in an independent source, a pair of limits the wrong way round, and
/// a value that neither the part nor its model gives.
///
/// Every path that writes a part's fields asks this one function, through
/// [`edited_part`](super::field_edit::edited_part) or for itself: a refusal
/// only one of them enforces is not a refusal.
pub fn commit_refusals(
    component: &Component,
    values: &HashMap<String, PropertyValue>,
    sheet: &PropertySheet,
) -> Vec<FieldRefusal> {
    let params = parse_params_string(&component.params);
    let number = |name: &str| {
        crate::properties::SourceFields::new(values, sheet, &params)
            .with_primary(get_primary_property_name(component.kind), &component.value)
            .number(name)
    };
    let resistances = |part: &str| {
        let refused = matches!(
            (number("ron"), number("roff")),
            (Some(on), Some(off)) if on <= 0.0 || off <= on
        );
        refused.then(|| FieldRefusal {
            fields: vec!["ron", "roff"],
            message: format!("{part} resistance requires 0 < on resistance < off resistance"),
        })
    };
    let limits = |lower: &'static str, upper: &'static str, limit: &str| {
        let refused = matches!(
            (number(lower), number(upper)),
            (Some(lower), Some(upper)) if lower > upper
        );
        refused.then(|| FieldRefusal {
            fields: vec![lower, upper],
            message: format!("{limit} minimum must not exceed its maximum"),
        })
    };
    let pair = match component.kind {
        ComponentType::VSwitch | ComponentType::ISwitch | ComponentType::GenericSwitch => {
            resistances("Switch")
        }
        ComponentType::Memristor => resistances("Memristor"),
        ComponentType::Vcvs | ComponentType::Ccvs => limits("vmin", "vmax", "Output-voltage limit"),
        ComponentType::Vccs | ComponentType::Cccs => limits("imin", "imax", "Output-current limit"),
        ComponentType::Resistor | ComponentType::Capacitor | ComponentType::Inductor => {
            missing_value(component).map(|value| FieldRefusal {
                fields: vec![get_primary_property_name(component.kind)],
                message: if params.contains_key(TOLERANCE_KEY) {
                    format!("{value} is required beside a tolerance.")
                } else {
                    format!("{value} is required unless a model gives it.")
                },
            })
        }
        _ => None,
    };
    component_source_contract(component, values, sheet)
        .into_iter()
        .filter(|finding| finding.strength == crate::properties::ContractStrength::Refusal)
        .map(|finding| FieldRefusal {
            fields: vec![finding.field],
            message: finding.message,
        })
        .chain(pair)
        .collect()
}

fn is_port_contract_property(key: &str) -> bool {
    matches!(key, "dir" | "signal_type" | "discipline" | "documentation")
}

fn property_value_from_schema(
    key: &str,
    value: String,
    sheet: Option<&PropertySheet>,
) -> PropertyValue {
    let Some(definition) =
        sheet.and_then(|sheet| sheet.iter().find(|definition| definition.name == key))
    else {
        return PropertyValue::Expression(value);
    };

    match &definition.default_value {
        PropertyValue::Number { .. } => {
            if let Ok(number) = rspice_vocabulary::quantity::parse_engineering_value(&value) {
                PropertyValue::Number {
                    value: number,
                    unit: definition.unit.clone(),
                }
            } else {
                PropertyValue::Expression(value)
            }
        }
        PropertyValue::String(_) => PropertyValue::String(value),
        PropertyValue::Expression(_) => PropertyValue::Expression(value),
        PropertyValue::Boolean(_) => PropertyValue::Boolean(matches!(
            value.to_lowercase().as_str(),
            "true" | "1" | "yes" | "on"
        )),
        PropertyValue::Enum { options, .. } => PropertyValue::Enum {
            selected: value,
            options: options.clone(),
        },
    }
}

/// The text of `value` as a part stores it, which is the text a netlist
/// carries: a number whole, never rounded as a reader's is.
pub fn property_value_to_string(value: &PropertyValue) -> String {
    match value {
        PropertyValue::Number { value, .. } => {
            rspice_vocabulary::quantity::exact_engineering_value(*value)
        }
        PropertyValue::String(s) => s.clone(),
        PropertyValue::Expression(expr) => expr.clone(),
        PropertyValue::Enum { selected, .. } => selected.clone(),
        PropertyValue::Boolean(b) => if *b { "1" } else { "0" }.to_string(),
    }
}

#[cfg(test)]
mod pwl_tests;
#[cfg(test)]
mod tests;
