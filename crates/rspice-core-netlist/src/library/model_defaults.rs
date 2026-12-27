//! The engine's parameter reference: for each `.MODEL` card type and level
//! the engine runs natively, every parameter its device reads, with the
//! spellings it also reads, its default, its unit and what it is.
//!
//! A model is created as Virtuoso's and ADS's are: the device type first,
//! then the card with that type's parameters at their defaults, which the
//! designer edits from there. This is the one table those defaults come
//! from, and the one the Models page, the model editor, netlist completion,
//! Monte Carlo and the DC sweep read a parameter's unit and meaning from.
//!
//! Each default is what the engine takes when the card leaves the parameter
//! out, read from the device's own code, so a card written from the table
//! simulates the same device as the bare card. The engine's tests hold the
//! table to the devices both ways: every default builds the same device as
//! the bare card, and every name a device reads is in its table.
//!
//! A parameter whose presence changes the model, not only its value, has no
//! default: an omitted `BV` means no breakdown, an omitted `VAF` no Early
//! effect, a given `TOX` derives `KP` and `GAMMA` from the process, a given
//! `CBD` replaces the area junction, and an omitted `IBV` is the dialect's
//! own. Writing such a parameter at any value would make a different device,
//! so the designer adds it when the device has it. So does a parameter whose
//! default the engine computes from others (`TOXP` from `TOXE`).
//!
//! A card the engine runs on a generated Verilog-A model (VBIC 1.3, EKV 2.6
//! and 3, PSP, BSIM-CMG and the other compact models) is not here: its names,
//! defaults, units and meanings are its module's own, in its descriptor.

mod bipolar;
mod bsim;
mod fet;
mod igbt;
mod junction;
mod lines;
mod magnetic;
mod memristor;
mod mos;
mod passive;
mod soi;
mod vdmos;

use crate::config::SpiceDialect;

/// One parameter of a card: its name as the card spells it, the other
/// spellings the engine reads for it, the value the engine takes when the
/// card omits it, its unit and what it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelParameterDefault {
    pub name: &'static str,
    /// Other names the engine reads as this parameter, as other simulators
    /// spell it: `CJ0` and `CJ` for a diode's `CJO`.
    pub aliases: &'static [&'static str],
    /// The value the engine takes when the card leaves the parameter out;
    /// `None` when it has no default, because giving it changes the model
    /// rather than a value of it, or because the engine computes it from
    /// other parameters.
    pub default: Option<f64>,
    pub unit: &'static str,
    pub description: &'static str,
    /// The card also takes the parameter's length, width and area terms,
    /// `L`, `W` and `P` before its name, each zero unless the card gives it.
    pub binned: bool,
}

impl ModelParameterDefault {
    /// The same parameter, also read under `aliases`.
    #[must_use]
    pub const fn aka(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }

    /// The same parameter, with its length, width and area terms.
    #[must_use]
    pub const fn with_bins(mut self) -> Self {
        self.binned = true;
        self
    }

    /// Whether `name` is this parameter, under its own name or another
    /// spelling the engine reads, compared as SPICE compares names.
    #[must_use]
    pub fn is_named(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
            || self
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(name))
    }
}

/// One device type a card can be: its `.MODEL` type, the model level the
/// card states when the type has more than one, what the type is called, and
/// its parameters, in the order a designer reads them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeviceModelDefaults {
    pub spice_type: &'static str,
    /// Other type names the engine reads as this type: `NVDMOS` for `VDMOS`.
    pub type_aliases: &'static [&'static str],
    /// The level a new card of this type states; `None` when the type's
    /// default law needs none, which SPICE reads as level 1.
    pub level: Option<u32>,
    /// Other levels that select the same device.
    pub also_levels: &'static [u32],
    /// The dialects that run a card of this type and level on this device;
    /// empty when every dialect does.
    pub dialects: &'static [SpiceDialect],
    pub label: &'static str,
    pub parameters: &'static [ModelParameterDefault],
}

