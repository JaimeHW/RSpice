//! What is compiled into the binary: the functional part library, the named
//! devices ([`parts`]), the Verilog-A modules shipped beside them, and the
//! generic cards a device with no chosen model runs.
//!
//! The functional library is the `rspice-functional` pack authored in this
//! repository, one file per group of parts, embedded so the same functional
//! parts exist on every platform.
//! This module hands out its bytes and nothing more: interpreting them is the
//! parser's job, and `netlist::builtin_subcircuit` does it there. The generic
//! cards carry no text at all; [`GenericDeviceFamily`] names them, and both
//! the netlist's model-existence check and the engine read that one table.

pub mod parts;

/// The functional parts placed from the Component shelf: RSpice-authored
/// subcircuits (op-amp, comparator, timer, gates, ...) built on the native
/// special-function devices. Resolved by name, so a deck may instantiate
/// them without an include. Pages list the parts in the order they stand here.
#[doc(hidden)]
pub const FUNCTIONAL_LIB: &str = concat!(
    include_str!("../../../models/spice/functional/amplifiers.lib"),
    include_str!("../../../models/spice/functional/logic.lib"),
    include_str!("../../../models/spice/functional/timing.lib"),
    include_str!("../../../models/spice/functional/passives.lib"),
    include_str!("../../../models/spice/functional/protection.lib"),
    include_str!("../../../models/spice/functional/semiconductors.lib"),
    include_str!("../../../models/spice/functional/sensors.lib"),
    include_str!("../../../models/spice/functional/regulators.lib"),
    include_str!("../../../models/spice/functional/tubes.lib"),
    include_str!("../../../models/spice/functional/lines_rf.lib"),
);

/// A Verilog-A module placed from the Component shelf, as the functional
/// parts are. A deck instantiates it by `name` with no source line, and the
/// engine compiles `source` when a deck does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibraryModule {
    /// The master an X line names.
    pub name: &'static str,
    /// The module `source` declares.
    pub module: &'static str,
    /// The source's path relative to `models/veriloga`.
    pub path: &'static str,
    pub source: &'static str,
}

/// Every Verilog-A module a deck may instantiate with no source line.
pub const LIBRARY_MODULES: &[LibraryModule] = &[
    LibraryModule {
        name: "RSPICE_FN_ANALOG_MUX",
        module: "analog_mux",
        path: "behavioral/analog_mux/analog_mux.va",
        source: include_str!("../../../models/veriloga/behavioral/analog_mux/analog_mux.va"),
    },
    LibraryModule {
        name: "RSPICE_FN_PHASE_VCO",
        module: "phase_vco",
        path: "behavioral/phase_vco/phase_vco.va",
        source: include_str!("../../../models/veriloga/behavioral/phase_vco/phase_vco.va"),
    },
    LibraryModule {
        name: "RSPICE_FN_ZFILTER",
        module: "zfilter",
        path: "behavioral/zfilter/zfilter.va",
        source: include_str!("../../../models/veriloga/behavioral/zfilter/zfilter.va"),
    },
];

/// The shipped module an X line naming `name` instantiates, ignoring case.
pub fn library_module(name: &str) -> Option<&'static LibraryModule> {
    LIBRARY_MODULES
        .iter()
        .find(|module| module.name.eq_ignore_ascii_case(name))
}

/// Whether a shipped module's name stands anywhere in `deck`, ignoring case, so
/// building it may compile one. A name in a comment counts too.
pub fn names_library_module(deck: &str) -> bool {
    let deck = deck.as_bytes();
    LIBRARY_MODULES.iter().any(|module| {
        let name = module.name.as_bytes();
        deck.windows(name.len())
            .any(|text| text.eq_ignore_ascii_case(name))
    })
}

/// The version of the library above: the application's own. A project
/// keeps it beside the text of each functional part it places.
pub const LIBRARY_VERSION: &str = env!("CARGO_PKG_VERSION");

/// A device family whose placement runs the standard SPICE defaults when no
/// model is chosen: the model a device runs when nobody chose one.
///
/// A device that names one of the generic type names below and finds no
/// `.MODEL` of that name in its deck runs an empty card of that type, so the
/// engine's standard SPICE defaults (`library::DEVICE_MODEL_DEFAULTS`) apply.
/// That is what LTspice's default devices do: a bare NPN is `Q1 c b e NPN`
/// over `.model NPN NPN`. A user's own `.model NPN NPN(BF=200)` always wins,
/// because the generic card is consulted only when the deck defines no model
/// of that name.
///
/// A card carries nothing but its type, and the level that selects the
/// device law where its type alone does not. No parameter value is written
/// here: a generic card that stated `BF=100` would be a part nobody chose.
///
/// Every consumer reads this one table: the netlist generator names the card
/// a bare placement runs, the model-existence check accepts the names, and
/// the engine binds them, so a bare placement means the same thing in the
/// editor, in the deck and in the solver.
///
/// A device the standard defaults would misdescribe has no entry. A zener
/// with no breakdown, or a Schottky diode or LED with a silicon junction, is
/// silently wrong, so such a placement must be given a model instead. So is a
/// self-heating bipolar: VBIC's defaults carry no thermal resistance, so its
/// dT terminal joins nothing and the matrix is singular.
///
/// Polarity is part of the family because it is part of the card: an
/// n-channel and a p-channel placement are different devices, not one device
/// with a sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GenericDeviceFamily {
    /// Junction diode.
    Diode,
    /// NPN bipolar transistor (Gummel-Poon).
    NpnBjt,
    /// PNP bipolar transistor (Gummel-Poon).
    PnpBjt,
    /// n-channel junction FET.
    Njfet,
    /// p-channel junction FET.
    Pjfet,
    /// n-channel MESFET.
    Nmesfet,
    /// p-channel MESFET.
    Pmesfet,
    /// n-channel MOSFET (level 1).
    Nmos,
    /// p-channel MOSFET (level 1).
    Pmos,
    /// n-channel vertical power MOSFET.
    NVdmos,
    /// p-channel vertical power MOSFET.
    PVdmos,
    /// n-channel partially depleted SOI MOSFET (BSIMSOI).
    NmosSoi,
    /// p-channel partially depleted SOI MOSFET (BSIMSOI).
    PmosSoi,
}

