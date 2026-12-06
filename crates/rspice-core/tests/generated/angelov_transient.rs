//! The generated Angelov GaN model in transient once its bias-dependent
//! gate-drain charge is on.
//!
//! The reference charge `Qgd` (CAPMOD 2) depends on Vds through `tanh3` as
//! well as on Vgd, and all of it sits on the gate-drain branch. With the gate
//! held, the drain therefore sees `dQgd/dVgd - dQgd/dVds`; deep below the
//! gate-drain threshold the first term vanishes, and with no drain-source
//! capacitance the net capacitance is negative (about -10 pF for CGD0=0.3n
//! at Vgd = -7.8 V). Behind a resistive load that equilibrium is unstable: a
//! transient leaves it exponentially, at the rate the operating point's
//! linearization gives, which the first test checks. A drain-source
//! capacitance larger than that coupling (the second test) makes it stable.

use num_complex::Complex64;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

/// A common-source stage: the gate held at -1.2 V, a 200 Ω load to 10 V,
/// and a zero AC current injected at the drain to read its admittance.
fn stage(card: &str) -> Netlist {
    Netlist::parse(&format!(
        "* Angelov GaN stage\nVDD vdd 0 10\nVG g 0 -1.2\nRD vdd d 200\nIP 0 d DC 0 AC 1\n\
         MA d g 0 ag\n.model ag {card}\n.end\n"
    ))
    .expect("stage parses")
}

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

/// The drain's operating-point voltage and its small-signal conductance and
/// capacitance to ground, from the admittance at 1 MHz.
fn drain_linearization(netlist: &Netlist) -> (f64, f64, f64) {
    let op = engine().run_dc_op(netlist).expect("operating point solves");
    let drain = op
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("d"))
        .expect("drain node");
    let frequency = 1.0e6;
    let ac = engine()
        .run_ac(netlist, &[frequency])
        .expect("AC solves at the operating point");
    let index = ac[0]
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("d"))
        .expect("AC drain node");
    let admittance = Complex64::new(1.0, 0.0) / ac[0].voltages[index];
    (
        op.node_voltages[drain],
        admittance.re,
        admittance.im / (2.0 * std::f64::consts::PI * frequency),
    )
}

/// V(d) over a transient from the operating point to `stop`.
fn drain_waveform(netlist: &Netlist, stop: f64) -> (Vec<f64>, Vec<f64>) {
    let result = engine()
        .run_tran(netlist, stop, stop / 400.0)
        .unwrap_or_else(|error| panic!("transient to {stop:e} runs: {error}"));
    let drain = result
        .try_voltage_waveform_named("d")
        .expect("drain waveform")
        .to_vec();
    (result.time.clone(), drain)
}

/// With no drain-source capacitance, CGD0's Vds coupling gives the drain a
/// negative capacitance, and the transient leaves the operating point at the
/// rate -G/C of the drain's small-signal admittance within 1e-3 (5.002e8/s
/// predicted, 5.001e8/s measured: a 2.0 ns time constant).
#[test]
fn a_negative_drain_capacitance_departs_at_the_linearized_rate() {
    let netlist = stage("angelov_gan cgd0=0.3n");
    let (operating_point, conductance, capacitance) = drain_linearization(&netlist);
    assert!(
        capacitance < 0.0 && conductance > 0.0,
        "G {conductance:e} S, C {capacitance:e} F"
    );
    let predicted = -conductance / capacitance;

    let (time, drain) = drain_waveform(&netlist, 25.0e-9);
    let departure = |at: f64| {
        let k = time
            .iter()
            .position(|&t| t >= at)
            .unwrap_or_else(|| panic!("no sample at {at:e}"));
        (drain[k] - operating_point, time[k])
    };
    let ((early, t1), (late, t2)) = (departure(5.0e-9), departure(20.0e-9));
    assert!(
        early.signum() == late.signum() && late.abs() > early.abs(),
        "departure {early:e} V at {t1:e} s, {late:e} V at {t2:e} s"
    );
    let measured = (late / early).ln() / (t2 - t1);
    eprintln!(
        "Angelov GaN drain: G {conductance:.4e} S, C {capacitance:.4e} F, \
         predicted {predicted:.4e}/s, measured {measured:.4e}/s"
    );
    assert!(
        (measured - predicted).abs() <= 1.0e-3 * predicted,
        "measured {measured:e}/s, predicted {predicted:e}/s"
    );
}

/// A drain-source capacitance larger than CGD0's Vds coupling makes the
/// drain's capacitance positive: the stage stays within 1e-8 V of its
/// operating point over 2 µs (2.5e-9 V measured), and an AM gate drive with
/// both gate charges on runs to the end.
#[test]
fn a_positive_drain_capacitance_holds_the_operating_point() {
    let netlist = stage("angelov_gan cgs0=2n cgd0=0.3n cds=1n");
    let (operating_point, _, capacitance) = drain_linearization(&netlist);
    assert!(capacitance > 0.0, "C {capacitance:e} F");
    let (_, drain) = drain_waveform(&netlist, 2.0e-6);
    let drift = drain
        .iter()
        .map(|v| (v - operating_point).abs())
        .fold(0.0, f64::max);
    eprintln!("Angelov GaN drain drift over 2 us: {drift:e} V");
    assert!(drift <= 1.0e-8, "drain drifts {drift:e} V");

    let driven = Netlist::parse(
        "* AM Angelov GaN stage\nVDD vdd 0 10\nVG g1 0 SIN(-1.2 0.2 20k)\n\
         VRF g1 g2 SIN(0 0.5 1MEG)\nRG g2 g 1k\nRD vdd d 200\nMA d g 0 ag\n\
         .model ag angelov_gan cgs0=2n cgd0=0.3n cds=1n\n.end\n",
    )
    .expect("AM stage parses");
    engine()
        .run_tran(&driven, 2.0e-6, 5.0e-9)
        .unwrap_or_else(|error| panic!("AM stage runs: {error}"));
}
