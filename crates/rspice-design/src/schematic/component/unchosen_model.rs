//! What a model-taking device runs while it names no model.
//!
//! A bare diode, transistor or FET runs its type's generic card, an empty
//! card on which the engine's standard SPICE defaults apply (see
//! [`GenericDeviceFamily`]). Some placements have no such card, because the
//! standard defaults would misdescribe what was drawn: a zener would have no
//! breakdown, a Schottky diode or an LED a silicon junction, and a
//! self-heating bipolar a thermal terminal that joins nothing. Those must be
//! given a model before the design can run.
//!
//! The netlist generator, the design check and the inspector all ask this one
//! question, so a bare placement cannot mean one thing in the editor and
//! another in the deck.

use rspice_core_netlist::library::GenericDeviceFamily;

use super::{Component, explicit_component_model};
use crate::schematic::component_type::ComponentType;

/// What a model-taking device runs while it names no model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnchosenModel {
    /// Its family's generic card: the standard SPICE defaults.
    StandardDefaults(GenericDeviceFamily),
    /// Nothing: the standard defaults would misdescribe the device, so the
    /// design cannot run until a model is chosen for it.
    MustBeChosen(ModelRequirement),
}

/// Why a device that names no model cannot run on the standard defaults.
///
/// Ordered as declared, which is the order the design check states its
/// findings in: one per kind, since each kind needs a model of its own.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum ModelRequirement {
    /// A zener diode: the standard diode has no reverse breakdown.
    Zener,
    /// A Schottky diode: the standard diode is a silicon junction.
    Schottky,
    /// A light-emitting diode: the standard diode is a silicon junction.
    Led,
    /// A tunnel diode: the standard diode has no negative resistance.
    Tunnel,
    /// A self-heating bipolar: the standard VBIC card has no thermal
    /// resistance, so its dT terminal joins nothing.
    ThermalBjt,
}

impl ModelRequirement {
    /// What the device is, as a sentence names it: "a zener diode".
    #[must_use]
    pub const fn device(self) -> &'static str {
        match self {
            Self::Zener => "a zener diode",
            Self::Schottky => "a Schottky diode",
            Self::Led => "an LED",
            Self::Tunnel => "a tunnel diode",
            Self::ThermalBjt => "a self-heating transistor",
        }
    }

    /// What one such device is called inside a sentence: "zener diode".
    /// Only a proper name or an initialism keeps a capital.
    #[must_use]
    pub const fn singular(self) -> &'static str {
        match self {
            Self::Zener => "zener diode",
            Self::Schottky => "Schottky diode",
            Self::Led => "LED",
            Self::Tunnel => "tunnel diode",
            Self::ThermalBjt => "self-heating transistor",
        }
    }

    /// What several such devices are called inside a sentence: "zener
    /// diodes".
    #[must_use]
    pub const fn plural(self) -> &'static str {
        match self {
            Self::Zener => "zener diodes",
            Self::Schottky => "Schottky diodes",
            Self::Led => "LEDs",
            Self::Tunnel => "tunnel diodes",
            Self::ThermalBjt => "self-heating transistors",
        }
    }

    /// `count` such devices, counted: "1 zener diode", "12 zener diodes".
    #[must_use]
    pub fn counted(self, count: usize) -> String {
        let name = if count == 1 {
            self.singular()
        } else {
            self.plural()
        };
        format!("{count} {name}")
    }

    /// Why such a device needs a model of its own, as a sentence: "The
    /// standard SPICE diode has no breakdown voltage, so a zener diode needs
    /// a model of its own."
    #[must_use]
    pub const fn need(self) -> &'static str {
        match self {
            Self::Zener => {
                "The standard SPICE diode has no breakdown voltage, so a zener diode needs a \
                 model of its own."
            }
            Self::Schottky => {
                "The standard SPICE diode is a silicon junction, so a Schottky diode needs a \
                 model of its own."
            }
            Self::Led => {
                "The standard SPICE diode is a silicon junction, so an LED needs a model of its \
                 own."
            }
            Self::Tunnel => {
                "The standard SPICE diode has no negative resistance, so a tunnel diode needs a \
                 model of its own."
            }
            Self::ThermalBjt => {
                "The standard SPICE VBIC transistor has no thermal resistance, so a self-heating \
                 transistor needs a model of its own."
            }
        }
    }

    /// Why the standard SPICE defaults would misdescribe it, as a clause.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Zener => "the standard SPICE diode has no breakdown voltage",
            Self::Schottky | Self::Led => "the standard SPICE diode is a silicon junction",
            Self::Tunnel => "the standard SPICE diode has no negative resistance",
            Self::ThermalBjt => {
                "the standard SPICE VBIC transistor has no thermal resistance, so its thermal \
                 terminal joins nothing"
            }
        }
    }
}

impl Component {
    /// What this device runs while it names no model: its family's generic
    /// card, or nothing until a model is chosen.
    ///
    /// `None` for a device that names a model or takes no model card at all.
    #[must_use]
    pub fn unchosen_model(&self) -> Option<UnchosenModel> {
        if explicit_component_model(self).is_some() {
            return None;
        }
        if matches!(self.kind, ComponentType::NpnBjt5 | ComponentType::PnpBjt5) {
            return Some(UnchosenModel::MustBeChosen(ModelRequirement::ThermalBjt));
        }
        let family = self.generic_family()?;
        if self.kind == ComponentType::Diode
            && let Some(requirement) = diode_requirement(self.symbol_variant.as_deref())
        {
            return Some(UnchosenModel::MustBeChosen(requirement));
        }
        Some(UnchosenModel::StandardDefaults(family))
    }

