//! Typed value editors for registry rows — mono inputs for numbers,
//! strings, and expressions; chips for small enums; checks for booleans.
//!
//! Every editor takes the width of its grid cell and stands exactly one
//! control track tall, so the fields after a boolean or a small enum stay on
//! the rows of the mono inputs beside it.

use egui::{Sense, Ui, pos2, vec2};

use rspice_design::properties::value::{
    parse_expression_source, parse_number_source, property_quantity_kind,
};
use rspice_design::schematic::component::{Component, UnchosenModel};
use rspice_design::schematic::component_type::ComponentType;
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::{self, Tokens};
use rspice_ui_kit::widgets::{
    EmptyStandIn, chip, mono_input_standing_in, mono_input_with_hint, select_mono_with_response,
    select_with_response,
};
use rspice_vocabulary::property::{DisplayMode, PropertyDefinition, PropertyType, PropertyValue};
use rspice_vocabulary::quantity::{
    ESeries, QuantityInputKind, QuantityPresentationPolicy, UiNumberLocale,
    format_engineering_value,
};

/// The engineering spelling of a value written in resistor code, where the
/// scale letter stands in the decimal point (IEC 60062): `4k7` is `4.7k`,
/// `1R5` is `1.5`, `2M2` is `2.2Meg`, `6n8` is `6.8n`. `None` for any other
/// text, so `1N4148`, `10k` and `1.5k` are left to the ordinary parser.
///
/// A value field reads this spelling when a value is committed; the number
/// parser itself does not, so the deck, the plan and a measurement never
/// take `4k7` for a number.
pub fn resistor_code_spelling(text: &str) -> Option<String> {
    let text = text.trim();
    let (index, letter) = text.char_indices().find(|(_, c)| !c.is_ascii_digit())?;
    let whole = &text[..index];
    let fraction = &text[index + letter.len_utf8()..];
    if whole.is_empty() || fraction.is_empty() || !fraction.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let scale = match letter {
        'R' | 'r' => "",
        'p' => "p",
        'n' => "n",
        'u' | '\u{b5}' | '\u{3bc}' => "u",
        'm' => "m",
        'k' | 'K' => "k",
        'M' => "Meg",
        'G' => "G",
        'T' => "T",
        _ => return None,
    };
    Some(format!("{whole}.{fraction}{scale}"))
}

/// `parse` over `text`, or over its resistor-code spelling when `text` is
/// written that way and does not parse as it stands. The first error is the
/// one reported.
pub fn read_resistor_code<T>(
    text: &str,
    parse: impl Fn(&str) -> Result<T, String>,
) -> Result<T, String> {
    parse(text).or_else(|error| {
        resistor_code_spelling(text)
            .and_then(|spelled| parse(&spelled).ok())
            .ok_or(error)
    })
}

/// Step a focused value field's text to the next standard value of `series`:
/// Up and Down step up and down, and so does the wheel while the pointer is
/// over the field. Returns whether the text moved.
///
/// The wheel over a focused field belongs to the field, so the panel behind
/// it does not scroll as the value steps. A text with no neighbour in the
/// series, such as an expression or a parameter, is left as it is.
pub fn step_standard_value(
    ui: &mut Ui,
    field: egui::Id,
    series: ESeries,
    text: &mut String,
) -> bool {
    if !ui.memory(|memory| memory.has_focus(field)) {
        return false;
    }
    // The vertical arrows are the field's from the frame it takes the
    // keyboard, or egui's focus navigation would move to the next field.
    ui.memory_mut(|memory| {
        memory.set_focus_lock_filter(
            field,
            egui::EventFilter {
                tab: false,
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: false,
            },
        );
    });
    let over_field = ui
        .ctx()
        .read_response(field)
        .zip(ui.ctx().pointer_hover_pos())
        .is_some_and(|(response, pointer)| response.rect.contains(pointer));
    let (keys, notches) = ui.input_mut(|input| {
        let keys = i32::from(input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp))
            - i32::from(input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown));
        let mut notches = 0.0;
        if over_field {
            // Line and page notches step; a trackpad's continuous points are
            // too fine to count and are only kept from the panel.
            for event in &input.events {
                if let egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line | egui::MouseWheelUnit::Page,
                    delta,
                    ..
                } = event
                {
                    notches += delta.y;
                }
            }
            input.smooth_scroll_delta = egui::Vec2::ZERO;
        }
        (keys, notches)
    });
    let up = match (keys, notches) {
        (0, notches) if notches > 0.0 => true,
        (0, notches) if notches < 0.0 => false,
        (0, _) => return false,
        (keys, _) => keys > 0,
    };
    let Some(next) = series.step_text(text.trim(), up) else {
        return false;
    };
    *text = next;
    // The caret follows the value's end, as it does after typing.
    if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), field) {
        let end = egui::text::CCursor::new(text.chars().count());
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(end)));
        state.store(ui.ctx(), field);
    }
    true
}