impl GenericDeviceFamily {
    /// Every family with a generic card.
    pub const ALL: &'static [Self] = &[
        Self::Diode,
        Self::NpnBjt,
        Self::PnpBjt,
        Self::Njfet,
        Self::Pjfet,
        Self::Nmesfet,
        Self::Pmesfet,
        Self::Nmos,
        Self::Pmos,
        Self::NVdmos,
        Self::PVdmos,
        Self::NmosSoi,
        Self::PmosSoi,
    ];

    /// The card's name.
    #[must_use]
    pub const fn model_name(self) -> &'static str {
        match self {
            Self::Diode => "D",
            Self::NpnBjt => "NPN",
            Self::PnpBjt => "PNP",
            Self::Njfet => "NJF",
            Self::Pjfet => "PJF",
            Self::Nmesfet => "NMF",
            Self::Pmesfet => "PMF",
            Self::Nmos => "NMOS",
            Self::Pmos => "PMOS",
            Self::NVdmos => "NVDMOS",
            Self::PVdmos => "PVDMOS",
            Self::NmosSoi => "NMOS_SOI",
            Self::PmosSoi => "PMOS_SOI",
        }
    }

    /// The card's SPICE model type: its name, except where one type serves
    /// two device laws and the level tells them apart.
    #[must_use]
    pub const fn model_type(self) -> &'static str {
        match self {
            Self::NmosSoi => "NMOS",
            Self::PmosSoi => "PMOS",
            family => family.model_name(),
        }
    }

    /// The `LEVEL` the card states, where its type alone does not select the
    /// device law: the partially depleted BSIMSOI for an SOI MOSFET. Every
    /// other card states none, and its type's own default law applies.
    #[must_use]
    pub const fn level(self) -> Option<u32> {
        match self {
            Self::NmosSoi | Self::PmosSoi => Some(57),
            _ => None,
        }
    }

    /// The card's whole text, as a deck would state it.
    #[must_use]
    pub fn card_source(self) -> String {
        match self.level() {
            Some(level) => format!(
                ".model {} {} (LEVEL={level})",
                self.model_name(),
                self.model_type()
            ),
            None => format!(".model {} {}", self.model_name(), self.model_type()),
        }
    }

    /// The family whose generic card is called `name`, compared without
    /// regard to case, as SPICE compares model names.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|family| family.model_name().eq_ignore_ascii_case(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name counts wherever it stands: behind a continuation mark, in lower
    /// case, or with a comment straight behind it.
    #[test]
    fn a_library_modules_name_is_found_anywhere_in_a_deck() {
        for deck in [
            "X1 in out RSPICE_FN_ZFILTER fs=1e6",
            "X1 in out\n+RSPICE_FN_ZFILTER",
            "x1 in out rspice_fn_zfilter",
            "x1 in out rspice_fn_zfilter;a filter",
        ] {
            assert!(names_library_module(deck), "{deck}");
        }
        for deck in ["", "R1 in out 1k", "X1 in out RSPICE_FN_ZFILTE"] {
            assert!(!names_library_module(deck), "{deck}");
        }
    }

    #[test]
    fn names_resolve_without_regard_to_case_and_unknown_names_do_not() {
        assert_eq!(
            GenericDeviceFamily::named("npn"),
            Some(GenericDeviceFamily::NpnBjt)
        );
        assert_eq!(
            GenericDeviceFamily::named("PVdmos"),
            Some(GenericDeviceFamily::PVdmos)
        );
        assert_eq!(
            GenericDeviceFamily::named("nmos_soi"),
            Some(GenericDeviceFamily::NmosSoi)
        );
        assert_eq!(GenericDeviceFamily::named("VDMOS"), None);
        assert_eq!(GenericDeviceFamily::named("RSPICE_NPN"), None);
    }

    /// A card states its type and at most the level that selects its law:
    /// never a parameter value.
    #[test]
    fn cards_carry_no_parameter_value() {
        assert_eq!(GenericDeviceFamily::NpnBjt.card_source(), ".model NPN NPN");
        assert_eq!(
            GenericDeviceFamily::PmosSoi.card_source(),
            ".model PMOS_SOI PMOS (LEVEL=57)"
        );
        for family in GenericDeviceFamily::ALL {
            let card = family.card_source();
            let parameters = card
                .split_whitespace()
                .filter(|token| token.contains('='))
                .collect::<Vec<_>>();
            assert!(
                parameters.iter().all(|token| token.starts_with("(LEVEL=")),
                "{card}"
            );
        }
    }
}
