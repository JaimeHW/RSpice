//! The regulators and the half-bridge gate driver.

use rspice_design_model::symbol_pin::SymbolPinSide;

use super::device::{DeviceParameter, device_parameter};
use super::{
    ComponentCategory, FunctionalArtwork, FunctionalBlock, FunctionalParameter,
    FunctionalPartDescriptor, FunctionalPin, FunctionalPreset, FunctionalPresetChoice, In, InOut,
    Out, SettingArtwork, Supply, choice, logic_pin, number, pin, selector,
};

const SHUNT_REGULATOR_PINS: &[FunctionalPin] = &[pin("K", InOut), pin("REF", In), pin("A", InOut)];

/// A Zener diode standing cathode up, its reference lead on the left.
const SHUNT_REGULATOR_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 40,
    height: 40,
    pins: &[
        (SymbolPinSide::Top, 0, -20),
        (SymbolPinSide::Left, -20, 0),
        (SymbolPinSide::Bottom, 0, 20),
    ],
};

const SHUNT_REGULATOR_PARAMETERS: &[FunctionalParameter] = &[
    number(
        "VREF",
        "Reference voltage",
        "V",
        "2.495",
        "Voltage from REF to A at a cathode current of 10 mA with REF tied to K.",
    ),
    number(
        "IREF",
        "Reference input current",
        "A",
        "2u",
        "Current into REF.",
    ),
    number(
        "IMIN",
        "Minimum cathode current",
        "A",
        "0.4m",
        "Cathode current below which it no longer regulates; the supply resistor must deliver more than this.",
    ),
    number(
        "ZKA",
        "Dynamic impedance",
        "Ω",
        "0.2",
        "Change of the cathode voltage with the cathode current, with REF tied to K.",
    ),
    number(
        "DVREF",
        "Reference change with cathode voltage",
        "V/V",
        "-1.4m",
        "Change of the reference voltage per volt of cathode voltage.",
    ),
    number(
        "VMIN",
        "Minimum cathode voltage",
        "V",
        "2",
        "Lowest voltage the cathode is pulled down to. With less than the minimum cathode current it can fall lower.",
    ),
    number(
        "IMAX",
        "Maximum cathode current",
        "A",
        "100m",
        "Largest current the cathode sinks.",
    ),
    number(
        "GBW",
        "Gain-bandwidth",
        "Hz",
        "3Meg",
        "Voltage gain from REF to K times the frequency, on the falling part of the data sheet's gain curve.",
    ),
    number(
        "EN",
        "Voltage noise",
        "V/√Hz",
        "125n",
        "White noise density of the reference voltage.",
    ),
    number(
        "ENK",
        "Voltage noise corner",
        "Hz",
        "25",
        "1/f corner of the voltage noise; 0 leaves it white.",
    ),
];

pub(super) const SHUNT_REGULATOR: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.shunt_regulator",
    display_name: "Shunt Regulator",
    subcircuit: "RSPICE_FN_SHUNTREG",
    pins: SHUNT_REGULATOR_PINS,
    symbol_asset: "functional_shunt_regulator.svg",
    block: Some(SHUNT_REGULATOR_BLOCK),
    keywords: &[
        "shunt regulator",
        "programmable zener",
        "adjustable zener",
        "voltage reference",
        "error amplifier",
    ],
    category: ComponentCategory::RegulatorsDrivers,
    parameters: SHUNT_REGULATOR_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: None,
};

const LINEAR_REGULATOR_PINS: &[FunctionalPin] =
    &[pin("IN", Supply), pin("GND", Supply), pin("OUT", Out)];

const LINEAR_REGULATOR_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 80,
    height: 60,
    pins: &[
        (SymbolPinSide::Left, -40, -10),
        (SymbolPinSide::Bottom, 0, 30),
        (SymbolPinSide::Right, 40, -10),
    ],
};

