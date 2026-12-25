//! The resistor, capacitor, inductor and switch models' parameters.

use super::{ModelParameterDefault, given, p};

pub(super) const RESISTOR_BEST_XYCE: &[ModelParameterDefault] = &[
    p("TC1", 0.0, "1/K", "first-order temperature coefficient"),
    p("TC2", 0.0, "1/K²", "second-order temperature coefficient"),
    p("KF", 0.0, "", "flicker-noise coefficient"),
    p(
        "NOISELESS",
        0.0,
        "",
        "nonzero to suppress resistor and parasitic noise",
    ),
    p("NOISY", 1.0, "", "enable noise unless NOISELESS is set").aka(&["NOISE"]),
    p("R", 1.0, "Ω", "resistance multiplier of a part's value").aka(&[
        "R0",
        "RES",
        "RESISTANCE",
        "VALUE",
    ]),
    p("TCE", 0.0, "%/K", "exponential temperature coefficient"),
];

pub(super) const RESISTOR_NGSPICE: &[ModelParameterDefault] = &[
    p("TC1", 0.0, "1/K", "first-order temperature coefficient"),
    p("TC2", 0.0, "1/K²", "second-order temperature coefficient"),
    p("KF", 0.0, "", "flicker-noise coefficient"),
    p(
        "NOISELESS",
        0.0,
        "",
        "nonzero to suppress resistor and parasitic noise",
    ),
    p("NOISY", 1.0, "", "enable noise unless NOISELESS is set").aka(&["NOISE"]),
    p("TCE", 0.0, "%/K", "exponential temperature coefficient"),
];

pub(super) const TEMPERATURE_COEFFICIENTS: &[ModelParameterDefault] = &[
    p("TC1", 0.0, "1/K", "first-order temperature coefficient"),
    p("TC2", 0.0, "1/K²", "second-order temperature coefficient"),
];

pub(super) const CAPACITOR_XYCE: &[ModelParameterDefault] = &[
    p("TC1", 0.0, "1/K", "first-order temperature coefficient"),
    p("TC2", 0.0, "1/K²", "second-order temperature coefficient"),
    p("C", 1.0, "", "capacitance multiplier of a part's value"),
];

pub(super) const INDUCTOR_XYCE: &[ModelParameterDefault] = &[
    p("TC1", 0.0, "1/K", "first-order temperature coefficient"),
    p("TC2", 0.0, "1/K²", "second-order temperature coefficient"),
    p("L", 1.0, "", "inductance multiplier of a part's value"),
];

pub(super) const VOLTAGE_SWITCH_BEST: &[ModelParameterDefault] = &[
    p("VT", 0.0, "V", "threshold voltage"),
    p("VH", 0.0, "V", "hysteresis voltage"),
    p("RON", 1.0, "Ω", "on resistance"),
    p("ROFF", 1000000000000.0, "Ω", "off resistance"),
    p(
        "ILIMIT",
        0.0,
        "A",
        "current limit of the on state; none when zero",
    ),
    given("OFF", "", "control value that turns the switch fully off"),
    given("OFFH", "", "turn-off control value of the hysteresis band"),
    given("ON", "", "control value that turns the switch fully on"),
    given("ONH", "", "turn-on control value of the hysteresis band"),
    p(
        "SMOOTH",
        0.0,
        "",
        "nonzero for a smooth transition between on and off",
    ),
    given("VHOFF", "V", "turn-off voltage of the hysteresis band"),
    given("VHON", "V", "turn-on voltage of the hysteresis band"),
    given(
        "VOFF",
        "V",
        "control voltage that turns the switch fully off; none when not given",
    ),
    given(
        "VON",
        "V",
        "control voltage that turns the switch fully on; none when not given",
    ),
    p("VSER", 0.0, "V", "series voltage drop of the on state"),
];

pub(super) const VOLTAGE_SWITCH_NGSPICE: &[ModelParameterDefault] = &[
    p("VT", 0.0, "V", "threshold voltage"),
    p("VH", 0.0, "V", "hysteresis voltage"),
    p("RON", 1.0, "Ω", "on resistance"),
    p("ROFF", 1000000000000.0, "Ω", "off resistance"),
    p(
        "ILIMIT",
        0.0,
        "A",
        "current limit of the on state; none when zero",
    ),
    given("OFF", "", "control value that turns the switch fully off"),
    given("OFFH", "", "turn-off control value of the hysteresis band"),
    given("ON", "", "control value that turns the switch fully on"),
    given("ONH", "", "turn-on control value of the hysteresis band"),
    p(
        "SMOOTH",
        0.0,
        "",
        "nonzero for a smooth transition between on and off",
    ),
    given("VHOFF", "V", "turn-off voltage of the hysteresis band"),
    given("VHON", "V", "turn-on voltage of the hysteresis band"),
    given(
        "VOFF",
        "V",
        "control voltage that turns the switch fully off; none when not given",
    ),
    given(
        "VON",
        "V",
        "control voltage that turns the switch fully on; none when not given",
    ),
];

