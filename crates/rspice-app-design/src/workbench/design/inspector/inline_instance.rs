//! Editing an instance's fields in place, from the inspector.
//!
//! An inline edit is committed against the design, not against the widget that
//! shows it: the field reads its value from the component every frame, and a
//! commit is refused rather than coerced when the text does not parse to the
//! field's type. That is why the parse and the commit are separate steps here
//! — a coerced value would persist a number the operator never typed.

use super::*;
use crate::workbench::framework::command_registry::ids;
use rspice_vocabulary::property::{deck_list_spelling, deck_number_spelling};

/// Whether `key` is the choice of symbol a family part is drawn with, which
/// the part holds as its symbol variant.
pub(super) fn is_symbol_choice(component: &Component, key: &str) -> bool {
    key == "symbol" && component.kind != ComponentType::CellInstance
}

pub fn field_value(component: &Component, field: &InlineEditField) -> String {
    match field {
        InlineEditField::Instance => component.name.clone(),
        InlineEditField::Value
            if component.value.trim().is_empty()
                && matches!(
                    component.kind,
                    ComponentType::VoltageSourceAc | ComponentType::CurrentSourceAc
                ) =>
        {
            rspice_design::stimulus_library::resolved::ResolvedSource::new(component)
                .primary()
                .to_owned()
        }
        InlineEditField::Value => component.value.clone(),
        InlineEditField::Parameters => component.params.clone(),
        // A cell instance's `m` is its typed multiplicity, never text.
        InlineEditField::Parameter(key)
            if crate::workbench::app_state::model::is_instance_multiplicity(component, key) =>
        {
            component
                .multiplicity
                .map(|multiplicity| multiplicity.to_string())
                .unwrap_or_default()
        }
        // The symbol a part is drawn with is its typed variant, never text.
        InlineEditField::Parameter(key) if is_symbol_choice(component, key) => {
            component.symbol_variant.clone().unwrap_or_default()
        }
        // Parameter text is keyed case-insensitively, and stored lower-case.
        InlineEditField::Parameter(key) => crate::state::parse_params_string(&component.params)
            .get(&key.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default(),
    }
}

/// Why `candidate` cannot be applied to `field`, if it cannot.
///
/// Reference designators obey SPICE identity rules. Declared instance
/// parameters reuse their property-sheet type, quantity, enum, and range
/// contract; unknown extension parameters remain losslessly editable.
///
/// A field of an independent source is then put through
/// [`source_commit_refusal`](crate::properties::property_bridge::source_commit_refusal)
/// — the same gate the modal component editor commits through — because a
/// value the engine refuses is refused wherever it was typed. Until this ran
/// here, `TD=-1n` was turned away by the editor and accepted by the inline
/// field beside it.
#[cfg(test)]
pub(super) fn field_rejection(
    design: &DesignState,
    model: &Model,
    wb: &WorkbenchSession,
    component: &Component,
    field: &InlineEditField,
    candidate: &str,
) -> Option<String> {
    prepare_field_edit(design, model, wb, component, field, candidate).err()
}

/// The property an inline field edits: a parameter its own, the part's value
/// its sheet's primary property; the name and the parameter line none.
fn field_property<'a>(field: &'a InlineEditField, component: &Component) -> Option<&'a str> {
    match field {
        InlineEditField::Parameter(key) => Some(
            rspice_design::properties::component::parameter_field(component.kind, key),
        ),
        InlineEditField::Value => {
            Some(crate::properties::property_bridge::get_primary_property_name(component.kind))
        }
        InlineEditField::Instance | InlineEditField::Parameters => None,
    }
}

pub fn prepare_field_edit(
    design: &DesignState,
    model: &Model,
    wb: &WorkbenchSession,
    component: &Component,
    field: &InlineEditField,
    source: &str,
) -> Result<Component, String> {
    let registry = &design.property_registry;
    let mut authored = source.to_owned();
    let mut typed_value = None;
    // The part's value is its sheet's primary property, and is held to that
    // property's type and range as the component editor holds it; it keeps
    // the text it was typed in, which the deck reads as written.
    let key = field_property(field, component);
    if let Some(key) = key
        && let Some(sheet) = crate::workbench::app::authoritative_component_property_sheet(
            registry, model, component,
        )?
        && let Some(definition) = sheet.get(key)
    {
        let mut source = if definition.verilog_numbers {
            deck_number_spelling(source)
        } else {
            source.to_owned()
        };
        // A value in resistor code is stored as the number it stands for:
        // `4k7` is kept as `4.7k`, which the deck reads, where it would read
        // `4k7` as 4k.
        if matches!(
            definition.prop_type,
            PropertyType::Number | PropertyType::Expression
        ) && parameter_source_value(model, wb, definition, &source).is_err()
            && let Some(spelled) =
                rspice_schematic_editor::property_values::resistor_code_spelling(&source)
            && parameter_source_value(model, wb, definition, &spelled).is_ok()
        {
            source = spelled;
        }
        typed_value = parameter_source_value(model, wb, definition, &source)?;
        authored = match field {
            InlineEditField::Value => source.trim().to_owned(),
            _ => typed_value
                .as_ref()
                .map(|value| parameter_source_text(definition, &source, value))
                .unwrap_or_default(),
        };
    }
    let mut candidate = edited_component(component, field, &authored)?;
    model.read_nport_ports(&mut candidate)?;
    if let Some(refusal) =
        source_contract_rejection(registry, &candidate, field, typed_value.as_ref())
    {
        return Err(refusal);
    }
    let InlineEditField::Instance = field else {
        return Ok(candidate);
    };
    if candidate.name.is_empty() {
        return Err("Enter a non-empty instance name.".to_owned());
    }
    if candidate.name.eq_ignore_ascii_case(&component.name) {
        return Ok(candidate);
    }
    candidate.validate_reference_designator(&candidate.name)?;
    if model
        .schematic
        .document()
        .components
        .iter()
        .any(|other| other.id != component.id && other.name.eq_ignore_ascii_case(&candidate.name))
    {
        return Err(format!(
            "A component named \u{201c}{}\u{201d} already exists; SPICE designators are case-insensitively unique.",
            candidate.name
        ));
    }
    Ok(candidate)
}

