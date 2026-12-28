//! The passive, protection, electromechanical and power-semiconductor
//! functional parts. Each default describes a sensible generic part of its
//! kind; none is any manufacturer's part.

use rspice_design_model::symbol_pin::SymbolPinSide;

use crate::symbol_generation::GENERATED_WIDTH;

use super::{
    ComponentCategory, FunctionalArtwork, FunctionalBlock, FunctionalParameter,
    FunctionalPartDescriptor, FunctionalPin, FunctionalPreset, FunctionalPresetChoice, In, InOut,
    Out, SettingArtwork, choice, number, pin, selector,
};

/// Two terminals on the block's centre line, one each side.
const TWO_TERMINAL_BLOCK: FunctionalBlock = FunctionalBlock {
    width: GENERATED_WIDTH,
    height: 20,
    pins: &[(SymbolPinSide::Left, -30, 0), (SymbolPinSide::Right, 30, 0)],
};

const TWO_TERMINAL_PINS: &[FunctionalPin] = &[pin("A", InOut), pin("B", InOut)];

const POTENTIOMETER_PINS: &[FunctionalPin] = &[pin("A", InOut), pin("W", InOut), pin("B", InOut)];

/// The ends on the block's centre line, the wiper on its upper edge, high
/// enough above the zigzag for its arrow.
const POTENTIOMETER_BLOCK: FunctionalBlock = FunctionalBlock {
    width: GENERATED_WIDTH,
    height: 40,
    pins: &[
        (SymbolPinSide::Left, -30, 0),
        (SymbolPinSide::Top, 0, -20),
        (SymbolPinSide::Right, 30, 0),
    ],
};

/// A 10 kΩ linear potentiometer at mid travel.
const POTENTIOMETER_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "R",
        "Resistance",
        "Ω",
        "10k",
        "Resistance between the two ends, A and B.",
    ),
    number(
        "POS",
        "Wiper position",
        "",
        "0.5",
        "Where the wiper sits along the travel: 0 at A, 1 at B. A value outside that range counts as the nearer end.",
    ),
    selector(
        "TAPER",
        "Taper",
        "Linear",
        "How the resistance from A to the wiper grows along the travel: evenly, or as an audio taper's, a tenth of the resistance at mid travel.",
        &[choice("Linear", "0"), choice("Logarithmic", "1")],
    ),
];

pub(super) const POTENTIOMETER: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.potentiometer",
    display_name: "Potentiometer",
    subcircuit: "RSPICE_FN_POT",
    pins: POTENTIOMETER_PINS,
    symbol_asset: "functional_potentiometer.svg",
    block: Some(POTENTIOMETER_BLOCK),
    keywords: &[
        "pot",
        "potentiometer",
        "trimmer",
        "variable resistor",
        "rheostat",
        "wiper",
        "volume control",
    ],
    category: ComponentCategory::Passives,
    parameters: POTENTIOMETER_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};

/// The resistor's block with room under the zigzag for the bar's foot and the
/// lettering.
const THERMISTOR_BLOCK: FunctionalBlock = FunctionalBlock {
    width: GENERATED_WIDTH,
    height: 40,
    pins: &[(SymbolPinSide::Left, -30, 0), (SymbolPinSide::Right, 30, 0)],
};

