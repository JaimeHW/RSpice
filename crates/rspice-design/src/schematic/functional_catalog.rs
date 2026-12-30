//! Functional parts: subcircuits of the embedded functional library and the
//! Verilog-A modules shipped beside it, placed from the Component shelf as
//! library cells.
//!
//! A functional part is data rather than a component type. Its subcircuit or
//! its module is one the engine resolves by name; this table owns the rest of
//! the part: its pins, artwork, the words a reader finds it
//! by, its shelf group and its parameter sheet. Placement freezes the part's
//! identity, pins, parameter names and text on the instance, and every later
//! read revalidates them here. A placement whose part has since changed shape
//! runs the text it keeps, through the pins and parameters that text
//! declares; one that keeps no text fails closed instead of binding the wrong
//! pins or parameters. A deck cannot hold a module's text, so a placement of a
//! module keeps none and runs this build's.

use rspice_core_base::builtin_lib::{LibraryModule, library_module};
use rspice_design_model::{Point, symbol_pin::SymbolPinSide};

use super::{
    component::{BuiltinFunctionalInstance, Component, KeptPartText, LibraryCellInstance},
    component_category::ComponentCategory,
    port::{PortDirection, PortSpec},
};
use crate::symbol_generation::{GENERATED_WIDTH, GeneratedPin, GeneratedSymbol};

mod coupler;
mod device;
mod discrete;
mod logic;
mod microstrip;
mod modules;
mod oscillator;
mod power;
mod tubes;

pub use device::{
    DeviceParameter, card_values, deck_device, older_card, part_of_card, placed_device,
    project_card, set_functional_device, shipped_card,
};

/// One pin of a functional part, in subcircuit port order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionalPin {
    pub name: &'static str,
    pub direction: PortDirection,
    /// The pin reads or drives a logic level, as a gate's, a flip-flop's or
    /// a counter's pins do, rather than an analog quantity or a supply.
    pub logic: bool,
}

/// One named setting of a selector parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionalChoice {
    /// What the sheet offers and the instance stores.
    pub label: &'static str,
    /// What the instance card passes to the subcircuit.
    pub value: &'static str,
    /// The subcircuit the part instantiates at this setting, when that is not
    /// its own. It has the part's pins, and the card gives it the selector's
    /// value, which the part's own does not read.
    pub subcircuit: Option<&'static str>,
}

impl FunctionalChoice {
    /// The setting, at which the part instantiates `subcircuit`.
    const fn runs(mut self, subcircuit: &'static str) -> Self {
        self.subcircuit = Some(subcircuit);
        self
    }
}

/// One subcircuit parameter as the parameter sheet presents it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionalParameter {
    /// The subcircuit parameter, as the instance card spells it.
    pub name: &'static str,
    pub label: &'static str,
    pub unit: &'static str,
    /// The subcircuit's own default: for a selector, the label of the
    /// choice whose value the subcircuit defaults to.
    pub default: &'static str,
    pub description: &'static str,
    /// The settings of a selector parameter; empty for a numeric one.
    pub choices: &'static [FunctionalChoice],
    /// Read, and so shown, only while this selector holds one of these labels.
    pub shown_when: Option<(&'static str, &'static [&'static str])>,
}

impl FunctionalParameter {
    /// The parameter, read only while the part's selector `setting` holds one
    /// of `labels`.
    const fn when(mut self, setting: &'static str, labels: &'static [&'static str]) -> Self {
        self.shown_when = Some((setting, labels));
        self
    }
}

/// One setting of a preset and the parameter values it fills in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionalPresetChoice {
    pub label: &'static str,
    pub values: &'static [(&'static str, &'static str)],
}

/// A sheet setting that is no subcircuit parameter: choosing one of its
/// settings fills parameters in, and each stays editable afterwards. The
/// instance keeps the setting it was given, and its card never carries it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionalPreset {
    pub name: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub choices: &'static [FunctionalPresetChoice],
}

/// How many of a part's leading input pins a placement draws, when that
/// varies. The native gates take five inputs and ignore any tied to their
/// common, so one subcircuit serves every count: the card ties the inputs a
/// placement leaves off to ground.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionalInputs {
    pub fewest: usize,
    pub most: usize,
}

/// The sheet setting that holds a variable-input placement's input count.
pub const FUNCTIONAL_INPUTS_SETTING: &str = "INPUTS";

/// Pin geometry a part draws instead of the generated block's: the block
/// width and height and, in pin order, the edge each pin meets and its
/// terminal relative to the block's centre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionalBlock {
    pub width: i32,
    pub height: i32,
    pub pins: &'static [(SymbolPinSide, i32, i32)],
}

/// Artwork a placement draws instead of the part's own while one of its
/// selector parameters holds a given setting: the parameter, then each such
/// setting and what it draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionalArtwork {
    pub parameter: &'static str,
    pub settings: &'static [SettingArtwork],
}

/// What a placement draws while its selector holds the setting `label`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingArtwork {
    pub label: &'static str,
    pub asset: &'static str,
    /// The pins this setting gives another name, as the part and then the
    /// setting names each. The placement carries the setting's names.
    pub renamed_pins: &'static [(&'static str, &'static str)],
}

impl SettingArtwork {
    const fn new(label: &'static str, asset: &'static str) -> Self {
        Self {
            label,
            asset,
            renamed_pins: &[],
        }
    }

    /// The artwork, with each pin of `pins` renamed: the part's name for it,
    /// then the setting's.
    const fn naming(mut self, pins: &'static [(&'static str, &'static str)]) -> Self {
        self.renamed_pins = pins;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionalPartDescriptor {
    pub stable_id: &'static str,
    pub display_name: &'static str,
    /// What the part's instance card names: a subcircuit of the functional
    /// library or a [`LibraryModule`].
    pub subcircuit: &'static str,
    pub pins: &'static [FunctionalPin],
    pub symbol_asset: &'static str,
    /// The part's own pin geometry, or None for the generated block.
    pub block: Option<FunctionalBlock>,
    /// What a reader may type for this part on the Component shelf besides
    /// its display name.
    pub keywords: &'static [&'static str],
    pub category: ComponentCategory,
    pub parameters: &'static [FunctionalParameter],
    /// A setting that fills parameters in, shown above them.
    pub preset: Option<FunctionalPreset>,
    /// How many of the leading input pins a placement may draw, when that
    /// varies; the pins list them all.
    pub inputs: Option<FunctionalInputs>,
    /// The artwork some settings of a selector draw instead of the part's.
    pub artwork: Option<FunctionalArtwork>,
}

impl FunctionalPartDescriptor {
    /// The Verilog-A module the part is an instance of; None for a part that
    /// is a subcircuit.
    #[must_use]
    pub fn module(&self) -> Option<&'static LibraryModule> {
        library_module(self.subcircuit)
    }
}

const fn pin(name: &'static str, direction: PortDirection) -> FunctionalPin {
    FunctionalPin {
        name,
        direction,
        logic: false,
    }
}

/// A pin that reads or drives a logic level.
const fn logic_pin(name: &'static str, direction: PortDirection) -> FunctionalPin {
    FunctionalPin {
        name,
        direction,
        logic: true,
    }
}

const fn number(
    name: &'static str,
    label: &'static str,
    unit: &'static str,
    default: &'static str,
    description: &'static str,
) -> FunctionalParameter {
    FunctionalParameter {
        name,
        label,
        unit,
        default,
        description,
        choices: &[],
        shown_when: None,
    }
}

const fn selector(
    name: &'static str,
    label: &'static str,
    default: &'static str,
    description: &'static str,
    choices: &'static [FunctionalChoice],
) -> FunctionalParameter {
    FunctionalParameter {
        name,
        label,
        unit: "",
        default,
        description,
        choices,
        shown_when: None,
    }
}

const fn choice(label: &'static str, value: &'static str) -> FunctionalChoice {
    FunctionalChoice {
        label,
        value,
        subcircuit: None,
    }
}

use PortDirection::{In, InOut, Out, Supply};

const AMPLIFIER_PINS: &[FunctionalPin] = &[
    pin("IN+", In),
    pin("IN-", In),
    pin("V+", Supply),
    pin("V-", Supply),
    pin("OUT", Out),
];

/// A general-purpose 10 MHz rail-to-rail CMOS voltage-feedback op-amp.
const OP_AMP_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "AVOL",
        "Open-loop gain",
        "V/V",
        "200k",
        "DC open-loop voltage gain.",
    ),
    number(
        "GBW",
        "Gain-bandwidth",
        "Hz",
        "10Meg",
        "Frequency at which the single-pole open-loop gain falls to one.",
    ),
    number(
        "SLEW",
        "Slew rate",
        "V/s",
        "10Meg",
        "Largest rate of change of the output, rising and falling.",
    ),
    number(
        "VOS",
        "Input offset voltage",
        "V",
        "0",
        "Added to the non-inverting input.",
    ),
    number(
        "IB",
        "Input bias current",
        "A",
        "0",
        "Mean of the currents flowing into the two inputs.",
    ),
    number(
        "IOS",
        "Input offset current",
        "A",
        "0",
        "IN+ bias current less IN- bias current.",
    ),
    number(
        "RIN",
        "Input resistance",
        "Ω",
        "1T",
        "Differential resistance between the inputs.",
    ),
    number(
        "CIN",
        "Input capacitance",
        "F",
        "2p",
        "Differential capacitance between the inputs.",
    ),
    number(
        "EN",
        "Voltage noise",
        "V/√Hz",
        "10n",
        "White input-referred voltage noise density.",
    ),
    number(
        "ENK",
        "Voltage noise corner",
        "Hz",
        "100",
        "1/f corner of the voltage noise; 0 leaves it white.",
    ),
    number(
        "IN",
        "Current noise",
        "A/√Hz",
        "1f",
        "White current noise density between the inputs.",
    ),
    number(
        "INK",
        "Current noise corner",
        "Hz",
        "0",
        "1/f corner of the current noise; 0 leaves it white.",
    ),
    number(
        "ROUT",
        "Output resistance",
        "Ω",
        "50",
        "Open-loop output resistance.",
    ),
    number(
        "ISRC",
        "Source current limit",
        "A",
        "25m",
        "Largest current the output sources, drawn from V+.",
    ),
    number(
        "ISNK",
        "Sink current limit",
        "A",
        "25m",
        "Largest current the output sinks, returned to V-.",
    ),
    number(
        "HEADROOM",
        "Rail headroom",
        "V",
        "0",
        "How far inside each supply pin the output swing stops; 0 is rail-to-rail.",
    ),
    number(
        "IQ",
        "Quiescent current",
        "A",
        "1m",
        "Supply current from V+ to V- with no load.",
    ),
];

/// A fast general-purpose comparator with a push-pull output.
const COMPARATOR_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "VOS",
        "Input offset voltage",
        "V",
        "0",
        "Added to the non-inverting input; the thresholds centre on -VOS.",
    ),
    number(
        "HYST",
        "Hysteresis",
        "V",
        "1m",
        "Distance between the rising and falling input thresholds.",
    ),
    number(
        "TPD",
        "Propagation delay",
        "s",
        "100n",
        "Time from the input crossing a threshold to the output edge starting; a pulse shorter than this never reaches the output.",
    ),
    number(
        "TRISE",
        "Rise time",
        "s",
        "10n",
        "Time the output takes to rise across its full swing.",
    ),
    number(
        "TFALL",
        "Fall time",
        "s",
        "10n",
        "Time the output takes to fall across its full swing.",
    ),
    selector(
        "OC",
        "Output stage",
        "Push-pull",
        "Push-pull drives both ways between the supply pins; open collector only sinks toward V- and needs a pull-up.",
        &[choice("Push-pull", "0"), choice("Open collector", "1")],
    ),
    number(
        "ROUT",
        "Output resistance",
        "Ω",
        "50",
        "Resistance of the output stage.",
    ),
    number(
        "ISRC",
        "Source current limit",
        "A",
        "20m",
        "Largest current the output sources, drawn from V+.",
    ),
    number(
        "ISNK",
        "Sink current limit",
        "A",
        "20m",
        "Largest current the output sinks, returned to V-.",
    ),
    number(
        "IQ",
        "Quiescent current",
        "A",
        "500u",
        "Supply current from V+ to V- with no load.",
    ),
];

const OTA_PINS: &[FunctionalPin] = &[
    pin("IN+", In),
    pin("IN-", In),
    pin("IABC", In),
    pin("V+", Supply),
    pin("V-", Supply),
    pin("OUT", Out),
];

/// The Op-Amp's triangle and pins, with the bias current entering the lower
/// edge left of V-, as the LM13700 and CA3080 datasheets draw it.
const OTA_BLOCK: FunctionalBlock = FunctionalBlock {
    width: GENERATED_WIDTH,
    height: 40,
    pins: &[
        (SymbolPinSide::Left, -30, -10),
        (SymbolPinSide::Left, -30, 10),
        (SymbolPinSide::Bottom, -10, 20),
        (SymbolPinSide::Top, 0, -20),
        (SymbolPinSide::Bottom, 0, 20),
        (SymbolPinSide::Right, 30, 0),
    ],
};