/// Why committing `candidate` into `field` would break this source's waveform
/// contract, if it would.
///
/// The candidate is written onto a copy of the instance first, so the gate
/// reads the fields as they will stand *after* the commit rather than as they
/// stand now: an inline edit moves exactly one field, and a rule that spans two
/// of them has to see the new value in place. The copy is built by the same
/// `edited_component` preparation the commit uses, so the gate can never judge a string the
/// commit would not have written.
fn source_contract_rejection(
    registry: &crate::properties::PropertyEditorSchema,
    component: &Component,
    field: &InlineEditField,
    typed_value: Option<&PropertyValue>,
) -> Option<String> {
    let sheet = registry.get(component.kind)?;
    if matches!(field, InlineEditField::Instance) {
        // The reference designator is not a waveform field, and re-reading the
        // contract on a rename would refuse a rename for a value the rename
        // did not touch.
        return None;
    }
    let mut values =
        crate::properties::property_bridge::collect_properties_from_component(component, registry);
    // The edited field is presented as the *typed* value it commits as, which
    // is what the modal editor's own commit hands the gate. Without this the
    // gate saw the raw parameter text, and the waveform rules read that with a
    // bare engineering parser: `td=-1ns` carries its unit into the parameter
    // string, fails that parse, and became a field the contract could not see.
    let key = field_property(field, component);
    if let Some(key) = key
        && let Some(value) = typed_value
    {
        values.insert(key.to_owned(), value.clone());
    }
    crate::properties::property_bridge::source_commit_refusal(component, &values, sheet)
}

/// The text a committed value is stored as. A number stays as it was typed,
/// so long as the deck reads the same value from that text: a pulse width
/// typed `49n` reaches the netlist as `49n`, not `0.000000049`. A spelling
/// the deck cannot read as one token (`49 ns`, `1µs`) is stored as the
/// number it means.
fn parameter_source_text(
    definition: &PropertyDefinition,
    typed: &str,
    value: &PropertyValue,
) -> String {
    let typed = typed.trim();
    if let PropertyValue::Number { value: number, .. } = value {
        let read = if definition.verilog_numbers {
            rspice_vocabulary::quantity::engineering::parse_engineering_value(typed).ok()
        } else {
            rspice_results::spice_value::parse_spice_value_checked(typed).ok()
        };
        if read.is_some_and(|read| (read - number).abs() <= 1e-12 * number.abs()) {
            return typed.to_owned();
        }
    }
    crate::properties::property_bridge::property_value_to_string(value)
}

/// The typed value `candidate` commits as, or why it cannot commit.
///
/// One parse, two readers: the field's own type contract refuses from here, and
/// the source-contract gate is handed the value this produced rather than
/// re-reading the raw text. `Ok(None)` is an empty secondary parameter, which
/// means "inherit the model or property-sheet default" and is not the same
/// transaction as authoring an empty value.
pub(crate) fn parameter_source_value(
    model: &Model,
    wb: &WorkbenchSession,
    definition: &PropertyDefinition,
    candidate: &str,
) -> Result<Option<PropertyValue>, String> {
    let candidate = candidate.trim();
    if candidate.is_empty() {
        return if definition.required {
            Err(format!("{} is required.", definition.display_name))
        } else {
            Ok(None)
        };
    }
    let value = match definition.prop_type {
        PropertyType::Number | PropertyType::Expression => {
            return rspice_design::properties::value::parse_expression_source(
                definition,
                candidate,
                model.preferences.quantity_presentation_policy(),
                wb.number_locale,
            )
            .map(Some);
        }
        // A list is stored as one spelling however it was typed.
        PropertyType::String if definition.value_list.is_some() => {
            PropertyValue::String(deck_list_spelling(candidate))
        }
        PropertyType::String => PropertyValue::String(candidate.to_owned()),
        PropertyType::Boolean => match candidate.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => PropertyValue::Boolean(true),
            "false" | "0" | "no" | "off" => PropertyValue::Boolean(false),
            _ => {
                return Err(format!(
                    "{} must be yes/no, true/false, on/off, or 1/0",
                    definition.display_name
                ));
            }
        },
        PropertyType::Enum => {
            let PropertyValue::Enum { options, .. } = &definition.default_value else {
                return Err(format!(
                    "{} has an invalid enumerated property contract",
                    definition.display_name
                ));
            };
            let Some(selected) = options
                .iter()
                .find(|option| option.eq_ignore_ascii_case(candidate))
            else {
                return Err(format!(
                    "{} must be one of: {}",
                    definition.display_name,
                    options.join(", ")
                ));
            };
            PropertyValue::Enum {
                selected: selected.clone(),
                options: options.clone(),
            }
        }
    };
    definition.validate(&value)?;
    Ok(Some(value))
}

/// Build the complete component candidate without publishing draft text.
fn edited_component(
    component: &Component,
    field: &InlineEditField,
    candidate: &str,
) -> Result<Component, String> {
    let mut component = component.clone();
    match field {
        InlineEditField::Instance => component.name = candidate.trim().to_owned(),
        InlineEditField::Value => component.value = candidate.to_owned(),
        InlineEditField::Parameters => {
            crate::state::params_string::validate_parameter_text(candidate)?;
            component.params = candidate.trim().to_owned();
        }
        // The multiplicity goes back to the typed field it is read from, and
        // the plain 1 that means "stands for itself" is no multiplier at all,
        // as the component editor stores it.
        InlineEditField::Parameter(key)
            if crate::workbench::app_state::model::is_instance_multiplicity(&component, key) =>
        {
            component.multiplicity = if candidate.trim().is_empty() {
                None
            } else {
                Some(crate::state::InstanceMultiplicity::parse(candidate)?)
                    .filter(|multiplicity| multiplicity.value() != 1.0)
            };
        }
        InlineEditField::Parameter(key) if is_symbol_choice(&component, key) => {
            let chosen = candidate.trim();
            let variant = (!chosen.is_empty() && chosen != "default").then(|| chosen.to_owned());
            // A chosen skin replaces the glyph a ground was imported with, as
            // the component editor's choice does.
            if variant != component.symbol_variant {
                component.ground_glyph =
                    rspice_design::schematic::ground_glyph::GroundGlyph::Native;
            }
            component.symbol_variant = variant;
        }
        InlineEditField::Parameter(key) => {
            component.params = crate::state::params_string::set_parameter_value(
                &component.params,
                key,
                candidate,
            )?;
            // Choosing a functional part's preset fills its parameters in.
            if let Some(descriptor) = component
                .library_cell
                .as_ref()
                .filter(|binding| binding.is_builtin_functional())
                .and_then(|binding| crate::state::validate_builtin_functional_binding(binding).ok())
                .filter(|descriptor| {
                    descriptor
                        .preset
                        .is_some_and(|preset| preset.name.eq_ignore_ascii_case(key))
                })
            {
                component.params = crate::state::apply_functional_preset(
                    descriptor,
                    &component.params,
                    candidate.trim(),
                )?;
            }
        }
    }
    // A gate is redrawn with the input count its parameters now set.
    crate::state::conform_functional_inputs(&mut component)?;
    rspice_design::schematic::redrawn_pins::conform(&mut component)?;
    Ok(component)
}
/// Finish the previous field before opening a draft against the live component.
///
/// A previous field whose text is refused is set aside, outlined with its
/// reason, rather than holding the reader there. A field with its own refused
/// draft resumes it, read again against the component as it is now.
pub fn begin_edit(
    cx: &mut Cx<'_, DesignFeature>,
    component_id: u64,
    field: InlineEditField,
) -> bool {
    if cx.model.schematic_edit_read_only() {
        return false;
    }
    if cx.wb.inline_edit.is_editing(component_id, &field) {
        return true;
    }
    if !leave_inline_field(cx.model, cx.wb) {
        return false;
    }
    let refused = cx.wb.inline_edit.take_refused(component_id, &field);
    let Some(component) = cx
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)
        .map(|component| {
            cx.model
                .workspace
                .content
                .stimulus_library
                .driven(component)
                .into_owned()
        })
    else {
        return false;
    };
    let session = crate::workbench::state::InlineEditSession {
        buffer: field_value(&component, &field),
        candidate: Some(component.clone()),
        expected: component,
        description: edit_description(&field),
        field,
        authority: inline_edit_authority(cx.model),
        error: None,
        widget: None,
    };
    cx.wb.inline_edit.begin(session);
    if let Some(refused) = refused {
        update_edit(cx, refused.buffer);
    }
    true
}