/// A parameter with the default the engine takes.
const fn p(
    name: &'static str,
    default: f64,
    unit: &'static str,
    description: &'static str,
) -> ModelParameterDefault {
    ModelParameterDefault {
        name,
        aliases: &[],
        default: Some(default),
        unit,
        description,
        binned: false,
    }
}

/// A parameter with no default: giving it changes the model.
const fn given(
    name: &'static str,
    unit: &'static str,
    description: &'static str,
) -> ModelParameterDefault {
    ModelParameterDefault {
        name,
        aliases: &[],
        default: None,
        unit,
        description,
        binned: false,
    }
}

/// A device type every dialect runs the same way at `level`.
const fn device(
    spice_type: &'static str,
    level: Option<u32>,
    label: &'static str,
    parameters: &'static [ModelParameterDefault],
) -> DeviceModelDefaults {
    DeviceModelDefaults {
        spice_type,
        type_aliases: &[],
        level,
        also_levels: &[],
        dialects: &[],
        label,
        parameters,
    }
}

impl DeviceModelDefaults {
    /// The same device, also read under the type names `aliases`.
    const fn types(mut self, aliases: &'static [&'static str]) -> Self {
        self.type_aliases = aliases;
        self
    }

    /// The same device, also selected by `levels`.
    const fn levels(mut self, levels: &'static [u32]) -> Self {
        self.also_levels = levels;
        self
    }

    /// The same device, run so only in `dialects`.
    const fn only_in(mut self, dialects: &'static [SpiceDialect]) -> Self {
        self.dialects = dialects;
        self
    }

    /// Whether a card's type `spice_type` is this type, compared as SPICE
    /// compares names.
    #[must_use]
    pub fn reads_type(&self, spice_type: &str) -> bool {
        self.spice_type.eq_ignore_ascii_case(spice_type)
            || self
                .type_aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(spice_type))
    }

    /// Whether a card at `level` (`None` when it states none, which SPICE
    /// reads as level 1) runs on this device.
    #[must_use]
    pub fn reads_level(&self, level: Option<u32>) -> bool {
        let level = level.unwrap_or(1);
        level == self.level.unwrap_or(1) || self.also_levels.contains(&level)
    }

    /// Whether `dialect` runs a card of this type and level on this device.
    #[must_use]
    pub fn read_in(&self, dialect: SpiceDialect) -> bool {
        self.dialects.is_empty() || self.dialects.contains(&dialect)
    }

    /// The parameter a card of this type names `name`: under its own name,
    /// another spelling the engine reads, or, for a parameter with bins, its
    /// length, width or area term.
    #[must_use]
    pub fn parameter(&self, name: &str) -> Option<&'static ModelParameterDefault> {
        self.parameters
            .iter()
            .find(|parameter| parameter.is_named(name))
            .or_else(|| {
                let term = name.get(1..)?;
                matches!(
                    name.as_bytes().first(),
                    Some(b'L' | b'W' | b'P' | b'l' | b'w' | b'p')
                )
                .then(|| {
                    self.parameters
                        .iter()
                        .find(|parameter| parameter.binned && parameter.is_named(term))
                })
                .flatten()
            })
    }

    /// The bare card of this type for `name`: the level when the type has
    /// more than one, and no parameter, so the engine takes every default.
    #[must_use]
    pub fn bare_card(&self, name: &str) -> String {
        match self.level {
            Some(level) => format!(".model {name} {} (LEVEL={level})", self.spice_type),
            None => format!(".model {name} {}", self.spice_type),
        }
    }

    /// The card of this type for `name` with `parameters` written out at
    /// the values given, the level first when the type states one.
    #[must_use]
    pub fn card_with<'a>(
        &self,
        name: &str,
        parameters: impl IntoIterator<Item = (&'a str, f64)>,
    ) -> String {
        let mut card = format!(".model {name} {} (", self.spice_type);
        if let Some(level) = self.level {
            card.push_str(&format!(" LEVEL={level}"));
        }
        for (parameter, value) in parameters {
            card.push_str(&format!(" {parameter}={value}"));
        }
        card.push_str(" )");
        card
    }
}

