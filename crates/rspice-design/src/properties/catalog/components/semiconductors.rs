//! Property sheets for semiconductor devices: diodes, BJTs, JFETs, MOSFETs,
//! and MESFETs.

use super::*;

mod bjt;
mod diode;
mod jfet;
mod mesfet;
mod mosfet;

/// The model a device is bound to, `description` saying what it names. It
/// holds nothing until one is chosen: an empty field runs the family's
/// standard defaults or asks for a model, and the editor says which. A
/// family's generic card name ("D", "npn") stood here, so a bare part's
/// editor read as bound to a card it does not store.
fn model_property(description: &str) -> PropertyDefinition {
    PropertyDefinition::new("model")
        .with_display_name("Model")
        .with_description(description)
        .with_type(PropertyType::String)
        .with_default(PropertyValue::string(""))
        .with_order(10)
        .with_category("Model")
}

fn symbol_variant_property(
    display_name: &str,
    description: &str,
    default_variant: &str,
    options: &[&str],
) -> PropertyDefinition {
    PropertyDefinition::new("symbol")
        .with_display_name(display_name)
        .with_description(description)
        .with_type(PropertyType::Enum)
        .with_default(PropertyValue::enumeration(
            default_variant,
            options.iter().map(|option| (*option).to_string()).collect(),
        ))
        .with_order(900)
        .with_category("Appearance")
}

impl PropertyCatalog {
    pub(in super::super) fn register_semiconductors(&mut self) {
        // Diode with commercial-grade parameters
        self.register_diode();

        // MOSFET (NMOS/PMOS) with full Spectre-compatible parameters
        self.register_mosfet();

        // BJT (NPN/PNP) with commercial-grade parameters
        self.register_bjt();

        // JFET (NJFET/PJFET)
        self.register_jfet();

        // MESFET/HFET (Z element)
        self.register_mesfet();
    }
}