pub fn update_edit(cx: &mut Cx<'_, DesignFeature>, text: String) {
    let Some(session) = cx.wb.inline_edit.session() else {
        return;
    };
    let candidate = prepare_field_edit(
        cx.state,
        cx.model,
        cx.wb,
        &session.expected,
        &session.field,
        &text,
    );
    cx.wb.inline_edit.set_draft(text, candidate);
}

/// Commit `text` to `field` at once, as one undo step: what a check box or a
/// drop-down does when it is clicked. A value the gate refuses is set aside
/// in its row with its reason, as a typed field's is when the reader moves
/// on.
pub fn commit_field_now(
    cx: &mut Cx<'_, DesignFeature>,
    component: u64,
    field: InlineEditField,
    text: String,
) {
    if !begin_edit(cx, component, field) {
        return;
    }
    update_edit(cx, text);
    let _ = leave_inline_field(cx.model, cx.wb);
}

fn restore_edit_focus(ctx: &egui::Context, cx: &Cx<'_, DesignFeature>) {
    if let Some(widget) = cx
        .wb
        .inline_edit
        .session()
        .and_then(|session| session.widget)
    {
        ctx.memory_mut(|memory| memory.request_focus(widget));
    }
}

fn edit_description(field: &InlineEditField) -> String {
    match field {
        InlineEditField::Instance => "rename instance".to_owned(),
        InlineEditField::Value => "edit instance value".to_owned(),
        InlineEditField::Parameters => "edit instance parameters".to_owned(),
        InlineEditField::Parameter(key) => format!("edit {key}"),
    }
}

/// One editable instance row.
///
/// The row applies each keystroke to the design so the canvas, connectivity,
/// and netlist track the edit as it is typed, but the undo history records a
/// single entry when the field loses focus. Illegal text is held in the
/// session buffer, outlined and explained, and never written to the design.
pub(super) fn edit_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    field: InlineEditField,
    label: &str,
) -> Option<String> {
    edit_row_with_hint(
        ui,
        cx,
        component,
        field,
        label,
        "",
        PropertyRowCaption::default(),
    )
}

/// An editable row whose empty authoritative value presents inherited/default
/// copy. The hint is never written into the design.
///
/// A parameter whose sheet states its unit or what it is passes them as
/// `caption`: the unit sits inside the field's trailing edge and the
/// description on the label's hover, editable or not.
pub fn edit_row_with_hint(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    field: InlineEditField,
    label: &str,
    hint: &str,
    caption: PropertyRowCaption<'_>,
) -> Option<String> {
    edit_row_in(
        ui, cx, component, field, label, hint, caption, None, None, None,
    )
    .0
}

/// A module parameter's row: the field short, the note after it, and the
/// reset arrow while the value differs from the module's default; `menu`
/// names the one row of the field's right-click menu, if any. Returns the
/// row's refusal, whether the menu row was taken, and whether the reset
/// arrow was pressed.
#[expect(
    clippy::too_many_arguments,
    reason = "the row's component, field and label, what its empty field shows, how it looks and its menu"
)]
pub fn edit_module_parameter_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    field: InlineEditField,
    label: &str,
    hint: &str,
    caption: PropertyRowCaption<'_>,
    look: crate::workbench::design_system::ParameterRow<'_>,
    menu: Option<&str>,
) -> (Option<String>, bool, bool) {
    let mut reset = false;
    let (rejection, acted) = edit_row_in(
        ui,
        cx,
        component,
        field,
        label,
        hint,
        caption,
        None,
        menu,
        Some((look, &mut reset)),
    );
    (rejection, acted, reset)
}

/// [`edit_row_with_hint`] whose field's right-click menu holds the one row
/// `menu` names, such as a numeric parameter's Sweep value. Returns the
/// row's refusal and whether that row was taken.
pub fn edit_row_with_menu(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    field: InlineEditField,
    label: &str,
    hint: &str,
    caption: PropertyRowCaption<'_>,
    menu: &str,
) -> (Option<String>, bool) {
    edit_row_in(
        ui,
        cx,
        component,
        field,
        label,
        hint,
        caption,
        None,
        Some(menu),
        None,
    )
}

/// What an empty field with an action beside it shows in its value's place.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EmptyValue<'a> {
    /// Nothing.
    #[default]
    Blank,
    /// What applies while the field is empty, a step below an authored value,
    /// such as the standard defaults a device with no model runs.
    Default(&'a str),
    /// What the field asks for, in the faintest tone, where nothing applies
    /// until it is filled.
    Prompt(&'a str),
}

impl<'a> EmptyValue<'a> {
    fn text(self) -> &'a str {
        match self {
            Self::Blank => "",
            Self::Default(text) | Self::Prompt(text) => text,
        }
    }
}

/// An editable row with one action beside its field, such as Choose model…
/// beside a model's name, and `note` muted after its value at rest, such as the
/// library the model is bound from. `empty` is what the field shows while it
/// holds nothing. Returns the row's refusal and whether the action was taken;
/// a read-only document shows the value alone.
#[expect(
    clippy::too_many_arguments,
    reason = "the row's component, field and label, the note after its value, what its empty value shows and its action"
)]
pub fn edit_row_with_action(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    field: InlineEditField,
    label: &str,
    note: Option<&str>,
    empty: EmptyValue<'_>,
    action: crate::workbench::design_system::PropertyRowAction<'_>,
) -> (Option<String>, bool) {
    edit_row_in(
        ui,
        cx,
        component,
        field,
        label,
        empty.text(),
        PropertyRowCaption::default(),
        Some((action, note, empty)),
        None,
        None,
    )
}