/// Every device type and level a card can be, in every dialect that reads
/// it.
pub const DEVICE_MODEL_DEFAULTS: &[DeviceModelDefaults] = &[
    device("D", None, "Diode", junction::DIODE).types(&["DIODE"]),
    device("D", Some(2), "Diode (level 2)", junction::DIODE_LEVEL2).types(&["DIODE"]),
    device(
        "D",
        Some(3),
        "Diode (level 3, geometric)",
        junction::DIODE_LEVEL3,
    )
    .types(&["DIODE"]),
    device(
        "NPN",
        None,
        "NPN transistor (Gummel-Poon)",
        bipolar::GUMMEL_POON_BEST_NGSPICE,
    )
    .levels(&[0, 2])
    .only_in(&[SpiceDialect::BestAvailable, SpiceDialect::Ngspice]),
    device(
        "NPN",
        None,
        "NPN transistor (Gummel-Poon)",
        bipolar::GUMMEL_POON_XYCE,
    )
    .levels(&[0, 2])
    .only_in(&[SpiceDialect::Xyce]),
    device(
        "PNP",
        None,
        "PNP transistor (Gummel-Poon)",
        bipolar::GUMMEL_POON_BEST_NGSPICE,
    )
    .levels(&[0, 2])
    .only_in(&[SpiceDialect::BestAvailable, SpiceDialect::Ngspice])
    .types(&["LPNP"]),
    device(
        "PNP",
        None,
        "PNP transistor (Gummel-Poon)",
        bipolar::GUMMEL_POON_XYCE,
    )
    .levels(&[0, 2])
    .only_in(&[SpiceDialect::Xyce])
    .types(&["LPNP"]),
    device("NPN", Some(4), "NPN transistor (VBIC 1.2)", bipolar::VBIC).levels(&[9, 13]),
    device("PNP", Some(4), "PNP transistor (VBIC 1.2)", bipolar::VBIC).levels(&[9, 13]),
    device("NMOS", Some(1), "N-channel MOSFET (level 1)", mos::MOS1),
    device("PMOS", Some(1), "P-channel MOSFET (level 1)", mos::MOS1),
    device("NMOS", Some(2), "N-channel MOSFET (level 2)", mos::MOS2),
    device("PMOS", Some(2), "P-channel MOSFET (level 2)", mos::MOS2),
    device("NMOS", Some(3), "N-channel MOSFET (level 3)", mos::MOS3),
    device("PMOS", Some(3), "P-channel MOSFET (level 3)", mos::MOS3),
    device("NMOS", Some(6), "N-channel MOSFET (level 6)", mos::MOS6),
    device("PMOS", Some(6), "P-channel MOSFET (level 6)", mos::MOS6),
    device(
        "NMOS",
        Some(9),
        "N-channel MOSFET (level 9)",
        mos::MOS9_BEST,
    )
    .only_in(&[SpiceDialect::BestAvailable]),
    device("NMOS", Some(9), "N-channel MOSFET (level 9)", mos::MOS3)
        .only_in(&[SpiceDialect::Ngspice]),
    device(
        "PMOS",
        Some(9),
        "P-channel MOSFET (level 9)",
        mos::MOS9_BEST,
    )
    .only_in(&[SpiceDialect::BestAvailable]),
    device("PMOS", Some(9), "P-channel MOSFET (level 9)", mos::MOS3)
        .only_in(&[SpiceDialect::Ngspice]),
    device("NMOS", Some(4), "N-channel MOSFET (BSIM1)", mos::BSIM1),
    device("PMOS", Some(4), "P-channel MOSFET (BSIM1)", mos::BSIM1),
    device("NMOS", Some(5), "N-channel MOSFET (BSIM2)", mos::BSIM2)
        .only_in(&[SpiceDialect::Ngspice, SpiceDialect::Xyce]),
    device("PMOS", Some(5), "P-channel MOSFET (BSIM2)", mos::BSIM2)
        .only_in(&[SpiceDialect::Ngspice, SpiceDialect::Xyce]),
    device("VDMOS", None, "Vertical power MOSFET", vdmos::VDMOS_BEST)
        .types(&["NVDMOS", "PVDMOS", "VDMOSN", "VDMOSP"])
        .only_in(&[SpiceDialect::BestAvailable]),
    device(
        "VDMOS",
        None,
        "Vertical power MOSFET",
        vdmos::VDMOS_NGSPICE_XYCE,
    )
    .types(&["NVDMOS", "PVDMOS", "VDMOSN", "VDMOSP"])
    .only_in(&[SpiceDialect::Ngspice, SpiceDialect::Xyce]),
    device(
        "NMOS",
        Some(18),
        "N-channel vertical power MOSFET (level 18)",
        vdmos::VDMOS_LEVEL18,
    ),
    device(
        "PMOS",
        Some(18),
        "P-channel vertical power MOSFET (level 18)",
        vdmos::VDMOS_LEVEL18,
    ),
    device(
        "NMOS",
        Some(49),
        "N-channel MOSFET (BSIM3, level 49)",
        bsim::BSIM3_N,
    )
    .only_in(&[SpiceDialect::BestAvailable, SpiceDialect::Ngspice]),
    device(
        "PMOS",
        Some(49),
        "P-channel MOSFET (BSIM3, level 49)",
        bsim::BSIM3_P,
    )
    .only_in(&[SpiceDialect::BestAvailable, SpiceDialect::Ngspice]),
    device(
        "NMOS",
        Some(49),
        "N-channel MOSFET (BSIM3, level 49)",
        bsim::xyce_bsim3(bsim::BSIM3_N),
    )
    .only_in(&[SpiceDialect::Xyce]),
    device(
        "PMOS",
        Some(49),
        "P-channel MOSFET (BSIM3, level 49)",
        bsim::xyce_bsim3(bsim::BSIM3_P),
    )
    .only_in(&[SpiceDialect::Xyce]),
    device(
        "NMOS",
        Some(9),
        "N-channel MOSFET (BSIM3, level 9)",
        bsim::xyce_bsim3(bsim::BSIM3_N),
    )
    .only_in(&[SpiceDialect::Xyce]),
    device(
        "PMOS",
        Some(9),
        "P-channel MOSFET (BSIM3, level 9)",
        bsim::xyce_bsim3(bsim::BSIM3_P),
    )
    .only_in(&[SpiceDialect::Xyce]),
    // Xyce registers BSIM3 at LEVEL=9 and 49, never 8.
    device(
        "NMOS",
        Some(8),
        "N-channel MOSFET (BSIM3, level 8)",
        bsim::BSIM3_N,
    )
    .only_in(&[SpiceDialect::BestAvailable, SpiceDialect::Ngspice]),
    device(
        "PMOS",
        Some(8),
        "P-channel MOSFET (BSIM3, level 8)",
        bsim::BSIM3_P,
    )
    .only_in(&[SpiceDialect::BestAvailable, SpiceDialect::Ngspice]),
    device("NMOS", Some(54), "N-channel MOSFET (BSIM4)", bsim::BSIM4_N).levels(&[14]),
    device("PMOS", Some(54), "P-channel MOSFET (BSIM4)", bsim::BSIM4_P).levels(&[14]),
    device(
        "NMOS",
        Some(57),
        "N-channel SOI MOSFET (BSIM3-SOI, partially depleted)",
        soi::SOI_PD_N,
    ),
    device(
        "PMOS",
        Some(57),
        "P-channel SOI MOSFET (BSIM3-SOI, partially depleted)",
        soi::SOI_PD_P,
    ),
    device(
        "NMOS",
        Some(56),
        "N-channel SOI MOSFET (BSIM3-SOI, dynamically depleted)",
        soi::SOI_DD_N,
    ),
    device(
        "PMOS",
        Some(56),
        "P-channel SOI MOSFET (BSIM3-SOI, dynamically depleted)",
        soi::SOI_DD_P,
    ),
    // The Best dialect reads LEVEL=55 as EKV 2.6, as LTspice and QSPICE do.,
    device(
        "NMOS",
        Some(55),
        "N-channel SOI MOSFET (BSIM3-SOI, fully depleted)",
        soi::SOI_FD_N,
    )
    .only_in(&[SpiceDialect::Ngspice, SpiceDialect::Xyce]),
    device(
        "PMOS",
        Some(55),
        "P-channel SOI MOSFET (BSIM3-SOI, fully depleted)",
        soi::SOI_FD_P,
    )
    .only_in(&[SpiceDialect::Ngspice, SpiceDialect::Xyce]),
    device("NJF", None, "N-channel JFET", fet::JFET_BEST_NGSPICE)
        .only_in(&[SpiceDialect::BestAvailable, SpiceDialect::Ngspice]),
    device("NJF", None, "N-channel JFET", fet::JFET_XYCE).only_in(&[SpiceDialect::Xyce]),
    device("PJF", None, "P-channel JFET", fet::JFET_BEST_NGSPICE)
        .only_in(&[SpiceDialect::BestAvailable, SpiceDialect::Ngspice]),
    device("PJF", None, "P-channel JFET", fet::JFET_XYCE).only_in(&[SpiceDialect::Xyce]),
    device(
        "NJF",
        Some(2),
        "N-channel JFET (Parker-Skellern)",
        fet::PARKER_SKELLERN,
    ),
    device(
        "PJF",
        Some(2),
        "P-channel JFET (Parker-Skellern)",
        fet::PARKER_SKELLERN,
    ),
    device("NMF", None, "N-channel MESFET (level 1)", fet::MESFET_N1),
    device("NMF", Some(2), "N-channel MESFET (level 2)", fet::MESFET_N2),
    device("NMF", Some(3), "N-channel MESFET (level 3)", fet::MESFET_N2),
    device("NMF", Some(4), "N-channel MESFET (level 4)", fet::MESFET_N2),
    device("NMF", Some(5), "N-channel MESFET (level 5)", fet::MESFET_N5),
    device("NMF", Some(6), "N-channel MESFET (level 6)", fet::MESFET_N6),
    device("PMF", None, "P-channel MESFET (level 1)", fet::MESFET_P1),
    device("PMF", Some(2), "P-channel MESFET (level 2)", fet::MESFET_P2),
    device("PMF", Some(3), "P-channel MESFET (level 3)", fet::MESFET_P2),
    device("PMF", Some(4), "P-channel MESFET (level 4)", fet::MESFET_P2),
    device("PMF", Some(5), "P-channel MESFET (level 5)", fet::MESFET_P5),
    device("PMF", Some(6), "P-channel MESFET (level 6)", fet::MESFET_P6),
    device("NHFET", None, "N-channel HFET (level 1)", fet::MESFET_N5),
    device("NHFET", Some(5), "N-channel HFET (level 5)", fet::MESFET_N5),
    device("NHFET", Some(6), "N-channel HFET (level 6)", fet::MESFET_N6),
    device("PHFET", None, "P-channel HFET (level 1)", fet::MESFET_P5),
    device("PHFET", Some(5), "P-channel HFET (level 5)", fet::MESFET_P5),
    device("PHFET", Some(6), "P-channel HFET (level 6)", fet::MESFET_P6),
    device("R", None, "Resistor", passive::RESISTOR_BEST_XYCE)
        .only_in(&[SpiceDialect::BestAvailable, SpiceDialect::Xyce])
        .types(&["RES", "RESISTOR"]),
    device("R", None, "Resistor", passive::RESISTOR_NGSPICE)
        .only_in(&[SpiceDialect::Ngspice])
        .types(&["RES", "RESISTOR"]),
    device("C", None, "Capacitor", passive::TEMPERATURE_COEFFICIENTS)
        .only_in(&[SpiceDialect::BestAvailable, SpiceDialect::Ngspice])
        .types(&["CAP", "CAPACITOR"]),
    device("C", None, "Capacitor", passive::CAPACITOR_XYCE)
        .only_in(&[SpiceDialect::Xyce])
        .types(&["CAP", "CAPACITOR"]),
    device("L", None, "Inductor", passive::TEMPERATURE_COEFFICIENTS)
        .only_in(&[SpiceDialect::BestAvailable, SpiceDialect::Ngspice])
        .types(&["IND", "INDUCTOR"]),
    device("L", None, "Inductor", passive::INDUCTOR_XYCE)
        .only_in(&[SpiceDialect::Xyce])
        .types(&["IND", "INDUCTOR"]),
    device(
        "SW",
        None,
        "Voltage-controlled switch",
        passive::VOLTAGE_SWITCH_BEST,
    )
    .types(&["VSWITCH", "VSW"])
    .only_in(&[SpiceDialect::BestAvailable]),
    device(
        "SW",
        None,
        "Voltage-controlled switch",
        passive::VOLTAGE_SWITCH_NGSPICE,
    )
    .types(&["VSWITCH", "VSW"])
    .only_in(&[SpiceDialect::Ngspice]),
    device(
        "VSWITCH",
        None,
        "Voltage-controlled switch",
        passive::XYCE_VOLTAGE_SWITCH,
    )
    .types(&["SWITCH"])
    .only_in(&[SpiceDialect::Xyce]),
    device(
        "CSW",
        None,
        "Current-controlled switch",
        passive::CURRENT_SWITCH_BEST_NGSPICE,
    )
    .types(&["ISWITCH", "ISW"])
    .only_in(&[SpiceDialect::BestAvailable, SpiceDialect::Ngspice]),
    device(
        "CSW",
        None,
        "Current-controlled switch",
        passive::CURRENT_SWITCH_XYCE,
    )
    .only_in(&[SpiceDialect::Xyce])
    .types(&["ISW"]),
    device(
        "ISWITCH",
        None,
        "Current-controlled switch",
        passive::XYCE_CURRENT_SWITCH,
    )
    .only_in(&[SpiceDialect::Xyce]),
    device("NIGBT", None, "N-channel IGBT", igbt::IGBT),
    device("PIGBT", None, "P-channel IGBT", igbt::IGBT),
    device("LTRA", None, "Lossy transmission line", lines::LOSSY_LINE),
    device("TXL", None, "Lossy transmission line (TXL)", lines::TXL),
    device(
        "CPL",
        None,
        "Coupled transmission lines",
        lines::COUPLED_LINES,
    ),
    device("URC", None, "Distributed RC line", lines::DISTRIBUTED_RC),
    // A CORE card on a coupling K is Xyce's core; on a lone inductor it is
    // read as the Jiles-Atherton core below, in metres.
    device(
        "CORE",
        None,
        "Magnetic core on coupled windings",
        magnetic::XYCE_CORE,
    ),
    device(
        "JA",
        None,
        "Jiles-Atherton inductor core",
        magnetic::JILES_ATHERTON,
    )
    .types(&["JILES", "JILESATHERTON"]),
    device("MEMRISTOR", Some(2), "Memristor (TEAM)", memristor::TEAM),
];