/// A bipolar operational transconductance amplifier biased by the current
/// into its IABC pin, with an LM13700's input voltage noise. Its input stage
/// is the Op-Amp's.
const OTA_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "VLIN",
        "Input linear range",
        "V",
        "51.7m",
        "The output current is IABC·tanh(vd/VLIN), so the transconductance is IABC/VLIN; 51.7 mV is a bipolar pair's 2kT/q.",
    ),
    OP_AMP_PARAMETERS[3],
    OP_AMP_PARAMETERS[4],
    OP_AMP_PARAMETERS[5],
    OP_AMP_PARAMETERS[6],
    OP_AMP_PARAMETERS[7],
    number(
        "EN",
        "Voltage noise",
        "V/√Hz",
        "7n",
        "White input-referred voltage noise density.",
    ),
    number(
        "ENK",
        "Voltage noise corner",
        "Hz",
        "0",
        "1/f corner of the voltage noise; 0 leaves it white.",
    ),
    number(
        "IN",
        "Current noise",
        "A/√Hz",
        "0",
        "White current noise density between the inputs.",
    ),
    OP_AMP_PARAMETERS[11],
    number(
        "ROUT",
        "Output resistance",
        "Ω",
        "10Meg",
        "Resistance from the output to ground.",
    ),
    number(
        "COUT",
        "Output capacitance",
        "F",
        "5p",
        "Capacitance from the output to ground.",
    ),
    number(
        "HEADROOM",
        "Rail headroom",
        "V",
        "1",
        "How far inside each supply pin the output voltage stops.",
    ),
    number(
        "IQ",
        "Quiescent current",
        "A",
        "1m",
        "Supply current from V+ to V- besides the bias current.",
    ),
];

const ONE_INPUT_PINS: &[FunctionalPin] = &[logic_pin("A", In), logic_pin("Y", Out)];

/// A gate's five inputs, of which a placement draws two to five, and its
/// output.
const GATE_PINS: &[FunctionalPin] = &[
    logic_pin("A", In),
    logic_pin("B", In),
    logic_pin("C", In),
    logic_pin("D", In),
    logic_pin("E", In),
    logic_pin("Y", Out),
];

const GATE_INPUTS: FunctionalInputs = FunctionalInputs { fewest: 2, most: 5 };

const LOGIC_LEVELS: [FunctionalParameter; 2] = [
    number("VHIGH", "High level", "V", "5", "Output high voltage."),
    number("VLOW", "Low level", "V", "0", "Output low voltage."),
];

/// The input level a logic part switches at. Left blank, the subcircuit
/// takes the midpoint of the output levels.
pub(super) const INPUT_THRESHOLD: FunctionalParameter = number(
    "VTH",
    "Input threshold",
    "V",
    "",
    "An input is high at or above this voltage and low below it. Left blank, it is the midpoint of the high and low levels.",
);

const LOGIC_TIMING: [FunctionalParameter; 4] = [
    number(
        "TD",
        "Delay",
        "s",
        "10n",
        "Time from an input change to the output edge starting; a pulse shorter than this never reaches the output.",
    ),
    number(
        "TRISE",
        "Rise time",
        "s",
        "5n",
        "Time the output takes to rise from low to high.",
    ),
    number(
        "TFALL",
        "Fall time",
        "s",
        "5n",
        "Time the output takes to fall from high to low.",
    ),
    number(
        "ROUT",
        "Output resistance",
        "Ω",
        "50",
        "Resistance the output drives through.",
    ),
];

/// Analog-threshold logic: levels, then timing and drive.
const LOGIC_PARAMETERS: &[FunctionalParameter] = &[
    LOGIC_LEVELS[0],
    LOGIC_LEVELS[1],
    INPUT_THRESHOLD,
    LOGIC_TIMING[0],
    LOGIC_TIMING[1],
    LOGIC_TIMING[2],
    LOGIC_TIMING[3],
];

/// The output stage of the Inverter and the Buffer.
const OUTPUT_STAGE: FunctionalParameter = selector(
    "OUTPUT",
    "Output stage",
    "Push-pull",
    "Push-pull drives the output both high and low. An open drain only pulls it low and lets it go instead of driving it high, for a pull-up resistor or a wired-AND bus; an open source only pulls it high.",
    &[
        choice("Push-pull", "0"),
        choice("Open drain", "1"),
        choice("Open source", "2"),
    ],
);

/// The Inverter's and the Buffer's sheet: the logic sheet and the output
/// stage.
const ONE_INPUT_PARAMETERS: &[FunctionalParameter] = &[
    LOGIC_LEVELS[0],
    LOGIC_LEVELS[1],
    INPUT_THRESHOLD,
    LOGIC_TIMING[0],
    LOGIC_TIMING[1],
    LOGIC_TIMING[2],
    LOGIC_TIMING[3],
    OUTPUT_STAGE,
];

/// A Schmitt trigger: its two thresholds, then the logic levels and timing.
const SCHMITT_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "VT",
        "Threshold centre",
        "V",
        "2.5",
        "Midpoint of the rising and falling input thresholds.",
    ),
    number(
        "HYST",
        "Hysteresis",
        "V",
        "0.5",
        "The input rises through VT+HYST/2 to switch and falls through VT-HYST/2 to switch back.",
    ),
    number("VHIGH", "High level", "V", "5", "Output high voltage."),
    number("VLOW", "Low level", "V", "0", "Output low voltage."),
    LOGIC_TIMING[0],
    LOGIC_TIMING[1],
    LOGIC_TIMING[2],
    LOGIC_TIMING[3],
];

/// The comparators' TRIG and THR, the discharge and the control voltage
/// are analog; RESET reads a logic level and OUT drives one.
const TIMER_PINS: &[FunctionalPin] = &[
    pin("TRIG", In),
    pin("THR", In),
    logic_pin("RESET", In),
    logic_pin("OUT", Out),
    pin("DIS", InOut),
    pin("CTRL", InOut),
    pin("VCC", Supply),
    pin("GND", Supply),
];

/// Three pins down each side, the supply on the upper edge and ground on the
/// lower, the block wide and tall enough that every pin's name stands inside
/// it clear of the others: the supply's and ground's names a letter height
/// clear of the side names.
const TIMER_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 80,
    height: 100,
    pins: &[
        (SymbolPinSide::Left, -40, -20),
        (SymbolPinSide::Left, -40, 0),
        (SymbolPinSide::Left, -40, 20),
        (SymbolPinSide::Right, 40, -20),
        (SymbolPinSide::Right, 40, 0),
        (SymbolPinSide::Right, 40, 20),
        (SymbolPinSide::Top, 0, -50),
        (SymbolPinSide::Bottom, 0, 50),
    ],
};

/// A bipolar 555; the Process preset fills in a CMOS one.
const TIMER_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "DROP",
        "Output high drop",
        "V",
        "1.4",
        "How far below VCC the output stands when high.",
    ),
    number(
        "ROUT",
        "Output resistance",
        "Ω",
        "5",
        "Resistance the output drives through.",
    ),
    number(
        "ISRC",
        "Output source limit",
        "A",
        "200m",
        "Most current the output sources when high.",
    ),
    number(
        "ISNK",
        "Output sink limit",
        "A",
        "200m",
        "Most current the output sinks when low.",
    ),
    number(
        "TEDGE",
        "Output edge time",
        "s",
        "100n",
        "Time the output takes to cross its full swing.",
    ),
    number(
        "IQ",
        "Quiescent current",
        "A",
        "3m",
        "Supply current from VCC to GND besides the divider's.",
    ),
    number(
        "RDIV",
        "Divider resistors",
        "Ω",
        "5k",
        "Each of the three equal resistors that set the thresholds at 1/3 and 2/3 of VCC.",
    ),
    number(
        "RDIS",
        "Discharge resistance",
        "Ω",
        "10",
        "Resistance from DIS to GND while the output is low.",
    ),
    number(
        "IDIS",
        "Discharge current limit",
        "A",
        "50m",
        "Most current DIS sinks while the output is low.",
    ),
];

const TIMER_PRESET: FunctionalPreset = FunctionalPreset {
    name: "PROCESS",
    label: "Process",
    description: "Fills the parameters below with a bipolar 555's or a CMOS 555's values; each stays editable.",
    choices: &[
        FunctionalPresetChoice {
            label: "Bipolar",
            values: &[
                ("DROP", "1.4"),
                ("ROUT", "5"),
                ("ISRC", "200m"),
                ("ISNK", "200m"),
                ("TEDGE", "100n"),
                ("IQ", "3m"),
                ("RDIV", "5k"),
                ("RDIS", "10"),
                ("IDIS", "50m"),
            ],
        },
        FunctionalPresetChoice {
            label: "CMOS",
            values: &[
                ("DROP", "0"),
                ("ROUT", "50"),
                ("ISRC", "10m"),
                ("ISNK", "100m"),
                ("TEDGE", "20n"),
                ("IQ", "100u"),
                ("RDIV", "100k"),
                ("RDIS", "10"),
                ("IDIS", "50m"),
            ],
        },
    ],
};

/// Logic edges in, and the charge pump's current out.
const PHASE_DETECTOR_PINS: &[FunctionalPin] =
    &[logic_pin("A", In), logic_pin("B", In), pin("OUT", Out)];

const PHASE_DETECTOR_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "IOUT",
        "Charge-pump current",
        "A",
        "100u",
        "Current OUT sources while A leads and sinks while B leads.",
    ),
    number(
        "VTH",
        "Input threshold",
        "V",
        "2.5",
        "An input edge counts when it rises through this level.",
    ),
    number(
        "VHIGH",
        "Output high clamp",
        "V",
        "5",
        "Highest voltage the output is driven to.",
    ),
    number(
        "VLOW",
        "Output low clamp",
        "V",
        "0",
        "Lowest voltage the output is driven to.",
    ),
    number(
        "ROUT",
        "Output resistance",
        "Ω",
        "1G",
        "Resistance from the output to ground.",
    ),
];

const COUNTER_PINS: &[FunctionalPin] = &[
    logic_pin("CLK", In),
    logic_pin("RST", In),
    logic_pin("OUT", Out),
];

const COUNTER_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "N",
        "Divide ratio",
        "",
        "2",
        "Rising CLK edges per output cycle; at 1 the output stays at one level.",
    ),
    number(
        "DUTY",
        "Duty cycle",
        "",
        "0.5",
        "Fraction of each cycle's counts the output is high, rounded to whole counts; the output stays at one level when that leaves none or all of them.",
    ),
    LOGIC_LEVELS[0],
    LOGIC_LEVELS[1],
    INPUT_THRESHOLD,
    LOGIC_TIMING[1],
    LOGIC_TIMING[2],
    LOGIC_TIMING[3],
];

/// The held signal is analog; SAMPLE reads a logic level.
const SAMPLE_HOLD_PINS: &[FunctionalPin] =
    &[pin("IN", In), logic_pin("SAMPLE", In), pin("OUT", Out)];

/// The block of a part with two inputs and one output, wide enough that its
/// qualifying symbol sits at the centre of the body with more space on
/// either side than the widest pin name beside it, OUT: the Phase
/// Detector's phase sign, the Counter's division sign and the Sample &
/// Hold's staircase.
const CENTRED_SYMBOL_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 100,
    height: 40,
    pins: &[
        (SymbolPinSide::Left, -50, -10),
        (SymbolPinSide::Left, -50, 10),
        (SymbolPinSide::Right, 50, 0),
    ],
};

const SAMPLE_HOLD_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "VTH",
        "Sample threshold",
        "V",
        "2.5",
        "OUT tracks IN while SAMPLE is above this level and holds when it falls through it.",
    ),
    number(
        "VOS",
        "Input offset voltage",
        "V",
        "0",
        "Added to IN before it is sampled.",
    ),
    number(
        "DROOP",
        "Droop rate",
        "V/s",
        "0",
        "How fast the held output falls while holding; a negative rate rises.",
    ),
    number(
        "ROUT",
        "Output resistance",
        "Ω",
        "1",
        "Resistance the held value drives the output through.",
    ),
    number(
        "COUT",
        "Output capacitance",
        "F",
        "10p",
        "Capacitance from the output to ground.",
    ),
];

/// A part of the Logic & timing group.
const fn logic_part(
    stable_id: &'static str,
    display_name: &'static str,
    subcircuit: &'static str,
    pins: &'static [FunctionalPin],
    symbol_asset: &'static str,
    keywords: &'static [&'static str],
    parameters: &'static [FunctionalParameter],
) -> FunctionalPartDescriptor {
    FunctionalPartDescriptor {
        stable_id,
        display_name,
        subcircuit,
        pins,
        symbol_asset,
        block: None,
        keywords,
        category: ComponentCategory::LogicTiming,
        parameters,
        preset: None,
        inputs: None,
        artwork: None,
    }
}

