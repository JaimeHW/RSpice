//! The component palette: the one taxonomy of built-in placeable parts.
//!
//! Every native primitive is filed here under its functional group, with the
//! words a reader searches it by. Code models carry their own group on their
//! catalog descriptor; [`palette_rows`] merges the two, so the shelf, the
//! instance catalog and the symbol audit all read one list. The supply rails
//! are filed with the connectivity objects: each places a global net label
//! drawn with its rail symbol.

use std::borrow::Cow;

use crate::schematic::component::Component;
pub use crate::schematic::component_category::ComponentCategory;
use crate::schematic::component_type::ComponentType;
use crate::schematic::device_catalog::{CatalogXspiceDeviceDescriptor, engine_only_xspice_devices};
use crate::schematic::functional_catalog::{FunctionalPartDescriptor, functional_parts};
use crate::schematic::net_label::{NetLabelKind, SupplyGlyph};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComponentPaletteEntry {
    pub kind: ComponentType,
    pub label: &'static str,
    /// What a reader may type for this row besides its label: synonyms, the
    /// family it belongs to, and the SPICE card letter. Matched from word
    /// starts, never as substrings.
    pub keywords: &'static [&'static str],
    /// The symbol skin the row places, as the type's Symbol property names
    /// it; `None` for the type's own artwork.
    pub variant: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComponentPaletteSection {
    pub category: ComponentCategory,
    pub entries: &'static [ComponentPaletteEntry],
}

/// A supply rail the shelf places: a global net label named for the rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupplyPaletteEntry {
    /// The rail's net name, which is also the row's label.
    pub name: &'static str,
    /// What a reader may type for this row besides its name.
    pub keywords: &'static [&'static str],
}

impl SupplyPaletteEntry {
    /// The rail's conventional symbol.
    pub fn glyph(&self) -> SupplyGlyph {
        SupplyGlyph::for_name(self.name)
    }

    /// The label kind the row places.
    pub fn kind(&self) -> NetLabelKind {
        NetLabelKind::supply(self.glyph())
    }
}