/// A 10 kΩ sensing NTC.
const THERMISTOR_PARAMETERS: &[FunctionalParameter] = &[
    selector(
        "TYPE",
        "Type",
        "NTC",
        "NTC: the resistance falls as it warms, following the B value. PTC: the resistance stays low until the switching temperature and then rises steeply.",
        &[choice("NTC", "0"), choice("PTC", "1")],
    ),
    number(
        "R25",
        "Resistance at 25 °C",
        "Ω",
        "10k",
        "Resistance at 25 °C with no self-heating.",
    ),
    number(
        "BETA",
        "B value",
        "K",
        "3977",
        "The resistance at absolute temperature T is R25·exp(B·(1/T - 1/298.15)).",
    )
    .when("TYPE", &["NTC"]),
    number(
        "TREF",
        "Switching temperature",
        "°C",
        "120",
        "Temperature at which the resistance is twice the resistance at 25 °C.",
    )
    .when("TYPE", &["PTC"]),
    number(
        "ALPHA",
        "Temperature coefficient",
        "%/K",
        "16",
        "How fast the resistance rises well above the switching temperature, in percent per kelvin. At the switching temperature it rises half as fast.",
    )
    .when("TYPE", &["PTC"]),
    number(
        "RMAX",
        "Largest resistance",
        "Ω",
        "1.4Meg",
        "Largest resistance of a PTC. It acts in parallel with the rest, so keep it far above R25.",
    )
    .when("TYPE", &["PTC"]),
    number(
        "DISS",
        "Dissipation factor",
        "W/K",
        "7m",
        "Power that warms the part by one kelvin. 0 leaves self-heating out.",
    ),
    number(
        "TAU",
        "Thermal time constant",
        "s",
        "15",
        "Time the thermistor's temperature takes to settle to 63 %. Its heat capacity is DISS·TAU.",
    ),
    number(
        "DTEMP",
        "Temperature offset",
        "°C",
        "0",
        "Added to the circuit temperature, to warm or cool this part alone.",
    ),
];

/// Each kind's values are read from one data sheet: in order, those of the
/// NTCLE100E3 10 kΩ, the S237 5 Ω, the C850 120 °C and the MF-R050.
const THERMISTOR_PRESET: FunctionalPreset = FunctionalPreset {
    name: "KIND",
    label: "Kind",
    description: "Fills the parameters below with a typical thermistor of that kind; each stays editable.",
    choices: &[
        FunctionalPresetChoice {
            label: "10 kΩ sensing NTC",
            values: &[
                ("TYPE", "NTC"),
                ("R25", "10k"),
                ("BETA", "3977"),
                ("TREF", "120"),
                ("ALPHA", "16"),
                ("RMAX", "1.4Meg"),
                ("DISS", "7m"),
                ("TAU", "15"),
            ],
        },
        FunctionalPresetChoice {
            label: "5 Ω inrush NTC",
            values: &[
                ("TYPE", "NTC"),
                ("R25", "5"),
                ("BETA", "2900"),
                ("TREF", "120"),
                ("ALPHA", "16"),
                ("RMAX", "1.4Meg"),
                ("DISS", "17m"),
                ("TAU", "90"),
            ],
        },
        FunctionalPresetChoice {
            label: "10 Ω overload PTC",
            values: &[
                ("TYPE", "PTC"),
                ("R25", "10"),
                ("BETA", "3977"),
                ("TREF", "120"),
                ("ALPHA", "16"),
                ("RMAX", "1.4Meg"),
                ("DISS", "12m"),
                ("TAU", "100"),
            ],
        },
        FunctionalPresetChoice {
            label: "0.5 A resettable fuse",
            values: &[
                ("TYPE", "PTC"),
                ("R25", "0.6"),
                ("BETA", "3977"),
                ("TREF", "100"),
                ("ALPHA", "30"),
                ("RMAX", "1Meg"),
                ("DISS", "7.4m"),
                ("TAU", "24"),
            ],
        },
    ],
};

pub(super) const THERMISTOR: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.thermistor",
    display_name: "Thermistor",
    subcircuit: "RSPICE_FN_THERMISTOR",
    pins: TWO_TERMINAL_PINS,
    symbol_asset: "functional_thermistor.svg",
    block: Some(THERMISTOR_BLOCK),
    keywords: &[
        "thermistor",
        "ntc",
        "ptc",
        "temperature sensor",
        "inrush current limiter",
        "resettable fuse",
        "pptc",
    ],
    category: ComponentCategory::Passives,
    parameters: THERMISTOR_PARAMETERS,
    preset: Some(THERMISTOR_PRESET),
    inputs: None,
    artwork: Some(FunctionalArtwork {
        parameter: "TYPE",
        settings: &[SettingArtwork::new("PTC", "functional_thermistor_ptc.svg")],
    }),
};