pub(super) const XYCE_VOLTAGE_SWITCH: &[ModelParameterDefault] = &[
    given("IHOFF", "A", "turn-off current of the hysteresis band"),
    given("IHON", "A", "turn-on current of the hysteresis band"),
    given(
        "IOFF",
        "A",
        "control current that turns the switch fully off; none when not given",
    ),
    given(
        "ION",
        "A",
        "control current that turns the switch fully on; none when not given",
    ),
    given("OFF", "", "control value that turns the switch fully off"),
    given("OFFH", "", "turn-off control value of the hysteresis band"),
    given("ON", "", "control value that turns the switch fully on"),
    given("ONH", "", "turn-on control value of the hysteresis band"),
    given("ROFF", "Ω", "off resistance"),
    given("RON", "Ω", "on resistance"),
    given("VHOFF", "V", "turn-off voltage of the hysteresis band"),
    given("VHON", "V", "turn-on voltage of the hysteresis band"),
    given(
        "VOFF",
        "V",
        "control voltage that turns the switch fully off; none when not given",
    ),
    given(
        "VON",
        "V",
        "control voltage that turns the switch fully on; none when not given",
    ),
];

pub(super) const CURRENT_SWITCH_BEST_NGSPICE: &[ModelParameterDefault] = &[
    p("IT", 0.0, "A", "threshold current"),
    p("IH", 0.0, "A", "hysteresis current"),
    p("RON", 1.0, "Ω", "on resistance"),
    p("ROFF", 1000000000000.0, "Ω", "off resistance"),
    given("IHOFF", "A", "turn-off current of the hysteresis band"),
    given("IHON", "A", "turn-on current of the hysteresis band"),
    given(
        "IOFF",
        "A",
        "control current that turns the switch fully off; none when not given",
    ),
    given(
        "ION",
        "A",
        "control current that turns the switch fully on; none when not given",
    ),
    given("OFF", "", "control value that turns the switch fully off"),
    given("OFFH", "", "turn-off control value of the hysteresis band"),
    given("ON", "", "control value that turns the switch fully on"),
    given("ONH", "", "turn-on control value of the hysteresis band"),
    p(
        "SMOOTH",
        0.0,
        "",
        "nonzero for a smooth transition between on and off",
    ),
];

pub(super) const CURRENT_SWITCH_XYCE: &[ModelParameterDefault] = &[
    p("IT", 0.0, "A", "threshold current"),
    p("IH", 0.0, "A", "hysteresis current"),
    p("RON", 1.0, "Ω", "on resistance"),
    p("ROFF", 1000000.0, "Ω", "off resistance"),
    given("IHOFF", "A", "turn-off current of the hysteresis band"),
    given("IHON", "A", "turn-on current of the hysteresis band"),
    given(
        "IOFF",
        "A",
        "control current that turns the switch fully off; none when not given",
    ),
    given(
        "ION",
        "A",
        "control current that turns the switch fully on; none when not given",
    ),
    given("OFF", "", "control value that turns the switch fully off"),
    given("OFFH", "", "turn-off control value of the hysteresis band"),
    given("ON", "", "control value that turns the switch fully on"),
    given("ONH", "", "turn-on control value of the hysteresis band"),
    p(
        "SMOOTH",
        0.0,
        "",
        "nonzero for a smooth transition between on and off",
    ),
];

pub(super) const XYCE_CURRENT_SWITCH: &[ModelParameterDefault] = &[
    given("IH", "A", "hysteresis current"),
    given("IHOFF", "A", "turn-off current of the hysteresis band"),
    given("IHON", "A", "turn-on current of the hysteresis band"),
    given(
        "IOFF",
        "A",
        "control current that turns the switch fully off; none when not given",
    ),
    given(
        "ION",
        "A",
        "control current that turns the switch fully on; none when not given",
    ),
    given("IT", "A", "threshold current"),
    given("OFF", "", "control value that turns the switch fully off"),
    given("OFFH", "", "turn-off control value of the hysteresis band"),
    given("ON", "", "control value that turns the switch fully on"),
    given("ONH", "", "turn-on control value of the hysteresis band"),
    p("ROFF", 1000000.0, "Ω", "off resistance"),
    p("RON", 1.0, "Ω", "on resistance"),
    p(
        "SMOOTH",
        0.0,
        "",
        "nonzero for a smooth transition between on and off",
    ),
];