/// One row of a functional group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteRow {
    Primitive(&'static ComponentPaletteEntry),
    Functional(&'static FunctionalPartDescriptor),
    Xspice(&'static CatalogXspiceDeviceDescriptor),
    Supply(&'static SupplyPaletteEntry),
    Converter(&'static super::converter_catalog::ConverterDescriptor),
}

impl PaletteRow {
    pub fn label(self) -> &'static str {
        match self {
            Self::Primitive(entry) => entry.label,
            Self::Functional(descriptor) => descriptor.display_name,
            Self::Xspice(descriptor) => descriptor.display_name,
            Self::Supply(entry) => entry.name,
            Self::Converter(descriptor) => descriptor.display_name,
        }
    }
}

const fn entry(
    kind: ComponentType,
    label: &'static str,
    keywords: &'static [&'static str],
) -> ComponentPaletteEntry {
    ComponentPaletteEntry {
        kind,
        label,
        keywords,
        variant: None,
    }
}

/// A row that places `kind` with a symbol skin.
const fn variant(
    kind: ComponentType,
    label: &'static str,
    variant: &'static str,
    keywords: &'static [&'static str],
) -> ComponentPaletteEntry {
    ComponentPaletteEntry {
        kind,
        label,
        keywords,
        variant: Some(variant),
    }
}

use ComponentType as T;

const HIERARCHY: &[ComponentPaletteEntry] = &[
    entry(
        T::Port,
        "Port",
        &["pin", "io", "interface", "terminal", "hierarchical port"],
    ),
    entry(
        T::Ground,
        "Ground",
        &["gnd", "0", "node 0", "common", "reference"],
    ),
    variant(
        T::Ground,
        "Earth Ground",
        "earth",
        &["earth", "protective earth", "pe"],
    ),
    variant(
        T::Ground,
        "Chassis Ground",
        "chassis",
        &["chassis", "frame", "enclosure"],
    ),
];

/// The rails every analog and mixed-signal design draws: the positive rails
/// by their conventional names and by the common board voltages, as KiCad's
/// power library offers them, then the negative or return rails. A board
/// rail is named `3V3` rather than `+3V3`: a strict drawing's net names take
/// no `+`.
const SUPPLIES: &[SupplyPaletteEntry] = &[
    SupplyPaletteEntry {
        name: "VDD",
        keywords: &["vdd", "supply", "rail", "power", "global", "positive"],
    },
    SupplyPaletteEntry {
        name: "VCC",
        keywords: &["vcc", "supply", "rail", "power", "global", "positive"],
    },
    SupplyPaletteEntry {
        name: "3V3",
        keywords: &[
            "3v3", "3.3v", "+3v3", "supply", "rail", "power", "global", "positive",
        ],
    },
    SupplyPaletteEntry {
        name: "5V",
        keywords: &["5v", "+5v", "supply", "rail", "power", "global", "positive"],
    },
    SupplyPaletteEntry {
        name: "12V",
        keywords: &[
            "12v", "+12v", "supply", "rail", "power", "global", "positive",
        ],
    },
    SupplyPaletteEntry {
        name: "VSS",
        keywords: &[
            "vss", "supply", "rail", "power", "global", "negative", "return",
        ],
    },
    SupplyPaletteEntry {
        name: "VEE",
        keywords: &["vee", "supply", "rail", "power", "global", "negative"],
    },
];

const PASSIVES: &[ComponentPaletteEntry] = &[
    entry(T::Resistor, "Resistor", &["r", "res", "resistance", "ohm"]),
    entry(
        T::Capacitor,
        "Capacitor",
        &["c", "cap", "capacitance", "condenser"],
    ),
    variant(
        T::Capacitor,
        "Polarized Capacitor",
        "polarized",
        &["electrolytic", "polarised", "tantalum", "cap"],
    ),
    entry(
        T::Inductor,
        "Inductor",
        &["l", "ind", "inductance", "coil", "choke"],
    ),
    entry(T::Memristor, "Memristor", &["memristive"]),
];

const SOURCES: &[ComponentPaletteEntry] = &[
    entry(
        T::VoltageSource,
        "Voltage Source",
        &[
            "v",
            "vdc",
            "dc voltage",
            "supply",
            "power supply",
            "vcc",
            "vdd",
        ],
    ),
    variant(
        T::VoltageSource,
        "Battery",
        "battery",
        &["cell", "dc source"],
    ),
    entry(
        T::VoltageSourceAc,
        "AC Voltage Source",
        &["vac", "ac", "small signal"],
    ),
    entry(
        T::VoltageSourcePulse,
        "Pulse Voltage Source",
        &["vpulse", "square wave", "clock", "step"],
    ),
    entry(
        T::VoltageSourceSin,
        "Sinusoidal Voltage Source",
        &["vsin", "sine", "sin"],
    ),
    entry(
        T::VoltageSourcePwl,
        "PWL Voltage Source",
        &["vpwl", "piecewise linear"],
    ),
    entry(
        T::VoltageSourcePwlFile,
        "PWL File Voltage Source",
        &["vpwl file", "piecewise linear file", "waveform file"],
    ),
    entry(
        T::VoltageSourceExp,
        "Exponential Voltage Source",
        &["vexp", "exp"],
    ),
    entry(
        T::VoltageSourceSffm,
        "SFFM Voltage Source",
        &["vsffm", "fm", "frequency modulation"],
    ),
    entry(
        T::VoltageSourceAm,
        "AM Voltage Source",
        &["vam", "amplitude modulation"],
    ),
    entry(
        T::VoltageSourcePat,
        "Pattern Voltage Source",
        &["vpat", "bit pattern", "data pattern"],
    ),
    entry(
        T::VoltageSourceNoise,
        "Noise Voltage Source",
        &["vnoise", "trnoise", "white noise"],
    ),
    entry(
        T::VoltageSourceRandom,
        "Random Voltage Source",
        &["vrandom", "trrandom"],
    ),
    entry(
        T::VoltageSourcePrbs,
        "PRBS Voltage Source",
        &["vprbs", "prbs", "lfsr", "pseudo-random bit sequence"],
    ),
    entry(
        T::VoltageSourceMultiTone,
        "Multi-tone Voltage Source",
        &["vtone", "multi-tone", "two-tone", "tone"],
    ),
    entry(
        T::CurrentSource,
        "Current Source",
        &["i", "idc", "dc current", "bias current"],
    ),
    entry(T::CurrentSourceAc, "AC Current Source", &["iac", "ac"]),
    entry(
        T::CurrentSourcePulse,
        "Pulse Current Source",
        &["ipulse", "step"],
    ),
    entry(
        T::CurrentSourceSin,
        "Sinusoidal Current Source",
        &["isin", "sine", "sin"],
    ),
    entry(
        T::CurrentSourcePwl,
        "PWL Current Source",
        &["ipwl", "piecewise linear"],
    ),
    entry(
        T::CurrentSourcePwlFile,
        "PWL File Current Source",
        &["ipwl file", "piecewise linear file"],
    ),
    entry(
        T::CurrentSourceExp,
        "Exponential Current Source",
        &["iexp", "exp"],
    ),
    entry(
        T::CurrentSourceSffm,
        "SFFM Current Source",
        &["isffm", "fm", "frequency modulation"],
    ),
    entry(
        T::CurrentSourceAm,
        "AM Current Source",
        &["iam", "amplitude modulation"],
    ),
    entry(
        T::CurrentSourcePat,
        "Pattern Current Source",
        &["ipat", "bit pattern"],
    ),
    entry(
        T::CurrentSourceNoise,
        "Noise Current Source",
        &["inoise", "trnoise", "white noise"],
    ),
    entry(
        T::CurrentSourceRandom,
        "Random Current Source",
        &["irandom", "trrandom"],
    ),
    entry(
        T::CurrentSourcePrbs,
        "PRBS Current Source",
        &["iprbs", "prbs", "lfsr"],
    ),
    entry(
        T::CurrentSourceMultiTone,
        "Multi-tone Current Source",
        &["itone", "multi-tone", "two-tone"],
    ),
    entry(
        T::ElectronicLoad,
        "Electronic Load",
        &[
            "eload",
            "e-load",
            "electronic load",
            "load",
            "dummy load",
            "sink",
            "constant current",
            "constant resistance",
            "constant power",
            "constant voltage",
            "cc",
            "cr",
            "cp",
            "cv",
            "dynamic load",
            "transient load",
        ],
    ),
];

const SEMICONDUCTORS: &[ComponentPaletteEntry] = &[
    entry(
        T::Diode,
        "Diode",
        &["d", "rectifier", "pn junction", "junction diode"],
    ),
    variant(
        T::Diode,
        "Zener Diode",
        "zener",
        &["zener", "avalanche", "voltage reference", "regulator"],
    ),
    variant(
        T::Diode,
        "Schottky Diode",
        "schottky",
        &["schottky", "barrier diode", "rectifier"],
    ),
    // A zener, a Schottky diode and an LED place with no model: the standard
    // junction would misdescribe each, so the design check asks for one.
    variant(
        T::Diode,
        "LED",
        "led",
        &["led", "light emitting diode", "indicator", "red"],
    ),
    entry(
        T::Nmos,
        "NMOS",
        &[
            "m",
            "mosfet",
            "nfet",
            "nmosfet",
            "n channel",
            "transistor",
            "fet",
            "mos",
        ],
    ),
    entry(
        T::Pmos,
        "PMOS",
        &[
            "mosfet",
            "pfet",
            "pmosfet",
            "p channel",
            "transistor",
            "fet",
            "mos",
        ],
    ),
    entry(
        T::NmosSoi,
        "NMOS SOI",
        &[
            "soi",
            "bsimsoi",
            "mosfet",
            "nfet",
            "silicon on insulator",
            "transistor",
        ],
    ),
    entry(
        T::PmosSoi,
        "PMOS SOI",
        &[
            "soi",
            "bsimsoi",
            "mosfet",
            "pfet",
            "silicon on insulator",
            "transistor",
        ],
    ),
    entry(
        T::NpnBjt,
        "NPN BJT",
        &["q", "bjt", "npn", "bipolar", "transistor"],
    ),
    entry(
        T::PnpBjt,
        "PNP BJT",
        &["bjt", "pnp", "bipolar", "transistor"],
    ),
    entry(
        T::NpnBjt4,
        "NPN BJT (substrate)",
        &[
            "bjt",
            "npn",
            "bipolar",
            "substrate",
            "4 terminal",
            "transistor",
        ],
    ),
    entry(
        T::PnpBjt4,
        "PNP BJT (substrate)",
        &[
            "bjt",
            "pnp",
            "bipolar",
            "substrate",
            "4 terminal",
            "transistor",
        ],
    ),
    entry(
        T::NpnBjt5,
        "NPN BJT (thermal)",
        &[
            "bjt",
            "npn",
            "bipolar",
            "vbic",
            "self heating",
            "5 terminal",
            "transistor",
        ],
    ),
    entry(
        T::PnpBjt5,
        "PNP BJT (thermal)",
        &[
            "bjt",
            "pnp",
            "bipolar",
            "vbic",
            "self heating",
            "5 terminal",
            "transistor",
        ],
    ),
    entry(
        T::Njfet,
        "N-JFET",
        &["j", "jfet", "njf", "n channel", "transistor", "fet"],
    ),
    entry(
        T::Pjfet,
        "P-JFET",
        &["jfet", "pjf", "p channel", "transistor", "fet"],
    ),
    entry(
        T::Nmesfet,
        "N-MESFET",
        &["z", "mesfet", "nmf", "gaas", "statz", "fet", "transistor"],
    ),
    entry(
        T::Pmesfet,
        "P-MESFET",
        &["mesfet", "pmf", "gaas", "fet", "transistor"],
    ),
    entry(
        T::NVdmos,
        "N-VDMOS",
        &[
            "vdmos",
            "power mosfet",
            "mosfet",
            "nfet",
            "power fet",
            "transistor",
        ],
    ),
    entry(
        T::PVdmos,
        "P-VDMOS",
        &[
            "vdmos",
            "power mosfet",
            "mosfet",
            "pfet",
            "power fet",
            "transistor",
        ],
    ),
];

const AMPLIFIERS: &[ComponentPaletteEntry] = &[entry(
    T::OpAmp,
    "Ideal Op-Amp",
    &[
        "opamp",
        "operational amplifier",
        "amplifier",
        "amp",
        "ideal op amp",
    ],
)];

const CONTROLLED: &[ComponentPaletteEntry] = &[
    entry(
        T::Vcvs,
        "VCVS (E)",
        &[
            "e",
            "vcvs",
            "voltage controlled voltage source",
            "controlled source",
            "dependent source",
            "gain block",
        ],
    ),
    entry(
        T::Vccs,
        "VCCS (G)",
        &[
            "g",
            "vccs",
            "voltage controlled current source",
            "transconductance",
            "controlled source",
            "dependent source",
        ],
    ),
    entry(
        T::Ccvs,
        "CCVS (H)",
        &[
            "h",
            "ccvs",
            "current controlled voltage source",
            "transresistance",
            "controlled source",
            "dependent source",
        ],
    ),
    entry(
        T::Cccs,
        "CCCS (F)",
        &[
            "f",
            "cccs",
            "current controlled current source",
            "current gain",
            "controlled source",
            "dependent source",
        ],
    ),
    entry(
        T::VSwitch,
        "V-Switch (S)",
        &["s", "switch", "vswitch", "voltage controlled switch"],
    ),
    entry(
        T::ISwitch,
        "I-Switch (W)",
        &["w", "switch", "iswitch", "csw", "current controlled switch"],
    ),
    entry(
        T::GenericSwitch,
        "Expression Switch (S)",
        &["switch", "behavioral switch"],
    ),
];

const DIGITAL: &[ComponentPaletteEntry] = &[
    entry(
        T::XspiceBuffer,
        "Buffer (event-driven)",
        &["logic", "digital buffer"],
    ),
    entry(
        T::XspiceInverter,
        "Inverter (event-driven)",
        &["not", "not gate", "logic"],
    ),
    entry(
        T::XspiceTristate,
        "Tri-State Buffer (event-driven)",
        &["tristate", "three state", "logic"],
    ),
    entry(
        T::XspiceAndGate,
        "AND Gate (event-driven)",
        &["and", "logic"],
    ),
    entry(T::XspiceOrGate, "OR Gate (event-driven)", &["or", "logic"]),
    entry(
        T::XspiceNandGate,
        "NAND Gate (event-driven)",
        &["nand", "logic"],
    ),
    entry(
        T::XspiceNorGate,
        "NOR Gate (event-driven)",
        &["nor", "logic"],
    ),
    entry(
        T::XspiceXorGate,
        "XOR Gate (event-driven)",
        &["xor", "exclusive or", "logic"],
    ),
    entry(
        T::XspiceDFlipFlop,
        "D Flip-Flop (event-driven)",
        &["dff", "flip flop", "flop", "register"],
    ),
    entry(
        T::XspiceJkFlipFlop,
        "JK Flip-Flop (event-driven)",
        &["jkff", "flip flop", "flop"],
    ),
    entry(
        T::XspiceSrLatch,
        "SR Latch (event-driven)",
        &["latch", "set reset"],
    ),
    entry(
        T::XspiceAdcBridge,
        "ADC Bridge",
        &["adc", "analog to digital", "bridge"],
    ),
    entry(
        T::XspiceDacBridge,
        "DAC Bridge",
        &["dac", "digital to analog", "bridge"],
    ),
];

const BEHAVIORAL: &[ComponentPaletteEntry] = &[
    entry(
        T::BehavioralSource,
        "Behavioral Source",
        &[
            "b",
            "bsource",
            "expression",
            "arbitrary source",
            "behavioral voltage",
            "behavioral current",
        ],
    ),
    entry(
        T::XspiceSummer,
        "Summer",
        &["sum", "adder", "summing junction"],
    ),
    entry(
        T::XspiceMultiplier,
        "Multiplier",
        &["multiply", "product", "mixer"],
    ),
    entry(
        T::XspiceDivider,
        "Divider",
        &["divide", "quotient", "ratio"],
    ),
    entry(
        T::XspiceLimiter,
        "Limiter",
        &["clamp", "clip", "saturation"],
    ),
    entry(
        T::XspiceIntegrator,
        "Integrator",
        &["integral", "integrate"],
    ),
    entry(
        T::XspiceDifferentiator,
        "Differentiator",
        &["derivative", "differentiate"],
    ),
];

const MAGNETICS: &[ComponentPaletteEntry] = &[
    entry(
        T::Transformer,
        "Transformer",
        &["xfmr", "coupled inductors", "magnetics"],
    ),
    entry(
        T::CoupledInductor,
        "K Coupling",
        &[
            "k",
            "mutual inductance",
            "coupling coefficient",
            "coupled inductors",
        ],
    ),
    entry(
        T::SaturableInductor,
        "Saturable Inductor",
        &["jiles atherton", "saturation", "nonlinear inductor", "core"],
    ),
];

const LINES: &[ComponentPaletteEntry] = &[
    entry(
        T::TransmissionLine,
        "Transmission Line",
        &["t", "tline", "lossless line", "delay line", "coax"],
    ),
    entry(
        T::LossyTransmissionLine,
        "Lossy Transmission Line",
        &["o", "ltra", "lossy line", "rlgc"],
    ),
    entry(
        T::CoupledTransmissionLine,
        "Coupled Transmission Line",
        &["p", "cpl", "multiconductor line", "coupled line"],
    ),
    entry(
        T::RfPort,
        "RF Port",
        &["port", "s parameters", "termination", "50 ohm"],
    ),
];

const PROBES: &[ComponentPaletteEntry] = &[
    entry(
        T::LoopProbe,
        "Loop Probe",
        &[
            "stability",
            "loop gain",
            "phase margin",
            "middlebrook",
            "tian",
            "probe",
        ],
    ),
    entry(
        T::DiffLoopProbe,
        "Differential Loop Probe",
        &[
            "stability",
            "loop gain",
            "differential",
            "common mode",
            "cmfb",
            "probe",
        ],
    ),
];

const PALETTE: &[ComponentPaletteSection] = &[
    ComponentPaletteSection {
        category: ComponentCategory::HierarchyConnectivity,
        entries: HIERARCHY,
    },
    ComponentPaletteSection {
        category: ComponentCategory::Passives,
        entries: PASSIVES,
    },
    ComponentPaletteSection {
        category: ComponentCategory::Sources,
        entries: SOURCES,
    },
    ComponentPaletteSection {
        category: ComponentCategory::Semiconductors,
        entries: SEMICONDUCTORS,
    },
    ComponentPaletteSection {
        category: ComponentCategory::AmplifiersComparators,
        entries: AMPLIFIERS,
    },
    ComponentPaletteSection {
        category: ComponentCategory::ControlledSourcesSwitches,
        entries: CONTROLLED,
    },
    ComponentPaletteSection {
        category: ComponentCategory::DigitalEventDriven,
        entries: DIGITAL,
    },
    ComponentPaletteSection {
        category: ComponentCategory::BehavioralMath,
        entries: BEHAVIORAL,
    },
    ComponentPaletteSection {
        category: ComponentCategory::Magnetics,
        entries: MAGNETICS,
    },
    ComponentPaletteSection {
        category: ComponentCategory::LinesRf,
        entries: LINES,
    },
    ComponentPaletteSection {
        category: ComponentCategory::ProbesMeters,
        entries: PROBES,
    },
];

pub fn component_palette() -> &'static [ComponentPaletteSection] {
    PALETTE
}