/// A 10 MHz AT-cut fundamental crystal.
const CRYSTAL_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "FS",
        "Series resonance",
        "Hz",
        "10Meg",
        "Frequency at which the motional arm resonates in series; for an overtone crystal, the marked overtone's.",
    ),
    number(
        "ESR",
        "Series resistance",
        "Ω",
        "25",
        "Motional resistance: the crystal's impedance at series resonance.",
    ),
    number(
        "C0",
        "Shunt capacitance",
        "F",
        "4p",
        "Electrode and holder capacitance across the terminals.",
    ),
    number(
        "C1",
        "Motional capacitance",
        "F",
        "15f",
        "Capacitance of the motional arm; the motional inductance resonates with it at the series resonance.",
    ),
    number(
        "Q",
        "Quality factor",
        "",
        "0",
        "When positive, sets the motional capacitance to 1/(2π·FS·Q·ESR) in place of C1. It needs a series resistance above 0.",
    ),
    number(
        "OVERTONE",
        "Overtone",
        "",
        "1",
        "Mode the crystal is marked at: 1 for a fundamental crystal, 3 or 5 for an overtone one, which also resonates at its fundamental, FS/OVERTONE.",
    ),
];

const CRYSTAL_PRESET: FunctionalPreset = FunctionalPreset {
    name: "CUT",
    label: "Crystal",
    description: "Fills the parameters below with a typical crystal of that kind; each stays editable.",
    choices: &[
        FunctionalPresetChoice {
            label: "10 MHz AT-cut",
            values: &[
                ("FS", "10Meg"),
                ("ESR", "25"),
                ("C0", "4p"),
                ("C1", "15f"),
                ("Q", "0"),
                ("OVERTONE", "1"),
            ],
        },
        FunctionalPresetChoice {
            label: "32.768 kHz watch",
            values: &[
                ("FS", "32.768k"),
                ("ESR", "35k"),
                ("C0", "1.3p"),
                ("C1", "3f"),
                ("Q", "0"),
                ("OVERTONE", "1"),
            ],
        },
        FunctionalPresetChoice {
            label: "30 MHz third overtone",
            values: &[
                ("FS", "30Meg"),
                ("ESR", "40"),
                ("C0", "4p"),
                ("C1", "1.6f"),
                ("Q", "0"),
                ("OVERTONE", "3"),
            ],
        },
    ],
};

pub(super) const CRYSTAL: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.crystal",
    display_name: "Crystal",
    subcircuit: "RSPICE_FN_CRYSTAL",
    pins: TWO_TERMINAL_PINS,
    symbol_asset: "functional_crystal.svg",
    block: Some(TWO_TERMINAL_BLOCK),
    keywords: &[
        "crystal",
        "xtal",
        "quartz",
        "resonator",
        "quartz crystal",
        "oscillator crystal",
    ],
    category: ComponentCategory::Passives,
    parameters: CRYSTAL_PARAMETERS,
    preset: Some(CRYSTAL_PRESET),
    inputs: None,
    artwork: None,
};

/// A 275 VAC, 14 mm metal-oxide disc.
const VARISTOR_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "VBREAK",
        "Breakdown voltage",
        "V",
        "430",
        "Voltage across the varistor, either way, beyond which it conducts.",
    ),
    number(
        "RCLAMP",
        "Clamp resistance",
        "Ω",
        "5.6",
        "Resistance in series once the varistor conducts: at a current I it holds VBREAK + I·RCLAMP. Take it from the data sheet's clamping voltage at the surge current you expect.",
    ),
    number(
        "CP",
        "Capacitance",
        "F",
        "450p",
        "Capacitance of the disc across the terminals.",
    ),
];