const LINEAR_REGULATOR_PARAMETERS: &[FunctionalParameter] = &[
    selector(
        "TYPE",
        "Type",
        "Fixed",
        "Fixed: the third pin is GND and OUT stands at the output voltage. Adjustable: the third pin is ADJ, and two resistors set OUT from the reference voltage it holds between OUT and ADJ.",
        &[choice("Fixed", "0"), choice("Adjustable", "1")],
    ),
    number(
        "VOUT",
        "Output voltage",
        "V",
        "5",
        "Voltage from OUT to GND at no load; negative for a negative regulator.",
    )
    .when("TYPE", &["Fixed"]),
    number(
        "VREF",
        "Reference voltage",
        "V",
        "1.25",
        "Voltage from OUT to ADJ at no load; negative for a negative regulator.",
    )
    .when("TYPE", &["Adjustable"]),
    number(
        "IOUT",
        "Rated current",
        "A",
        "1",
        "Load current at which the dropout voltage and the load regulation are given.",
    ),
    number(
        "VDO",
        "Dropout voltage",
        "V",
        "2",
        "Least voltage between IN and OUT that keeps the output up at the rated current.",
    ),
    number(
        "VDOL",
        "Dropout at light load",
        "V",
        "1.4",
        "Least voltage between IN and OUT that keeps the output up at no load.",
    ),
    number(
        "LREG",
        "Load regulation",
        "V",
        "8m",
        "How far the output falls from no load to the rated current.",
    ),
    number(
        "ILIM",
        "Current limit",
        "A",
        "2.4",
        "Largest output current.",
    ),
    selector(
        "PROT",
        "Overload protection",
        "Safe area",
        "Constant current: the current limit holds at every voltage. Safe area: it falls as the voltage from IN to OUT rises. Foldback: it falls with the output voltage, to the short-circuit current.",
        &[
            choice("Constant current", "0"),
            choice("Safe area", "1"),
            choice("Foldback", "2"),
        ],
    ),
    number(
        "VHALF",
        "Voltage at half the limit",
        "V",
        "22.5",
        "Voltage from IN to OUT at which the current limit has fallen to half.",
    )
    .when("PROT", &["Safe area"]),
    number(
        "ISC",
        "Short-circuit current",
        "A",
        "1",
        "Output current into a short circuit.",
    )
    .when("PROT", &["Foldback"]),
    number(
        "PSRR",
        "Ripple rejection",
        "dB",
        "80",
        "How far below the input ripple the output ripple stands at 120 Hz.",
    ),
    number(
        "FPSRR",
        "Ripple rejection corner",
        "Hz",
        "1.6k",
        "Frequency beyond which the ripple rejection falls by 20 dB a decade.",
    ),
    number(
        "CFT",
        "IN to OUT capacitance",
        "F",
        "0",
        "Capacitance from IN to OUT, which carries fast ripple and steps on the input past the regulator.",
    ),
    number(
        "BW",
        "Loop bandwidth",
        "Hz",
        "160k",
        "Frequency up to which the regulator corrects its output; the output capacitor holds it beyond. A load step settles in about 1/(2π·BW).",
    ),
    number(
        "VN",
        "Output noise",
        "V",
        "40u",
        "RMS noise of the output from 10 Hz to 100 kHz.",
    ),
    number(
        "IQ",
        "Quiescent current",
        "A",
        "5m",
        "Current from IN to GND.",
    )
    .when("TYPE", &["Fixed"]),
    number(
        "IMIN",
        "Minimum load current",
        "A",
        "3.5m",
        "Current the regulator itself sends to OUT, which rises when the resistors and the load together take less.",
    )
    .when("TYPE", &["Adjustable"]),
    number(
        "IADJ",
        "ADJ pin current",
        "A",
        "50u",
        "Current out of the ADJ pin, through the lower resistor.",
    )
    .when("TYPE", &["Adjustable"]),
];

