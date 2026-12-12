//! The catalog's device class for one model card.
//!
//! A `.model` card is classified by its type token, and every surface that
//! does so has to reach the same answer, or the class a part is filed under
//! depends on which list it appears in.
//!
//! Classifying a card by its model type's *display name* instead gives `NMOS`
//! where the token gives `mosfet-n`. Two vocabularies under one search box
//! and one set of class chips means a search finds one list's parts and not
//! the other's.
//!
//! [`DEVICE_CLASS`] lives here, beside the card it classifies, rather than
//! beside either reader, so there is one of it.

use crate::{DeviceModel, ModelType};

/// The `.MODEL` type token to canonical device class map.
///
/// One class per family rather than per spelling: every VDMOS token answers
/// `mosfet-vdmos`, because a class the client offers no chip for is a class
/// that hides its parts. `NVDMOS` and `PVDMOS` used to stand for themselves,
/// which is exactly how polarity-typed power MOSFETs ended up under classes
/// no facet filtered on.
pub const DEVICE_CLASS: &[(&str, &str)] = &[
    ("d", "diode"),
    ("npn", "bjt-npn"),
    ("pnp", "bjt-pnp"),
    ("lpnp", "bjt-pnp"),
    ("njf", "jfet-n"),
    ("pjf", "jfet-p"),
    ("nmos", "mosfet-n"),
    ("pmos", "mosfet-p"),
    ("nmf", "mesfet-n"),
    ("pmf", "mesfet-p"),
    ("nsw", "switch"),
    ("sw", "switch"),
    ("vswitch", "switch"),
    ("csw", "switch-current"),
    ("iswitch", "switch-current"),
    ("r", "resistor"),
    ("res", "resistor"),
    ("c", "capacitor"),
    ("cap", "capacitor"),
    ("l", "inductor"),
    ("ind", "inductor"),
    ("k", "coupling"),
    ("core", "magnetic-core"),
    ("vdmos", "mosfet-vdmos"),
    ("nvdmos", "mosfet-vdmos"),
    ("pvdmos", "mosfet-vdmos"),
    ("vdmosn", "mosfet-vdmos"),
    ("vdmosp", "mosfet-vdmos"),
    ("txl", "transmission-line"),
    ("cpl", "transmission-line"),
    ("ltra", "transmission-line"),
    ("urc", "distributed-rc"),
    ("pzt", "piezo"),
];

/// The class the catalog files a subcircuit under.
///
/// One word for every subcircuit, so every list's subcircuits land on the
/// same chip.
pub const SUBCIRCUIT_CLASS: &str = "subckt";

/// The catalog's device class for one parsed card.
///
/// The declared type token decides. A card that carries no token at all — a synthesized or partially
/// migrated one — is classified from the type parsing settled on instead,
/// which names the same families in a different spelling.
#[must_use]
pub fn card_device(card: &DeviceModel) -> String {
    let token = card
        .spice_type
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if token.is_empty() {
        return parsed_type_device(card.model_type).to_owned();
    }
    type_device(&token)
}

/// The catalog's device class for a `.MODEL` type token, in lower case.
#[must_use]
pub fn type_device(token: &str) -> String {
    if let Some((_, device)) = DEVICE_CLASS
        .iter()
        .find(|(candidate, _)| *candidate == token)
    {
        return (*device).to_owned();
    }
    // PSpice digital primitives and the XSPICE behavioural family are folded
    // into two classes rather than enumerated.
    if token.starts_with("d_") {
        return "digital".to_owned();
    }
    if token.starts_with('u') {
        return "digital-behavioral".to_owned();
    }
    if token.is_empty() {
        return "unknown".to_owned();
    }
    token.to_owned()
}

/// The class a card whose token was lost still belongs to.
///
/// [`ModelType`] is what parsing concluded from the same token, so this names
/// the same families the token table does. The variants that carry no
/// device family — `Rf`, `Other` — answer `unknown` rather than inventing one,
/// which keeps them off every class chip but on the shelf.
const fn parsed_type_device(model_type: ModelType) -> &'static str {
    match model_type {
        ModelType::Nmos => "mosfet-n",
        ModelType::Pmos => "mosfet-p",
        ModelType::Npn => "bjt-npn",
        ModelType::Pnp => "bjt-pnp",
        ModelType::Njfet => "jfet-n",
        ModelType::Pjfet => "jfet-p",
        ModelType::Nmesfet => "mesfet-n",
        ModelType::Pmesfet => "mesfet-p",
        // One class for both polarities, because the token table has one.
        // Splitting it here would invent a class no token maps to, and the
        // chip built from it would find nothing.
        ModelType::NVdmos | ModelType::PVdmos => "mosfet-vdmos",
        ModelType::Resistor => "resistor",
        ModelType::Capacitor => "capacitor",
        ModelType::Inductor => "inductor",
        ModelType::Diode | ModelType::Varactor | ModelType::Esd => "diode",
        ModelType::Rf | ModelType::Other => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parsed_card_lands_on_the_class_its_token_names() {
        let card = |spice_type: Option<&str>, model_type| {
            let mut card = DeviceModel::new("X", model_type);
            card.spice_type = spice_type.map(str::to_owned);
            card
        };
        assert_eq!(card_device(&card(Some("NJF"), ModelType::Njfet)), "jfet-n");
        assert_eq!(card_device(&card(Some("D"), ModelType::Diode)), "diode");
        assert_eq!(
            card_device(&card(Some("d_and"), ModelType::Other)),
            "digital"
        );
        // A token nothing classifies stands for itself rather than becoming a
        // class the card never claimed.
        assert_eq!(
            card_device(&card(Some("psp103"), ModelType::Other)),
            "psp103"
        );
        // Every VDMOS spelling is one class, so a polarity-typed power MOSFET
        // is found under the same chip an ngspice one is.
        for token in ["VDMOS", "NVDMOS", "PVDMOS", "VDMOSN", "VDMOSP"] {
            assert_eq!(
                card_device(&card(Some(token), ModelType::Other)),
                "mosfet-vdmos",
                "token '{token}'"
            );
        }
        // And a card that lost its token is still filed under its family.
        assert_eq!(card_device(&card(None, ModelType::Nmos)), "mosfet-n");
        assert_eq!(card_device(&card(None, ModelType::PVdmos)), "mosfet-vdmos");
        assert_eq!(card_device(&card(None, ModelType::Other)), "unknown");
    }
}
