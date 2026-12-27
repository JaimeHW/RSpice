//! The magnetic cores' parameters: Xyce's core on coupled windings, and the
//! Jiles-Atherton core of a single inductor.

use super::{ModelParameterDefault, given, p};

/// Xyce's core, named by a coupling `K`: its geometry in centimetres.
pub(super) const XYCE_CORE: &[ModelParameterDefault] = &[
    p(
        "A",
        1000.0,
        "A/m",
        "shape of the anhysteretic magnetization",
    ),
    p("ALPHA", 5e-5, "", "coupling between the domains"),
    p("AREA", 0.1, "cm²", "mean magnetic cross-section").aka(&["ACORE", "COREAREA"]),
    p("BETAH", 1e-4, "", "modelling constant of the field"),
    p(
        "BETAM",
        3.125e-5,
        "",
        "modelling constant of the magnetization",
    ),
    p(
        "BHSIUNITS",
        0.0,
        "",
        "1 reports B and H in SI units rather than gauss and oersted",
    ),
    p("C", 0.2, "", "reversibility of the domain walls"),
    p(
        "CLIM",
        0.005,
        "",
        "value of C below which it is taken as zero",
    ),
    p(
        "CONSTDELVSCALING",
        0.0,
        "",
        "1 smooths the first winding's voltage difference by a fixed factor",
    ),
    p(
        "DELV",
        0.1,
        "V",
        "smoothing of the first winding's voltage difference",
    ),
    p(
        "DELVSCALING",
        1000.0,
        "",
        "scaling of the voltage difference smoothing",
    ),
    given(
        "FACTORMS",
        "",
        "giving it, at any value, scales the magnetization by MS",
    ),
    p("GAP", 0.0, "cm", "effective air gap"),
    p("K", 500.0, "A/m", "pinning of the domain walls").aka(&["KIRR"]),
    given(
        "MEQNSCALING",
        "",
        "scaling of the magnetization equation; giving it, at any value, changes the model",
    ),
    p("MS", 1e6, "A/m", "saturation magnetization"),
    p(
        "MVARSCALING",
        1000.0,
        "",
        "scaling of the magnetization unknown",
    ),
    p("PATH", 1.0, "cm", "mean magnetic path length").aka(&["LENGTH", "LEN", "PATHLEN"]),
    p(
        "PZEROTOL",
        0.1,
        "",
        "tolerance of the zero crossings the core watches",
    ),
    p(
        "RVARSCALING",
        1000.0,
        "",
        "scaling of the reluctance unknown",
    ),
    p("TC1", 0.0, "1/K", "first-order temperature coefficient"),
    p("TC2", 0.0, "1/K²", "second-order temperature coefficient"),
    p(
        "VINF",
        1.0,
        "V",
        "smoothing of the first winding's voltage difference far from zero",
    ),
];

/// The Jiles-Atherton core of a single inductor: its geometry in metres.
pub(super) const JILES_ATHERTON: &[ModelParameterDefault] = &[
    p("A", 200.0, "A/m", "shape of the anhysteretic magnetization"),
    p("ALPHA", 1e-4, "", "coupling between the domains"),
    p("AREA", 1e-4, "m²", "magnetic cross-section").aka(&["ACORE", "COREAREA"]),
    p("C", 0.1, "", "reversibility of the domain walls"),
    p("K", 150.0, "A/m", "pinning of the domain walls"),
    p("LENGTH", 0.1, "m", "magnetic path length").aka(&["LEN", "PATHLEN"]),
    p(
        "MS",
        0.4 / (4.0 * std::f64::consts::PI * 1e-7),
        "A/m",
        "saturation magnetization",
    ),
    given(
        "N",
        "",
        "turns of the winding; computed from the inductance when not given",
    )
    .aka(&["NT", "NTURNS", "TURNS"]),
];