/// The parameters from `TCV1` on, which only a named device's card gives.
pub(super) const LINEAR_REGULATOR_DEVICE: &[DeviceParameter] = &[
    device_parameter(
        "TCV1",
        "Linear temperature coefficient of the reference",
        "1/K",
        "0",
    ),
    device_parameter(
        "TCV2",
        "Quadratic temperature coefficient of the reference",
        "1/K²",
        "0",
    ),
    device_parameter(
        "TLREG",
        "Temperature coefficient of the load regulation",
        "1/K",
        "0",
    ),
    device_parameter(
        "TPSRR",
        "Temperature coefficient of the ripple that comes through",
        "1/K",
        "0",
    ),
    device_parameter(
        "TVDOL",
        "Change of the dropout at light load with temperature",
        "V/K",
        "0",
    ),
    device_parameter(
        "TRDO",
        "Temperature coefficient of the rest of the dropout",
        "1/K",
        "0",
    ),
    device_parameter(
        "KTH",
        "Fall of the reference per watt, first time constant",
        "1/W",
        "0",
    ),
    device_parameter("TTH1", "First thermal time constant", "s", "200u"),
    device_parameter(
        "KTH2",
        "Fall of the reference per watt, second time constant",
        "1/W",
        "0",
    ),
    device_parameter("TTH2", "Second thermal time constant", "s", "20m"),
    device_parameter(
        "GLL",
        "Conductance from IN to OUT below the dropout",
        "A/V",
        "0",
    ),
    device_parameter(
        "VLL",
        "Voltage from IN to OUT at which that conductance begins",
        "V",
        "0.65",
    ),
    device_parameter(
        "KMIN",
        "Growth of the minimum load current per volt from IN to OUT",
        "1/V",
        "0",
    ),
    device_parameter(
        "VBON",
        "Voltage from IN to OUT at which the minimum load current begins",
        "V",
        "0",
    ),
    device_parameter(
        "KADJ",
        "Growth of the ADJ pin or quiescent current per volt from IN to OUT",
        "1/V",
        "0",
    ),
    device_parameter(
        "KF",
        "Share of the loop\u{2019}s capacitance that lies at OUT",
        "",
        "0",
    ),
    device_parameter(
        "VB",
        "Largest error of a low output that the loop follows",
        "V",
        "0",
    ),
    device_parameter("VBR", "Breakdown voltage from IN to OUT", "V", "0"),
    device_parameter(
        "VBACK",
        "Voltage from OUT to IN at which current begins to flow back",
        "V",
        "0",
    ),
    device_parameter(
        "RADJ",
        "Resistance of the path between ADJ and OUT",
        "Ω",
        "0",
    ),
    device_parameter(
        "VFE",
        "Largest move of the output at a fast edge on IN",
        "V",
        "0",
    ),
    device_parameter(
        "FFE",
        "Frequency from which ripple on IN comes through whole",
        "Hz",
        "15e6",
    ),
    device_parameter(
        "TFE",
        "Time constant of the output\u{2019}s return after a fast edge on IN",
        "s",
        "300n",
    ),
];

pub(super) const LINEAR_REGULATOR: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.linear_regulator",
    display_name: "Linear Regulator",
    subcircuit: "RSPICE_FN_LINREG",
    pins: LINEAR_REGULATOR_PINS,
    symbol_asset: "functional_linear_regulator.svg",
    block: Some(LINEAR_REGULATOR_BLOCK),
    keywords: &[
        "linear regulator",
        "voltage regulator",
        "ldo",
        "low dropout",
        "three terminal regulator",
    ],
    category: ComponentCategory::RegulatorsDrivers,
    parameters: LINEAR_REGULATOR_PARAMETERS,
    preset: None,
    inputs: None,
    artwork: Some(FunctionalArtwork {
        parameter: "TYPE",
        settings: &[SettingArtwork::new(
            "Adjustable",
            "functional_linear_regulator_adjustable.svg",
        )
        .naming(&[("GND", "ADJ")])],
    }),
};