/// The supply rails, in shelf order.
pub fn supply_palette() -> &'static [SupplyPaletteEntry] {
    SUPPLIES
}

/// The skins a part's Symbol row offers that no palette row places: a
/// device the shelf leaves to the libraries, or another drawing of the same
/// device. Each is named as the palette names its own rows, and apart from
/// the type's own drawing, so the Symbol row never offers two alike.
const UNSHELVED_SKINS: &[(ComponentType, &str, &str)] = &[
    (T::Diode, "tunnel", "Tunnel Diode"),
    (T::VoltageSource, "battery_multi_cell", "Multi-Cell Battery"),
    (T::NpnBjt, "discrete", "NPN BJT (discrete)"),
    (T::PnpBjt, "discrete", "PNP BJT (discrete)"),
    (T::Njfet, "discrete", "N-JFET (discrete)"),
    (T::Pjfet, "discrete", "P-JFET (discrete)"),
];

/// The skin a Symbol row stores for a type's own drawing.
const OWN_SKIN: &str = "default";

/// What a placed part is called wherever the product says what kind of part
/// it is: the label of the palette row that places it, read from the
/// palette's own rows, so a zener is "Zener Diode" on the shelf, in its
/// inspector's title and in a selection's table alike.
///
/// Asked of the part's type and the skin it is drawn with; no skin, or the
/// type's own, is the type's own row. A skin no row places has the name
/// [`UNSHELVED_SKINS`] gives it, and a type no row places keeps its display
/// name. A skin nothing names, such as one an older drawing left, is the
/// type's name with the skin's words after it, never the bare key.
pub fn part_kind_name(kind: ComponentType, skin: Option<&str>) -> Cow<'static, str> {
    let Some(skin) = skin
        .map(str::trim)
        .filter(|skin| !skin.is_empty() && !skin.eq_ignore_ascii_case(OWN_SKIN))
    else {
        return Cow::Borrowed(primitive_name(kind));
    };
    named_skin(kind, skin).map_or_else(
        || {
            Cow::Owned(format!(
                "{} ({})",
                primitive_name(kind),
                skin.replace(['_', '-'], " ")
            ))
        },
        Cow::Borrowed,
    )
}

