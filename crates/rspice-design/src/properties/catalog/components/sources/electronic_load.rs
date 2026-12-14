//! The electronic load's sheet. One sheet serves every mode and function:
//! a field's caption and unit are its own, so each mode's setpoint, pulse
//! levels, knee and limit are fields of their own, shown while the Mode and
//! Function choose them.

use super::*;

use crate::schematic::electronic_load::{
    FILE, FUNCTION, LATCH, LoadFunction, LoadMode, MODE, PWL_DATA, REVERSE, field_default,
    field_hint,
};

/// Shown while `property` holds `value`.
fn when(property: &str, value: &str) -> VisibilityCondition {
    VisibilityCondition::WhenPropertyEquals {
        property: property.to_owned(),
        value: value.to_owned(),
    }
}

/// Shown while the Mode is `mode`.
fn in_mode(mode: LoadMode) -> VisibilityCondition {
    when(MODE, mode.token())
}

/// Shown while the Function is `function`.
fn driven_by(function: LoadFunction) -> VisibilityCondition {
    when(FUNCTION, function.token())
}

/// A numeric field holding `field`'s default, in `unit`.
fn quantity(field: &str, caption: &str, unit: &str) -> PropertyDefinition {
    let default = field_default(field);
    let value = match rspice_vocabulary::quantity::parse_engineering_value(default) {
        Ok(number) => PropertyValue::number(number),
        Err(_) => PropertyValue::expression(default),
    };
    let definition = PropertyDefinition::new(field)
        .with_display_name(caption)
        .with_type(PropertyType::Expression)
        .with_default(value)
        .with_unit(unit);
    match field_hint(field) {
        Some(hint) => definition.with_default_hint(hint),
        None => definition,
    }
}

/// A choice among `tokens`, stored as the token; the form names each in
/// words.
fn choice(field: &str, caption: &str, tokens: &[&str]) -> PropertyDefinition {
    PropertyDefinition::new(field)
        .with_display_name(caption)
        .with_type(PropertyType::Enum)
        .with_default(PropertyValue::enumeration(
            field_default(field),
            tokens.iter().map(|token| (*token).to_owned()).collect(),
        ))
}

impl PropertyCatalog {
    pub(super) fn register_electronic_load(&mut self) {
        let mut sheet = PropertySheet::new();
        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("I1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );

        let setting = "Setting";
        sheet.add(
            choice(MODE, "Mode", &LoadMode::ALL.map(LoadMode::token))
                .with_order(1)
                .with_category(setting),
        );
        sheet.add(
            choice(
                FUNCTION,
                "Function",
                &LoadFunction::ALL.map(LoadFunction::token),
            )
            .with_order(2)
            .with_category(setting),
        );
        for mode in LoadMode::ALL {
            sheet.add(
                quantity(mode.dc_field(), mode.quantity(), mode.unit())
                    .with_order(3)
                    .with_category(setting)
                    .required()
                    .with_visibility(VisibilityCondition::WhenAll(vec![
                        in_mode(mode),
                        driven_by(LoadFunction::Dc),
                    ])),
            );
        }
        sheet.add(
            PropertyDefinition::new(FILE)
                .with_display_name("Data file")
                .with_description("CSV (time,value rows) file holding the setpoint's waveform")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string(""))
                .with_order(4)
                .with_category(setting)
                .with_visibility(driven_by(LoadFunction::PwlFile)),
        );
        // The points are the table the form draws after the groups, and the
        // inspector's row named as a PWL source's is.
        sheet.add(
            PropertyDefinition::new(PWL_DATA)
                .with_display_name("PWL data")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string(field_default(PWL_DATA)))
                .with_order(5)
                .with_category(setting)
                .with_visibility(driven_by(LoadFunction::Pwl)),
        );

        let pulse = "Pulse";
        let pulsed = || driven_by(LoadFunction::Pulse);
        for mode in LoadMode::ALL {
            let quantity_word = mode.quantity().to_lowercase();
            let [initial, pulsed_level] = mode.pulse_fields();
            for (order, field, caption) in [
                (10, initial, format!("Initial {quantity_word}")),
                (11, pulsed_level, format!("Pulsed {quantity_word}")),
            ] {
                sheet.add(
                    quantity(field, &caption, mode.unit())
                        .with_order(order)
                        .with_category(pulse)
                        .required()
                        .with_visibility(VisibilityCondition::WhenAll(vec![
                            in_mode(mode),
                            pulsed(),
                        ])),
                );
            }
        }
        for (order, field, caption, unit) in [
            (12, "td", "Delay time (TD)", "s"),
            (13, "tr", "Rise time (TR)", "s"),
            (14, "tf", "Fall time (TF)", "s"),
            (15, "pw", "Pulse width (PW)", "s"),
            (16, "per", "Period (PER)", "s"),
            (17, "np", "Pulse count (NP)", ""),
        ] {
            sheet.add(
                quantity(field, caption, unit)
                    .with_order(order)
                    .with_category(pulse)
                    .with_visibility(pulsed()),
            );
        }

        let low = "Low voltage";
        let turning_on = VisibilityCondition::WhenAny(
            LoadMode::ALL
                .into_iter()
                .filter(|mode| mode.turns_on())
                .map(in_mode)
                .collect(),
        );
        for mode in LoadMode::ALL {
            if let Some(field) = mode.knee_field() {
                sheet.add(
                    quantity(field, "Knee voltage", "V")
                        .with_order(20)
                        .with_category(low)
                        .with_visibility(in_mode(mode)),
                );
            }
        }
        sheet.add(
            quantity("von", "Turn-on voltage", "V")
                .with_order(21)
                .with_category(low)
                .with_visibility(turning_on.clone()),
        );
        sheet.add(
            choice(LATCH, "Below it, once on", &["1", "0"])
                .with_order(22)
                .with_category(low)
                .with_visibility(VisibilityCondition::WhenAll(vec![
                    turning_on,
                    VisibilityCondition::WhenPropertySet("von".to_owned()),
                ])),
        );
        sheet.add(
            quantity("ilimit", "Current limit", "A")
                .with_order(23)
                .with_category(low)
                .with_visibility(VisibilityCondition::WhenAny(vec![
                    in_mode(LoadMode::Resistance),
                    in_mode(LoadMode::Power),
                ])),
        );

        let regulation = "Regulation";
        sheet.add(
            quantity("rslope", "Slope resistance", "\u{3a9}")
                .with_order(24)
                .with_category(regulation)
                .with_visibility(in_mode(LoadMode::Voltage)),
        );
        sheet.add(
            quantity("cvlimit", "Current limit", "A")
                .with_order(25)
                .with_category(regulation)
                .with_visibility(in_mode(LoadMode::Voltage)),
        );

        Self::add_ac_params(&mut sheet, "A", 0.0);
        // The AC group follows the load's own low-voltage and regulation
        // groups.
        for (field, order) in [("ac", 30), ("acphase", 31)] {
            if let Some(definition) = sheet.get(field).cloned() {
                sheet.add(definition.with_order(order));
            }
        }
        Self::add_parasitics_params(&mut sheet, false);
        if let Some(parallel) = sheet.get("rp").cloned() {
            sheet.add(parallel.with_default_hint("none"));
        }

        sheet.add(
            choice(REVERSE, "Reverse voltage", &["CONDUCT", "BLOCK"])
                .with_order(60)
                .with_category("Advanced")
                .with_visibility(in_mode(LoadMode::Current))
                .advanced(),
        );

        self.sheets.insert(ComponentType::ElectronicLoad, sheet);
    }
}
