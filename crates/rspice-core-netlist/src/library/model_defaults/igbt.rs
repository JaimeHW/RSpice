//! The IGBT's parameters: LTspice's NIGBT and PIGBT, Hefner's model.

use super::{ModelParameterDefault, p};

pub(super) const IGBT: &[ModelParameterDefault] = &[
    p("AGD", 5e-6, "m²", "gate-drain overlap area"),
    p("AREA", 1e-5, "m²", "device area"),
    p("BVF", 1.0, "", "avalanche uniformity factor"),
    p("BVN", 4.0, "", "avalanche multiplication exponent"),
    p("CGS", 1.24e-8, "F/cm²", "gate-source capacitance per area"),
    p(
        "COXD",
        3.5e-8,
        "F/cm²",
        "gate-drain oxide capacitance per area",
    ),
    p(
        "JSNE",
        6.5e-13,
        "A/cm²",
        "emitter saturation current density",
    ),
    p("KF", 1.0, "", "triode region factor"),
    p("KP", 0.38, "A/V²", "channel transconductance"),
    p("MUN", 1500.0, "cm²/(V·s)", "electron mobility"),
    p("MUP", 450.0, "cm²/(V·s)", "hole mobility"),
    p("NB", 2e14, "1/cm³", "base doping"),
    p(
        "SUBTHRES",
        0.02,
        "V",
        "how gradually the channel turns off below threshold",
    ),
    p("TAU", 7.1e-6, "s", "ambipolar recombination lifetime"),
    p("THETA", 0.02, "1/V", "transverse field factor"),
    p(
        "TNOM",
        27.0,
        "°C",
        "temperature the parameters were measured at",
    ),
    p("VT", 4.7, "V", "threshold voltage"),
    p("VTD", 1e-3, "V", "gate-drain overlap depletion threshold"),
    p("WB", 9e-5, "m", "metallurgical base width"),
];