/// Whether the editor's own text carries this property's unit.
///
/// The unit-safe parser reads these kinds by their unit, and refuses a bare
/// number for them when the reader requires units, so the unit is part of the
/// value's syntax rather than metadata about it. The well reads
/// the same predicate and states no unit beside such a value, so the unit is
/// presented exactly once.
pub fn unit_is_part_of_value_text(definition: &PropertyDefinition) -> bool {
    definition.prop_type == PropertyType::Number
        && matches!(
            definition.unit.as_deref(),
            Some("s" | "Hz" | "°" | "deg" | "rad" | "K" | "°C" | "°F")
        )
}

/// The unit a field states inside its well's trailing edge: the schema's,
/// unless the value's own text already carries it.
pub fn unit_beside_value(definition: &PropertyDefinition) -> Option<&str> {
    definition
        .unit
        .as_deref()
        .filter(|_| !unit_is_part_of_value_text(definition))
}

/// Append the unit the value's own syntax must carry, if any.
///
/// One owner for the suffix so the exact form and the engineering form the
/// editor offers can never disagree about it.
fn unit_suffixed(definition: &PropertyDefinition, magnitude: &str) -> String {
    match definition.unit.as_deref() {
        Some("s") => format!("{magnitude} s"),
        Some("Hz") => format!("{magnitude} Hz"),
        Some("°" | "deg") => format!("{magnitude} deg"),
        Some("rad") => format!("{magnitude} rad"),
        Some("K") => format!("{magnitude} K"),
        Some("°C") => format!("{magnitude} °C"),
        Some("°F") => format!("{magnitude} °F"),
        _ => magnitude.to_owned(),
    }
}

/// Build the retained editor source from the schema value without applying a
/// presentation-only precision limit. Quantity-aware fields receive an
/// explicit base unit so merely opening their tab cannot turn a valid stored
/// value into an invalid draft under the strict input policy.
pub fn numeric_source_text(definition: &PropertyDefinition, value: &PropertyValue) -> String {
    match value {
        PropertyValue::Number { value, .. } => unit_suffixed(definition, &value.to_string()),
        PropertyValue::Expression(expression) => expression.clone(),
        _ => value.display_string(),
    }
}

/// Typed edits, retained numeric text and focus identity from one field.
pub struct ValueEditorOutput {
    pub changed: Option<PropertyValue>,
    pub control_id: Option<egui::Id>,
    pub numeric_text: Option<String>,
    pub parse_error: Option<String>,
}

impl ValueEditorOutput {
    fn readonly() -> Self {
        Self {
            changed: None,
            control_id: None,
            numeric_text: None,
            parse_error: None,
        }
    }

    fn control(id: egui::Id, changed: Option<PropertyValue>) -> Self {
        Self {
            changed,
            control_id: Some(id),
            numeric_text: None,
            parse_error: None,
        }
    }

    fn numeric(
        id: egui::Id,
        changed: Option<PropertyValue>,
        text: String,
        parse_error: Option<String>,
    ) -> Self {
        Self {
            changed,
            control_id: Some(id),
            numeric_text: Some(text),
            parse_error,
        }
    }
}

/// What an empty model field says a device with no model runs.
pub const STANDARD_SPICE_DEFAULTS: &str = "SPICE defaults";

/// What an empty model field says where the device cannot run without one.
pub const CHOOSE_A_MODEL: &str = "Choose a model";

/// What the empty model field of `part` shows: the standard defaults its
/// family runs, or a prompt where it cannot run without a model of its own.
/// `None` for a part that takes no model, or names one.
pub fn empty_model_stand_in(part: &Component) -> Option<EmptyStandIn<'static>> {
    match part.unchosen_model()? {
        UnchosenModel::StandardDefaults(_) => Some(EmptyStandIn::Default(STANDARD_SPICE_DEFAULTS)),
        UnchosenModel::MustBeChosen(_) => Some(EmptyStandIn::Prompt(CHOOSE_A_MODEL)),
    }
}