pub(super) const VARISTOR: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.varistor",
    display_name: "Varistor",
    subcircuit: "RSPICE_FN_VARISTOR",
    pins: TWO_TERMINAL_PINS,
    symbol_asset: "functional_varistor.svg",
    block: Some(TWO_TERMINAL_BLOCK),
    keywords: &[
        "varistor",
        "mov",
        "metal oxide varistor",
        "surge",
        "surge protection",
        "transient suppressor",
        "vdr",
    ],
    category: ComponentCategory::ProtectionElectromechanical,
    parameters: VARISTOR_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};

/// A 1 A fast-acting fuse.
const FUSE_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "IRATED",
        "Rated current",
        "A",
        "1",
        "Current the fuse carries indefinitely; it blows from about 1.03 times this. On 50 Hz AC, a fuse whose I²t is under 0.032 s times the square of this current blows just below it.",
    ),
    number(
        "I2T",
        "Melting I²t",
        "A²s",
        "0.5",
        "Heat at which the element melts: a large overload I melts it after I2T/I². A transient starts with the element cold; an operating point, DC sweep or AC analysis takes the fuse as intact.",
    ),
    number(
        "RCOLD",
        "Cold resistance",
        "Ω",
        "0.1",
        "Resistance of the intact element.",
    ),
    number(
        "ROPEN",
        "Open resistance",
        "Ω",
        "1G",
        "Resistance once blown; the fuse never closes again.",
    ),
    number(
        "TARC",
        "Arcing time",
        "s",
        "100u",
        "Time the element takes to go from intact to open once it melts. No arc limits the voltage meanwhile, so an inductive circuit gives a high voltage.",
    ),
];

pub(super) const FUSE: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.fuse",
    display_name: "Fuse",
    subcircuit: "RSPICE_FN_FUSE",
    pins: TWO_TERMINAL_PINS,
    symbol_asset: "functional_fuse.svg",
    block: Some(TWO_TERMINAL_BLOCK),
    keywords: &[
        "fuse",
        "blown",
        "i2t",
        "fast acting fuse",
        "cartridge fuse",
        "overcurrent",
    ],
    category: ComponentCategory::ProtectionElectromechanical,
    parameters: FUSE_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};

const RELAY_PINS: &[FunctionalPin] = &[
    pin("A1", InOut),
    pin("A2", InOut),
    pin("COM", InOut),
    pin("NO", InOut),
    pin("NC", InOut),
];

/// The coil drawn upright on the left, its terminals top and bottom; the
/// contact's common below on the right, under its NC and NO terminals.
const RELAY_BLOCK: FunctionalBlock = FunctionalBlock {
    width: GENERATED_WIDTH,
    height: 40,
    pins: &[
        (SymbolPinSide::Top, -20, -20),
        (SymbolPinSide::Bottom, -20, 20),
        (SymbolPinSide::Bottom, 10, 20),
        (SymbolPinSide::Top, 20, -20),
        (SymbolPinSide::Top, 0, -20),
    ],
};

/// A 12 V, 400 Ω general-purpose relay with a changeover contact.
const RELAY_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "RCOIL",
        "Coil resistance",
        "Ω",
        "400",
        "Resistance of the coil.",
    ),
    number(
        "LCOIL",
        "Coil inductance",
        "H",
        "600m",
        "Inductance of the coil, which slows its current after a voltage step.",
    ),
    number(
        "VPULLIN",
        "Pull-in voltage",
        "V",
        "9",
        "Coil voltage, either polarity, at which the armature pulls in: the contacts operate once the coil current reaches VPULLIN/RCOIL.",
    ),
    number(
        "VDROPOUT",
        "Drop-out voltage",
        "V",
        "1.2",
        "Coil voltage at which the armature drops out again; below the pull-in voltage, so the relay holds between them. At 0 it never drops out.",
    ),
    number(
        "TOP",
        "Operate time",
        "s",
        "5m",
        "Time from the coil reaching pull-in to the contacts changing over.",
    ),
    number(
        "TREL",
        "Release time",
        "s",
        "2m",
        "Time from the coil falling to drop-out to the contacts changing back.",
    ),
    number(
        "RON",
        "Contact resistance",
        "Ω",
        "50m",
        "Resistance of a closed contact.",
    ),
    number(
        "ROFF",
        "Open resistance",
        "Ω",
        "1G",
        "Resistance of an open contact. An opening contact draws no arc.",
    ),
    selector(
        "FORM",
        "Contacts",
        "SPDT",
        "SPDT: COM connects to NC at rest and to NO once operated. SPST: a make contact from COM to NO, with NC never connected.",
        &[choice("SPDT", "1"), choice("SPST", "0")],
    ),
];