const GATE_DRIVER_PINS: &[FunctionalPin] = &[
    logic_pin("HI", In),
    logic_pin("LI", In),
    pin("VDD", Supply),
    pin("VSS", Supply),
    pin("HB", Supply),
    pin("HO", Out),
    pin("HS", InOut),
    pin("LO", Out),
];

/// Each input level with the output it drives, and the high side's own
/// supply above and return below its output.
const GATE_DRIVER_BLOCK: FunctionalBlock = FunctionalBlock {
    width: 80,
    height: 120,
    pins: &[
        (SymbolPinSide::Left, -40, -10),
        (SymbolPinSide::Left, -40, 30),
        (SymbolPinSide::Top, 0, -60),
        (SymbolPinSide::Bottom, 0, 60),
        (SymbolPinSide::Right, 40, -30),
        (SymbolPinSide::Right, 40, -10),
        (SymbolPinSide::Right, 40, 10),
        (SymbolPinSide::Right, 40, 30),
    ],
};

const GATE_DRIVER_PARAMETERS: &[FunctionalParameter] = &[
    selector(
        "LIPOL",
        "LI input",
        "Active high",
        "Active high: LO follows LI. Active low: LO is on while LI is low, so one signal can drive both inputs.",
        &[choice("Active high", "1"), choice("Active low", "0")],
    ),
    number(
        "VTH",
        "Input threshold",
        "V",
        "1.6",
        "Input voltage above which an input is high.",
    ),
    number(
        "TPD",
        "Propagation delay",
        "s",
        "100n",
        "Time from an input to its unloaded output, rising and falling. A pulse shorter than about a quarter of it, or than the smaller of it and 6 ns, is lost.",
    ),
    number(
        "DT",
        "Dead time",
        "s",
        "150n",
        "Time both outputs stay off between one turning off and the other turning on; both are also off while both inputs ask. 0 leaves the outputs independent, so both can be on together.",
    ),
    number(
        "UVON",
        "VDD undervoltage turn-on",
        "V",
        "8.9",
        "Voltage from VDD to VSS at which the driver starts to work. 0 means no lockout.",
    ),
    number(
        "UVOFF",
        "VDD undervoltage turn-off",
        "V",
        "8.4",
        "Voltage from VDD to VSS at which both outputs are held off again. Above the turn-on voltage it counts as equal to it.",
    ),
    number(
        "UVBON",
        "HB undervoltage turn-on",
        "V",
        "8.2",
        "Voltage from HB to HS at which the high side starts to work. 0 means no lockout.",
    ),
    number(
        "UVBOFF",
        "HB undervoltage turn-off",
        "V",
        "7.3",
        "Voltage from HB to HS at which HO is held off again. Above the turn-on voltage it counts as equal to it.",
    ),
    selector(
        "BOOT",
        "Bootstrap diode",
        "None",
        "None: the circuit needs a diode from VDD to HB. Built in: the driver has that diode, and only the capacitor from HB to HS is outside. Built in, on with LO: it conducts only while LO is on.",
        &[
            choice("None", "0"),
            choice("Built in", "1"),
            choice("Built in, on with LO", "2"),
        ],
    ),
    number(
        "RBOOT",
        "Bootstrap resistance",
        "Ω",
        "0.55",
        "Resistance in series with the bootstrap diode.",
    )
    .when("BOOT", &["Built in", "Built in, on with LO"]),
    number(
        "RSRC",
        "Pull-up resistance",
        "Ω",
        "3",
        "Resistance of an output while it is high.",
    ),
    number(
        "RSNK",
        "Pull-down resistance",
        "Ω",
        "1.5",
        "Resistance of an output while it is low.",
    ),
    number(
        "ISRC",
        "Peak source current",
        "A",
        "1.8",
        "Largest current an output delivers to turn a gate on. The outputs have no diodes to their supplies.",
    ),
    number(
        "ISNK",
        "Peak sink current",
        "A",
        "2.8",
        "Largest current an output takes to turn a gate off. The outputs have no diodes to their supplies.",
    ),
    number(
        "IQ",
        "VDD quiescent current",
        "A",
        "190u",
        "Current from VDD to VSS besides the gate charge.",
    ),
    number(
        "IQB",
        "HB quiescent current",
        "A",
        "65u",
        "Current from HB to HS besides the gate charge; it discharges the bootstrap capacitor.",
    ),
];