fn edit_row_in(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    field: InlineEditField,
    label: &str,
    hint: &str,
    caption: PropertyRowCaption<'_>,
    action: Option<(
        crate::workbench::design_system::PropertyRowAction<'_>,
        Option<&str>,
        EmptyValue<'_>,
    )>,
    menu: Option<&str>,
    module: Option<(crate::workbench::design_system::ParameterRow<'_>, &mut bool)>,
) -> (Option<String>, bool) {
    let captioned = caption.unit.is_some() || caption.description.is_some();
    let editable = !cx.model.schematic_edit_read_only();
    if !editable {
        // A value nobody set reads faint, as its empty field shows it where
        // the document can be edited, never in an authored value's ink.
        let value = field_value(component, &field);
        let faint = crate::ui::tokens::Tokens::get(ui.ctx()).color.text_faint;
        match (value.is_empty(), captioned) {
            (false, true) => {
                property_row_captioned(ui, label, &value, caption);
            }
            (false, false) => {
                property_row(ui, label, &value);
            }
            (true, true) => {
                crate::workbench::design_system::property_row_captioned_default(
                    ui, label, hint, caption,
                );
            }
            (true, false) => {
                crate::workbench::design_system::property_row_toned(ui, label, hint, faint);
            }
        }
        return (None, false);
    }

    let mut buffer = cx
        .wb
        .inline_edit
        .buffer_for(component.id, &field)
        .map_or_else(|| field_value(component, &field), str::to_owned);
    let rejection = cx
        .wb
        .inline_edit
        .error_for(component.id, &field)
        .map(str::to_owned);
    let cancel = cx.wb.inline_edit.session().is_some_and(|session| {
        session.expected.id == component.id
            && session.field == field
            && session.widget.is_some_and(|widget| {
                ui.memory(|memory| memory.has_focus(widget) || memory.had_focus_last_frame(widget))
            })
    }) && ui.input(|input| input.key_pressed(egui::Key::Escape));

    let (response, acted) = ui
        .push_id((component.id, &field), |ui| {
            if let Some((action, note, empty)) = action {
                // An empty field says what its emptiness means; a filled one
                // states its note after the value instead.
                let invalid = rejection.is_some();
                let (response, action) = match empty {
                    EmptyValue::Default(default) if buffer.is_empty() => {
                        crate::workbench::design_system::property_row_input_action_with_default(
                            ui,
                            label,
                            &mut buffer,
                            default,
                            invalid,
                            action,
                        )
                    }
                    EmptyValue::Prompt(prompt) if buffer.is_empty() => {
                        crate::workbench::design_system::property_row_input_action_with_hint(
                            ui,
                            label,
                            &mut buffer,
                            prompt,
                            invalid,
                            action,
                        )
                    }
                    _ => crate::workbench::design_system::property_row_input_action_noted(
                        ui,
                        label,
                        &mut buffer,
                        note,
                        invalid,
                        action,
                    ),
                };
                (response, action.clicked())
            } else if let Some((look, reset)) = module {
                let shown = crate::workbench::design_system::property_row_input_parameter(
                    ui,
                    label,
                    &mut buffer,
                    crate::workbench::design_system::ParameterRow {
                        invalid: rejection.is_some(),
                        ..look
                    },
                );
                *reset = shown.reset;
                (shown.field, false)
            } else if captioned {
                let response = property_row_input_captioned(
                    ui,
                    label,
                    &mut buffer,
                    hint,
                    rejection.is_some(),
                    caption,
                );
                (response, false)
            } else {
                let response =
                    property_row_input_with_hint(ui, label, &mut buffer, hint, rejection.is_some());
                (response, false)
            }
        })
        .inner;
    // The field's own menu row, taken as the row's action.
    let acted = acted
        || menu.is_some_and(|row| {
            let mut taken = false;
            crate::ui::widgets::context_menu_popup(&response).show(|ui| {
                if ui.button(row).clicked() {
                    taken = true;
                    ui.close();
                }
            });
            taken
        });
    // A resistor, capacitor or inductor's value steps along the project's
    // series from the keyboard and the wheel, as typing it would.
    let stepped = matches!(field, InlineEditField::Value)
        && crate::schematic::view::standard_value_snap::takes_standard_value(component.kind)
        && rspice_schematic_editor::property_values::step_standard_value(
            ui,
            response.id,
            cx.model.workspace.content.standard_value_series,
            &mut buffer,
        );
    if cancel {
        cx.wb.inline_edit.end();
        ui.input_mut(|input| {
            input.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
        });
        response.surrender_focus();
        return (None, acted);
    }
    if response.gained_focus() || response.changed() || stepped {
        let opened = !cx.wb.inline_edit.is_editing(component.id, &field);
        if !begin_edit(cx, component.id, field.clone()) {
            restore_edit_focus(ui.ctx(), cx);
            return (None, acted);
        }
        if opened {
            undo_from(ui.ctx(), response.id, &field_value(component, &field));
        }
        cx.wb.inline_edit.set_widget(response.id);
        if response.changed() || stepped {
            update_edit(cx, buffer);
        }
    }
    // Enter on refused text keeps the reader in the field; moving on to
    // another field or the canvas sets it aside, outlined with its reason,
    // so what is typed next lands where it was typed.
    if response.lost_focus() && cx.wb.inline_edit.is_editing(component.id, &field) {
        let entered = ui.input(|input| input.key_pressed(egui::Key::Enter));
        let left = if entered {
            commit_inline_session(cx.model, cx.wb).is_ok()
        } else {
            leave_inline_field(cx.model, cx.wb)
        };
        if !left {
            restore_edit_focus(ui.ctx(), cx);
        }
    }
    let rejection = cx
        .wb
        .inline_edit
        .error_for(component.id, &field)
        .map(str::to_owned);
    if let Some(reason) = rejection.as_deref() {
        // The module's own account of the parameter stays; the error joins it.
        let description = match caption.description.filter(|text| !text.is_empty()) {
            Some(description) => format!("{description} {reason}"),
            None => reason.to_owned(),
        };
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_description(description);
            node.set_invalid(egui::accesskit::Invalid::True);
        });
    }
    (rejection, acted)
}

/// Start the field `id`'s own Undo at `held`, the value the design holds as
/// its edit opens: a field's Cmd+Z takes back what was typed since and
/// stops there, never reaching a value from before the last one entered.
fn undo_from(ctx: &egui::Context, id: egui::Id, held: &str) {
    let Some(mut state) = egui::TextEdit::load_state(ctx, id) else {
        return;
    };
    state.clear_undoer();
    let mut undoer = state.undoer();
    let end = egui::text::CCursor::new(held.chars().count());
    undoer.add_undo(&(egui::text::CCursorRange::one(end), held.to_owned()));
    state.set_undoer(undoer);
    state.store(ctx, id);
}

/// What a net's off-sheet connectors declare, for the identity section: the
/// direction, and the pages its partners stand on, as the canvas letters
/// them beside each connector.
pub(super) struct OffSheetDeclaration {
    pub(super) direction: String,
    /// In page order.
    pub(super) partners: Vec<OffSheetPartnerPage>,
}