impl Component {
    /// What kind of part this is, wherever the product names it: the
    /// [`part_kind_name`] of its type and the skin it is drawn with.
    #[must_use]
    pub fn kind_name(&self) -> Cow<'static, str> {
        part_kind_name(self.kind, self.symbol_variant.as_deref())
    }
}

/// The label of the row that places `kind` in its own drawing, else the
/// type's display name.
pub fn primitive_name(kind: ComponentType) -> &'static str {
    palette_entries()
        .find(|entry| entry.kind == kind && entry.variant.is_none())
        .map_or(kind.display_name(), |entry| entry.label)
}

/// The article a sentence sets before `name`, a part's name: "an" where the
/// name is spoken starting with a vowel sound ("an Inductor", "an LED", "an
/// NPN BJT"), else "a" ("a Resistor", "a PNP BJT").
///
/// A word starting with a vowel letter takes "an". An initialism, read
/// letter by letter, takes "an" where its first letter's name starts with a
/// vowel sound: A, E, F, H, I, L, M, N, O, R, S and X. A capitalised word
/// read as a word, as a gate's or a source function's is, is a word.
#[must_use]
pub fn indefinite_article(name: &str) -> &'static str {
    let first = name
        .trim_start()
        .split([' ', '-', '/', '('])
        .next()
        .unwrap_or_default();
    let Some(letter) = first.chars().next() else {
        return "a";
    };
    let initialism = first.chars().any(char::is_alphabetic)
        && !first.chars().any(char::is_lowercase)
        && !READ_AS_WORDS.contains(&first);
    let vowel_sounds = if initialism { "AEFHILMNORSX" } else { "AEIOU" };
    if vowel_sounds.contains(letter.to_ascii_uppercase()) {
        "an"
    } else {
        "a"
    }
}