    /// The generic card a device of this type runs when it names it: the
    /// family's empty card, which a deck resolves to the standard SPICE
    /// defaults wherever it defines no model of that name.
    ///
    /// Asked of the type alone, so a zener answers the diode's card: naming
    /// `D` on one is a choice its author made. `None` for a self-heating
    /// bipolar, whose thermal terminal no generic card serves, and for a
    /// device that takes no model card.
    #[must_use]
    pub fn generic_family(&self) -> Option<GenericDeviceFamily> {
        Some(match self.kind {
            ComponentType::Diode => GenericDeviceFamily::Diode,
            ComponentType::NpnBjt | ComponentType::NpnBjt4 => GenericDeviceFamily::NpnBjt,
            ComponentType::PnpBjt | ComponentType::PnpBjt4 => GenericDeviceFamily::PnpBjt,
            ComponentType::Nmos => GenericDeviceFamily::Nmos,
            ComponentType::Pmos => GenericDeviceFamily::Pmos,
            ComponentType::NmosSoi => GenericDeviceFamily::NmosSoi,
            ComponentType::PmosSoi => GenericDeviceFamily::PmosSoi,
            ComponentType::NVdmos => GenericDeviceFamily::NVdmos,
            ComponentType::PVdmos => GenericDeviceFamily::PVdmos,
            ComponentType::Njfet => GenericDeviceFamily::Njfet,
            ComponentType::Pjfet => GenericDeviceFamily::Pjfet,
            ComponentType::Nmesfet => GenericDeviceFamily::Nmesfet,
            ComponentType::Pmesfet => GenericDeviceFamily::Pmesfet,
            _ => return None,
        })
    }
}

/// The diode skins the standard junction would misdescribe.
fn diode_requirement(symbol_variant: Option<&str>) -> Option<ModelRequirement> {
    match symbol_variant?.trim().to_ascii_lowercase().as_str() {
        "zener" => Some(ModelRequirement::Zener),
        "schottky" => Some(ModelRequirement::Schottky),
        "led" => Some(ModelRequirement::Led),
        "tunnel" => Some(ModelRequirement::Tunnel),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design_model::Point;

    fn placed(kind: ComponentType, variant: Option<&str>, value: &str) -> Component {
        let mut component = Component::new(1, kind, Point::origin()).with_name_value("X1", value);
        component.symbol_variant = variant.map(str::to_owned);
        component
    }

    #[test]
    fn a_bare_device_runs_its_familys_generic_card() {
        assert_eq!(
            placed(ComponentType::NpnBjt, None, "").unchosen_model(),
            Some(UnchosenModel::StandardDefaults(GenericDeviceFamily::NpnBjt))
        );
        assert_eq!(
            placed(ComponentType::Diode, Some("default"), "").unchosen_model(),
            Some(UnchosenModel::StandardDefaults(GenericDeviceFamily::Diode))
        );
        assert_eq!(
            placed(ComponentType::PmosSoi, None, "").unchosen_model(),
            Some(UnchosenModel::StandardDefaults(
                GenericDeviceFamily::PmosSoi
            ))
        );
    }

    #[test]
    fn a_skin_the_standard_junction_misdescribes_must_be_given_a_model() {
        for (variant, requirement) in [
            ("zener", ModelRequirement::Zener),
            ("schottky", ModelRequirement::Schottky),
            ("led", ModelRequirement::Led),
            ("tunnel", ModelRequirement::Tunnel),
        ] {
            assert_eq!(
                placed(ComponentType::Diode, Some(variant), "").unchosen_model(),
                Some(UnchosenModel::MustBeChosen(requirement)),
                "{variant}"
            );
        }
        assert_eq!(
            placed(ComponentType::NpnBjt5, None, "").unchosen_model(),
            Some(UnchosenModel::MustBeChosen(ModelRequirement::ThermalBjt))
        );
    }

    #[test]
    fn a_zener_names_the_diode_card_and_a_self_heating_bipolar_none() {
        assert_eq!(
            placed(ComponentType::Diode, Some("zener"), "").generic_family(),
            Some(GenericDeviceFamily::Diode)
        );
        assert_eq!(
            placed(ComponentType::PnpBjt4, None, "").generic_family(),
            Some(GenericDeviceFamily::PnpBjt)
        );
        assert_eq!(
            placed(ComponentType::NpnBjt5, None, "").generic_family(),
            None
        );
        assert_eq!(
            placed(ComponentType::Resistor, None, "1k").generic_family(),
            None
        );
    }

    #[test]
    fn a_device_that_names_a_model_or_takes_none_has_no_unchosen_model() {
        assert_eq!(
            placed(ComponentType::Diode, Some("zener"), "BZX84C5V1").unchosen_model(),
            None
        );
        assert_eq!(
            placed(ComponentType::Resistor, None, "1k").unchosen_model(),
            None
        );
    }
}