/// Render the appropriate value editor for a property type, for `part` when
/// the form edits one.
///
/// An empty value shows `hint` in its place, faint: the value that applies
/// while the field is empty.
///
/// Returns typed edits, retained numeric text, parse errors and control identity.
#[expect(
    clippy::too_many_arguments,
    reason = "the field, its value and retained text, what stands in for an empty value, its width, the two number conventions and the part's kind"
)]
pub fn render_value_editor(
    ui: &mut Ui,
    def: &PropertyDefinition,
    current: &PropertyValue,
    numeric_text_draft: Option<&str>,
    hint: &str,
    width: f32,
    quantity_policy: QuantityPresentationPolicy,
    number_locale: UiNumberLocale,
    part: Option<&Component>,
) -> ValueEditorOutput {
    if def.read_only || def.display_mode == DisplayMode::Readonly {
        let t = Tokens::get(ui.ctx());
        // Readonly values still occupy a full control track: dropping to a
        // bare label would pull every field below them out of alignment.
        let (rect, _) = ui.allocate_exact_size(vec2(width, t.metrics.ctl_h), Sense::hover());
        if ui.is_rect_visible(rect) {
            let value = current.display_string();
            let (shown, tone) = if value.is_empty() {
                (hint.to_owned(), t.color.text_faint)
            } else {
                (value, t.color.text_dim)
            };
            ui.painter().text(
                pos2(rect.left() + 8.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                shown,
                theme::mono(tokens::FS_1, FontWeight::Regular),
                tone,
            );
        }
        return ValueEditorOutput::readonly();
    }

    match def.prop_type {
        PropertyType::Number => render_number_editor(
            ui,
            def,
            current,
            numeric_text_draft,
            hint,
            width,
            quantity_policy,
            number_locale,
        ),
        PropertyType::String => {
            // An empty model field says what the part runs without one, as
            // the inspector's does.
            let stand_in = part
                .filter(|_| def.name == "model")
                .and_then(empty_model_stand_in);
            render_string_editor(ui, def, current, hint, width, stand_in)
        }
        PropertyType::Expression => render_expression_editor(
            ui,
            def,
            current,
            numeric_text_draft,
            hint,
            width,
            quantity_policy,
            number_locale,
        ),
        PropertyType::Enum => {
            render_enum_editor(ui, def, current, width, part.map(|part| part.kind))
        }
        PropertyType::Boolean => render_boolean_editor(ui, def, current, width),
    }
}

/// Number editor with engineering notation and expression escape. Left
/// empty, a field that does not have to be set is unset.
#[expect(
    clippy::too_many_arguments,
    reason = "the field, its value and retained text, what stands in for an empty value, its width and the two number conventions"
)]
fn render_number_editor(
    ui: &mut Ui,
    def: &PropertyDefinition,
    current: &PropertyValue,
    retained_text: Option<&str>,
    hint: &str,
    width: f32,
    quantity_policy: QuantityPresentationPolicy,
    number_locale: UiNumberLocale,
) -> ValueEditorOutput {
    let text = retained_text
        .map(str::to_owned)
        .unwrap_or_else(|| editor_source_text(def, current, quantity_policy, number_locale));

    let mut new_text = text.clone();
    let response = mono_input_with_hint(
        ui,
        &def.display_name,
        &mut new_text,
        hint,
        width,
        unit_beside_value(def),
    );
    let parse = |text: &str| {
        if text.trim().is_empty() && !def.required {
            return Ok(PropertyValue::Expression(String::new()));
        }
        read_resistor_code(text, |text| {
            parse_number_source(def, text, quantity_policy, number_locale)
        })
    };

    if response.changed() && new_text != text {
        return match parse(&new_text) {
            Ok(value) => ValueEditorOutput::numeric(response.id, Some(value), new_text, None),
            Err(error) => ValueEditorOutput::numeric(response.id, None, new_text, Some(error)),
        };
    }

    let parse_error = parse(&new_text).err();
    ValueEditorOutput::numeric(response.id, None, new_text, parse_error)
}