/// Capitalised words a part's name or a source's function starts with that
/// are read as words, not letter by letter, where the two would take
/// different articles: "a NAND Gate", "a SIN source".
const READ_AS_WORDS: &[&str] = &["NAND", "NOR", "SIN"];

/// The name a palette row or [`UNSHELVED_SKINS`] gives `kind` drawn as
/// `skin`.
fn named_skin(kind: ComponentType, skin: &str) -> Option<&'static str> {
    palette_entries()
        .find(|entry| {
            entry.kind == kind
                && entry
                    .variant
                    .is_some_and(|variant| variant.eq_ignore_ascii_case(skin))
        })
        .map(|entry| entry.label)
        .or_else(|| {
            UNSHELVED_SKINS
                .iter()
                .find(|(own, key, _)| *own == kind && key.eq_ignore_ascii_case(skin))
                .map(|(.., name)| *name)
        })
}

/// Every native row of the palette, in shelf order.
fn palette_entries() -> impl Iterator<Item = &'static ComponentPaletteEntry> {
    PALETTE.iter().flat_map(|section| section.entries)
}

/// Every row filed under `category`: its native primitives in palette order,
/// its functional parts in catalog order, then its code models by name, then
/// (for the connectivity group) the supply rails. A code model that duplicates
/// a native part carries no group and is never listed; it stays valid in
/// netlists.
pub fn palette_rows(category: ComponentCategory) -> Vec<PaletteRow> {
    let mut rows = PALETTE
        .iter()
        .filter(|section| section.category == category)
        .flat_map(|section| section.entries.iter().map(PaletteRow::Primitive))
        .collect::<Vec<_>>();
    // The multi-bit converters stand just before the one-bit bridges, so a
    // search for "adc" lists the converter first.
    if let Some(bridges) = rows.iter().position(|row| {
        matches!(row, PaletteRow::Primitive(entry) if entry.kind == ComponentType::XspiceAdcBridge)
    }) {
        rows.splice(
            bridges..bridges,
            super::converter_catalog::converter_parts()
                .iter()
                .map(PaletteRow::Converter),
        );
    }
    rows.extend(
        functional_parts()
            .iter()
            .filter(|descriptor| descriptor.category == category)
            .map(PaletteRow::Functional),
    );
    let mut models = engine_only_xspice_devices()
        .iter()
        .filter(|descriptor| descriptor.category == Some(category))
        .collect::<Vec<_>>();
    models.sort_by_key(|descriptor| descriptor.display_name);
    rows.extend(models.into_iter().map(PaletteRow::Xspice));
    if category == ComponentCategory::HierarchyConnectivity {
        rows.extend(SUPPLIES.iter().map(PaletteRow::Supply));
    }
    rows
}

