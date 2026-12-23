//! The regulators.

use rspice_design_model::symbol_pin::SymbolPinSide;

use super::{
    ComponentCategory, FunctionalArtwork, FunctionalBlock, FunctionalParameter,
    FunctionalPartDescriptor, FunctionalPin, In, InOut, Out, SettingArtwork, Supply, choice,
    number, pin, selector,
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
        "Cathode current below which it no longer regulates.",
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
        "Lowest voltage the cathode is pulled down to.",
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