const RELAY_PRESET: FunctionalPreset = FunctionalPreset {
    name: "COIL",
    label: "Coil",
    description: "Fills the coil's resistance, inductance, pull-in and drop-out with a typical relay's for that coil voltage; each stays editable.",
    choices: &[
        FunctionalPresetChoice {
            label: "12 V",
            values: &[
                ("RCOIL", "400"),
                ("LCOIL", "600m"),
                ("VPULLIN", "9"),
                ("VDROPOUT", "1.2"),
            ],
        },
        FunctionalPresetChoice {
            label: "5 V",
            values: &[
                ("RCOIL", "70"),
                ("LCOIL", "100m"),
                ("VPULLIN", "3.75"),
                ("VDROPOUT", "0.5"),
            ],
        },
        FunctionalPresetChoice {
            label: "24 V",
            values: &[
                ("RCOIL", "1.6k"),
                ("LCOIL", "2.4"),
                ("VPULLIN", "18"),
                ("VDROPOUT", "2.4"),
            ],
        },
    ],
};

pub(super) const RELAY: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.relay",
    display_name: "Relay",
    subcircuit: "RSPICE_FN_RELAY",
    pins: RELAY_PINS,
    symbol_asset: "functional_relay.svg",
    block: Some(RELAY_BLOCK),
    keywords: &[
        "relay",
        "coil",
        "contact",
        "spdt",
        "spst",
        "electromechanical relay",
        "changeover",
    ],
    category: ComponentCategory::ProtectionElectromechanical,
    parameters: RELAY_PARAMETERS,
    preset: Some(RELAY_PRESET),
    inputs: None,
    artwork: None,
};

const OPTO_PINS: &[FunctionalPin] = &[pin("A", In), pin("K", In), pin("C", Out), pin("E", Out)];

/// The LED's anode and cathode down the left edge, the phototransistor's
/// collector and emitter down the right.
const OPTO_BLOCK: FunctionalBlock = FunctionalBlock {
    width: GENERATED_WIDTH,
    height: 40,
    pins: &[
        (SymbolPinSide::Left, -30, -10),
        (SymbolPinSide::Left, -30, 10),
        (SymbolPinSide::Right, 30, -10),
        (SymbolPinSide::Right, 30, 10),
    ],
};

/// A 4N25-class phototransistor coupler.
const OPTO_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "CTR",
        "Current transfer ratio",
        "",
        "0.2",
        "Collector current per unit of LED current while the phototransistor is out of saturation.",
    ),
    number(
        "VF",
        "LED forward voltage",
        "V",
        "1.15",
        "LED voltage at the test current IFT.",
    ),
    number(
        "IFT",
        "LED test current",
        "A",
        "10m",
        "LED current at which its forward voltage is VF.",
    ),
    number(
        "TAU",
        "Response time constant",
        "s",
        "2u",
        "Time constant with which the collector current follows the LED current.",
    ),
    number(
        "VCESAT",
        "Saturation voltage",
        "V",
        "0.4",
        "Collector-emitter voltage at which the output carries half of CTR times the LED current; the output saturates below it.",
    ),
    number(
        "CISO",
        "Isolation capacitance",
        "F",
        "0.5p",
        "Capacitance across the isolation barrier, from the LED's cathode to the emitter.",
    ),
];