/// A gate of two to five inputs.
const fn gate_part(
    stable_id: &'static str,
    display_name: &'static str,
    subcircuit: &'static str,
    symbol_asset: &'static str,
    keywords: &'static [&'static str],
) -> FunctionalPartDescriptor {
    FunctionalPartDescriptor {
        inputs: Some(GATE_INPUTS),
        ..logic_part(
            stable_id,
            display_name,
            subcircuit,
            GATE_PINS,
            symbol_asset,
            keywords,
            LOGIC_PARAMETERS,
        )
    }
}

static FUNCTIONAL_PARTS: &[FunctionalPartDescriptor] = &[
    FunctionalPartDescriptor {
        stable_id: "rspice.functional.opamp",
        display_name: "Op-Amp",
        subcircuit: "RSPICE_FN_OPAMP",
        pins: AMPLIFIER_PINS,
        symbol_asset: "functional_opamp.svg",
        block: None,
        keywords: &[
            "op amp",
            "opamp",
            "operational amplifier",
            "amplifier",
            "voltage feedback",
        ],
        category: ComponentCategory::AmplifiersComparators,
        parameters: OP_AMP_PARAMETERS,
        preset: None,
        inputs: None,
        artwork: None,
    },
    FunctionalPartDescriptor {
        stable_id: "rspice.functional.comparator",
        display_name: "Comparator",
        subcircuit: "RSPICE_FN_COMPARATOR",
        pins: AMPLIFIER_PINS,
        symbol_asset: "functional_comparator.svg",
        block: None,
        keywords: &[
            "comparator",
            "lm393",
            "lm339",
            "lm311",
            "voltage comparator",
            "open collector",
            "hysteresis",
            "level shifter",
            "level translator",
        ],
        category: ComponentCategory::AmplifiersComparators,
        parameters: COMPARATOR_PARAMETERS,
        preset: None,
        inputs: None,
        artwork: None,
    },
    FunctionalPartDescriptor {
        stable_id: "rspice.functional.ota",
        display_name: "OTA",
        subcircuit: "RSPICE_FN_OTA",
        pins: OTA_PINS,
        symbol_asset: "functional_ota.svg",
        block: Some(OTA_BLOCK),
        keywords: &[
            "ota",
            "operational transconductance amplifier",
            "transconductance amplifier",
            "lm13700",
            "ca3080",
            "gm",
            "vca",
        ],
        category: ComponentCategory::AmplifiersComparators,
        parameters: OTA_PARAMETERS,
        preset: None,
        inputs: None,
        artwork: None,
    },
    gate_part(
        "rspice.functional.and",
        "AND Gate",
        "RSPICE_FN_AND",
        "functional_and.svg",
        &["and", "logic gate", "74hc08"],
    ),
    gate_part(
        "rspice.functional.nand",
        "NAND Gate",
        "RSPICE_FN_NAND",
        "functional_nand.svg",
        &["nand", "logic gate", "74hc00"],
    ),
    gate_part(
        "rspice.functional.or",
        "OR Gate",
        "RSPICE_FN_OR",
        "functional_or.svg",
        &["or", "logic gate", "74hc32"],
    ),
    gate_part(
        "rspice.functional.nor",
        "NOR Gate",
        "RSPICE_FN_NOR",
        "functional_nor.svg",
        &["nor", "logic gate", "74hc02"],
    ),
    gate_part(
        "rspice.functional.xor",
        "XOR Gate",
        "RSPICE_FN_XOR",
        "functional_xor.svg",
        &["xor", "exclusive or", "logic gate", "74hc86"],
    ),
    logic::XNOR,
    FunctionalPartDescriptor {
        artwork: Some(FunctionalArtwork {
            parameter: "OUTPUT",
            settings: &[
                SettingArtwork::new("Open drain", "functional_inverter_open_drain.svg"),
                SettingArtwork::new("Open source", "functional_inverter_open_source.svg"),
            ],
        }),
        ..logic_part(
            "rspice.functional.inverter",
            "Inverter",
            "RSPICE_FN_INV",
            ONE_INPUT_PINS,
            "functional_inverter.svg",
            &[
                "inverter",
                "not",
                "not gate",
                "logic gate",
                "74hc04",
                "open drain",
                "open collector",
                "74hc05",
            ],
            ONE_INPUT_PARAMETERS,
        )
    },
    FunctionalPartDescriptor {
        artwork: Some(FunctionalArtwork {
            parameter: "OUTPUT",
            settings: &[
                SettingArtwork::new("Open drain", "functional_buffer_open_drain.svg"),
                SettingArtwork::new("Open source", "functional_buffer_open_source.svg"),
            ],
        }),
        ..logic_part(
            "rspice.functional.buffer",
            "Buffer",
            "RSPICE_FN_BUF",
            ONE_INPUT_PINS,
            "functional_buffer.svg",
            &[
                "buffer",
                "logic buffer",
                "driver",
                "logic gate",
                "open drain",
                "open collector",
                "74lvc1g07",
            ],
            ONE_INPUT_PARAMETERS,
        )
    },
    logic::TRISTATE,
    logic_part(
        "rspice.functional.schmitt_inverter",
        "Schmitt Inverter",
        "RSPICE_FN_SCHMITT_INV",
        ONE_INPUT_PINS,
        "functional_schmitt_inverter.svg",
        &[
            "schmitt",
            "schmitt trigger",
            "inverter",
            "hysteresis",
            "74hc14",
        ],
        SCHMITT_PARAMETERS,
    ),
    logic_part(
        "rspice.functional.schmitt_buffer",
        "Schmitt Buffer",
        "RSPICE_FN_SCHMITT_BUF",
        ONE_INPUT_PINS,
        "functional_schmitt_buffer.svg",
        &["schmitt", "schmitt trigger", "buffer", "hysteresis"],
        SCHMITT_PARAMETERS,
    ),
    logic::D_FLIP_FLOP,
    logic::JK_FLIP_FLOP,
    logic::T_FLIP_FLOP,
    logic::SR_LATCH,
    logic::ONE_SHOT,
    FunctionalPartDescriptor {
        preset: Some(TIMER_PRESET),
        block: Some(TIMER_BLOCK),
        ..logic_part(
            "rspice.functional.timer555",
            "555 Timer",
            "RSPICE_FN_555",
            TIMER_PINS,
            "functional_555.svg",
            &[
                "555",
                "timer",
                "ne555",
                "lm555",
                "tlc555",
                "icm7555",
                "astable",
                "monostable",
                "oscillator",
            ],
            TIMER_PARAMETERS,
        )
    },
    FunctionalPartDescriptor {
        block: Some(CENTRED_SYMBOL_BLOCK),
        ..logic_part(
            "rspice.functional.phase_detector",
            "Phase Detector",
            "RSPICE_FN_PHASEDET",
            PHASE_DETECTOR_PINS,
            "functional_phase_detector.svg",
            &[
                "phase detector",
                "pfd",
                "phase frequency detector",
                "charge pump",
                "pll",
            ],
            PHASE_DETECTOR_PARAMETERS,
        )
    },
    FunctionalPartDescriptor {
        block: Some(CENTRED_SYMBOL_BLOCK),
        ..logic_part(
            "rspice.functional.counter",
            "Counter",
            "RSPICE_FN_COUNTER",
            COUNTER_PINS,
            "functional_counter.svg",
            &[
                "divide by n",
                "divider",
                "frequency divider",
                "prescaler",
                "counter",
            ],
            COUNTER_PARAMETERS,
        )
    },
    FunctionalPartDescriptor {
        block: Some(CENTRED_SYMBOL_BLOCK),
        ..logic_part(
            "rspice.functional.sample_hold",
            "Sample & Hold",
            "RSPICE_FN_SAMPLEHOLD",
            SAMPLE_HOLD_PINS,
            "functional_sample_hold.svg",
            &["sample and hold", "track and hold", "s/h", "sampler"],
            SAMPLE_HOLD_PARAMETERS,
        )
    },
    oscillator::VCO,
    power::LINEAR_REGULATOR,
    power::SHUNT_REGULATOR,
    power::GATE_DRIVER,
    discrete::POTENTIOMETER,
    discrete::THERMISTOR,
    discrete::CRYSTAL,
    discrete::VARISTOR,
    discrete::FUSE,
    discrete::RELAY,
    discrete::OPTOCOUPLER,
    discrete::IDEAL_DIODE,
    discrete::DIAC,
    discrete::SCR,
    discrete::TRIAC,
    discrete::IGBT,
    tubes::TRIODE,
    tubes::PENTODE,
    coupler::DIRECTIONAL_COUPLER,
    microstrip::MICROSTRIP_LINE,
    microstrip::COUPLED_MICROSTRIP,
    microstrip::MICROSTRIP_OPEN,
    modules::ANALOG_MUX,
    modules::PHASE_VCO,
    modules::ZFILTER,
];

/// Every functional part, in catalog order.
pub fn functional_parts() -> &'static [FunctionalPartDescriptor] {
    FUNCTIONAL_PARTS
}

/// The functional part a placement's frozen identity names.
pub fn functional_part(stable_id: &str) -> Option<&'static FunctionalPartDescriptor> {
    FUNCTIONAL_PARTS
        .iter()
        .find(|descriptor| descriptor.stable_id == stable_id)
}

/// The library-cell binding a new placement of `descriptor` carries.
pub fn functional_library_binding(descriptor: &FunctionalPartDescriptor) -> LibraryCellInstance {
    placed_binding(
        descriptor,
        descriptor.inputs.map_or(0, |inputs| inputs.fewest),
        None,
    )
}

/// The pins a placement drawing `inputs` of the part's variable inputs has,
/// in subcircuit order, every pin for a part without them, as the setting
/// whose artwork it draws names them.
fn placed_pins(
    descriptor: &FunctionalPartDescriptor,
    inputs: usize,
    artwork: Option<&SettingArtwork>,
) -> Vec<FunctionalPin> {
    let mut pins: Vec<FunctionalPin> = match descriptor.inputs {
        None => descriptor.pins.to_vec(),
        Some(range) => descriptor.pins[..inputs.min(range.most)]
            .iter()
            .chain(&descriptor.pins[range.most..])
            .copied()
            .collect(),
    };
    for (name, shown) in artwork.map_or(&[][..], |artwork| artwork.renamed_pins) {
        for pin in pins.iter_mut().filter(|pin| pin.name == *name) {
            pin.name = shown;
        }
    }
    pins
}

/// How many of its part's variable inputs `binding` draws; None for a part
/// without them.
pub fn functional_input_count(
    descriptor: &FunctionalPartDescriptor,
    binding: &LibraryCellInstance,
) -> Option<usize> {
    let range = descriptor.inputs?;
    binding
        .terminal_order
        .len()
        .checked_sub(descriptor.pins.len() - range.most)
}

/// The binding of a placement that draws `inputs` of the part's variable
/// inputs, with the artwork drawn for that many, or `artwork`, the one of a
/// setting it holds.
fn placed_binding(
    descriptor: &FunctionalPartDescriptor,
    inputs: usize,
    artwork: Option<&SettingArtwork>,
) -> LibraryCellInstance {
    let ports = placed_pins(descriptor, inputs, artwork)
        .iter()
        .map(|pin| PortSpec {
            name: pin.name.to_owned(),
            direction: pin.direction,
        })
        .collect::<Vec<_>>();
    let mut binding = LibraryCellInstance::new("rspice", descriptor.subcircuit, "functional");
    binding.module_name = Some(descriptor.subcircuit.to_owned());
    binding.reference_prefix = Some("X".to_owned());
    binding.parameter_order = descriptor
        .parameters
        .iter()
        .map(|parameter| parameter.name.to_owned())
        .collect();
    binding.bind_interface(&ports);
    let symbol_asset = match (artwork, descriptor.inputs) {
        (Some(artwork), _) => artwork.asset.to_owned(),
        (None, Some(range)) if inputs != range.fewest => {
            descriptor.symbol_asset.strip_suffix(".svg").map_or_else(
                || descriptor.symbol_asset.to_owned(),
                |stem| format!("{stem}_{inputs}.svg"),
            )
        }
        _ => descriptor.symbol_asset.to_owned(),
    };
    binding.builtin_functional = Some(BuiltinFunctionalInstance {
        stable_id: descriptor.stable_id.to_owned(),
        subcircuit: descriptor.subcircuit.to_owned(),
        symbol_asset,
        kept: library_text(descriptor),
        card: None,
    });
    binding
}

