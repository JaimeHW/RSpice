//! What is typed into the fields of a part, as the part it leaves.
//!
//! The entry on the canvas, the inspector, the Properties dialog, the form for
//! several parts, Bulk edit and Replace all change a part here, so a value is
//! read, refused and stored the same way wherever it is typed, and a field
//! nobody edited keeps its text.

use super::component::{
    FieldRefusal, collect_properties_with_sheet, commit_refusals, get_primary_property_name,
    parameter_key,
};
use super::value::{NumberSource, read_number_source, stored_number_text};
use super::{PropertyDefinition, PropertySheet, PropertyType, PropertyValue};
use crate::parameters::{parse_params_string, set_parameter_value, validate_parameter_text};
use crate::schematic::component::{Component, InstanceMultiplicity, explicit_component_model};
use crate::schematic::component_type::ComponentType;
use crate::schematic::functional_catalog::{
    FunctionalPartDescriptor, apply_functional_preset, conform_functional_inputs, functional_part,
    set_functional_device, shipped_card, validate_builtin_functional_binding,
};
use crate::schematic::ground_glyph::GroundGlyph;
use crate::schematic::redrawn_pins;
use rspice_core_netlist::netlist::lexer::parse_spice_value_complete;
use rspice_vocabulary::property::deck_list_spelling;
use rspice_vocabulary::quantity::{QuantityPresentationPolicy, UiNumberLocale};

/// The number conventions of the reader who types.
#[derive(Debug, Clone, Copy, Default)]
pub struct NumberInput {
    pub policy: QuantityPresentationPolicy,
    pub locale: UiNumberLocale,
}

/// One field of a part, by its name in the part's sheet, and what is typed in
/// it. Empty text leaves the field to its default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldEdit {
    pub field: String,
    pub typed: String,
}

impl FieldEdit {
    pub fn new(field: impl Into<String>, typed: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            typed: typed.into(),
        }
    }
}

/// What types into a part's fields for code that does not know the part's
/// sheet or the reader's number conventions: [`edited_part`] with both.
pub type PartEditor<'a> = dyn Fn(&Component, &[FieldEdit]) -> Result<Component, String> + 'a;

/// `part` once `edits` are typed into its fields, or why it cannot be. `sheet`
/// is the part's own.
pub fn edited_part(
    part: &Component,
    sheet: Option<&PropertySheet>,
    edits: &[FieldEdit],
    input: NumberInput,
) -> Result<Component, String> {
    let edited = part_with_fields(part, sheet, edits, input)?;
    refuse_conflicts(part, edited, sheet, |field| typed_in(edits, field))
}

/// The field to say it at when [`edited_part`] refuses `edits` for what the
/// part's fields hold together, with the reason: the first of those that were
/// typed in.
pub fn refused_field(
    part: &Component,
    sheet: &PropertySheet,
    edits: &[FieldEdit],
    input: NumberInput,
) -> Option<(&'static str, String)> {
    let edited = part_with_fields(part, Some(sheet), edits, input).ok()?;
    let refusal = conflict(part, &edited, sheet, |field| typed_in(edits, field))?;
    let mut fields = refusal.fields.iter().copied();
    let field = (fields.clone().find(|field| typed_in(edits, field))).or(fields.next())?;
    Some((field, refusal.message))
}

fn typed_in(edits: &[FieldEdit], field: &str) -> bool {
    edits
        .iter()
        .any(|edit| edit.field.eq_ignore_ascii_case(field))
}

/// `part` with `line` as its whole parameter text, or why it cannot be.
pub fn part_with_parameters(
    part: &Component,
    sheet: Option<&PropertySheet>,
    line: &str,
) -> Result<Component, String> {
    let line = line.trim();
    validate_parameter_text(line)?;
    let mut edited = part.clone();
    line.clone_into(&mut edited.params);
    settle(&mut edited)?;
    refuse_conflicts(part, edited, sheet, |_| true)
}

/// `edited`, unless its fields now refuse one another.
fn refuse_conflicts(
    part: &Component,
    edited: Component,
    sheet: Option<&PropertySheet>,
    touched: impl Fn(&str) -> bool,
) -> Result<Component, String> {
    match sheet.and_then(|sheet| conflict(part, &edited, sheet, touched)) {
        Some(refusal) => Err(refusal.message),
        None => Ok(edited),
    }
}

/// What the fields of `edited` refuse of one another. What stood against
/// `part` before is held against no field but those `touched`.
fn conflict(
    part: &Component,
    edited: &Component,
    sheet: &PropertySheet,
    touched: impl Fn(&str) -> bool,
) -> Option<FieldRefusal> {
    let refusals = |part: &Component| -> Vec<FieldRefusal> {
        commit_refusals(
            part,
            &collect_properties_with_sheet(part, Some(sheet)),
            sheet,
        )
    };
    let stood = refusals(part);
    refusals(edited).into_iter().find(|refusal| {
        !stood.contains(refusal) || refusal.fields.iter().any(|field| touched(field))
    })
}

