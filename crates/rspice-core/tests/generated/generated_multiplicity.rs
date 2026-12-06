//! An instance line's M is that many identical devices in parallel on every
//! generated module, including one that declares an `m` of its own for
//! something else.

use num_complex::Complex64;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

/// The drain supply's DC current and the gate and drain supplies' AC
/// currents at 1 GHz, the gate driven.
fn drain_and_ac_currents(
    devices: &str,
    model: &str,
    vd: f64,
    vg: f64,
) -> (f64, Complex64, Complex64) {
    let deck = format!(
        "* generated multiplicity\n\
         .options gmin=0\n\
         {model}\n\
         VD d 0 DC {vd}\n\
         VG g 0 DC {vg} AC 1\n\
         {devices}\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("multiplicity deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let op = engine
        .run_dc_op(&netlist)
        .unwrap_or_else(|error| panic!("{devices} solves: {error}"));
    let drain = op
        .branch_current_named("vd")
        .unwrap_or_else(|| panic!("missing VD in {:?}", op.branch_names));
    let ac = engine
        .run_ac(&netlist, &[1.0e9])
        .unwrap_or_else(|error| panic!("{devices} AC solves: {error}"));
    let current = |branch: &str| {
        let index = ac[0]
            .branch_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(branch))
            .unwrap_or_else(|| panic!("missing AC {branch} in {:?}", ac[0].branch_names));
        ac[0].currents[index]
    };
    (drain, current("vg"), current("vd"))
}

fn assert_close(label: &str, got: Complex64, expected: Complex64) {
    let error = (got - expected).norm();
    assert!(
        error <= 1.0e-9 * expected.norm(),
        "{label}: got {got}, expected {expected}, error {error:.3e}"
    );
}

/// Angelov GaN's own `m` is a coefficient of its gate-source depletion
/// capacitance (0.5), read under CAPMOD 3 and 4, so an instance's M=2 must be
/// two devices, not a different capacitance; the card's `m` still sets the
/// coefficient.
#[test]
fn angelov_gan_instance_m_is_two_devices_and_its_card_m_the_capacitance_coefficient() {
    const CARDS: [&str; 2] = [
        ".model ag angelov_gan cgs0=1p cgd0=0.2p capmod=4 p222=1",
        ".model ag angelov_gan cgs0=1p cgd0=0.2p capmod=4 p222=1 m=0.3",
    ];
    for model in CARDS {
        let solve = |devices: &str| drain_and_ac_currents(devices, model, 5.0, -1.0);
        let (drain_m, gate_m, drain_ac_m) = solve("MA d g 0 ag M=2");
        let (drain_pair, gate_pair, drain_ac_pair) = solve("MA1 d g 0 ag\nMA2 d g 0 ag");
        let (drain_one, gate_one, _) = solve("MA d g 0 ag");
        assert!(
            drain_one.abs() > 1.0e-6,
            "{model}: M=1 conducts: {drain_one:e}"
        );
        assert!(
            gate_one.im.abs() > 0.0,
            "{model}: M=1 has gate charge: {gate_one}"
        );
        assert_close(
            &format!("{model}: M=2 I(VD)"),
            Complex64::new(drain_m, 0.0),
            Complex64::new(drain_pair, 0.0),
        );
        assert_close(&format!("{model}: M=2 AC I(VG)"), gate_m, gate_pair);
        assert_close(&format!("{model}: M=2 AC I(VD)"), drain_ac_m, drain_ac_pair);
    }
    let gate = |model: &str| drain_and_ac_currents("MA d g 0 ag", model, 5.0, -1.0).1;
    let default = gate(CARDS[0]);
    let coefficient = gate(CARDS[1]);
    assert!(
        (default - coefficient).norm() > 1.0e-6 * default.norm(),
        "the card's m sets the capacitance coefficient: {default} against {coefficient}"
    );
}