pub(super) const OPTOCOUPLER: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.optocoupler",
    display_name: "Optocoupler",
    subcircuit: "RSPICE_FN_OPTO",
    pins: OPTO_PINS,
    symbol_asset: "functional_optocoupler.svg",
    block: Some(OPTO_BLOCK),
    keywords: &[
        "opto",
        "optocoupler",
        "optoisolator",
        "photocoupler",
        "phototransistor",
        "isolator",
        "4n25",
        "pc817",
    ],
    category: ComponentCategory::Semiconductors,
    parameters: OPTO_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};

/// The library diode's own size, so either stands where the other stood.
const IDEAL_DIODE_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 40,
    height: 20,
    pins: &[(SymbolPinSide::Left, -20, 0), (SymbolPinSide::Right, 20, 0)],
};

/// A switch that turns on at zero volts and never breaks down.
const IDEAL_DIODE_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "VFWD",
        "Forward voltage",
        "V",
        "0",
        "Voltage at which the diode starts to conduct.",
    ),
    number(
        "RON",
        "On resistance",
        "Ω",
        "1m",
        "Resistance while it conducts. Zero is taken as 1 µΩ.",
    ),
    number(
        "ROFF",
        "Off resistance",
        "Ω",
        "1G",
        "Resistance while it blocks. At 0 it does not leak.",
    ),
    number(
        "VREV",
        "Breakdown voltage",
        "V",
        "0",
        "Reverse voltage at which the diode breaks down and conducts through its on resistance. At 0 it never breaks down.",
    ),
    number(
        "EPSILON",
        "Knee width",
        "V",
        "0",
        "Voltage over which the diode goes smoothly from blocking to conducting. At 0 it switches at once.",
    ),
];

pub(super) const IDEAL_DIODE: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.ideal_diode",
    display_name: "Ideal Diode",
    subcircuit: "RSPICE_FN_IDEAL_DIODE",
    pins: &[pin("A", InOut), pin("K", InOut)],
    symbol_asset: "functional_ideal_diode.svg",
    block: Some(IDEAL_DIODE_BLOCK),
    keywords: &[
        "ideal diode",
        "perfect diode",
        "piecewise linear diode",
        "rectifier",
    ],
    category: ComponentCategory::Semiconductors,
    parameters: IDEAL_DIODE_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};

const DIAC_PINS: &[FunctionalPin] = &[pin("A1", InOut), pin("A2", InOut)];

/// A 32 V trigger diode.
const DIAC_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "VBO",
        "Breakover voltage",
        "V",
        "32",
        "Voltage, either way, at which the diac breaks over and conducts.",
    ),
    number(
        "IBO",
        "Breakover current",
        "A",
        "50u",
        "Current at the breakover voltage.",
    ),
    number(
        "IH",
        "Holding current",
        "A",
        "10m",
        "Current the diac needs to stay on. Below it, the voltage climbs back towards VBO and the diac blocks. A resistor that feeds more than IBO but less than this into a capacitor makes an oscillator; one that feeds more keeps the diac on. At least 1.2 times IBO.",
    ),
    number(
        "DV",
        "Fold-back voltage",
        "V",
        "5",
        "How far the voltage falls from VBO once the diac conducts its holding current.",
    ),
    number(
        "RON",
        "On resistance",
        "Ω",
        "10",
        "Slope of the conducting voltage with current.",
    ),
    number(
        "TON",
        "Switching time",
        "s",
        "100n",
        "Time the diac takes to break over, and to block again.",
    ),
];

pub(super) const DIAC: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.diac",
    display_name: "DIAC",
    subcircuit: "RSPICE_FN_DIAC",
    pins: DIAC_PINS,
    symbol_asset: "functional_diac.svg",
    block: Some(TWO_TERMINAL_BLOCK),
    keywords: &["diac", "trigger diode", "db3", "breakover diode"],
    category: ComponentCategory::Semiconductors,
    parameters: DIAC_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};