/// The subcircuits a placement of `descriptor` may instantiate: its own, then
/// those some of its settings run instead.
fn part_subcircuits(descriptor: &FunctionalPartDescriptor) -> Vec<&'static str> {
    let mut names = vec![descriptor.subcircuit];
    for name in descriptor
        .parameters
        .iter()
        .flat_map(|parameter| parameter.choices)
        .filter_map(|choice| choice.subcircuit)
    {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// The text this build's library writes for `descriptor`, as a placement
/// keeps it: the blocks of the subcircuits it may instantiate, its own first,
/// and the version that wrote them. None for a part that is a module.
pub fn library_text(descriptor: &FunctionalPartDescriptor) -> Option<KeptPartText> {
    let blocks = part_subcircuits(descriptor)
        .into_iter()
        .map(rspice_core_netlist::netlist::functional_part_text)
        .collect::<Option<Vec<_>>>()?;
    Some(KeptPartText {
        text: blocks.join("\n"),
        version: rspice_core_base::builtin_lib::LIBRARY_VERSION.to_owned(),
    })
}

/// The text a functional placement keeps when it differs from what this
/// build's library writes for its part; None when the two agree, or when the
/// placement keeps none and so runs this build's.
pub fn older_kept_text(binding: &LibraryCellInstance) -> Option<&KeptPartText> {
    let contract = binding.builtin_functional.as_ref()?;
    let kept = contract.kept.as_ref()?;
    let current = functional_part(&contract.stable_id).and_then(library_text);
    current
        .is_none_or(|current| current.text != kept.text)
        .then_some(kept)
}

/// The `.subckt` … `.ends` blocks of a part's text.
fn subcircuit_blocks(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(text);
    std::iter::from_fn(move || {
        let text = rest?;
        let next = text.find("\n.subckt ");
        rest = next.map(|at| &text[at + 1..]);
        Some(next.map_or(text, |at| &text[..at]))
    })
}

/// The pins and parameters a part's text declares on its `.subckt` lines and
/// the `+` lines that continue them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeclaredInterface {
    /// Its ports, in connection order.
    pub pins: Vec<String>,
    /// The name of each `NAME=value` default, in the order it is written.
    pub parameters: Vec<String>,
    /// The value each of `parameters` defaults to, as it is written.
    pub defaults: Vec<String>,
}

/// What `text`, a part's `.subckt` … `.ends` blocks, declares: the ports of
/// the first, which are every block's, and the parameters of them all.
pub fn declared_interface(text: &str) -> DeclaredInterface {
    let mut blocks = subcircuit_blocks(text).map(block_interface);
    let mut interface = blocks.next().unwrap_or_default();
    for (name, default) in blocks.flat_map(|block| block.parameters.into_iter().zip(block.defaults))
    {
        if !interface
            .parameters
            .iter()
            .any(|declared| declared.eq_ignore_ascii_case(&name))
        {
            interface.parameters.push(name);
            interface.defaults.push(default);
        }
    }
    interface
}

/// What one `.subckt` … `.ends` block declares on its first line and the `+`
/// lines that continue it: the ports after the subcircuit's name, up to
/// `PARAMS:` or the first `NAME=value`, then the name and value of each
/// default.
fn block_interface(text: &str) -> DeclaredInterface {
    let mut header = String::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim_start();
        let continued = line.strip_prefix('+');
        if index > 0 && continued.is_none() {
            break;
        }
        // A `;` starts a comment that runs to the end of its line.
        header.push(' ');
        header.push_str(
            continued
                .unwrap_or(line)
                .split(';')
                .next()
                .unwrap_or_default(),
        );
    }
    // `NAME = value` reads as `NAME=value` does.
    let spaced = header.replace('=', " = ");
    let words = spaced.split_whitespace().collect::<Vec<_>>();
    let mut interface = DeclaredInterface::default();
    let mut in_parameters = false;
    // A value follows its equals sign, and one written as an expression may
    // run over several words: how deep inside braces it is, and whether
    // inside quotes.
    let (mut value_next, mut depth, mut quoted) = (false, 0_i32, false);
    for (index, &word) in words.iter().enumerate().skip(2) {
        if value_next || depth > 0 || quoted {
            value_next = false;
            if let Some(default) = interface.defaults.last_mut() {
                if !default.is_empty() {
                    default.push(' ');
                }
                default.push_str(word);
            }
            for character in word.chars() {
                match character {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    '\'' => quoted = !quoted,
                    _ => {}
                }
            }
            continue;
        }
        if word == "=" {
            value_next = true;
            continue;
        }
        let name = word
            .get(..7)
            .filter(|prefix| prefix.eq_ignore_ascii_case("params:"))
            .map_or(word, |_| &word[7..]);
        if name.len() != word.len() {
            in_parameters = true;
        }
        if words.get(index + 1) == Some(&"=") {
            in_parameters = true;
            interface.parameters.push(name.to_owned());
            interface.defaults.push(String::new());
        } else if !in_parameters && !name.is_empty() {
            interface.pins.push(name.to_owned());
        }
    }
    interface
}

/// How the pins of a placement's kept text differ from those this build's
/// library writes for its part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinChange {
    /// The pins the library's text has and the kept text does not.
    pub added: Vec<String>,
    /// The pins the kept text has and the library's text does not.
    pub removed: Vec<String>,
}

/// How the pins `library` declares differ from those `kept` declares; None
/// when both declare the same pins in the same order. Two texts with the
/// same pins in another order differ, with nothing added or removed.
pub fn pin_change(kept: &str, library: &str) -> Option<PinChange> {
    let kept = declared_interface(kept).pins;
    let library = declared_interface(library).pins;
    let same = kept.len() == library.len()
        && kept
            .iter()
            .zip(&library)
            .all(|(kept, library)| kept.eq_ignore_ascii_case(library));
    let lacks = |pins: &[String], pin: &String| !pins.iter().any(|it| it.eq_ignore_ascii_case(pin));
    (!same).then(|| PinChange {
        added: library
            .iter()
            .filter(|pin| lacks(&kept, pin))
            .cloned()
            .collect(),
        removed: kept
            .iter()
            .filter(|pin| lacks(&library, pin))
            .cloned()
            .collect(),
    })
}

/// `component` running the text this build's library writes for its part, and
/// the card it ships of the named device the placement is: placed again as
/// this build places the part, drawing as many inputs as it drew, with the
/// values of the parameters the part no longer has taken off. A placement
/// that keeps no older text is returned as it is. Refused when this build's
/// part has other pins than the text the placement keeps: that part is placed
/// anew and rewired, never rebound in place.
pub fn updated_to_library(component: &Component) -> Result<Component, String> {
    let binding = component
        .library_cell
        .as_ref()
        .ok_or_else(|| format!("{} is not a functional part.", component.name))?;
    let descriptor = validate_builtin_functional_binding(binding)?;
    let device = binding.functional_device();
    let card = (older_card(binding).zip(device))
        .and_then(|(_, name)| shipped_card(descriptor, name))
        .or_else(|| binding.device_card().cloned());
    let Some(kept) = older_kept_text(binding) else {
        let mut updated = component.clone();
        set_functional_device(&mut updated, device, card)?;
        return Ok(updated);
    };
    let library = library_text(descriptor).ok_or_else(|| {
        format!(
            "This build's library has no {} to update {} to.",
            descriptor.display_name, component.name
        )
    })?;
    if pin_change(&kept.text, &library.text).is_some() {
        return Err(format!(
            "The {part} in this build has other pins than {name} has. To use the new {part}, replace {name} with it.",
            part = descriptor.display_name,
            name = component.name
        ));
    }
    let inputs = descriptor.inputs.map_or(0, |range| {
        functional_input_count(descriptor, binding)
            .unwrap_or(range.fewest)
            .clamp(range.fewest, range.most)
    });
    let mut updated = component.clone();
    let mut placed = placed_binding(descriptor, inputs, drawn_artwork(descriptor, binding));
    placed.model_card.clone_from(&binding.model_card);
    if let Some(contract) = placed.builtin_functional.as_mut() {
        contract.card = card;
    }
    updated.library_cell = Some(placed);
    for name in declared_interface(&kept.text).parameters {
        if !descriptor
            .parameters
            .iter()
            .any(|parameter| parameter.name.eq_ignore_ascii_case(&name))
        {
            updated.params = crate::parameters::set_parameter_value(&updated.params, &name, "")?;
        }
    }
    conform_functional_inputs(&mut updated)?;
    Ok(updated)
}