/// The tables a new card starts from, in the order the New model form lists
/// them: each type and level the default dialect reads, once.
pub fn new_model_types() -> impl Iterator<Item = &'static DeviceModelDefaults> {
    DEVICE_MODEL_DEFAULTS
        .iter()
        .filter(|defaults| defaults.read_in(SpiceDialect::default()))
}

/// The first device type `spice_type` names, compared as SPICE compares
/// names: the one a new card of that type is.
#[must_use]
pub fn device_model_defaults(spice_type: &str) -> Option<&'static DeviceModelDefaults> {
    DEVICE_MODEL_DEFAULTS
        .iter()
        .find(|defaults| defaults.reads_type(spice_type))
}

/// The table a card of `spice_type` at `level` (`None` when the card states
/// none, which SPICE reads as level 1) runs on in the default dialect.
/// `None` for a card the engine runs on a generated model, or does not run.
#[must_use]
pub fn card_defaults(spice_type: &str, level: Option<u32>) -> Option<&'static DeviceModelDefaults> {
    card_defaults_in(spice_type, level, SpiceDialect::default())
}

/// The table a card of `spice_type` at `level` runs on in `dialect`.
#[must_use]
pub fn card_defaults_in(
    spice_type: &str,
    level: Option<u32>,
    dialect: SpiceDialect,
) -> Option<&'static DeviceModelDefaults> {
    DEVICE_MODEL_DEFAULTS.iter().find(|defaults| {
        defaults.reads_type(spice_type) && defaults.reads_level(level) && defaults.read_in(dialect)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_takes_its_types_defaults_only_at_the_level_they_are_for() {
        assert!(
            card_defaults("nmos", None).is_some(),
            "a bare card is level 1"
        );
        assert!(card_defaults("NMOS", Some(1)).is_some());
        assert!(card_defaults("D", None).is_some());
        assert!(card_defaults("XYZ", None).is_none());
    }

    #[test]
    fn a_new_card_is_offered_each_type_and_level_once() {
        let mut seen = std::collections::HashSet::new();
        for defaults in new_model_types() {
            assert!(
                seen.insert((defaults.spice_type, defaults.level)),
                "{} level {:?} twice",
                defaults.spice_type,
                defaults.level
            );
        }
        assert!(seen.contains(&("NMOS", Some(54))));
    }

    #[test]
    fn bsim3_offers_only_the_geometry_parameters_of_the_dialect() {
        for kind in ["NMOS", "PMOS"] {
            let full = card_defaults(kind, Some(49)).unwrap();
            for name in bsim::NGSPICE_GEOMETRY {
                assert!(full.parameter(name).is_some(), "{kind} {name}");
            }
            for level in [9, 49] {
                let xyce = card_defaults_in(kind, Some(level), SpiceDialect::Xyce).unwrap();
                for row in full.parameters {
                    let supported = !bsim::NGSPICE_GEOMETRY.contains(&row.name);
                    assert_eq!(
                        xyce.parameter(row.name),
                        supported.then_some(row),
                        "{kind} {}",
                        row.name
                    );
                }
            }
        }
    }

    #[test]
    fn a_type_alias_reads_its_types_table() {
        for alias in ["NVDMOS", "pvdmos", "VDMOSN", "VDMOSP"] {
            assert_eq!(
                card_defaults(alias, None).map(|defaults| defaults.spice_type),
                Some("VDMOS"),
                "{alias}"
            );
        }
    }

    #[test]
    fn a_parameter_is_found_under_every_spelling_the_engine_reads() {
        let diode = card_defaults("D", None).expect("the diode");
        assert_eq!(diode.parameter("cj0").map(|row| row.name), Some("CJO"));
        assert_eq!(diode.parameter("PB").map(|row| row.name), Some("VJ"));
        assert!(diode.parameter("LCJO").is_none(), "a diode has no bins");
    }

    /// Every name and spelling in a table is unique to one parameter, so a
    /// name never reads two rows.
    #[test]
    fn no_two_rows_of_a_table_share_a_spelling() {
        for defaults in DEVICE_MODEL_DEFAULTS {
            let mut seen = std::collections::HashSet::new();
            for parameter in defaults.parameters {
                for spelling in
                    std::iter::once(parameter.name).chain(parameter.aliases.iter().copied())
                {
                    assert!(
                        seen.insert(spelling.to_ascii_uppercase()),
                        "{} level {:?}: {spelling} twice",
                        defaults.spice_type,
                        defaults.level
                    );
                }
            }
        }
    }
}
