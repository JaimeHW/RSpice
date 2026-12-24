//! A junction's voltage-step test holds Newton to VNTOL only above the
//! rounding the linear solve leaves in the junction voltage.

use rspice_core::config::DiodeConstants;
use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::Netlist;

/// VNTOL=1e-15 is nine ulps of a junction at 0.62 V. Behind RS=0.01 with
/// M=2, the 200 S series conductance leaves each converged Newton iterate
/// about 1e-12 V from the last, so a diode that demands a step under 1e-15 V
/// waits for a lucky rounding, and in every dialect the operating point
/// failed before the step test learnt the solve's rounding (ngspice-46
/// solves the deck in 11 iterations). Check every profile against the
/// common SI solution. Reproduce the older ngspice-46 and Xyce 7.10
/// measurements separately with their archived thermal voltages.
#[test]
fn a_diode_settles_when_vntol_asks_for_less_than_the_solve_resolves() {
    let deck = "* junction voltage resolution\n\
                v1 in 0 1\n\
                r1 in out 2k\n\
                d1 out 0 dmod m=2\n\
                .model dmod d(is=1e-14 n=1.05 rs=0.01)\n\
                .options reltol=1e-9 vntol=1e-15 abstol=1e-21 gmin=1e-30\n\
                .op\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect("deck parses");
    // Solve I = (1 - V)/2000 = 2 IS expm1((V - 0.005 I)/(1.05 Vt)).
    // QSPICE reports 0.623683397961444 V at this bias.
    let si = 0.623_683_397_960_205;
    for (dialect, diode_constants, expected) in [
        (SpiceDialect::BestAvailable, DiodeConstants::Si, si),
        (SpiceDialect::Ngspice, DiodeConstants::Si, si),
        (SpiceDialect::Xyce, DiodeConstants::Si, si),
        (
            SpiceDialect::Ngspice,
            DiodeConstants::Codata2014,
            6.236_832_005_191_907e-1,
        ),
        (
            SpiceDialect::Xyce,
            DiodeConstants::Spice3,
            6.236_667_688_028_713e-1,
        ),
    ] {
        let op = Engine::new(SimulationConfig {
            diode_constants,
            ..SimulationConfig::default().with_spice_dialect(dialect)
        })
        .run_dc_op(&netlist)
        .unwrap_or_else(|error| panic!("{dialect:?}: operating point failed: {error}"));
        let out = op
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .map(|index| op.node_voltages[index])
            .expect("node out");
        let rel = (out - expected).abs() / expected;
        assert!(
            rel <= 1e-9,
            "{dialect:?}: v(out) = {out:.15e}, reference {expected:.15e} (rel {rel:.2e})"
        );
    }
}