const SCR_PINS: &[FunctionalPin] = &[pin("A", InOut), pin("G", In), pin("K", InOut)];

/// Anode left, cathode right, the gate leaving the cathode side downward.
const THYRISTOR_BLOCK: FunctionalBlock = FunctionalBlock {
    width: GENERATED_WIDTH,
    height: 40,
    pins: &[
        (SymbolPinSide::Left, -30, 0),
        (SymbolPinSide::Bottom, 10, 20),
        (SymbolPinSide::Right, 30, 0),
    ],
};

/// A 2N5064-class sensitive-gate 200 V, 0.8 A thyristor.
const SCR_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "VDRM",
        "Off-state voltage",
        "V",
        "200",
        "Forward voltage the thyristor blocks. Beyond it the thyristor breaks down, and turns on without gate current once IL flows.",
    ),
    number(
        "IDRM",
        "Off-state current",
        "A",
        "10u",
        "Leakage at VDRM, either way, while blocking.",
    ),
    number(
        "VGT",
        "Gate trigger voltage",
        "V",
        "0.8",
        "Gate-cathode voltage at the gate trigger current.",
    ),
    number(
        "IGT",
        "Gate trigger current",
        "A",
        "200u",
        "Gate current above which the thyristor turns on.",
    ),
    number(
        "IH",
        "Holding current",
        "A",
        "5m",
        "Anode current below which a latched thyristor turns off.",
    ),
    number(
        "IL",
        "Latching current",
        "A",
        "6m",
        "Anode current the thyristor must reach while triggered to stay on once the gate is removed. A smaller value than IH is taken as IH.",
    ),
    number(
        "VTM",
        "On-state voltage",
        "V",
        "1.7",
        "Anode-cathode voltage while conducting ITM.",
    ),
    number(
        "ITM",
        "On-state test current",
        "A",
        "1.2",
        "Anode current at which the on-state voltage is VTM.",
    ),
    number(
        "RT",
        "On-state slope resistance",
        "Ω",
        "0.6",
        "Slope of the on-state voltage with current about ITM. Never less than about 26 mV/ITM, and at most 0.7·VTM/ITM, which leaves a voltage at which it starts to conduct.",
    ),
    number(
        "TON",
        "Turn-on time",
        "s",
        "1u",
        "Time the thyristor takes to turn fully on, and off; the gate also stores IGT·TON of charge at VGT.",
    ),
];

pub(super) const SCR: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.scr",
    display_name: "SCR",
    subcircuit: "RSPICE_FN_SCR",
    pins: SCR_PINS,
    symbol_asset: "functional_scr.svg",
    block: Some(THYRISTOR_BLOCK),
    keywords: &["scr", "thyristor", "silicon controlled rectifier", "2n5064"],
    category: ComponentCategory::Semiconductors,
    parameters: SCR_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};

const TRIAC_PINS: &[FunctionalPin] = &[pin("MT2", InOut), pin("G", In), pin("MT1", InOut)];