/// The search words for a model-library part's device class, in the class
/// vocabulary the unified part index publishes (`diode`, `mosfet-n`, …).
///
/// A part is found by its number, and by what it is: `transistor` finds every
/// BJT and MOSFET card whatever its number says.
pub fn device_class_keywords(class: &str) -> &'static [&'static str] {
    match class {
        "diode" => &["diode", "rectifier"],
        "bjt-npn" => &["bjt", "npn", "bipolar", "transistor"],
        "bjt-pnp" => &["bjt", "pnp", "bipolar", "transistor"],
        "jfet-n" => &["jfet", "njf", "transistor", "fet"],
        "jfet-p" => &["jfet", "pjf", "transistor", "fet"],
        "mosfet-n" => &["mosfet", "nmos", "nfet", "transistor", "fet"],
        "mosfet-p" => &["mosfet", "pmos", "pfet", "transistor", "fet"],
        "mosfet-vdmos" => &["mosfet", "vdmos", "power mosfet", "transistor", "fet"],
        "mesfet-n" | "mesfet-p" => &["mesfet", "gaas", "fet", "transistor"],
        "switch" => &["switch", "voltage controlled switch"],
        "switch-current" => &["switch", "current controlled switch"],
        "resistor" => &["resistor"],
        "capacitor" => &["capacitor"],
        "inductor" => &["inductor"],
        "coupling" => &["coupling", "mutual inductance"],
        "magnetic-core" => &["core", "magnetic core"],
        "transmission-line" => &["transmission line", "tline"],
        "distributed-rc" => &["distributed rc", "rc line", "urc"],
        "piezo" => &["piezo", "crystal", "resonator"],
        "opamp" => &["opamp", "operational amplifier", "amplifier"],
        "subckt" => &["subcircuit", "subckt", "macromodel"],
        "digital" | "digital-behavioral" => &["digital", "logic"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::properties::{PropertyCatalog, PropertyValue};

    /// Every palette row names the part it places by its own label, so a
    /// part reads the same placed as it did on the shelf.
    #[test]
    fn every_placed_part_is_named_by_the_row_that_places_it() {
        for entry in palette_entries() {
            assert_eq!(
                part_kind_name(entry.kind, entry.variant),
                entry.label,
                "{:?} drawn as {:?}",
                entry.kind,
                entry.variant
            );
        }
        assert_eq!(
            part_kind_name(ComponentType::Diode, Some("default")),
            "Diode"
        );
        assert_eq!(
            part_kind_name(ComponentType::Diode, Some(" Zener ")),
            "Zener Diode"
        );
    }

    /// Every skin a part's Symbol row offers has a name of its own, apart
    /// from every other skin of that part, and never its stored key.
    #[test]
    fn every_skin_the_symbol_row_offers_has_a_readable_name() {
        let catalog = PropertyCatalog::new();
        let mut offered = 0;
        for kind in ComponentType::ALL {
            let Some(PropertyValue::Enum { options, .. }) = catalog
                .get(kind)
                .and_then(|sheet| sheet.get("symbol"))
                .map(|definition| &definition.default_value)
            else {
                continue;
            };
            let names = options
                .iter()
                .map(|skin| {
                    let named = skin == OWN_SKIN || named_skin(kind, skin).is_some();
                    assert!(named, "{kind:?} drawn as {skin:?} has no name");
                    let name = part_kind_name(kind, Some(skin));
                    assert_ne!(name, skin.as_str(), "{kind:?} shows its key");
                    name
                })
                .collect::<Vec<_>>();
            let distinct = names.iter().collect::<std::collections::BTreeSet<_>>();
            assert_eq!(distinct.len(), names.len(), "{kind:?} offers {names:?}");
            offered += options.len();
        }
        assert!(offered > 0, "the catalog offers skins");
    }

    /// A skin nothing names reads as the type's name with the skin's words
    /// after it, not as a bare key.
    #[test]
    fn a_skin_nothing_names_is_read_after_its_types_name() {
        assert_eq!(
            part_kind_name(ComponentType::Diode, Some("power_rectifier")),
            "Diode (power rectifier)"
        );
    }

    /// A part's name takes the article its spoken sound asks for: a vowel
    /// letter, or an initialism whose first letter's name starts with a
    /// vowel sound, takes "an".
    #[test]
    fn a_part_name_takes_the_article_its_sound_asks_for() {
        for (name, article) in [
            ("Inductor", "an"),
            ("LED", "an"),
            ("NMOS", "an"),
            ("NPN BJT", "an"),
            ("Resistor", "a"),
            ("Voltage Source", "a"),
            ("Zener Diode", "a"),
            ("Ideal Op-Amp", "an"),
            ("PNP BJT", "a"),
            ("N-JFET", "an"),
            ("V-Switch (S)", "a"),
            ("RF Port", "an"),
            ("NAND Gate (event-driven)", "a"),
            ("diode/varactor", "a"),
        ] {
            assert_eq!(indefinite_article(name), article, "{name}");
        }
    }
}