const GATE_DRIVER_PRESET: FunctionalPreset = FunctionalPreset {
    name: "KIND",
    label: "Kind",
    description: "Fills the parameters below with typical values for a driver of that kind; each stays editable.",
    choices: &[
        FunctionalPresetChoice {
            label: "Dead time built in",
            values: &[
                ("LIPOL", "Active high"),
                ("VTH", "1.6"),
                ("TPD", "100n"),
                ("DT", "150n"),
                ("UVON", "8.9"),
                ("UVOFF", "8.4"),
                ("UVBON", "8.2"),
                ("UVBOFF", "7.3"),
                ("BOOT", "None"),
                ("RBOOT", "0.55"),
                ("RSRC", "3"),
                ("RSNK", "1.5"),
                ("ISRC", "1.8"),
                ("ISNK", "2.8"),
                ("IQ", "190u"),
                ("IQB", "65u"),
            ],
        },
        FunctionalPresetChoice {
            label: "Fast, no dead time",
            values: &[
                ("LIPOL", "Active high"),
                ("VTH", "1.95"),
                ("TPD", "20n"),
                ("DT", "0"),
                ("UVON", "7"),
                ("UVOFF", "6.5"),
                ("UVBON", "6.7"),
                ("UVBOFF", "5.6"),
                ("BOOT", "Built in"),
                ("RBOOT", "0.55"),
                ("RSRC", "1.1"),
                ("RSNK", "0.7"),
                ("ISRC", "3.7"),
                ("ISNK", "4.5"),
                ("IQ", "110u"),
                ("IQB", "65u"),
            ],
        },
        FunctionalPresetChoice {
            label: "LI active low",
            values: &[
                ("LIPOL", "Active low"),
                ("VTH", "1.5"),
                ("TPD", "125n"),
                ("DT", "320n"),
                ("UVON", "9.5"),
                ("UVOFF", "8"),
                ("UVBON", "9"),
                ("UVBOFF", "8"),
                ("BOOT", "Built in, on with LO"),
                ("RBOOT", "120"),
                ("RSRC", "30"),
                ("RSNK", "13"),
                ("ISRC", "0.29"),
                ("ISNK", "0.43"),
                ("IQ", "380u"),
                ("IQB", "190u"),
            ],
        },
    ],
};

pub(super) const GATE_DRIVER: FunctionalPartDescriptor = FunctionalPartDescriptor {
    stable_id: "rspice.functional.half_bridge_gate_driver",
    display_name: "Half-Bridge Gate Driver",
    subcircuit: "RSPICE_FN_GATEDRV",
    pins: GATE_DRIVER_PINS,
    symbol_asset: "functional_gate_driver.svg",
    block: Some(GATE_DRIVER_BLOCK),
    keywords: &[
        "gate driver",
        "half bridge driver",
        "mosfet driver",
        "high side driver",
        "bootstrap",
        "dead time",
        "level shifter",
    ],
    category: ComponentCategory::RegulatorsDrivers,
    parameters: GATE_DRIVER_PARAMETERS,
    preset: Some(GATE_DRIVER_PRESET),
    inputs: None,
    artwork: Some(FunctionalArtwork {
        parameter: "LIPOL",
        settings: &[SettingArtwork::new(
            "Active low",
            "functional_gate_driver_li_low.svg",
        )],
    }),
};