/// A BT136-class 600 V, 4 A triac.
const TRIAC_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "VDRM",
        "Off-state voltage",
        "V",
        "600",
        "Voltage the triac blocks either way. Beyond it the triac breaks down, and turns on without gate current once IL flows.",
    ),
    number(
        "IDRM",
        "Off-state current",
        "A",
        "5u",
        "Leakage at VDRM, either way, while blocking.",
    ),
    number(
        "VGT",
        "Gate trigger voltage",
        "V",
        "0.7",
        "Gate voltage, either sign against MT1, at the gate trigger current.",
    ),
    number(
        "IGT",
        "Gate trigger current",
        "A",
        "10m",
        "Gate current, either way, above which the triac turns on in any quadrant.",
    ),
    number(
        "IH",
        "Holding current",
        "A",
        "15m",
        "Current, either way, below which a latched triac turns off.",
    ),
    number(
        "IL",
        "Latching current",
        "A",
        "20m",
        "Current the triac must reach while triggered to stay on once the gate is removed. A smaller value than IH is taken as IH.",
    ),
    number(
        "VTM",
        "On-state voltage",
        "V",
        "1.4",
        "Voltage across the triac, either way, while conducting ITM.",
    ),
    number(
        "ITM",
        "On-state test current",
        "A",
        "5",
        "Current at which the on-state voltage is VTM.",
    ),
    number(
        "RT",
        "On-state slope resistance",
        "Ω",
        "0.1",
        "Slope of the on-state voltage with current about ITM. Never less than about 26 mV/ITM, and at most 0.7·VTM/ITM, which leaves a voltage at which it starts to conduct.",
    ),
    number(
        "TON",
        "Turn-on time",
        "s",
        "2u",
        "Time the triac takes to turn fully on, and off; the gate also stores IGT·TON of charge at VGT.",
    ),
];

pub(super) const TRIAC: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.triac",
    display_name: "TRIAC",
    subcircuit: "RSPICE_FN_TRIAC",
    pins: TRIAC_PINS,
    symbol_asset: "functional_triac.svg",
    block: Some(THYRISTOR_BLOCK),
    keywords: &[
        "triac",
        "bidirectional thyristor",
        "ac switch",
        "bt136",
        "phase control",
        "dimmer",
    ],
    category: ComponentCategory::Semiconductors,
    parameters: TRIAC_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};

const IGBT_PINS: &[FunctionalPin] = &[pin("C", InOut), pin("G", In), pin("E", InOut)];

/// The gate on the left, the collector above and the emitter below, as a
/// transistor is drawn.
const IGBT_BLOCK: FunctionalBlock = FunctionalBlock {
    width: GENERATED_WIDTH,
    height: 40,
    pins: &[
        (SymbolPinSide::Top, 10, -20),
        (SymbolPinSide::Left, -30, 0),
        (SymbolPinSide::Bottom, 10, 20),
    ],
};

/// A 600 V, 40 A IGBT.
const IGBT_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "VCESAT",
        "Saturation voltage",
        "V",
        "1.8",
        "Collector-emitter voltage at the rated current with 15 V on the gate.",
    ),
    number(
        "ICR",
        "Rated current",
        "A",
        "40",
        "Collector current at which the saturation voltage is VCESAT.",
    ),
    number(
        "VTH",
        "Gate threshold voltage",
        "V",
        "5.5",
        "Gate-emitter voltage above which the channel conducts.",
    ),
    number(
        "CIES",
        "Input capacitance",
        "F",
        "2.2n",
        "Gate capacitance with collector and emitter shorted: gate-emitter plus gate-collector, so at least the reverse transfer capacitance.",
    ),
    number(
        "COES",
        "Output capacitance",
        "F",
        "150p",
        "Collector capacitance with gate and emitter shorted: collector-emitter plus gate-collector, so at least the reverse transfer capacitance.",
    ),
    number(
        "CRES",
        "Reverse transfer capacitance",
        "F",
        "50p",
        "Gate-collector (Miller) capacitance.",
    ),
    number(
        "TAU",
        "Tail time constant",
        "s",
        "150n",
        "Time constant with which the tail current decays after the gate turns off.",
    ),
    number(
        "FTAIL",
        "Tail fraction",
        "",
        "0.25",
        "Share of the collector current the PNP carries, which forms the tail at turn-off. At most 0.99.",
    ),
];

pub(super) const IGBT: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.igbt",
    display_name: "IGBT",
    subcircuit: "RSPICE_FN_IGBT",
    pins: IGBT_PINS,
    symbol_asset: "functional_igbt.svg",
    block: Some(IGBT_BLOCK),
    keywords: &[
        "igbt",
        "insulated gate",
        "insulated gate bipolar transistor",
        "power switch",
    ],
    category: ComponentCategory::Semiconductors,
    parameters: IGBT_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};
