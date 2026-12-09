//! The transmission lines' parameters: the lossy line, TXL, the coupled
//! lines and the distributed RC line.

use super::{ModelParameterDefault, given, p};

pub(super) const LOSSY_LINE: &[ModelParameterDefault] = &[
    p(
        "ABS",
        1.0,
        "",
        "absolute change of slope at which the line sets a time step breakpoint",
    )
    .aka(&["ABSTOL"]),
    given("C", "F/m", "capacitance per length").aka(&["C0"]),
    p(
        "COMPACTABS",
        1e-12,
        "",
        "absolute tolerance of the line's history compaction",
    ),
    p(
        "COMPACTREL",
        0.001,
        "",
        "relative tolerance of the line's history compaction",
    ),
    p("G", 0.0, "S/m", "shunt conductance per length").aka(&["G0"]),
    given("L", "H/m", "inductance per length").aka(&["L0"]),
    given("LEN", "m", "length of the line; the card must give it").aka(&["LENGTH"]),
    p(
        "LININTERP",
        0.0,
        "",
        "1 interpolates the line's history linearly",
    ),
    p(
        "MIXEDINTERP",
        0.0,
        "",
        "1 interpolates the line's history linearly where quadratic interpolation fails",
    ),
    p(
        "NOSTEPLIMIT",
        0.0,
        "",
        "1 lets a time step run past the line's delay",
    ),
    p("R", 0.0, "Ω/m", "series resistance per length").aka(&["R0"]),
    p(
        "REL",
        1.0,
        "",
        "relative change of slope at which the line sets a time step breakpoint",
    )
    .aka(&["RELTOL"]),
    p(
        "TRUNCDONTCUT",
        0.0,
        "",
        "1 keeps a time step the line's truncation error would cut",
    ),
];

pub(super) const TXL: &[ModelParameterDefault] = &[
    p(
        "ABS",
        1.0,
        "",
        "absolute change of slope at which the line sets a time step breakpoint",
    )
    .aka(&["ABSTOL"]),
    given(
        "ALPHA",
        "",
        "attenuation; computed from R, L, G and C when not given",
    ),
    given(
        "ATTEN",
        "dB",
        "attenuation over the line; computed from R, L, G and C when not given",
    )
    .aka(&["ATTENDB", "LOSSDB"]),
    given("C", "F/m", "capacitance per length; the card must give it").aka(&["C0"]),
    p(
        "COMPACTABS",
        1e-12,
        "",
        "absolute tolerance of the line's history compaction",
    ),
    p(
        "COMPACTREL",
        0.001,
        "",
        "relative tolerance of the line's history compaction",
    ),
    given(
        "F",
        "Hz",
        "frequency at which NL gives the line's length in wavelengths",
    )
    .aka(&["FREQ"]),
    given(
        "G",
        "S/m",
        "shunt conductance per length; the card must give it",
    )
    .aka(&["G0"]),
    given("L", "H/m", "inductance per length; the card must give it").aka(&["L0"]),
    given("LENGTH", "m", "length of the line; the card must give it").aka(&["LEN"]),
    given("NL", "", "length of the line in wavelengths at F"),
    given(
        "R",
        "Ω/m",
        "series resistance per length; the card must give it",
    )
    .aka(&["R0"]),
    p(
        "REL",
        1.0,
        "",
        "relative change of slope at which the line sets a time step breakpoint",
    )
    .aka(&["RELTOL"]),
    given(
        "TD",
        "s",
        "delay of the line; computed from L, C and LENGTH when not given",
    )
    .aka(&["TDELAY"]),
    given(
        "Z0",
        "Ω",
        "characteristic impedance; computed from L and C when not given",
    )
    .aka(&["ZO"]),
];

pub(super) const COUPLED_LINES: &[ModelParameterDefault] = &[
    given(
        "C",
        "F/m",
        "capacitance per length between the conductors; the card must give the matrix's upper triangle, row by row",
    ),
    given(
        "G",
        "S/m",
        "shunt conductance per length between the conductors; the card must give the matrix's upper triangle, row by row",
    ),
    given(
        "L",
        "H/m",
        "inductance per length between the conductors; the card must give the matrix's upper triangle, row by row",
    ),
    given("LENGTH", "m", "length of the lines; the card must give it").aka(&["LEN"]),
    given(
        "R",
        "Ω/m",
        "series resistance per length of the conductors; the card must give the matrix's upper triangle, row by row",
    ),
];

pub(super) const DISTRIBUTED_RC: &[ModelParameterDefault] = &[
    p("CPERL", 1e-12, "F/m", "capacitance per length"),
    p(
        "FMAX",
        1e9,
        "Hz",
        "highest frequency the lumped sections follow",
    ),
    given(
        "ISPERL",
        "A/m",
        "saturation current per length; given, diodes take the place of the line's capacitors",
    ),
    p(
        "K",
        1.5,
        "",
        "ratio of each section's length to the one before",
    ),
    p("RPERL", 1000.0, "Ω/m", "resistance per length"),
    p("RSPERL", 0.0, "Ω/m", "diode series resistance per length"),
];