/// [`edited_part`] without what the fields refuse of one another: the part a
/// draft describes while it is still being typed.
pub fn part_with_fields(
    part: &Component,
    sheet: Option<&PropertySheet>,
    edits: &[FieldEdit],
    input: NumberInput,
) -> Result<Component, String> {
    let mut edited = part.clone();
    let preset = functional_preset(part);
    let mut edits: Vec<_> = edits
        .iter()
        .map(|edit| {
            let definition = sheet.and_then(|sheet| definition(sheet, &edit.field));
            let place = sheet.zip(definition).and_then(|(sheet, definition)| {
                sheet
                    .iter()
                    .position(|other| std::ptr::eq(other, definition))
            });
            (edit, definition, place)
        })
        .collect();
    // A preset fills its values in first, so a value typed beside it stands.
    // New parameters are written in the order the sheet has them.
    edits.sort_by_key(|(edit, _, place)| {
        let fills = preset.is_some_and(|(_, name)| name.eq_ignore_ascii_case(&edit.field));
        (!fills, place.unwrap_or(usize::MAX))
    });
    for (edit, definition, _) in edits {
        let field = definition.map_or(edit.field.as_str(), |definition| definition.name.as_str());
        // Text that is what the part holds is no edit, whatever it is.
        if edit.typed.trim() == field_text(&edited, field) {
            continue;
        }
        let stored = match definition {
            Some(definition) if field != "name" => stored_text(definition, &edit.typed, input)?,
            _ => edit.typed.trim().to_owned(),
        };
        write_field(&mut edited, definition, field, &stored)?;
        if let Some((descriptor, name)) = preset
            && name.eq_ignore_ascii_case(field)
            && !stored.is_empty()
        {
            edited.params = apply_functional_preset(descriptor, &edited.params, &stored)?;
        }
    }
    settle(&mut edited)?;
    Ok(edited)
}

/// Bring what follows from a part's parameters up to them: the pins and the
/// drawing its settings ask for, and a port's whole contract.
fn settle(part: &mut Component) -> Result<(), String> {
    if part.kind == ComponentType::Port
        && let Some(contract) = part.port_contract()
    {
        let held = parse_params_string(&part.params);
        for (name, value) in [
            ("dir", contract.direction.keyword()),
            ("signal_type", contract.signal_type.keyword()),
            ("discipline", contract.discipline.keyword()),
            ("documentation", contract.documentation.as_str()),
        ] {
            if !held.contains_key(name) {
                part.params = set_parameter_value(&part.params, name, value)?;
            }
        }
    }
    conform_functional_inputs(part)?;
    redrawn_pins::conform(part)
}

/// The text `part` holds for `field`, a name of its sheet, as the field shows
/// it: empty where it holds none and the default applies.
pub fn field_text(part: &Component, field: &str) -> String {
    let stored = held_text(part, field);
    shown_number(&stored).unwrap_or(stored)
}

/// Each number `part` stores, spelled as a field shows it, for a part read
/// from a netlist or another tool's drawing: its `1M` is a thousandth, which
/// the drawing would letter as a million.
pub fn show_numbers(part: &mut Component) {
    if let Some(shown) = shown_number(&part.value) {
        part.value = shown;
    }
    if !part.params.contains('M') {
        return;
    }
    for (name, stored) in parse_params_string(&part.params) {
        if let Some(shown) = shown_number(&stored)
            && let Ok(params) = set_parameter_value(&part.params, &name, &shown)
        {
            part.params = params;
        }
    }
}

/// `stored` as a field shows it, where it is a number or a formula that is
/// shown in another spelling.
fn shown_number(stored: &str) -> Option<String> {
    if !stored.contains('M') {
        return None;
    }
    let number = stored.trim_start().starts_with('{') || parse_spice_value_complete(stored).is_ok();
    let shown = rspice_vocabulary::property::shown_number_spelling(stored);
    (number && shown != stored).then_some(shown)
}

fn held_text(part: &Component, field: &str) -> String {
    if field == "name" {
        part.name.clone()
    } else if field == get_primary_property_name(part.kind) {
        part.value.clone()
    } else if field == "symbol" && part.kind != ComponentType::CellInstance {
        part.symbol_variant.clone().unwrap_or_default()
    } else if is_multiplicity(part, field) {
        part.multiplicity
            .map(|multiplicity| multiplicity.to_string())
            .unwrap_or_default()
    } else if names_a_device(part, field) {
        explicit_component_model(part).unwrap_or_default()
    } else {
        parse_params_string(&part.params)
            .remove(&parameter_key(part.kind, field).to_ascii_lowercase())
            .unwrap_or_default()
    }
}

/// Parameter text reads case-insensitively, so a field may be named in
/// another case than the sheet names it.
fn definition<'a>(sheet: &'a PropertySheet, field: &str) -> Option<&'a PropertyDefinition> {
    sheet.get(field).or_else(|| {
        sheet
            .iter()
            .find(|definition| definition.name.eq_ignore_ascii_case(field))
    })
}