/// A page a net's off-sheet connectors continue on, and the first of them
/// standing there, which following the page brings forward.
pub(super) struct OffSheetPartnerPage {
    pub(super) page: u32,
    pub(super) sheet: crate::state::SheetId,
    pub(super) connector: u64,
    pub(super) at: crate::state::Point,
}

/// `None` for a net no off-sheet connector names, which is why its rows are
/// absent rather than filled with "not applicable".
pub(super) fn off_sheet_declaration(model: &Model, name: &str) -> Option<OffSheetDeclaration> {
    // Net names are not case-sensitive under either naming policy: the
    // extraction joins `Out` and `out`, so their connectors are one net's.
    let same_name = |candidate: &str| candidate.eq_ignore_ascii_case(name);
    let connectors: Vec<&crate::state::NetLabel> = model
        .schematic
        .document()
        .net_labels
        .iter()
        .filter(|label| label.kind.off_sheet_direction().is_some() && same_name(&label.name))
        .collect();
    if connectors.is_empty() {
        return None;
    }

    // Declared in the product's canonical order, so two connectors that
    // disagree read the same way whichever was drawn first.
    let direction = crate::state::NetLabelKind::DIRECTIONS
        .into_iter()
        .filter(|direction| {
            connectors
                .iter()
                .any(|label| label.kind.off_sheet_direction() == Some(*direction))
        })
        .map(crate::state::NetLabelKind::direction_label)
        .collect::<Vec<_>>()
        .join(", ");

    let key = model.workspace.content.active_schematic_reference().key();
    let catalog = model
        .workspace
        .content
        .design_management
        .sheet_catalog(&key);
    let active_sheet = catalog.and_then(|catalog| catalog.active_sheet_id());
    let mut partners: Vec<OffSheetPartnerPage> = Vec::new();
    if let Some(catalog) = catalog {
        for label in &connectors {
            let Some(sheet) = model
                .workspace
                .content
                .design_management
                .sheet_for_object_or_active(&key, label.id)
            else {
                continue;
            };
            if Some(sheet) == active_sheet {
                continue;
            }
            if let Some((page, _)) = catalog.page_number_and_count(sheet)
                && partners.iter().all(|partner| partner.page != page)
            {
                partners.push(OffSheetPartnerPage {
                    page,
                    sheet,
                    connector: label.id,
                    at: label.pos,
                });
            }
        }
    }
    partners.sort_unstable_by_key(|partner| partner.page);

    Some(OffSheetDeclaration {
        direction,
        partners,
    })
}

/// How far a net's name reaches, as the net panel's Scope row states it.
///
/// Read from what the design declares: a port, the ground, a supply symbol
/// (whose rail joins every sheet and cell, and which the deck writes as
/// `.GLOBAL`), a `!` name, an off-sheet connector, or a name, which joins the
/// same name on every sheet of the cell view. Only an unnamed net, or a name
/// on a view of one sheet, stays on its sheet.
pub(super) fn net_scope(model: &Model, net: &DesignNet, off_sheet: bool) -> String {
    if let Some(direction) = net.port {
        return format!("interface port · {}", direction.keyword());
    }
    match net.class {
        NetClass::Ground => "global reference".to_owned(),
        NetClass::Supply => "global (supply rail)".to_owned(),
        NetClass::Signal if net.name.ends_with('!') => "global".to_owned(),
        NetClass::Signal if off_sheet => "cell view (off-sheet)".to_owned(),
        NetClass::Signal if net.authored_name && model.multi_sheet_catalog().is_some() => {
            "cell view".to_owned()
        }
        NetClass::Signal => "sheet-local".to_owned(),
    }
}

pub fn net_panel(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>, name: &str, nets: &[DesignNet]) {
    let Some(net) = nets.iter().find(|net| net.name.eq_ignore_ascii_case(name)) else {
        // The conductor resolved to a net connectivity no longer reports.
        // Fall back to the sheet rather than narrate a phantom object.
        cx.state.inspector_yields_to_sheet = true;
        return;
    };
    let class = net.class;
    let domain = net.domain;
    let net_name = net.name.clone();
    let terminals = net.terminals.clone();
    let off_sheet = off_sheet_declaration(cx.model, &net_name);
    let scope = net_scope(cx.model, net, off_sheet.is_some());

    // What a run publishes for this net, by its kind: a logic net has no
    // voltage to plot, and a net with a converter on it has both sides.
    let probes = if class == NetClass::Ground {
        &[][..]
    } else {
        domain.probe_accessors()
    };
    let connected: Vec<u64> = terminals
        .iter()
        .map(|terminal| terminal.component_id)
        .collect();
    let action = net_title(ui, cx, &net_name, probes, !connected.is_empty());

    // One label column down the whole panel, at the x a part's panel puts
    // it, so selecting a net after a part moves no field.
    let labels = super::inspector_label_width(ui, std::iter::empty());
    crate::workbench::design_system::label_column(ui, labels, |ui| {
        // The net's own rows stand under the title band with no heading.
        // Its scope and kind are words, set in the interface face.
        section_block_gap(ui);
        crate::workbench::design_system::property_row_words(ui, "Scope", &scope);
        crate::workbench::design_system::property_row_words(ui, "Discipline", &net.kind_label());
        if let Some(declaration) = &off_sheet {
            property_row(
                ui,
                "Direction",
                &format!("Off-sheet \u{b7} {}", declaration.direction),
            );
            if declaration.partners.is_empty() {
                property_row(ui, "Partners", "none \u{2014} no partner on another sheet");
            } else {
                let links = declaration
                    .partners
                    .iter()
                    .map(|partner| {
                        (
                            format!("p{}", partner.page),
                            format!("Show the connector on page {}", partner.page),
                        )
                    })
                    .collect::<Vec<_>>();
                if let Some(index) =
                    crate::workbench::design_system::property_row_links(ui, "Partners", &links)
                {
                    let partner = &declaration.partners[index];
                    crate::schematic::view::off_sheet_follow::show_partner(
                        cx.state.navigation_parts(cx.model, cx.wb, cx.runs),
                        partner.sheet,
                        partner.connector,
                        partner.at,
                    );
                }
            }
        }
        super::annotation::net_label_rows(ui, cx);

        // The pins on the net, one row each: the pin as the canvas names it,
        // and the part it belongs to, by its kind and value. A press selects
        // the part.
        section_header(
            ui,
            "Connected terminals",
            Some(&terminals.len().to_string()),
        );
        if terminals.is_empty() {
            muted_inspector_copy(ui, "No pins on this net.");
        } else {
            connected_terminals_table(ui, cx, &terminals);
        }

        // The node voltage the active run solved for this net, when it
        // solved one; with none the section is absent.
        if let Some(annotation) = net_operating_point(cx.model, &net_name) {
            if annotation.current {
                section_header(ui, "Operating point", None);
            } else {
                section_header_explained(
                    ui,
                    "Operating point",
                    "stale, rerun",
                    &format!(
                        "Run {} solved an earlier version of this schematic.",
                        annotation.run_id
                    ),
                );
            }
            property_row(
                ui,
                "Node voltage",
                &crate::workbench::docks::inspector::compact_readout(
                    annotation.voltage,
                    &annotation.unit,
                ),
            );
        }

        // Only this net's own findings, and only from a check of the drawing
        // as it stands. A clean or unchecked net is the normal state.
        let findings =
            current_findings(cx.model, |violation| violation_targets_net(violation, net));
        let collisions = if checks_current(cx.model) {
            net_name_collision_count(cx.model, net)
        } else {
            0
        };
        if !findings.is_empty() || collisions > 0 {
            section_header(ui, "Checks", None);
            if !findings.is_empty() {
                property_row_problem(
                    ui,
                    "Connectivity",
                    &count_label(findings.len(), "finding"),
                    findings_problem(&findings),
                );
            }
            if collisions > 0 {
                property_row_problem(
                    ui,
                    "Name collisions",
                    &count_label(collisions, "conflicting name"),
                    Some(Problem::Failure),
                );
            }
        }
    });

    if let Some(action) = action {
        take_net_action(cx, &net_name, &connected, action);
    }
}