/// String editor.
fn render_string_editor(
    ui: &mut Ui,
    def: &PropertyDefinition,
    current: &PropertyValue,
    hint: &str,
    width: f32,
    stand_in: Option<EmptyStandIn<'_>>,
) -> ValueEditorOutput {
    let text = match current {
        PropertyValue::String(s) => s.clone(),
        _ => current.display_string(),
    };

    let mut new_text = text.clone();
    let response = match stand_in {
        Some(stand_in) => {
            mono_input_standing_in(ui, &def.display_name, &mut new_text, width, stand_in)
        }
        None => mono_input_with_hint(ui, &def.display_name, &mut new_text, hint, width, None),
    };
    if response.changed() && new_text != text {
        return ValueEditorOutput::control(response.id, Some(PropertyValue::String(new_text)));
    }

    ValueEditorOutput::control(response.id, None)
}

/// Expression editor.
#[expect(
    clippy::too_many_arguments,
    reason = "the field, its value and retained text, what stands in for an empty value, its width and the two number conventions"
)]
fn render_expression_editor(
    ui: &mut Ui,
    def: &PropertyDefinition,
    current: &PropertyValue,
    retained_text: Option<&str>,
    hint: &str,
    width: f32,
    quantity_policy: QuantityPresentationPolicy,
    number_locale: UiNumberLocale,
) -> ValueEditorOutput {
    let text = retained_text
        .map(str::to_owned)
        .unwrap_or_else(|| editor_source_text(def, current, quantity_policy, number_locale));

    let mut new_text = text.clone();
    let response = mono_input_with_hint(
        ui,
        &def.display_name,
        &mut new_text,
        hint,
        width,
        unit_beside_value(def),
    );

    if response.changed() && new_text != text {
        return match read_resistor_code(&new_text, |text| {
            parse_expression_source(def, text, quantity_policy, number_locale)
        }) {
            Ok(value) => ValueEditorOutput::numeric(response.id, Some(value), new_text, None),
            Err(error) => ValueEditorOutput::numeric(response.id, None, new_text, Some(error)),
        };
    }

    let parse_error = read_resistor_code(&new_text, |text| {
        parse_expression_source(def, text, quantity_policy, number_locale)
    })
    .err();
    ValueEditorOutput::numeric(response.id, None, new_text, parse_error)
}

/// Editor text for a stored numeric value.
///
/// The editor offers a compact form such as `1ns` for `0.000000001 s`. The
/// text is also what a commit re-parses, and the
/// engineering formatter rounds. The candidate is therefore run back through
/// the real parser and used only when it reproduces the stored number bit for
/// bit; anything lossy keeps the exact decimal. Temperatures and angles are
/// left alone because SI prefixes are not idiomatic for them ("1m °C").
pub fn editor_source_text(
    def: &PropertyDefinition,
    value: &PropertyValue,
    quantity_policy: QuantityPresentationPolicy,
    number_locale: UiNumberLocale,
) -> String {
    let exact = numeric_source_text(def, value);
    let PropertyValue::Number { value: number, .. } = value else {
        return exact;
    };
    if !number.is_finite()
        || matches!(
            property_quantity_kind(def),
            QuantityInputKind::Temperature
                | QuantityInputKind::TemperatureDelta
                | QuantityInputKind::Angle
        )
    {
        return exact;
    }

    // The engineering prefix has to abut its unit — the parser reads `1ns`,
    // never `1n s`, because it strips the unit and then expects a bare prefix.
    let magnitude = format_engineering_value(*number);
    let candidate = match def.unit.as_deref() {
        Some("s") => format!("{magnitude}s"),
        Some("Hz") => format!("{magnitude}Hz"),
        _ => magnitude,
    };
    if candidate == exact {
        return exact;
    }
    match parse_number_source(def, &candidate, quantity_policy, number_locale) {
        Ok(PropertyValue::Number { value: parsed, .. }) if parsed.to_bits() == number.to_bits() => {
            candidate
        }
        _ => exact,
    }
}