/// What a functional part's preset is called, with the part.
fn functional_preset(
    part: &Component,
) -> Option<(&'static FunctionalPartDescriptor, &'static str)> {
    let binding = part
        .library_cell
        .as_ref()
        .filter(|binding| binding.is_builtin_functional())?;
    let descriptor = validate_builtin_functional_binding(binding).ok()?;
    Some((descriptor, descriptor.preset?.name))
}

/// Whether `field` names the device a functional part is, which its binding
/// holds.
fn names_a_device(part: &Component, field: &str) -> bool {
    field.eq_ignore_ascii_case("model")
        && (part.library_cell.as_ref()).is_some_and(|binding| binding.is_builtin_functional())
}

/// On a cell instance `m` is the number of copies, which has a field of its
/// own rather than a place among the parameters.
fn is_multiplicity(part: &Component, field: &str) -> bool {
    part.kind == ComponentType::CellInstance
        && field.eq_ignore_ascii_case(InstanceMultiplicity::PARAMETER_NAME)
}

/// What `typed` is stored as in the field `definition`, or why the field
/// refuses it.
fn stored_text(
    definition: &PropertyDefinition,
    typed: &str,
    input: NumberInput,
) -> Result<String, String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return if definition.required {
            Err(format!("{} is required.", definition.display_name))
        } else {
            Ok(String::new())
        };
    }
    let refuse = |rule: String| format!("{} {rule}", definition.display_name);
    match definition.prop_type {
        PropertyType::Number | PropertyType::Expression => {
            let source = read_number_source(definition, typed, input.policy, input.locale)?;
            debug_assert_ne!(source, NumberSource::Empty);
            Ok(stored_number_text(definition, typed, &source))
        }
        PropertyType::String => {
            // A list is stored as one spelling however it was typed.
            let text = if definition.value_list.is_some() {
                deck_list_spelling(typed)
            } else {
                typed.to_owned()
            };
            definition.validate(&PropertyValue::String(text.clone()))?;
            Ok(text)
        }
        PropertyType::Boolean => match typed.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok("1".to_owned()),
            "false" | "0" | "no" | "off" => Ok("0".to_owned()),
            _ => Err(refuse(
                "must be yes/no, true/false, on/off, or 1/0".to_owned(),
            )),
        },
        PropertyType::Enum => {
            let PropertyValue::Enum { options, .. } = &definition.default_value else {
                return Err(refuse(
                    "has an invalid enumerated property contract".to_owned(),
                ));
            };
            options
                .iter()
                .find(|option| option.eq_ignore_ascii_case(typed))
                .cloned()
                .ok_or_else(|| refuse(format!("must be one of: {}", options.join(", "))))
        }
    }
}

/// Put `stored` where the part keeps `field`; empty text unsets it.
fn write_field(
    part: &mut Component,
    definition: Option<&PropertyDefinition>,
    field: &str,
    stored: &str,
) -> Result<(), String> {
    let primary = get_primary_property_name(part.kind);
    if field == "name" {
        stored.clone_into(&mut part.name);
        // A ground's name is its value as well.
        if primary == "name" {
            stored.clone_into(&mut part.value);
        }
    } else if field == primary {
        stored.clone_into(&mut part.value);
    } else if field == "symbol" && part.kind != ComponentType::CellInstance {
        let variant = (!stored.is_empty() && stored != "default").then(|| stored.to_owned());
        // A chosen skin replaces the glyph a ground was imported with, so
        // choosing the default afterwards draws RSpice's own.
        if variant != part.symbol_variant {
            part.ground_glyph = GroundGlyph::Native;
        }
        part.symbol_variant = variant;
    } else if is_multiplicity(part, field) {
        // The plain 1 that means "stands for itself" is no multiplier at all.
        part.multiplicity = if stored.is_empty() {
            None
        } else {
            let copies = match parse_spice_value_complete(stored) {
                Ok(copies) => InstanceMultiplicity::new(copies)?,
                Err(_) => InstanceMultiplicity::parse(stored)?,
            };
            Some(copies).filter(|copies| copies.value() != 1.0)
        };
    } else if names_a_device(part, field) {
        let card = (part.library_cell.as_ref())
            .and_then(|binding| binding.builtin_functional.as_ref())
            .and_then(|contract| functional_part(&contract.stable_id))
            .and_then(|descriptor| shipped_card(descriptor, stored));
        set_functional_device(part, Some(stored), card)?;
    } else {
        // Position 0 of a port is the document's order, which is no position.
        let document_order = part.kind == ComponentType::Port
            && field == "interface_order"
            && definition.is_some_and(|definition| {
                definition.default_value.as_number() == stored.parse().ok()
            });
        part.params = set_parameter_value(
            &part.params,
            parameter_key(part.kind, field),
            if document_order { "" } else { stored },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