/// The pins on a net as a table: each pin as the canvas names it ("VDD +"),
/// and the part it belongs to by its kind and value ("Voltage Source ·
/// 3.3 V"). A press on a row selects that part.
fn connected_terminals_table(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    terminals: &[rspice_design::connectivity::summary::NetTerminal],
) {
    use rspice_ui_kit::widgets::table::{CELL_PAD, Cell, Column, DataTable, TableState};
    // The parts start where a form's fields start, so the table and the rows
    // above it read down one edge.
    let terminal_width =
        (crate::workbench::design_system::field_text_offset(ui) - CELL_PAD).max(NET_TERMINAL_MIN_W);
    let columns = [
        Column::words("Terminal", terminal_width).unsortable(),
        Column::name("Part", 0.0).unsortable(),
    ];
    let rows = terminals
        .iter()
        .map(|terminal| {
            let part = cx
                .model
                .schematic
                .document()
                .components
                .iter()
                .find(|component| component.id == terminal.component_id)
                .map_or_else(Cell::empty, |component| {
                    Cell::runs(part_summary(cx.state, component))
                });
            vec![
                Cell::text(format!(
                    "{} {}",
                    terminal.reference,
                    pin_as_drawn(&terminal.pin)
                ))
                .hint(format!("Select {} on the sheet", terminal.reference)),
                part,
            ]
        })
        .collect::<Vec<_>>();
    // A press picks a part, not a row: the table keeps no selection of its
    // own between frames.
    let mut state = TableState::default();
    let response = DataTable::new("design-inspector-net-terminals", &columns, rows.len())
        .state(&mut state)
        .standard_rows()
        .without_head_rules()
        .show(ui, |index| rows[index].clone());
    if let Some(terminal) = response.clicked.and_then(|index| terminals.get(index)) {
        select_component(cx, terminal.component_id);
    }
}

/// The narrowest the Terminal column is drawn, for a panel too narrow to
/// align its parts with the form's fields.
const NET_TERMINAL_MIN_W: f32 = 64.0;

/// A part by its kind and value, for a row that names it beside one of its
/// pins: "Resistor · 100 kΩ", "Voltage Source · 3.3 V", "NMOS · nch", by
/// [`component_title_kind`] and [`part_value`]. A cell instance is its cell
/// alone.
pub fn part_summary(
    design: &DesignState,
    component: &Component,
) -> Vec<rspice_ui_kit::widgets::table::TextRun> {
    use rspice_ui_kit::widgets::table::TextRun;
    let kind = component_title_kind(component);
    let value = part_value(design, component);
    if value.is_empty() || component.kind == ComponentType::CellInstance {
        return vec![TextRun::Value(kind)];
    }
    vec![
        TextRun::Value(kind),
        TextRun::Muted(" \u{b7} ".to_owned()),
        TextRun::Value(value),
    ]
}

/// A part's value in its unit, to four significant figures, when it is a
/// number ("100 kΩ", "3.3 V"), and as written otherwise ("nch"). A function
/// source reads as its function on one line ("PULSE 0 → 5 V"): its value
/// alone is only the level it starts at. An S-parameter block reads as its
/// file.
pub fn part_value(design: &DesignState, component: &Component) -> String {
    if let Some(line) = rspice_design::schematic::value_label::source_function_line(component) {
        return line;
    }
    if let Some(file) = rspice_design::schematic::nport_catalog::placed_file_name(component) {
        return file;
    }
    let value = component.value.trim();
    let unit = design
        .property_registry
        .get(component.kind)
        .and_then(|sheet| {
            sheet.get(crate::properties::property_bridge::get_primary_property_name(component.kind))
        })
        .and_then(|definition| definition.unit.clone())
        .unwrap_or_default();
    match rspice_vocabulary::quantity::parse_engineering_value(value) {
        Ok(number) if !unit.is_empty() => {
            crate::workbench::docks::inspector::compact_readout(number, &unit)
        }
        _ => value.to_owned(),
    }
}

/// What the net panel's title band can do for its net.
enum NetAction {
    /// Put a trace of the net on the plot, or take it off.
    Plot(char),
    /// Save the net's voltage on every run, or stop saving it.
    Keep,
    /// Select every instance with a pin on the net.
    SelectConnected,
}