/// The subcircuit that the X line of a placement of `binding`, whose
/// parameters are `params`, names, and the block the deck must define it with.
/// A placement that keeps this build's text names the library's subcircuit,
/// which the engine resolves with no definition. One that keeps older text
/// names a subcircuit of that text's own, written into the deck, so two texts
/// of one part in one deck never meet and each placement runs the text it
/// keeps.
pub fn deck_subcircuit(
    descriptor: &FunctionalPartDescriptor,
    binding: &LibraryCellInstance,
    params: &str,
) -> (String, Option<String>) {
    let parsed = crate::parameters::parse_params_string(params);
    let held = device::held_settings(binding, &parsed);
    let subcircuit = descriptor
        .parameters
        .iter()
        .find_map(|parameter| held_choice(&held, parameter)?.subcircuit)
        .unwrap_or(descriptor.subcircuit);
    let Some(kept) = older_kept_text(binding) else {
        return (subcircuit.to_owned(), None);
    };
    let names = |block: &str| {
        (block.split_whitespace().nth(1)).is_some_and(|name| name.eq_ignore_ascii_case(subcircuit))
    };
    let text = subcircuit_blocks(&kept.text)
        .find(|block| names(block))
        .unwrap_or(&kept.text);
    let name = own_name(subcircuit, &kept.text);
    let last = text.lines().count().saturating_sub(1);
    let block = text
        .lines()
        .enumerate()
        .map(|(index, line)| {
            let mut words = line.split_whitespace();
            let opener = words.next().unwrap_or_default().to_ascii_lowercase();
            let named = words
                .next()
                .filter(|word| word.eq_ignore_ascii_case(subcircuit));
            match named {
                Some(word)
                    if (index == 0 && opener == ".subckt")
                        || (index == last && opener == ".ends") =>
                {
                    line.replacen(word, &name, 1)
                }
                _ => line.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    (name, Some(block))
}

/// The name a deck gives `text`, a text of `name` that a placement keeps: its
/// own, so two texts of one name never meet in a deck.
fn own_name(name: &str, text: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(text.as_bytes());
    let suffix = digest
        .iter()
        .take(4)
        .map(|byte| format!("{byte:02X}"))
        .collect::<String>();
    format!("{name}_{suffix}")
}

/// A gate's inputs down its left edge, on the grid: three fit the 40-tall
/// body, four and five take a 60-tall block. The output is at the middle of
/// the right edge.
fn gate_input_rows(inputs: usize) -> (i32, &'static [i32]) {
    match inputs {
        0..=2 => (40, &[-10, 10]),
        3 => (40, &[-10, 0, 10]),
        4 => (60, &[-20, -10, 10, 20]),
        _ => (60, &[-20, -10, 0, 10, 20]),
    }
}

/// The block a functional placement draws when its part sets its own pin
/// geometry or draws a chosen number of inputs, and the placement still has
/// the part's pins; None otherwise, and the generated block applies.
pub fn functional_block_symbol(binding: &LibraryCellInstance) -> Option<GeneratedSymbol> {
    let descriptor = functional_part(&binding.builtin_functional.as_ref()?.stable_id)?;
    let inputs = functional_input_count(descriptor, binding).unwrap_or(0);
    let pins = placed_pins(descriptor, inputs, drawn_artwork(descriptor, binding));
    let (width, height, geometry) = if descriptor.inputs.is_some() {
        let (height, rows) = gate_input_rows(inputs);
        let geometry = rows
            .iter()
            .map(|&y| (SymbolPinSide::Left, -GENERATED_WIDTH / 2, y))
            .chain([(SymbolPinSide::Right, GENERATED_WIDTH / 2, 0)])
            .collect::<Vec<_>>();
        (GENERATED_WIDTH, height, geometry)
    } else {
        let block = descriptor.block?;
        (block.width, block.height, block.pins.to_vec())
    };
    let same_pins = binding.terminal_order.len() == pins.len()
        && geometry.len() == pins.len()
        && binding
            .terminal_order
            .iter()
            .zip(&pins)
            .all(|(placed, pin)| placed == pin.name);
    same_pins.then(|| {
        GeneratedSymbol::fixed_block(
            pins.iter()
                .zip(geometry)
                .map(|(pin, (side, x, y))| GeneratedPin {
                    name: pin.name.to_owned(),
                    direction: pin.direction,
                    side,
                    offset: Point::new(x, y),
                })
                .collect(),
            width,
            height,
        )
    })
}

/// The value a new placement of `binding` shows: a named device's name, a
/// functional part's or a built-in model's, else the cell it places.
pub fn placement_value(binding: &LibraryCellInstance) -> String {
    if let Some(device) = binding.functional_device() {
        device.to_owned()
    } else if binding.is_builtin_functional() || binding.is_generated_veriloga() {
        binding.master_name().to_owned()
    } else {
        binding.cell.clone()
    }
}

/// The part a functional placement still is, or why it no longer binds.
pub fn validate_builtin_functional_binding(
    binding: &LibraryCellInstance,
) -> Result<&'static FunctionalPartDescriptor, String> {
    let contract = binding
        .builtin_functional
        .as_ref()
        .ok_or_else(|| "the placement is not a functional part".to_owned())?;
    let descriptor = functional_part(&contract.stable_id).ok_or_else(|| {
        format!(
            "functional part '{}' is not part of this build",
            contract.stable_id
        )
    })?;
    // A placement keeping older text runs that text through the pins and
    // parameters it was placed with, whatever this build's part now has, so
    // only which part it places must still hold.
    if older_kept_text(binding).is_some() {
        return if contract.subcircuit == descriptor.subcircuit
            && binding.module_name.as_deref() == Some(descriptor.subcircuit)
        {
            Ok(descriptor)
        } else {
            Err(format!(
                "this {} was placed from an earlier revision of the part; replace it from the Component shelf",
                descriptor.display_name
            ))
        };
    }
    let expected = match (
        descriptor.inputs,
        functional_input_count(descriptor, binding),
    ) {
        (None, _) => placed_binding(descriptor, 0, drawn_artwork(descriptor, binding)),
        (Some(range), Some(inputs)) if (range.fewest..=range.most).contains(&inputs) => {
            placed_binding(descriptor, inputs, None)
        }
        (Some(range), _) => {
            return Err(format!(
                "this {} draws {} pins; it takes {} to {} inputs",
                descriptor.display_name,
                binding.terminal_order.len(),
                range.fewest,
                range.most
            ));
        }
    };
    let same_parameters = binding.parameter_order.len() == expected.parameter_order.len()
        && binding
            .parameter_order
            .iter()
            .zip(&expected.parameter_order)
            .all(|(placed, current)| placed.eq_ignore_ascii_case(current));
    let same_part = match (&binding.builtin_functional, &expected.builtin_functional) {
        (Some(placed), Some(current)) => placed.same_part(current),
        _ => false,
    };
    if !same_part
        || binding.module_name != expected.module_name
        || binding.terminal_order != expected.terminal_order
        || binding.terminal_dirs != expected.terminal_dirs
        || !same_parameters
    {
        return Err(format!(
            "this {} was placed from an earlier revision of the part; replace it from the Component shelf",
            descriptor.display_name
        ));
    }
    Ok(descriptor)
}

/// The parameter text a placement's instance card carries: the parameters
/// the instance sets, in sheet order, with each selector's label replaced by
/// the value the subcircuit reads. A parameter its selector switches off is
/// left out, whatever value the instance keeps for it.
pub fn functional_instance_parameters(
    descriptor: &FunctionalPartDescriptor,
    raw: &str,
) -> Result<String, String> {
    let declared = descriptor
        .parameters
        .iter()
        .map(|parameter| parameter.name)
        .collect::<Vec<_>>();
    instance_parameters(descriptor, None, &declared, raw, |key| {
        format!("{} has no parameter '{key}'", descriptor.display_name)
    })
}

/// The parameter text the card of a placement of `binding` carries, as
/// [`functional_instance_parameters`] writes it. A placement keeping older
/// text writes the parameters that text declares, whatever this build's part
/// now has, and refuses a value for one it does not declare.
pub fn functional_card_parameters(
    descriptor: &FunctionalPartDescriptor,
    binding: &LibraryCellInstance,
    raw: &str,
) -> Result<String, String> {
    let Some(kept) = older_kept_text(binding) else {
        let declared = (descriptor.parameters.iter()).map(|parameter| parameter.name);
        return instance_parameters(
            descriptor,
            Some(binding),
            &declared.collect::<Vec<_>>(),
            raw,
            |key| format!("{} has no parameter '{key}'", descriptor.display_name),
        );
    };
    let declared = declared_interface(&kept.text).parameters;
    let declared = declared.iter().map(String::as_str).collect::<Vec<_>>();
    instance_parameters(descriptor, Some(binding), &declared, raw, |key| {
        format!(
            "the {} text it keeps, from RSpice {}, has no parameter '{key}'",
            descriptor.display_name, kept.version
        )
    })
}

/// One parameter a placement of a functional part takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacementParameter {
    /// The subcircuit parameter, as the text the placement runs spells it.
    pub name: String,
    /// The value the placement has for it without one of its own: its named
    /// device's, else the one that text gives it. For a selector, the label
    /// of the choice that has the value.
    pub default: String,
    /// The parameter as this build's part describes it; `None` for one only
    /// the older text a placement keeps declares.
    pub described: Option<&'static FunctionalParameter>,
}

/// The parameters a placement of `binding` takes, in the order its text
/// declares them: this build's, or those of the older text it keeps, each
/// with the default its named device or that text gives it.
pub fn placement_parameters(
    descriptor: &FunctionalPartDescriptor,
    binding: &LibraryCellInstance,
) -> Vec<PlacementParameter> {
    let card = binding.device_card().map(|card| card_values(&card.text));
    let card = card.unwrap_or_default();
    let mut parameters = part_parameters(descriptor, binding);
    for parameter in &mut parameters {
        let Some(value) = card.get(&parameter.name.to_ascii_lowercase()) else {
            continue;
        };
        parameter.default = (parameter.described)
            .and_then(|described| {
                described
                    .choices
                    .iter()
                    .find(|choice| choice.value == value)
            })
            .map_or_else(|| value.clone(), |choice| choice.label.to_owned());
    }
    parameters
}

/// [`placement_parameters`] with the defaults of the text alone.
fn part_parameters(
    descriptor: &FunctionalPartDescriptor,
    binding: &LibraryCellInstance,
) -> Vec<PlacementParameter> {
    let Some(kept) = older_kept_text(binding) else {
        return descriptor
            .parameters
            .iter()
            .map(|parameter| PlacementParameter {
                name: parameter.name.to_owned(),
                default: parameter.default.to_owned(),
                described: Some(parameter),
            })
            .collect();
    };
    let declared = declared_interface(&kept.text);
    declared
        .parameters
        .into_iter()
        .zip(declared.defaults)
        .map(|(name, default)| {
            let described = descriptor
                .parameters
                .iter()
                .find(|parameter| parameter.name.eq_ignore_ascii_case(&name));
            let choices = described.map_or(&[][..], |parameter| parameter.choices);
            let default = match described.filter(|parameter| picks_subcircuit(parameter)) {
                // The text of a subcircuit that a setting picks defaults to
                // that setting; the part does not.
                Some(parameter) => parameter.default.to_owned(),
                None => choices
                    .iter()
                    .find(|choice| choice.value == default)
                    .map_or(default, |choice| choice.label.to_owned()),
            };
            PlacementParameter {
                name,
                default,
                described,
            }
        })
        .collect()
}

/// The parameters of `declared` that `raw` sets, in that order, each
/// selector's label replaced by the value the subcircuit reads; `undeclared`
/// says why a value for any other parameter is refused. The settings of the
/// device that `placed` is say which parameters are read where `raw` does not.
fn instance_parameters(
    descriptor: &FunctionalPartDescriptor,
    placed: Option<&LibraryCellInstance>,
    declared: &[&str],
    raw: &str,
    undeclared: impl FnOnce(&str) -> String,
) -> Result<String, String> {
    if raw.trim().is_empty() {
        return Ok(String::new());
    }
    if raw.chars().any(char::is_control) {
        return Err("parameter text contains a line break or control character".to_owned());
    }
    let parsed = super::replacement::parse_replacement_parameters_strict(raw)
        .map_err(|error| error.to_string())?;
    let held = placed.map_or_else(|| parsed.clone(), |it| device::held_settings(it, &parsed));
    let mut written = Vec::new();
    for &name in declared {
        let Some((_, value)) = parsed
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
        else {
            continue;
        };
        let parameter = descriptor
            .parameters
            .iter()
            .find(|parameter| parameter.name.eq_ignore_ascii_case(name));
        if parameter.is_some_and(|parameter| !parameter_applies(descriptor, &held, parameter)) {
            continue;
        }
        let label = parameter.map_or(name, |parameter| parameter.label);
        let value = value.trim();
        if value.is_empty()
            || value.len() > 512
            || value
                .chars()
                .any(|character| matches!(character, ';' | '$' | '#' | '\\'))
        {
            return Err(format!("{label} has an empty or unsafe value"));
        }
        let value = match parameter.filter(|parameter| !parameter.choices.is_empty()) {
            None => value,
            Some(parameter) => {
                let setting = unquoted(value);
                parameter
                    .choices
                    .iter()
                    .find(|choice| {
                        choice.label.eq_ignore_ascii_case(setting) || choice.value == setting
                    })
                    .map(|choice| choice.value)
                    .ok_or_else(|| {
                        format!(
                            "{label} is '{value}'; it takes {}",
                            parameter
                                .choices
                                .iter()
                                .map(|choice| choice.label)
                                .collect::<Vec<_>>()
                                .join(" or ")
                        )
                    })?
            }
        };
        written.push(format!("{name}={value}"));
    }
    if let Some(preset) = descriptor.preset
        && let Some((_, value)) = parsed
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(preset.name))
        && preset_choice(&preset, value).is_none()
    {
        return Err(format!(
            "{} is '{}'; it takes {}",
            preset.label,
            value.trim(),
            preset
                .choices
                .iter()
                .map(|choice| choice.label)
                .collect::<Vec<_>>()
                .join(" or ")
        ));
    }
    if let Some(range) = descriptor.inputs
        && let Some((_, value)) = parsed
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(FUNCTIONAL_INPUTS_SETTING))
    {
        input_count(descriptor, range, value)?;
    }
    if let Some((key, _)) = parsed.iter().find(|(key, _)| {
        !declared.iter().any(|name| name.eq_ignore_ascii_case(key))
            && descriptor
                .preset
                .is_none_or(|preset| !preset.name.eq_ignore_ascii_case(key))
            && (descriptor.inputs.is_none() || !key.eq_ignore_ascii_case(FUNCTIONAL_INPUTS_SETTING))
            && (placed.is_none() || !key.eq_ignore_ascii_case("model_library"))
    }) {
        return Err(undeclared(&key.to_ascii_uppercase()));
    }
    Ok(written
        .into_iter()
        .map(|parameter| format!(" {parameter}"))
        .collect())
}

/// A setting as its choices spell it: one whose label has a space is stored
/// quoted.
fn unquoted(value: &str) -> &str {
    let value = value.trim();
    ['"', '\'']
        .into_iter()
        .find_map(|quote| value.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(value)
}

/// The setting that `selector` holds for an instance that sets `parsed`; None
/// when it is no selector or holds none of its settings.
fn held_choice(
    parsed: &std::collections::HashMap<String, String>,
    selector: &FunctionalParameter,
) -> Option<&'static FunctionalChoice> {
    let setting = parsed
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(selector.name))
        .map_or(selector.default, |(_, value)| unquoted(value));
    selector
        .choices
        .iter()
        .find(|choice| choice.label.eq_ignore_ascii_case(setting) || choice.value == setting)
}

/// Whether a setting of `parameter` picks the subcircuit the part runs.
fn picks_subcircuit(parameter: &FunctionalParameter) -> bool {
    (parameter.choices.iter()).any(|choice| choice.subcircuit.is_some())
}

/// Whether the subcircuit reads `parameter` for an instance that sets
/// `parsed`: always, unless a selector that holds another setting switches it
/// off, or it is the selector whose setting leaves the part its own
/// subcircuit.
fn parameter_applies(
    descriptor: &FunctionalPartDescriptor,
    parsed: &std::collections::HashMap<String, String>,
    parameter: &FunctionalParameter,
) -> bool {
    if picks_subcircuit(parameter)
        && held_choice(parsed, parameter).is_some_and(|choice| choice.subcircuit.is_none())
    {
        return false;
    }
    let Some((name, labels)) = parameter.shown_when else {
        return true;
    };
    descriptor
        .parameters
        .iter()
        .find(|parameter| parameter.name == name)
        .and_then(|selector| held_choice(parsed, selector))
        .is_none_or(|choice| labels.contains(&choice.label))
}

/// The input count an Inputs setting names, inside the part's range.
fn input_count(
    descriptor: &FunctionalPartDescriptor,
    range: FunctionalInputs,
    value: &str,
) -> Result<usize, String> {
    value
        .trim()
        .trim_matches(['"', '\''])
        .parse::<usize>()
        .ok()
        .filter(|count| (range.fewest..=range.most).contains(count))
        .ok_or_else(|| {
            format!(
                "{} takes {} to {} inputs, not '{}'",
                descriptor.display_name,
                range.fewest,
                range.most,
                value.trim()
            )
        })
}

/// Whether the pin `name` of a placement of `descriptor` whose parameters
/// are `params` carries a logic level: one of the part's logic pins, except
/// an output its open-drain or open-source stage pulls only one way, which
/// a pull-up or a wired bus shares by design. A tri-state output is never
/// one, for a bus shares it too.
pub fn functional_pin_is_logic(
    descriptor: &FunctionalPartDescriptor,
    params: &str,
    name: &str,
) -> bool {
    descriptor
        .pins
        .iter()
        .find(|pin| pin.name.eq_ignore_ascii_case(name))
        .is_some_and(|pin| {
            pin.logic
                && (pin.direction != PortDirection::Out || drives_both_ways(descriptor, params))
        })
}