/// Enum editor — chips while the whole option set fits the cell, the
/// design-system select once it does not. The symbol a part of `kind` is
/// drawn with names each drawing as the palette names the part it draws
/// ("Zener Diode"), and stores its key; a switch's initial state names each
/// state in a word. A choice of words is the select in the form's own type,
/// as the Function choice is a select.
fn render_enum_editor(
    ui: &mut Ui,
    def: &PropertyDefinition,
    current: &PropertyValue,
    width: f32,
    kind: Option<ComponentType>,
) -> ValueEditorOutput {
    let (selected, options) = match current {
        PropertyValue::Enum { selected, options } => (selected.clone(), options.clone()),
        _ => (current.display_string(), vec![current.display_string()]),
    };
    let skins = kind.filter(|kind| def.name == "symbol" && *kind != ComponentType::CellInstance);
    let states = def.name == "state";
    let named = |option: &String| match skins {
        Some(kind) => crate::part_kind_name(kind, Some(option)).into_owned(),
        None if states => initial_state_word(option).unwrap_or(option).to_owned(),
        None => option.clone(),
    };
    let labels = options.iter().map(named).collect::<Vec<_>>();
    let words = skins.is_some() || states;

    let mut new_selected = selected.clone();
    let control_id;

    if !states && chips_fit(ui, &labels, width) {
        let t = Tokens::get(ui.ctx());
        let mut first = None;
        ui.allocate_ui_with_layout(
            vec2(width, t.metrics.ctl_h),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = CHIP_GAP;
                for (option, label) in options.iter().zip(&labels) {
                    let response = chip(ui, label, *option == selected);
                    first.get_or_insert(response.id);
                    if response.clicked() {
                        new_selected = option.clone();
                    }
                }
            },
        );
        control_id = first;
    } else {
        // A drawing's name and a switch's state are words, set as the
        // inspector's Symbol row sets them; any other option is a token the
        // netlist reads.
        let select = if words {
            select_with_response
        } else {
            select_mono_with_response
        };
        let output = select(
            ui,
            &format!("property-enum-{}", def.name),
            &def.display_name,
            &named(&selected),
            &labels,
            width,
        );
        if let Some(index) = output.picked
            && let Some(option) = options.get(index)
        {
            new_selected = option.clone();
        }
        control_id = Some(output.response.id);
    }

    ValueEditorOutput {
        changed: (new_selected != selected)
            .then(|| PropertyValue::enumeration(new_selected, options)),
        control_id,
        numeric_text: None,
        parse_error: None,
    }
}

/// A switch's initial state in a word: what the deck's `ON` and `OFF` after
/// the model say, and Auto where nothing is written and the controlling
/// value decides.
fn initial_state_word(option: &str) -> Option<&'static str> {
    match option {
        "auto" => Some("Auto"),
        "on" => Some("On"),
        "off" => Some("Off"),
        _ => None,
    }
}

/// Gap between adjacent option chips.
const CHIP_GAP: f32 = 4.0;

/// Whether the complete option set can be presented as chips inside `width`.
/// Chips must never wrap: a second chip line would break the fixed control
/// track every neighboring field is aligned to.
fn chips_fit(ui: &Ui, options: &[String], width: f32) -> bool {
    if options.len() > 4 {
        return false;
    }
    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let color = Tokens::get(ui.ctx()).color.text;
    let total = options
        .iter()
        .map(|option| {
            ui.fonts_mut(|fonts| fonts.layout_no_wrap(option.clone(), font.clone(), color))
                .size()
                .x
                + CHIP_WIDTH_PADDING
        })
        .sum::<f32>()
        + CHIP_GAP * options.len().saturating_sub(1) as f32;
    total <= width
}

/// Horizontal padding `chip` adds around its label.
const CHIP_WIDTH_PADDING: f32 = 18.0;