/// The net's title band: its name, with a bordered button for each trace the
/// run publishes for it, the voltage's showing whether it is on the plot, and
/// the net's further actions in the menu beside them. Returns the action
/// taken.
fn net_title(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    net_name: &str,
    probes: &[char],
    has_connected: bool,
) -> Option<NetAction> {
    let plotted = probes.contains(&'V')
        && crate::schematic::view::probe_trace_plotted(
            cx.model,
            cx.peers.results(),
            net_name,
            &format!("V({net_name})"),
        );
    let voltage = format!("V({net_name})");
    let keeps = probes.contains(&'V') && !cx.model.schematic_edit_read_only();
    let kept = keeps && crate::schematic::view::probe_is_kept(cx.model, net_name, &voltage);
    let mut routes: Vec<(String, NetAction, Option<String>)> = Vec::new();
    // Keeping a voltage saves it on every run, with a flag on the net that
    // says so; looking at it saves nothing. A net it would keep nothing for
    // has the row greyed, saying why; one already kept can always stop.
    if keeps {
        let (label, refusal) = if kept {
            (format!("Stop keeping {voltage}"), None)
        } else {
            (
                format!("Keep {voltage} on every run"),
                crate::schematic::view::net_keep_refusal(cx.model, cx.state, net_name, &voltage),
            )
        };
        routes.push((label, NetAction::Keep, refusal));
    }
    if has_connected {
        routes.push((
            "Select connected instances".to_owned(),
            NetAction::SelectConnected,
            None,
        ));
    }
    // Each trace the run publishes for the net is a button, V first; the
    // voltage's button is filled while that trace is on the plot. The band
    // names the net, so the button says only the quantity; read out, it
    // names the trace ("Plot V(vdd)").
    let spoken = probes
        .iter()
        .map(|quantity| format!("Plot {quantity}({net_name})"))
        .collect::<Vec<_>>();
    // A trace there is nothing to plot of is greyed, saying why: a drawing
    // outside the design the test simulates, a net with no run shown and no
    // test to save it, or an event net the active run holds no history of.
    let mut buttons = probes
        .iter()
        .zip(&spoken)
        .map(|(&quantity, spoken)| {
            let refusal = if quantity == 'V' {
                crate::schematic::view::net_plot_refusal(cx.model, net_name, &voltage)
            } else {
                event_net_refusal(cx.model, net_name, quantity)
            };
            Button::new(match quantity {
                'V' => "Plot V",
                'D' => "Plot D",
                'E' => "Plot E",
                _ => "Plot",
            })
            .icon(Icon::Results)
            .selected(quantity == 'V' && plotted)
            .accessible_label(spoken)
            .unavailable(refusal)
        })
        .collect::<Vec<_>>();
    if !routes.is_empty() {
        buttons.push(crate::workbench::design_system::title_menu_button());
    }
    let pressed = object_title_with(ui, net_name, Some("Net"), None, buttons);
    let mut taken = None;
    for (&quantity, response) in probes.iter().zip(&pressed) {
        let display = format!("{quantity}({net_name})");
        let hover = if quantity == 'V' && plotted {
            format!("{display} is on the plot. Press to take it off.")
        } else {
            format!("Plot {display} from the active run")
        };
        if response.clone().on_hover_text(hover).clicked() {
            taken = Some(NetAction::Plot(quantity));
        }
    }
    if let Some(more) = pressed.get(probes.len()) {
        let rows = routes
            .iter()
            .map(|(label, _, refusal)| (label.as_str(), refusal.as_deref()))
            .collect::<Vec<_>>();
        if let Some(index) = crate::workbench::design_system::title_menu(more, &rows) {
            taken = routes.into_iter().nth(index).map(|(_, action, _)| action);
        }
    }
    taken
}

fn take_net_action(
    cx: &mut Cx<'_, DesignFeature>,
    net_name: &str,
    connected: &[u64],
    action: NetAction,
) {
    match action {
        NetAction::Plot(quantity) if quantity != 'V' => plot_event_net(cx, net_name, quantity),
        NetAction::Plot(quantity) => {
            let display = format!("{quantity}({net_name})");
            let configuration_changed = crate::schematic::view::toggle_probe_with_feedback(
                &mut crate::schematic::view::canvas_parts_in(cx),
                net_name,
                &display,
            );
            if configuration_changed {
                rspice_app_runs::workbench::preflight::invalidate(
                    &mut cx.runs.preflight,
                    &mut *cx.handles.run_controller,
                );
            }
        }
        NetAction::Keep => {
            let display = format!("V({net_name})");
            if crate::schematic::view::toggle_kept_net_with_feedback(
                &mut crate::schematic::view::canvas_parts_in(cx),
                net_name,
                &display,
            ) {
                rspice_app_runs::workbench::preflight::invalidate(
                    &mut cx.runs.preflight,
                    &mut *cx.handles.run_controller,
                );
            }
        }
        NetAction::SelectConnected => {
            cx.model.schematic.session.editor.selection.clear();
            cx.model.schematic.session.editor.net_highlight.clear();
            for id in connected {
                cx.model
                    .schematic
                    .session
                    .editor
                    .selection
                    .select_component(*id);
            }
        }
    }
}

/// Put the event trace `quantity` (`D` or `E`) of net `name` on the waveform
/// viewer, from the active run. An event net needs no saved output: a
/// transient run records the history of every one, so the only net it can
/// lack is one no transient has reached yet.
pub fn plot_event_net(cx: &mut Cx<'_, DesignFeature>, name: &str, quantity: char) {
    use crate::workbench::framework::requests::ShowWaveforms;
    use rspice_results::result_presentation::{
        AnalysisPresentationKey, SourceWaveformPresentationKey,
    };
    if let Some(refusal) = event_net_refusal(cx.model, name, quantity) {
        cx.wb.prompt_warning(refusal);
        return;
    }
    let Some(engine) = net_engine_name(cx.model, name) else {
        return;
    };
    let found = cx.model.simulation.active_run().and_then(|run| {
        run.analyses
            .iter()
            .enumerate()
            .find_map(|(index, analysis)| {
                let recorded = recorded_event_net(analysis, quantity, &engine)?;
                let shown = analysis
                    .waveforms
                    .iter()
                    .find(|waveform| waveform.name == recorded)
                    .is_some_and(|waveform| waveform.visible);
                let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
                Some((
                    index,
                    SourceWaveformPresentationKey::new(key, recorded),
                    shown,
                ))
            })
    });
    let Some((index, key, shown)) = found else {
        return;
    };
    if !cx.model.simulation.select_analysis(index) {
        return;
    }
    // Raised before the viewer's command and taken after it, as every
    // hand-off into the waveform viewer is.
    cx.wb.outbox.push(ShowWaveforms {
        visibility: vec![(key, shown)],
        selected: None,
    });
    cx.execute(ids::RESULT_WAVEFORMS);
}

/// Why Plot D or Plot E (`quantity`) of net `name` has nothing to plot: the
/// net has no name the engine can be asked for, or the active run holds no
/// history of it. Nothing changes here: the net's button is greyed with it.
fn event_net_refusal(model: &Model, name: &str, quantity: char) -> Option<String> {
    let display = format!("{quantity}({name})");
    let Some(engine) = net_engine_name(model, name) else {
        return Some(format!(
            "{display} has no name the engine can be asked for."
        ));
    };
    let recorded = model.simulation.active_run().is_some_and(|run| {
        run.analyses
            .iter()
            .any(|analysis| recorded_event_net(analysis, quantity, &engine).is_some())
    });
    (!recorded)
        .then(|| format!("{display} has no history in the active run; a transient run records it."))
}

/// The name `analysis` keeps the event trace `quantity` of node `engine`
/// under: its column's when it has one, else its event history's, spelled as
/// the run spelled the node.
fn recorded_event_net(
    analysis: &crate::state::AnalysisResult,
    quantity: char,
    engine: &str,
) -> Option<String> {
    let wrapped = format!("{quantity}({engine})");
    if let Some(column) = analysis
        .waveforms
        .iter()
        .find(|waveform| waveform.name.eq_ignore_ascii_case(&wrapped))
    {
        return Some(column.name.clone());
    }
    let Some(AnalysisResultPayload::TransientEvents {
        digital_traces,
        real_traces,
        ..
    }) = analysis.result_payload.as_ref()
    else {
        return None;
    };
    let node = if quantity == 'D' {
        digital_traces
            .iter()
            .map(|trace| trace.node_name.as_str())
            .find(|node| node.eq_ignore_ascii_case(engine))
    } else {
        real_traces
            .iter()
            .map(|trace| trace.node_name.as_str())
            .find(|node| node.eq_ignore_ascii_case(engine))
    }?;
    Some(format!("{quantity}({node})"))
}