/// Whether a placement whose parameters are `params` drives its outputs
/// both high and low: unless its output stage is set to anything but
/// push-pull.
fn drives_both_ways(descriptor: &FunctionalPartDescriptor, params: &str) -> bool {
    let Some(stage) = descriptor
        .parameters
        .iter()
        .find(|parameter| parameter.name == OUTPUT_STAGE.name)
    else {
        return true;
    };
    let push_pull = stage.choices[0];
    crate::parameters::parse_params_string(params)
        .get(&stage.name.to_ascii_lowercase())
        .map(|setting| setting.trim().trim_matches(['"', '\'']))
        .is_none_or(|setting| {
            setting.eq_ignore_ascii_case(push_pull.label) || setting == push_pull.value
        })
}

/// The artwork a placement of `binding` whose parameters are `params` asks
/// for, when a setting it holds draws its own; None for the part's.
fn setting_artwork(
    descriptor: &FunctionalPartDescriptor,
    binding: &LibraryCellInstance,
    params: &str,
) -> Option<&'static SettingArtwork> {
    let artwork = descriptor.artwork?;
    let parsed = crate::parameters::parse_params_string(params);
    let parsed = device::held_settings(binding, &parsed);
    if !parsed.contains_key(&artwork.parameter.to_ascii_lowercase()) {
        return None;
    }
    let selector = descriptor
        .parameters
        .iter()
        .find(|parameter| parameter.name.eq_ignore_ascii_case(artwork.parameter))?;
    let held = held_choice(&parsed, selector)?;
    artwork
        .settings
        .iter()
        .find(|drawn| drawn.label.eq_ignore_ascii_case(held.label))
}

/// The setting's artwork `binding` draws; None when it draws the part's.
fn drawn_artwork(
    descriptor: &FunctionalPartDescriptor,
    binding: &LibraryCellInstance,
) -> Option<&'static SettingArtwork> {
    let drawn = binding.builtin_symbol_asset()?;
    descriptor
        .artwork?
        .settings
        .iter()
        .find(|artwork| artwork.asset == drawn)
}

/// Redraw a placement as its settings ask: a variable-input placement with
/// as many inputs as its Inputs setting asks for (the part's fewest when it
/// names none), and a placement whose setting draws its own artwork with
/// that artwork and the pin names the setting gives. An input keeps its name
/// at another place, where [`super::redrawn_pins::redrawn_parts`] has its
/// wiring follow it.
pub fn conform_functional_inputs(component: &mut Component) -> Result<(), String> {
    let Some(binding) = component
        .library_cell
        .as_ref()
        .filter(|binding| binding.builtin_functional.is_some())
    else {
        return Ok(());
    };
    let descriptor = validate_builtin_functional_binding(binding)?;
    if descriptor.artwork.is_some() {
        let renamed = |artwork: Option<&'static SettingArtwork>| {
            artwork.map_or(&[][..], |artwork| artwork.renamed_pins)
        };
        let before = renamed(drawn_artwork(descriptor, binding));
        let artwork = setting_artwork(descriptor, binding, &component.params);
        let shown_as = |pin: &str| {
            let name = (before.iter())
                .find(|(_, shown)| pin.eq_ignore_ascii_case(shown))
                .map_or(pin, |(name, _)| name);
            (renamed(artwork).iter())
                .find(|(part, _)| name.eq_ignore_ascii_case(part))
                .map_or(name, |(_, shown)| shown)
                .to_owned()
        };
        component.carry_no_connects(|pin| Some(shown_as(pin)));
        component.carry_pin_nets(|pin| Some(shown_as(pin)));
        if let Some(binding) = component.library_cell.as_mut() {
            for pin in &mut binding.terminal_order {
                *pin = shown_as(pin);
            }
            if let Some(contract) = binding.builtin_functional.as_mut() {
                contract.symbol_asset = artwork
                    .map_or(descriptor.symbol_asset, |artwork| artwork.asset)
                    .to_owned();
            }
        }
        return Ok(());
    }
    let Some(range) = descriptor.inputs else {
        return Ok(());
    };
    let wanted = match crate::parameters::parse_params_string(&component.params)
        .get(&FUNCTIONAL_INPUTS_SETTING.to_ascii_lowercase())
    {
        Some(value) => input_count(descriptor, range, value)?,
        None => range.fewest,
    };
    if functional_input_count(descriptor, binding) != Some(wanted) {
        // A redraw takes this build's pins, which must be those of the text
        // the placement keeps.
        if let Some(kept) = older_kept_text(binding)
            && library_text(descriptor)
                .is_none_or(|library| pin_change(&kept.text, &library.text).is_some())
        {
            return Err(format!(
                "this {part} keeps older text with other pins than this build's, so it cannot \
                 draw another number of inputs; place a new {part}",
                part = descriptor.display_name
            ));
        }
        // The redrawn placement keeps the texts the old one kept.
        let mut redrawn = placed_binding(descriptor, wanted, None);
        redrawn.model_card.clone_from(&binding.model_card);
        if let (Some(contract), Some(old)) =
            (&mut redrawn.builtin_functional, &binding.builtin_functional)
        {
            contract.kept.clone_from(&old.kept);
            contract.card.clone_from(&old.card);
        }
        component.library_cell = Some(redrawn);
    }
    Ok(())
}

/// The nodes of a placement's card, in subcircuit port order, from the nodes
/// its drawn pins land on. A placement draws its part's pins in the order of
/// the ports of the text it was placed with, a gate's inputs first: an input
/// it leaves off is tied to ground, which the gate ignores. A placement
/// keeping older text connects the ports that text declares, whatever this
/// build's part now has.
pub fn functional_card_nodes(
    descriptor: &FunctionalPartDescriptor,
    binding: &LibraryCellInstance,
    nodes: &[String],
) -> Result<Vec<String>, String> {
    if nodes.len() != binding.terminal_order.len() {
        return Err(format!(
            "{} draws {} pins but {} nodes reached it",
            descriptor.display_name,
            binding.terminal_order.len(),
            nodes.len()
        ));
    }
    let ports = older_kept_text(binding).map_or(descriptor.pins.len(), |kept| {
        declared_interface(&kept.text).pins.len()
    });
    // The pins after a gate's inputs: its output.
    let trailing = descriptor
        .inputs
        .map_or(0, |range| descriptor.pins.len() - range.most);
    let (inputs, drawn) = match (
        ports.checked_sub(trailing),
        nodes.len().checked_sub(trailing),
    ) {
        (Some(inputs), Some(drawn))
            if drawn <= inputs && (descriptor.inputs.is_some() || drawn == inputs) =>
        {
            (inputs, drawn)
        }
        _ => {
            return Err(format!(
                "{} draws {} pins for a subcircuit of {ports} ports",
                descriptor.display_name,
                nodes.len()
            ));
        }
    };
    Ok(nodes[..drawn]
        .iter()
        .cloned()
        .chain(std::iter::repeat_n("0".to_owned(), inputs - drawn))
        .chain(nodes[drawn..].iter().cloned())
        .collect())
}

/// The drawn input pins of a Logic & timing part or an oscillator wired to
/// ground, by index among `nodes`, the nodes its drawn pins land on. The
/// part's devices take an input on node 0, their common, as no input at all,
/// as LTspice's do, so the card gives each of these a node of its own held at
/// 0 V, where a logic input reads low and a control reads 0 V.
pub fn grounded_inputs(
    descriptor: &FunctionalPartDescriptor,
    binding: &LibraryCellInstance,
    nodes: &[String],
) -> Vec<usize> {
    if !grounds_its_inputs(descriptor) {
        return Vec::new();
    }
    binding
        .terminal_order
        .iter()
        .zip(nodes)
        .enumerate()
        .filter(|(_, (pin, node))| {
            node.as_str() == "0"
                && descriptor
                    .pins
                    .iter()
                    .any(|part| part.direction == In && part.name.eq_ignore_ascii_case(pin))
        })
        .map(|(index, _)| index)
        .collect()
}

/// Whether a placement of `descriptor` gives an input wired to ground a node
/// of its own, as [`grounded_inputs`] finds them: a Logic & timing part's or
/// an oscillator's.
pub fn grounds_its_inputs(descriptor: &FunctionalPartDescriptor) -> bool {
    matches!(
        descriptor.category,
        ComponentCategory::LogicTiming | ComponentCategory::Sources
    ) && descriptor.pins.iter().any(|pin| pin.direction == In)
}

/// The setting of `preset` that `value` names, quoted or not.
fn preset_choice(preset: &FunctionalPreset, value: &str) -> Option<FunctionalPresetChoice> {
    let setting = unquoted(value);
    preset
        .choices
        .iter()
        .find(|choice| choice.label.eq_ignore_ascii_case(setting))
        .copied()
}