/// Boolean editor: the kit's switch at the start of the control track, under
/// the caption that names it, as every yes/no value in the product is drawn.
///
/// The switch states the value; the caption names it. The press target is the
/// switch on the control track's height, so it is as easy to reach as the
/// fields beside it.
fn render_boolean_editor(
    ui: &mut Ui,
    def: &PropertyDefinition,
    current: &PropertyValue,
    width: f32,
) -> ValueEditorOutput {
    let value = matches!(current, PropertyValue::Boolean(true));
    let t = Tokens::get(ui.ctx());

    let (track, _) = ui.allocate_exact_size(vec2(width, t.metrics.ctl_h), Sense::hover());
    let target = egui::Rect::from_min_size(
        track.min,
        vec2(
            rspice_ui_kit::widgets::SWITCH_WIDTH.min(width),
            t.metrics.ctl_h,
        ),
    );
    let response = ui.interact(
        target,
        ui.id().with(("property-check", &def.name)),
        Sense::click(),
    );
    let mut new_value = value;
    if response.clicked() {
        new_value = !value;
    }
    if response.has_focus()
        && ui.input_mut(|input| {
            input.consume_key(egui::Modifiers::NONE, egui::Key::Space)
                || input.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
        })
    {
        new_value = !value;
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Checkbox,
            ui.is_enabled(),
            new_value,
            &def.display_name,
        )
    });
    if ui.is_rect_visible(track) {
        rspice_ui_kit::widgets::paint_switch(
            ui,
            target.center(),
            new_value,
            ui.is_enabled() && response.hovered(),
            target,
        );
    }
    theme::paint_focus_ring_outset(ui, &response, target);

    ValueEditorOutput::control(
        response.id,
        (new_value != value).then_some(PropertyValue::Boolean(new_value)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design::properties::PropertyCatalog;
    use rspice_design::schematic::component_type::ComponentType;

    #[test]
    fn retained_numeric_sources_are_unit_safe_and_do_not_quantize_schema_values() {
        let policy = QuantityPresentationPolicy::default();
        let locale = UiNumberLocale::default();
        let cases = [
            (
                PropertyDefinition::new("td").with_unit("s"),
                0.001_234_567_890_123_45,
            ),
            (
                PropertyDefinition::new("freq").with_unit("Hz"),
                1_234_567.890_123_45,
            ),
            (
                PropertyDefinition::new("phase").with_unit("°"),
                89.123_456_789_012_3,
            ),
            (
                PropertyDefinition::new("phase_rad").with_unit("rad"),
                1.234_567_890_123_45,
            ),
            (
                PropertyDefinition::new("temp").with_unit("°C"),
                27.123_456_789_012_3,
            ),
            (
                PropertyDefinition::new("temp").with_unit("°F"),
                80.123_456_789_012_3,
            ),
            (
                PropertyDefinition::new("temp_k").with_unit("K"),
                300.123_456_789_012_3,
            ),
        ];

        for (definition, stored) in cases {
            let source = numeric_source_text(&definition, &PropertyValue::number(stored));
            let parsed = parse_number_source(&definition, &source, policy, locale)
                .unwrap_or_else(|error| panic!("{source:?} rejected: {error}"));
            let parsed = parsed.as_number().expect("retained number stays numeric");
            let tolerance = stored.abs().max(1.0) * f64::EPSILON * 4.0;
            assert!(
                (parsed - stored).abs() <= tolerance,
                "{source:?} changed {stored:?} to {parsed:?}"
            );
        }

        let scalar = PropertyDefinition::new("gain").with_unit("V");
        let stored = 1.234_567_890_123_456_7;
        let source = numeric_source_text(&scalar, &PropertyValue::number(stored));
        assert_eq!(source, stored.to_string());
        assert_eq!(
            parse_number_source(&scalar, &source, policy, locale),
            Ok(PropertyValue::number(stored))
        );
    }

    #[test]
    fn expression_numeric_fallback_uses_lossless_retained_source() {
        let registry = PropertyCatalog::new();
        let phase = registry
            .get(ComponentType::VoltageSource)
            .and_then(|sheet| sheet.get("acphase"))
            .expect("voltage-source AC phase definition");
        let stored = 89.123_456_789_012_3;
        let source = numeric_source_text(phase, &PropertyValue::number(stored));

        assert_eq!(source, format!("{} deg", stored));
        assert_eq!(
            parse_expression_source(
                phase,
                &source,
                QuantityPresentationPolicy::default(),
                UiNumberLocale::default(),
            )
            .expect("retained expression number"),
            PropertyValue::number(stored)
        );
    }

    #[test]
    fn optional_source_sentinels_are_blank_valid_expression_drafts() {
        let registry = PropertyCatalog::new();
        let policy = QuantityPresentationPolicy::default();
        let locale = UiNumberLocale::default();

        for kind in [
            ComponentType::VoltageSource,
            ComponentType::VoltageSourceAc,
            ComponentType::CurrentSource,
            ComponentType::CurrentSourceAc,
        ] {
            let sheet = registry.get(kind).expect("source property sheet");
            for name in ["pacdbm", "rp"] {
                let definition = sheet.get(name).expect("optional source property");
                assert_eq!(definition.prop_type, PropertyType::Expression);
                assert_eq!(
                    definition.default_value,
                    PropertyValue::Expression(String::new())
                );
                let source = numeric_source_text(definition, &definition.default_value);
                assert!(source.is_empty());
                assert_eq!(
                    parse_expression_source(definition, &source, policy, locale),
                    Ok(PropertyValue::Expression(String::new()))
                );
            }
        }
    }

    #[test]
    fn engineering_display_is_offered_only_when_it_round_trips_exactly() {
        let policy = QuantityPresentationPolicy::default();
        let locale = UiNumberLocale::default();

        // A time whose engineering form the parser reads back bit for bit.
        let rise = PropertyDefinition::new("tr")
            .with_type(PropertyType::Number)
            .with_unit("s");
        assert_eq!(
            editor_source_text(&rise, &PropertyValue::number(1e-9), policy, locale),
            "1ns"
        );
        // ... and one it cannot: the engineering formatter stops at three
        // decimals, so the exact decimal has to survive.
        let awkward = PropertyValue::number(1.234_567_89e-9);
        assert_eq!(
            editor_source_text(&rise, &awkward, policy, locale),
            numeric_source_text(&rise, &awkward)
        );

        // Temperatures keep their plain form: "1m °C" is not how anyone
        // writes a temperature.
        let dtemp = PropertyDefinition::new("dtemp")
            .with_type(PropertyType::Number)
            .with_unit("°C");
        assert_eq!(
            editor_source_text(&dtemp, &PropertyValue::number(0.001), policy, locale),
            "0.001 °C"
        );
    }

    #[test]
    fn every_offered_engineering_form_parses_back_to_the_stored_value() {
        let policy = QuantityPresentationPolicy::default();
        let locale = UiNumberLocale::default();
        let cases = [
            (PropertyDefinition::new("tr").with_unit("s"), 1e-9),
            (PropertyDefinition::new("per").with_unit("s"), 2e-6),
            (PropertyDefinition::new("f").with_unit("Hz"), 1.5e9),
            (PropertyDefinition::new("r"), 1e3),
            (PropertyDefinition::new("c").with_unit("F"), 1e-12),
            (PropertyDefinition::new("td").with_unit("s"), 0.0),
        ];
        for (definition, stored) in cases {
            let definition = definition.with_type(PropertyType::Number);
            let value = PropertyValue::number(stored);
            let text = editor_source_text(&definition, &value, policy, locale);
            let Ok(PropertyValue::Number { value: parsed, .. }) =
                parse_number_source(&definition, &text, policy, locale)
            else {
                panic!("offered text {text:?} for {stored} does not parse as a number");
            };
            assert_eq!(
                parsed.to_bits(),
                stored.to_bits(),
                "offered text {text:?} does not restore {stored}"
            );
        }
    }

    /// A resistance, a capacitance and an inductance written in resistor
    /// code read as the value the code stands for; text that is not resistor
    /// code is refused as before, with the parser's own reason.
    #[test]
    fn a_value_field_reads_resistor_code() {
        let policy = QuantityPresentationPolicy::default();
        let locale = UiNumberLocale::default();
        let catalog = PropertyCatalog::new();
        let primary = |kind: ComponentType, name: &str| {
            catalog
                .get(kind)
                .and_then(|sheet| sheet.get(name))
                .cloned()
                .expect("the primary property")
        };
        let read = |definition: &PropertyDefinition, text: &str| {
            read_resistor_code(text, |text| {
                parse_expression_source(definition, text, policy, locale)
            })
        };
        let resistance = primary(ComponentType::Resistor, "r");
        let capacitance = primary(ComponentType::Capacitor, "c");
        for (definition, text, expected) in [
            (&resistance, "4k7", 4.7e3),
            (&resistance, "1R5", 1.5),
            (&resistance, "2M2", 2.2e6),
            (&capacitance, "6n8", 6.8e-9),
            (&capacitance, "4u7", 4.7e-6),
        ] {
            let Ok(PropertyValue::Number { value, .. }) = read(definition, text) else {
                panic!("{text} reads as a number");
            };
            assert!(
                (value - expected).abs() <= 1e-12 * expected,
                "{text} reads {value}"
            );
        }
        assert_eq!(resistor_code_spelling("4k7").as_deref(), Some("4.7k"));
        assert_eq!(resistor_code_spelling("1N4148"), None);
        assert_eq!(resistor_code_spelling("10k"), None);
        assert_eq!(resistor_code_spelling("1.5k"), None);
        assert_eq!(
            read(&resistance, "1k5k").err(),
            parse_expression_source(&resistance, "1k5k", policy, locale).err()
        );
    }
}