pub(super) struct NetAnnotation {
    run_id: u64,
    voltage: f64,
    unit: String,
    current: bool,
}

/// The engine's name for net `name` at the occurrence being edited: the bare
/// name on the top sheet, the dotted instance path below it. The run names
/// every node that way, so a bare name below the root would read a node of
/// the top sheet.
pub(super) fn net_engine_name(model: &Model, name: &str) -> Option<String> {
    model
        .workspace
        .content
        .occurrence_path()
        .engine_name_for(name)
        .ok()
}

/// The selected run's DC node voltage for a net. A run of an earlier
/// drawing is still read, and says it is stale.
pub(super) fn net_operating_point(model: &Model, net: &str) -> Option<NetAnnotation> {
    let bare = net_engine_name(model, net)?;
    let wrapped = format!("v({bare})");
    let current = active_run_matches_design(model);
    model.simulation.active_run().and_then(|run| {
        run.analyses.iter().find_map(|analysis| {
            analysis.dc_op.as_ref().and_then(|op| {
                op.node_voltages
                    .iter()
                    .find(|value| {
                        let name = value.name.to_ascii_lowercase();
                        name == wrapped || name == bare
                    })
                    .map(|value| NetAnnotation {
                        run_id: run.id,
                        voltage: value.value,
                        unit: value.unit.clone(),
                        current,
                    })
            })
        })
    })
}

pub(super) fn active_run_matches_design(model: &Model) -> bool {
    let Some(run) = model.simulation.active_run() else {
        return false;
    };
    run.prepared_receipt().is_some_and(|receipt| {
        receipt.project_revision() == model.workspace.content.project.revision()
    }) && model.result_mapping_is_current()
        && !model.veriloga_changed_since_shown_run()
}

pub(super) fn violation_targets_net(violation: &DrcViolation, net: &DesignNet) -> bool {
    use rspice_design::drc::DrcViolationType;

    if !matches!(
        violation.violation_type,
        // Every unattached-terminal finding is listed, so the family stays
        // complete when one of them is located somewhere a net can claim.
        DrcViolationType::FloatingNode
            | DrcViolationType::UnconnectedPin
            | DrcViolationType::UndrivenInput
            | DrcViolationType::UnloadedOutput
            | DrcViolationType::OrphanNetLabel
            | DrcViolationType::DanglingWire
            | DrcViolationType::ShortedOutputs
            | DrcViolationType::SourceToSource
            | DrcViolationType::InvalidName
    ) {
        return false;
    }
    match &violation.location {
        DrcLocation::Node { net_name, .. } | DrcLocation::NetLabel { name: net_name } => {
            net_name.eq_ignore_ascii_case(&net.name)
        }
        DrcLocation::Wire { id } => net.wire_ids.contains(id),
        DrcLocation::Component { id, .. } => {
            net.terminals
                .iter()
                .any(|terminal| terminal.component_id == *id)
                && violation.related_items().iter().any(|item| {
                    item.eq_ignore_ascii_case(&net.name)
                        || net
                            .terminals
                            .iter()
                            .any(|terminal| item.eq_ignore_ascii_case(&terminal.reference))
                })
        }
        // An unattached terminal is, by definition, on no net: the component
        // that owns it may well stand on this one through its other pins, and
        // that is not what the finding is about. This arm is why the component
        // arm above no longer has to exclude an open-pin finding — such a
        // finding is never located on a component any more.
        DrcLocation::Terminal { .. } => false,
        // A finding inside an instantiated cellview belongs to that cellview's
        // nets, not to this one's.
        DrcLocation::InsideInstance { .. } | DrcLocation::CellView { .. } => false,
        DrcLocation::Point { .. }
        | DrcLocation::Bus { .. }
        | DrcLocation::BusTap { .. }
        | DrcLocation::Global
        | DrcLocation::SymbolPin { .. } => violation
            .related_items()
            .iter()
            .any(|item| item.eq_ignore_ascii_case(&net.name)),
    }
}

pub(super) fn net_name_collision_count(model: &Model, net: &DesignNet) -> usize {
    // Which labels stand on this net is the one extraction's answer, so the
    // collision count describes the node the deck emits.
    let connectivity = extract(&model.schematic, None);
    let wire_ids = net
        .wire_ids
        .iter()
        .copied()
        .collect::<std::collections::HashSet<_>>();
    let mut names = model
        .schematic
        .document()
        .net_labels
        .iter()
        .filter(|label| {
            if wire_ids.is_empty() {
                return label.name.eq_ignore_ascii_case(&net.name);
            }
            connectivity
                .net_at(label.pos)
                .is_some_and(|extracted| extracted.wires.iter().any(|id| wire_ids.contains(id)))
        })
        .map(|label| normalized_net_name(&label.name))
        .collect::<std::collections::HashSet<_>>();
    for terminal in &net.terminals {
        if let Some(port) = model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == terminal.component_id)
            .and_then(Component::port_spec)
        {
            names.insert(normalized_net_name(&port.name));
        }
    }
    names.insert(normalized_net_name(&net.name));
    names.len().saturating_sub(1)
}

/// The spelling two names share when they are one net. Connectivity folds
/// case under both naming policies (the policy only limits which characters
/// a name may use), so this does too.
pub(super) fn normalized_net_name(name: &str) -> String {
    name.to_ascii_lowercase()
}

pub(super) fn select_component(cx: &mut Cx<'_, DesignFeature>, id: u64) {
    let position = cx
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .map(|component| component.pos);
    cx.model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(id);
    cx.model.schematic.session.editor.net_highlight.clear();
    cx.model.schematic.session.editor.center_request = position;
}

/// Select every conductor of a net and highlight it — the same transaction
/// the navigator's net rows commit.
pub(super) fn select_net(cx: &mut Cx<'_, DesignFeature>, net: &DesignNet) {
    cx.model.schematic.session.editor.selection.clear();
    for wire in &net.wire_ids {
        cx.model
            .schematic
            .session
            .editor
            .selection
            .select_wire(*wire);
    }
    if net.wire_ids.is_empty() {
        for component_id in net.terminals.iter().map(|terminal| terminal.component_id) {
            cx.model
                .schematic
                .session
                .editor
                .selection
                .select_component(component_id);
        }
    }
    cx.model
        .schematic
        .session
        .editor
        .net_highlight
        .highlight_named_wires(&net.name, net.wire_ids.iter().copied().collect());
}

// =============================================================================