/// `params` after choosing `setting` of the part's preset: the setting is
/// recorded, and every parameter it fills is written over.
pub fn apply_functional_preset(
    descriptor: &FunctionalPartDescriptor,
    params: &str,
    setting: &str,
) -> Result<String, String> {
    let preset = descriptor
        .preset
        .ok_or_else(|| format!("{} has no preset", descriptor.display_name))?;
    let choice = preset_choice(&preset, setting).ok_or_else(|| {
        format!(
            "{} has no {} '{setting}'",
            descriptor.display_name, preset.label
        )
    })?;
    let mut params = crate::parameters::set_parameter_value(params, preset.name, choice.label)?;
    for (name, value) in choice.values {
        params = crate::parameters::set_parameter_value(&params, name, value)?;
    }
    Ok(params)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_core_netlist::netlist::{lexer::parse_spice_value_complete, parse_netlist};

    /// The parameters that only a named device's card gives.
    fn names_of_devices(
        descriptor: &FunctionalPartDescriptor,
    ) -> std::collections::BTreeSet<String> {
        (descriptor.device_parameters().iter())
            .map(|parameter| parameter.name.to_ascii_uppercase())
            .collect()
    }

    /// The parts that are subcircuits of the functional library.
    fn library_subcircuits() -> impl Iterator<Item = &'static FunctionalPartDescriptor> {
        functional_parts()
            .iter()
            .filter(|part| part.module().is_none())
    }

    /// Every module the engine resolves by name is a part a reader can place.
    #[test]
    fn every_library_module_is_a_part() {
        let mut placed: Vec<&str> = functional_parts()
            .iter()
            .filter_map(|part| part.module().map(|module| module.name))
            .collect();
        let mut shipped: Vec<&str> = rspice_core_base::builtin_lib::LIBRARY_MODULES
            .iter()
            .map(|module| module.name)
            .collect();
        placed.sort_unstable();
        shipped.sort_unstable();
        assert_eq!(placed, shipped);
    }

    /// The engine reads a converter's level from the functional logic outputs
    /// it lists, and those are the outputs the catalog types Logic, plus the
    /// Tri-state Buffer's Y: the catalog leaves that one untyped because it
    /// lets go, but whenever it drives, it drives the part's levels. A part
    /// that declares no VHIGH drives no level of its own and is in neither.
    #[test]
    fn the_engine_reads_a_level_from_the_outputs_the_catalog_types_logic() {
        for descriptor in library_subcircuits() {
            let text = rspice_core_netlist::netlist::functional_part_text(descriptor.subcircuit)
                .expect("a library part");
            let declares_high = text
                .lines()
                .skip_while(|line| !line.starts_with(".subckt"))
                .take_while(|line| line.starts_with(".subckt") || line.starts_with('+'))
                .flat_map(str::split_whitespace)
                .any(|word| word.to_ascii_uppercase().starts_with("VHIGH="));
            let mut typed: Vec<&str> = descriptor
                .pins
                .iter()
                .filter(|pin| {
                    declares_high
                        && pin.direction == PortDirection::Out
                        && (pin.logic || descriptor.subcircuit == "RSPICE_FN_TRISTATE")
                })
                .map(|pin| pin.name)
                .collect();
            let mut listed =
                rspice_core_netlist::netlist::functional_logic_outputs(descriptor.subcircuit)
                    .to_vec();
            typed.sort_unstable();
            listed.sort_unstable();
            assert_eq!(listed, typed, "{}", descriptor.subcircuit);
        }
    }

    /// A parameter waits on a selector of its own part and on a label that
    /// selector has, and the card leaves it out under every other label: the
    /// value a preset filled in for it stays with the instance unread.
    #[test]
    fn a_switched_off_parameter_never_reaches_the_card() {
        for descriptor in functional_parts() {
            for parameter in descriptor.parameters {
                let Some((name, labels)) = parameter.shown_when else {
                    continue;
                };
                let selector = descriptor
                    .parameters
                    .iter()
                    .find(|selector| selector.name == name)
                    .expect("the part has the selector");
                for label in labels {
                    assert!(selector.choices.iter().any(|choice| choice.label == *label));
                }
                for choice in selector.choices {
                    let card = functional_instance_parameters(
                        descriptor,
                        &format!("{name}=\"{}\" {}=2", choice.label, parameter.name),
                    )
                    .expect("a valid placement");
                    assert_eq!(
                        card.contains(&format!(" {}=2", parameter.name)),
                        labels.contains(&choice.label),
                        "{} {}: {card}",
                        descriptor.display_name,
                        parameter.name
                    );
                }
            }
        }
        let thermistor = functional_part("rspice.functional.thermistor").expect("catalog part");
        assert_eq!(
            functional_instance_parameters(thermistor, "BETA=3400 RMAX=1k").as_deref(),
            Ok(" BETA=3400"),
            "a selector the instance does not set holds its default"
        );
    }

    /// A logic part's logic pins are the ones that read or drive a level: a
    /// gate's every pin, the timer's RESET and OUT but not its comparator
    /// inputs, the detector's inputs but not its pump. An output a pull-up
    /// or a bus shares, an open drain's, an open source's or a tri-state's,
    /// is none; and an analog part has none at all.
    #[test]
    fn logic_pins_are_the_ones_that_read_or_drive_a_level() {
        let logic = |stable_id: &str, params: &str, pin: &str| {
            functional_pin_is_logic(
                functional_part(stable_id).expect("catalog part"),
                params,
                pin,
            )
        };
        assert!(logic("rspice.functional.and", "", "A"));
        assert!(logic("rspice.functional.and", "", "Y"));
        assert!(logic("rspice.functional.timer555", "", "RESET"));
        assert!(logic("rspice.functional.timer555", "", "OUT"));
        assert!(!logic("rspice.functional.timer555", "", "TRIG"));
        assert!(logic("rspice.functional.phase_detector", "", "A"));
        assert!(!logic("rspice.functional.phase_detector", "", "OUT"));
        assert!(logic(
            "rspice.functional.inverter",
            "OUTPUT=\"Push-pull\"",
            "Y"
        ));
        assert!(!logic(
            "rspice.functional.inverter",
            "OUTPUT=\"Open drain\"",
            "Y"
        ));
        assert!(!logic("rspice.functional.inverter", "OUTPUT=2", "Y"));
        assert!(logic(
            "rspice.functional.inverter",
            "OUTPUT=\"Open drain\"",
            "A"
        ));
        assert!(!logic("rspice.functional.tristate", "", "Y"));
        assert!(logic("rspice.functional.tristate", "", "EN"));
        assert!(!logic("rspice.functional.opamp", "", "OUT"));
    }

    /// The shelf draws each part from its descriptor; the engine runs the
    /// library's subcircuit. Each pin, in order, is the subcircuit's port of
    /// that place, by the port's name or by the name the part's heading lists
    /// it under (`IN+` for `INP`).
    #[test]
    fn every_descriptors_pins_are_its_library_parts_ports_in_order() {
        for descriptor in library_subcircuits() {
            let part = rspice_core_netlist::netlist::functional_library()
                .iter()
                .find(|part| part.name.eq_ignore_ascii_case(descriptor.subcircuit))
                .unwrap_or_else(|| panic!("{} is not in the library", descriptor.display_name));
            let listed = part.about.find("Pins:").map(|at| {
                part.about[at + "Pins:".len()..]
                    .split_once('.')
                    .map_or(&part.about[at + "Pins:".len()..], |(pins, _)| pins)
                    .split_whitespace()
                    .collect::<Vec<_>>()
            });
            let pins = descriptor
                .pins
                .iter()
                .map(|pin| pin.name)
                .collect::<Vec<_>>();
            assert_eq!(
                pins.len(),
                part.ports.len(),
                "{} draws {pins:?}; the library's {} has ports {:?}",
                descriptor.display_name,
                part.name,
                part.ports
            );
            for (index, (pin, port)) in pins.iter().zip(&part.ports).enumerate() {
                let heading = listed.as_ref().and_then(|listed| listed.get(index));
                assert!(
                    pin.eq_ignore_ascii_case(port)
                        || heading.is_some_and(|name| name.eq_ignore_ascii_case(pin)),
                    "{} pin {index} is {pin}; the library's {} has {port} there",
                    descriptor.display_name,
                    part.name
                );
            }
        }
    }

    #[test]
    fn a_library_subcircuits_parameters_are_its_parts_sheet() {
        let library =
            parse_netlist(rspice_core_base::builtin_lib::FUNCTIONAL_LIB).expect("library parses");
        for descriptor in library_subcircuits() {
            let subcircuits = part_subcircuits(descriptor)
                .into_iter()
                .map(|name| {
                    library
                        .subcircuits
                        .iter()
                        .find(|subcircuit| subcircuit.name.eq_ignore_ascii_case(name))
                        .unwrap_or_else(|| panic!("{} has no {name}", descriptor.display_name))
                })
                .collect::<Vec<_>>();
            for subcircuit in &subcircuits {
                assert_eq!(
                    subcircuit.ports.len(),
                    descriptor.pins.len(),
                    "{} pins",
                    descriptor.display_name
                );
                assert_eq!(subcircuit.ports, subcircuits[0].ports);
            }
            // The sheet is the part's subcircuits: every parameter they
            // declare is offered, or kept for the cards of named devices, and
            // nothing is offered that none declares.
            let declared = subcircuits
                .iter()
                .flat_map(|subcircuit| {
                    (subcircuit.params.iter().map(|(name, _)| name))
                        .chain(subcircuit.expr_params.iter().map(|(name, _)| name))
                })
                .map(|name| name.to_ascii_uppercase())
                .collect::<std::collections::BTreeSet<_>>();
            let offered = descriptor
                .parameters
                .iter()
                .map(|parameter| parameter.name.to_ascii_uppercase())
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(
                offered.len(),
                descriptor.parameters.len(),
                "{} offers a parameter twice",
                descriptor.display_name
            );
            let of_devices = names_of_devices(descriptor);
            assert!(
                offered.is_disjoint(&of_devices),
                "{} offers a parameter that only a device's card gives",
                descriptor.display_name
            );
            assert_eq!(
                &offered | &of_devices,
                declared,
                "{}: the sheet and the subcircuit name different parameters",
                descriptor.display_name
            );
            for parameter in descriptor.parameters {
                // A blank default is the subcircuit's own expression, as an
                // input threshold left blank is the midpoint of the levels.
                if parameter.default.is_empty() {
                    assert!(
                        subcircuits
                            .iter()
                            .flat_map(|subcircuit| &subcircuit.expr_params)
                            .any(|(name, _)| name.eq_ignore_ascii_case(parameter.name)),
                        "{}.{}: a blank default needs the subcircuit's own expression",
                        descriptor.subcircuit,
                        parameter.name
                    );
                    continue;
                }
                let defaults = subcircuits
                    .iter()
                    .flat_map(|subcircuit| &subcircuit.params)
                    .filter(|(name, _)| name.eq_ignore_ascii_case(parameter.name))
                    .map(|(_, value)| *value)
                    .collect::<Vec<_>>();
                assert!(
                    !defaults.is_empty(),
                    "{} has no {}",
                    descriptor.subcircuit,
                    parameter.name
                );
                // A selector that picks the subcircuit defaults to the part's
                // own, which does not read it.
                if picks_subcircuit(parameter) {
                    let held = held_choice(&std::collections::HashMap::new(), parameter);
                    assert!(held.is_some_and(|choice| choice.subcircuit.is_none()));
                    continue;
                }
                let shown = if parameter.choices.is_empty() {
                    parameter.default
                } else {
                    parameter
                        .choices
                        .iter()
                        .find(|choice| choice.label == parameter.default)
                        .map(|choice| choice.value)
                        .expect("a selector defaults to one of its choices")
                };
                let shown = parse_spice_value_complete(shown)
                    .unwrap_or_else(|_| panic!("{} default {shown}", parameter.name));
                for default in defaults {
                    assert!(
                        (shown - default).abs() <= 1e-12 * default.abs(),
                        "{}.{}: the sheet shows {shown}, the subcircuit defaults to {default}",
                        descriptor.subcircuit,
                        parameter.name
                    );
                }
            }
        }
    }

    #[test]
    fn a_placement_binds_and_revalidates_its_frozen_part() {
        for descriptor in functional_parts() {
            let binding = functional_library_binding(descriptor);
            assert_eq!(
                validate_builtin_functional_binding(&binding).map(|part| part.stable_id),
                Ok(descriptor.stable_id)
            );
            let encoded = serde_json::to_string(&binding).expect("serializes");
            let decoded: LibraryCellInstance =
                serde_json::from_str(&encoded).expect("deserializes");
            assert!(validate_builtin_functional_binding(&decoded).is_ok());

            let mut reordered = binding.clone();
            reordered.terminal_order.swap(0, 1);
            assert!(validate_builtin_functional_binding(&reordered).is_err());
            let mut renamed = binding;
            renamed.parameter_order.pop();
            assert!(validate_builtin_functional_binding(&renamed).is_err());
        }
    }

    /// Every part's text declares the ports the engine's parse of the library
    /// reads, and the parameters its sheet offers and a device's card gives,
    /// so a kept text is read the way the library's own is.
    #[test]
    fn a_parts_text_declares_the_ports_the_engine_reads_and_its_sheets_parameters() {
        let upper = |names: &[String]| {
            names
                .iter()
                .map(|name| name.to_ascii_uppercase())
                .collect::<Vec<_>>()
        };
        for descriptor in library_subcircuits() {
            let part = rspice_core_netlist::netlist::functional_library()
                .iter()
                .find(|part| part.name.eq_ignore_ascii_case(descriptor.subcircuit))
                .expect("every part is in the library");
            let text = library_text(descriptor).expect("every part is in the library");
            let declared = declared_interface(&text.text);
            assert_eq!(upper(&declared.pins), upper(&part.ports), "{}", part.name);
            let offered = descriptor
                .parameters
                .iter()
                .map(|parameter| parameter.name.to_ascii_uppercase())
                .collect::<std::collections::BTreeSet<_>>();
            let read = upper(&declared.parameters)
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(
                read,
                &offered | &names_of_devices(descriptor),
                "{}",
                part.name
            );
        }

        let amp = ".subckt AMP IN OUT PARAMS: GAIN = {2 * K} K='a b'\n+ ROUT=50 ; output\n\
                   E1 OUT 0 IN 0 {GAIN}\n.ends AMP\n";
        let declared = declared_interface(amp);
        assert_eq!(declared.pins, ["IN", "OUT"]);
        assert_eq!(declared.parameters, ["GAIN", "K", "ROUT"]);
        assert_eq!(pin_change(amp, amp), None);
        let enabled = amp.replacen("IN OUT", "IN EN OUT", 1);
        assert_eq!(
            pin_change(amp, &enabled),
            Some(PinChange {
                added: vec!["EN".to_owned()],
                removed: Vec::new(),
            })
        );
        assert_eq!(
            pin_change(&enabled, amp),
            Some(PinChange {
                added: Vec::new(),
                removed: vec!["EN".to_owned()],
            })
        );
        let swapped = amp.replacen("IN OUT", "out in", 1);
        assert_eq!(
            pin_change(amp, &swapped),
            Some(PinChange {
                added: Vec::new(),
                removed: Vec::new(),
            })
        );
        assert_eq!(pin_change(amp, &amp.replacen("IN OUT", "in out", 1)), None);
    }

    /// The op-amp `X1`, placed when the op-amp had no V- pin and called its
    /// quiescent current ISUP.
    fn older_op_amp(op_amp: &FunctionalPartDescriptor) -> Component {
        let mut binding = functional_library_binding(op_amp);
        let ports = op_amp
            .pins
            .iter()
            .filter(|pin| pin.name != "V-")
            .map(|pin| PortSpec {
                name: pin.name.to_owned(),
                direction: pin.direction,
            })
            .collect::<Vec<_>>();
        binding.bind_interface(&ports);
        for name in &mut binding.parameter_order {
            if name == "IQ" {
                *name = "ISUP".to_owned();
            }
        }
        let kept = binding
            .builtin_functional
            .as_mut()
            .and_then(|contract| contract.kept.as_mut())
            .expect("a placement keeps its text");
        kept.text = kept
            .text
            .replacen(" VN OUT", " OUT", 1)
            .replace("IQ=1m", "ISUP=1m");
        kept.version = "0.0.9".to_owned();
        let mut component = Component::new(
            1,
            super::super::component_type::ComponentType::CellInstance,
            Point::origin(),
        )
        .with_library_cell(binding);
        component.name = "X1".to_owned();
        component
    }

    /// A placement keeping older text runs that text, so it still binds when
    /// this build's part has other pins and parameters, and its card connects
    /// the pins and writes the parameters that text declares. The same
    /// binding keeping this build's text is a stale placement.
    #[test]
    fn a_placement_keeping_older_text_runs_the_pins_and_parameters_it_declares() {
        let op_amp = functional_part("rspice.functional.opamp").expect("the op-amp ships");
        let component = older_op_amp(op_amp);
        let binding = component.library_cell.as_ref().expect("bound");
        assert_eq!(
            validate_builtin_functional_binding(binding).map(|part| part.stable_id),
            Ok(op_amp.stable_id)
        );
        let nodes = ["a", "b", "vcc", "out"].map(str::to_owned);
        assert_eq!(
            functional_card_nodes(op_amp, binding, &nodes),
            Ok(nodes.to_vec())
        );
        assert_eq!(
            functional_card_parameters(op_amp, binding, "isup=2m AVOL=1e5"),
            Ok(" AVOL=1e5 ISUP=2m".to_owned())
        );
        let refusal = functional_card_parameters(op_amp, binding, "IQ=2m")
            .expect_err("the older text has no IQ");
        assert!(
            refusal.contains("0.0.9") && refusal.contains("'IQ'"),
            "{refusal}"
        );

        let mut current = binding.clone();
        if let Some(contract) = current.builtin_functional.as_mut() {
            contract.kept = library_text(op_amp);
        }
        assert!(validate_builtin_functional_binding(&current).is_err());
    }

    /// Updating a placement gives it this build's text and binds it as this
    /// build places the part, taking off the values of parameters the part no
    /// longer has. A placement whose kept text has other pins is refused.
    #[test]
    fn updating_a_placement_takes_the_librarys_parameters_but_never_its_pins() {
        let op_amp = functional_part("rspice.functional.opamp").expect("the op-amp ships");
        let mut component = older_op_amp(op_amp);
        component.params = "AVOL=1e5 ISUP=2m".to_owned();
        let refusal = updated_to_library(&component).expect_err("the pins differ");
        assert!(refusal.contains("other pins than X1"), "{refusal}");

        // The same op-amp with the build's pins, but still ISUP.
        let binding = component.library_cell.as_mut().expect("bound");
        let parameter_order = binding.parameter_order.clone();
        let kept = binding
            .builtin_functional
            .as_ref()
            .and_then(|contract| contract.kept.clone())
            .expect("kept");
        *binding = functional_library_binding(op_amp);
        binding.parameter_order = parameter_order;
        if let Some(contract) = binding.builtin_functional.as_mut() {
            contract.kept = Some(KeptPartText {
                text: kept.text.replacen(" VP OUT", " VP VN OUT", 1),
                ..kept
            });
        }
        let updated = updated_to_library(&component).expect("the pins agree");
        assert_eq!(
            updated.library_cell.as_ref(),
            Some(&functional_library_binding(op_amp))
        );
        assert_eq!(updated.params, "AVOL=1e5");
        assert_eq!(
            updated_to_library(&updated).as_ref(),
            Ok(&updated),
            "a placement keeping this build's text is already up to date"
        );
    }

    /// A setting that gives a pin another name gives it to the placement, so
    /// everything that names the pin reads the name its symbol shows, and a
    /// no-connect mark stays on the pin; another setting takes the name back,
    /// and an update to this build's text keeps it.
    #[test]
    fn a_setting_names_the_pins_of_the_symbol_it_draws() {
        let regulator = functional_part("rspice.functional.linear_regulator").expect("it ships");
        let mut component = Component::new(
            1,
            super::super::component_type::ComponentType::CellInstance,
            Point::origin(),
        )
        .with_library_cell(functional_library_binding(regulator));
        component.set_no_connect("GND", true);
        for (params, third) in [
            ("TYPE=Adjustable", "ADJ"),
            ("TYPE=Fixed", "GND"),
            ("TYPE=Adjustable VREF=1.2", "ADJ"),
            ("", "GND"),
            ("TYPE=Adjustable", "ADJ"),
        ] {
            component.params = params.to_owned();
            conform_functional_inputs(&mut component).expect("a setting it takes");
            let binding = component.library_cell.as_ref().expect("bound");
            assert_eq!(binding.terminal_order, ["IN", third, "OUT"], "{params}");
            assert_eq!(validate_builtin_functional_binding(binding), Ok(regulator));
            let symbol = functional_block_symbol(binding).expect("its own block");
            assert_eq!(symbol.pins[1].name, third);
            assert!(component.no_connect_pins().eq([third]));
        }

        let mut older = component.clone();
        let contract = older
            .library_cell
            .as_mut()
            .and_then(|binding| binding.builtin_functional.as_mut())
            .expect("functional");
        let kept = contract.kept.as_mut().expect("the library's text");
        kept.text.push_str("\n* earlier");
        assert_eq!(updated_to_library(&older).as_ref(), Ok(&component));
    }

    #[test]
    fn a_part_drawing_its_own_block_keeps_every_pin_on_its_edge_and_on_the_grid() {
        for descriptor in functional_parts() {
            let binding = functional_library_binding(descriptor);
            let Some(block) = functional_block_symbol(&binding) else {
                assert!(
                    descriptor.block.is_none() && descriptor.inputs.is_none(),
                    "{}",
                    descriptor.display_name
                );
                continue;
            };
            let (half_width, half_height) = (block.width / 2, block.height / 2);
            for pin in &block.pins {
                let Point { x, y } = pin.offset;
                let on_edge = match pin.side {
                    SymbolPinSide::Left => x == -half_width,
                    SymbolPinSide::Right => x == half_width,
                    SymbolPinSide::Top => y == -half_height,
                    SymbolPinSide::Bottom => y == half_height,
                };
                assert!(
                    on_edge
                        && x % 10 == 0
                        && y % 10 == 0
                        && x.abs() <= half_width
                        && y.abs() <= half_height,
                    "{} pin {} at ({x}, {y})",
                    descriptor.display_name,
                    pin.name
                );
            }
            // Connectivity reads pins through the resolver: it must agree.
            let buffers = std::collections::HashMap::<
                String,
                crate::schematic::document::SchematicDocument,
            >::new();
            let libraries = crate::library::LibraryCatalog::default();
            let resolved = crate::symbol_resolver::SymbolResolver::new(&libraries, &buffers)
                .resolve_binding(&binding)
                .expect("a functional part resolves");
            let geometry =
                |name: &str, side: SymbolPinSide, offset: Point| (name.to_owned(), side, offset);
            assert_eq!(
                resolved
                    .connectable_pins()
                    .map(|pin| geometry(&pin.name, pin.side, pin.offset))
                    .collect::<Vec<_>>(),
                block
                    .pins
                    .iter()
                    .map(|pin| geometry(&pin.name, pin.side, pin.offset))
                    .collect::<Vec<_>>(),
                "{}",
                descriptor.display_name
            );
            let mut stale = binding.clone();
            stale.terminal_order.swap(0, 1);
            assert!(functional_block_symbol(&stale).is_none());
        }
    }

    #[test]
    fn a_placement_shows_its_part_name() {
        for descriptor in functional_parts() {
            assert_eq!(
                placement_value(&functional_library_binding(descriptor)),
                descriptor.display_name
            );
        }
    }

    #[test]
    fn instance_parameters_are_declared_ordered_and_selector_values() {
        let op_amp = functional_part("rspice.functional.opamp").expect("op-amp");
        assert_eq!(
            functional_instance_parameters(op_amp, "slew=1Meg AVOL=1e5"),
            Ok(" AVOL=1e5 SLEW=1Meg".to_owned())
        );
        assert_eq!(
            functional_instance_parameters(op_amp, "  "),
            Ok(String::new())
        );
        assert!(
            functional_instance_parameters(op_amp, "GAIN=2")
                .unwrap_err()
                .contains("no parameter 'GAIN'")
        );
        assert!(functional_instance_parameters(op_amp, "AVOL=1;2").is_err());

        let comparator = functional_part("rspice.functional.comparator").expect("comparator");
        assert_eq!(
            functional_instance_parameters(comparator, "OC=\"Open collector\" HYST=10m"),
            Ok(" HYST=10m OC=1".to_owned())
        );
        assert_eq!(
            functional_instance_parameters(comparator, "oc=push-pull"),
            Ok(" OC=0".to_owned())
        );
        assert!(
            functional_instance_parameters(comparator, "OC=Totem")
                .unwrap_err()
                .contains("takes Push-pull or Open collector")
        );
    }

    #[test]
    fn a_preset_fills_its_parameters_and_never_reaches_the_card() {
        let library =
            parse_netlist(rspice_core_base::builtin_lib::FUNCTIONAL_LIB).expect("library parses");
        let value = |text: &str| parse_spice_value_complete(text).expect("a number");
        for descriptor in functional_parts() {
            let Some(preset) = descriptor.preset else {
                continue;
            };
            let subcircuit = library
                .subcircuits
                .iter()
                .find(|subcircuit| subcircuit.name.eq_ignore_ascii_case(descriptor.subcircuit))
                .expect("subcircuit");
            // The first setting is the subcircuit's own defaults, and every
            // setting fills the same parameters.
            for (name, filled) in preset.choices[0].values {
                let default = subcircuit
                    .params
                    .iter()
                    .find(|(declared, _)| declared.eq_ignore_ascii_case(name))
                    .map(|(_, default)| *default)
                    .unwrap_or_else(|| panic!("{} has no {name}", descriptor.subcircuit));
                // A selector is filled by a choice's label, which stands for its value.
                let filled = descriptor
                    .parameters
                    .iter()
                    .find(|parameter| parameter.name == *name)
                    .and_then(|parameter| parameter.choices.iter().find(|it| it.label == *filled))
                    .map_or(*filled, |choice| choice.value);
                assert_eq!(value(filled), default, "{}.{name}", descriptor.subcircuit);
            }
            for choice in preset.choices {
                let names = |choice: &FunctionalPresetChoice| {
                    choice
                        .values
                        .iter()
                        .map(|(name, _)| *name)
                        .collect::<Vec<_>>()
                };
                assert_eq!(names(choice), names(&preset.choices[0]), "{}", choice.label);
            }
        }

        let timer = functional_part("rspice.functional.timer555").expect("555");
        let cmos = apply_functional_preset(timer, "ROUT=7 IDIS=20m", "cmos").expect("applies");
        assert_eq!(
            cmos,
            "ROUT=50 IDIS=50m PROCESS=CMOS DROP=0 ISRC=10m ISNK=100m TEDGE=20n IQ=100u RDIV=100k RDIS=10"
        );
        // The setting is kept on the instance and left off its card.
        let card = functional_instance_parameters(timer, &cmos).expect("a valid card");
        assert!(
            !card.contains("PROCESS") && card.contains(" DROP=0 ROUT=50"),
            "{card}"
        );
        assert!(
            functional_instance_parameters(timer, "PROCESS=GaAs")
                .unwrap_err()
                .contains("takes Bipolar or CMOS")
        );
        assert!(apply_functional_preset(timer, "", "GaAs").is_err());
    }

    #[test]
    fn a_gate_draws_two_to_five_inputs_on_the_grid_and_ties_the_rest_to_ground() {
        for descriptor in functional_parts() {
            let Some(range) = descriptor.inputs else {
                continue;
            };
            for inputs in range.fewest..=range.most {
                let mut component = Component::new(
                    1,
                    super::super::component_type::ComponentType::CellInstance,
                    Point::origin(),
                )
                .with_library_cell(functional_library_binding(descriptor));
                component.params = format!("INPUTS={inputs} VHIGH=3.3");
                conform_functional_inputs(&mut component).expect("a count in range");
                let binding = component.library_cell.clone().expect("bound");
                assert_eq!(functional_input_count(descriptor, &binding), Some(inputs));
                assert_eq!(
                    validate_builtin_functional_binding(&binding),
                    Ok(descriptor)
                );
                let symbol = functional_block_symbol(&binding).expect("a gate block");
                let rows = symbol
                    .pins
                    .iter()
                    .filter(|pin| pin.side == SymbolPinSide::Left)
                    .map(|pin| pin.offset.y)
                    .collect::<Vec<_>>();
                assert_eq!(rows.len(), inputs, "{}", descriptor.display_name);
                assert!(rows.windows(2).all(|pair| pair[1] - pair[0] >= 10));
                assert!(
                    rows.iter()
                        .all(|y| y % 10 == 0 && 2 * y.abs() < symbol.height)
                );
                let asset = &binding
                    .builtin_functional
                    .as_ref()
                    .expect("functional")
                    .symbol_asset;
                assert_eq!(
                    asset == descriptor.symbol_asset,
                    inputs == range.fewest,
                    "{asset}"
                );
                let nodes = binding
                    .terminal_order
                    .iter()
                    .map(|pin| pin.to_ascii_lowercase())
                    .collect::<Vec<_>>();
                let card = functional_card_nodes(descriptor, &binding, &nodes).expect("nodes");
                let expected = ["a", "b", "c", "d", "e"]
                    .iter()
                    .enumerate()
                    .map(|(index, name)| if index < inputs { *name } else { "0" })
                    .chain(["y"])
                    .collect::<Vec<_>>();
                assert_eq!(card, expected);
                assert_eq!(
                    functional_instance_parameters(descriptor, &component.params),
                    Ok(" VHIGH=3.3".to_owned())
                );
            }
            let mut component = Component::new(
                1,
                super::super::component_type::ComponentType::CellInstance,
                Point::origin(),
            )
            .with_library_cell(functional_library_binding(descriptor));
            component.params = "INPUTS=6".to_owned();
            assert!(conform_functional_inputs(&mut component).is_err());
            assert!(functional_instance_parameters(descriptor, "INPUTS=1").is_err());
        }
    }
}
