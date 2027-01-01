//! Generated compact models through harmonic balance.
//!
//! The generator decides per model whether harmonic balance can sample its
//! residual as `F(x) + dQ(x)/dt`; an admitted model's harmonics must be those
//! of its native twin where one exists, and those of RSpice's own settled
//! transient everywhere one settles, or of shooting's orbit where none does.

use num_complex::Complex64;
use rspice_core::analysis::PssConfig;
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::engine::{
    Engine, HbAnalysisResult, PssOperatingPoint, SimulationConfig, TransientStartupMode,
};
use rspice_core::netlist::Netlist;
use std::f64::consts::TAU;

const F0: f64 = 1.0e6;
const HARMONICS: usize = 8;

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

#[cfg(any(
    feature = "veriloga-model-r2-cmc",
    feature = "veriloga-model-bjt504va",
    feature = "veriloga-model-angelov",
    feature = "veriloga-model-pspnqs102va",
    feature = "veriloga-model-pspnqs102bva",
    feature = "veriloga-model-pspnqs102eva",
    feature = "veriloga-model-pspnqs103va",
    feature = "veriloga-model-pspnqs104va"
))]
fn run_hb(deck: &str) -> HbAnalysisResult {
    let netlist = Netlist::parse(deck).expect("parse");
    engine()
        .run_hb(
            &netlist,
            HbConfig::new(F0)
                .with_harmonics(HARMONICS)
                .with_tolerance(1e-9),
        )
        .unwrap_or_else(|error| panic!("HB must run: {error}\n{deck}"))
}

fn spectrum(result: &HbAnalysisResult, name: &str) -> Vec<Complex64> {
    result
        .result
        .spectral_voltages
        .iter()
        .find(|voltage| voltage.node_name.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} present"))
        .coefficients
        .clone()
}

/// A resistor in a diode clipper: the generated R2_CMC at its default
/// coefficients is the native resistor of the same value, so every harmonic
/// the diode makes must be the same at every node, to the Newton tolerance.
#[cfg(feature = "veriloga-model-r2-cmc")]
#[test]
fn a_generated_resistor_gives_its_native_twins_harmonics() {
    let deck = |resistor: &str| {
        format!(
            "* resistor twin in a clipper\nV1 in 0 SIN(0.4 0.6 1meg)\n{resistor}\n\
             D1 a 0 dm\nC1 a 0 50p\n.model dm D IS=1e-14 CJO=2p\n.end\n"
        )
    };
    let native = run_hb(&deck("R1 in a 1k"));
    let generated = run_hb(&deck("XR1 in a r2_cmc r=1k"));
    for name in ["in", "a"] {
        let reference = spectrum(&native, name);
        let twin = spectrum(&generated, name);
        let scale = reference[1].norm();
        for (k, (native_value, twin_value)) in reference.iter().zip(&twin).enumerate() {
            assert!(
                (native_value - twin_value).norm() <= 1e-7 * scale,
                "V({name}) harmonic {k}: generated {twin_value} against native {native_value}"
            );
        }
    }
    assert!(
        spectrum(&native, "a")[2].norm() > 1e-3,
        "the clipper must make harmonics for the comparison to mean anything"
    );
}

/// VBIC 4T et against RSpice's native VBIC on one card, in a common-emitter
/// stage: once with the thermal node grounded, and once self-heating through
/// a thermal resistance and capacitance. Both are VBIC's equations; the
/// generated model takes k and q from CODATA 2010 (`constants.vams`) where
/// the native one takes ngspice's CODATA 2014 values, a 2.4e-7 difference in
/// the thermal voltage that moves the collector current by about 30 times
/// that at this bias. Allowance, fixed from that before the comparison: each
/// of the DC term and harmonics 1-3 at the collector, the base and the
/// thermal node within 1e-4 of the native collector fundamental.
#[cfg(feature = "veriloga-model-vbic-4t-et-cf")]
#[test]
fn vbic_4t_et_gives_the_native_vbic_harmonics() {
    let resistances = "RCX=10 RCI=10 RBX=10 RBI=10 RE=1 RBP=10 RS=10";
    let stage = |card: &str| {
        format!(
            "* VBIC common emitter\nVCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\n\
             RC vcc c 1k\n{card}\n.end\n"
        )
    };
    let run = |deck: String| {
        let netlist = Netlist::parse(&deck).expect("parse");
        engine()
            .run_hb(
                &netlist,
                HbConfig::new(F0)
                    .with_harmonics(HARMONICS)
                    .with_tolerance(1e-9),
            )
            .unwrap_or_else(|error| panic!("HB must run: {error}\n{deck}"))
    };
    for (generated, native, nodes) in [
        (
            format!("Q1 c b 0 0 0 qv\n.model qv VBIC_4T_ET_CF {resistances}"),
            format!("Q1 c b 0 0 qn\n.model qn NPN LEVEL=4 {resistances}"),
            &["c", "b"][..],
        ),
        (
            format!("Q1 c b 0 0 t qv\n.model qv VBIC_4T_ET_CF {resistances} RTH=300 CTH=1n"),
            format!("Q1 c b 0 0 t qn\n.model qn NPN LEVEL=4 {resistances} RTH=300 CTH=1n"),
            &["c", "b", "t"][..],
        ),
    ] {
        let generated = run(stage(&generated));
        let native = run(stage(&native));
        let scale = spectrum(&native, "c")[1].norm();
        for node in nodes {
            let (twin, reference) = (spectrum(&generated, node), spectrum(&native, node));
            for k in 0..=3 {
                assert!(
                    (twin[k] - reference[k]).norm() <= 1e-4 * scale,
                    "V({node}) harmonic {k}: VBIC 4T et {} against native VBIC {}",
                    twin[k],
                    reference[k]
                );
            }
        }
        assert!(
            spectrum(&native, "c")[2].norm() > 1e-3,
            "the stage must make harmonics for the comparison to mean anything"
        );
    }
}

/// VBIC 4T et's default card gives one answer in every analysis.
/// `vbic_4T_et_cf.va` reads its zero default series resistances as open
/// branches, so `cx`, `ci`, `bx`, `bi`, `ei`, `bp` and `si` reach only one
/// another, and the default `RTH = 0` leaves the net on `dt` without an
/// equation. Spectre installs GMIN on such nodes at setup; the operating
/// point, the transient and harmonic balance all hold them there, and the
/// transistor conducts nothing: the collector sits at the supply and the
/// base at the drive. Before, the operating point and the transient failed
/// on the singular system while harmonic balance answered, and shooting,
/// whose steps took no floor, failed on every step's singular matrix.
/// Harmonic balance's own GMIN leaves `c` within 3e-9 V of the supply.
#[cfg(feature = "veriloga-model-vbic-4t-et-cf")]
#[test]
fn vbic_4t_et_default_card_gives_one_answer_in_every_analysis() {
    let deck = "* VBIC 4T et default card\nVCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\n\
                RB in b 10k\nRC vcc c 1k\nQ1 c b 0 0 t qv\n.model qv VBIC_4T_ET_CF\n.end\n";
    let netlist = Netlist::parse(deck).expect("parse");
    let op = engine()
        .run_dc_op(&netlist)
        .unwrap_or_else(|error| panic!("the operating point holds the open card: {error}"));
    for (name, expected) in [("c", 3.0), ("b", 0.8), ("t", 0.0)] {
        let value = op.try_voltage_named(name).expect("node voltage");
        assert!((value - expected).abs() <= 1e-9, "V({name}) = {value}");
    }
    let tran = engine()
        .run_tran(&netlist, 2.0 / F0, 1.0 / (256.0 * F0))
        .unwrap_or_else(|error| panic!("the transient holds the open card: {error}"));
    let collector = tran.try_voltage_waveform_named("c").expect("V(c)");
    assert!(collector.iter().all(|&value| (value - 3.0).abs() <= 1e-9));
    let hb = engine()
        .run_hb(
            &netlist,
            HbConfig::new(F0)
                .with_harmonics(HARMONICS)
                .with_tolerance(1e-9),
        )
        .unwrap_or_else(|error| panic!("HB must run: {error}"));
    let c = spectrum(&hb, "c");
    assert!((c[0].re - 3.0).abs() <= 1e-8, "{c:?}");
    assert!(
        c[1..].iter().all(|harmonic| harmonic.norm() <= 1e-9),
        "{c:?}"
    );
    let pss = engine()
        .run_pss(
            &netlist,
            PssConfig::new(F0)
                .with_points_per_period(512)
                .with_tolerance(1e-9),
        )
        .unwrap_or_else(|error| panic!("shooting holds the open card: {error}"))
        .result;
    let output = pss
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("c"))
        .expect("V(c)");
    assert!(
        pss.waveforms[output]
            .values
            .iter()
            .all(|&value| (value - 3.0).abs() <= 1e-9),
        "{:?}",
        &pss.waveforms[output].values[..4]
    );
}

/// The one-sided Fourier coefficients of `waveform` over the period ending
/// at `end`, sampled at `samples` uniform points by linear interpolation:
/// `c_0` the mean and `c_k = (2/N) sum v(t_n) e^{-jk w t_n}`, the convention
/// harmonic balance reports.
fn period_spectrum(time: &[f64], waveform: &[f64], end: f64, samples: usize) -> Vec<Complex64> {
    let period = F0.recip();
    let start = end - period;
    let at = |t: f64| {
        let index = time
            .partition_point(|&sample| sample < t)
            .clamp(1, time.len() - 1);
        let (t0, t1) = (time[index - 1], time[index]);
        let (v0, v1) = (waveform[index - 1], waveform[index]);
        v0 + (v1 - v0) * (t - t0) / (t1 - t0)
    };
    (0..=HARMONICS)
        .map(|k| {
            let sum: Complex64 = (0..samples)
                .map(|n| {
                    let phase = n as f64 / samples as f64;
                    at(start + phase * period) * Complex64::from_polar(1.0, -TAU * k as f64 * phase)
                })
                .sum();
            let scale = if k == 0 { 1.0 } else { 2.0 };
            sum * scale / samples as f64
        })
        .collect()
}

/// Each admitted family's fixture: the family, its circuit and the node read.
fn settled_fixtures() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![
        #[cfg(feature = "veriloga-model-r2-cmc")]
        (
            "resistor (R2_CMC)",
            "V1 in 0 SIN(0.5 1 1meg)\nR1 in a 1k\nXR a 0 r2_cmc r=2k\nC1 a 0 50p\n",
            "a",
        ),
        #[cfg(feature = "veriloga-model-diode-cmc")]
        (
            "diode (DIODE_CMC)",
            "V1 in 0 SIN(0.3 0.6 1meg)\nR1 in a 1k\nXD a 0 diode_cmc\n",
            "a",
        ),
        #[cfg(feature = "veriloga-model-mosvar")]
        (
            "MOS varactor (MOSVAR)",
            "V1 in 0 SIN(0 1 1meg)\nR1 in g 10k\nXV g 0 0 mosvar\n",
            "g",
        ),
        #[cfg(feature = "veriloga-model-r2-et-cmc")]
        (
            "electrothermal resistor (R2_ET_CMC)",
            "V1 in 0 SIN(0.5 1 1meg)\nR1 in a 1k\nXR a 0 0 r2_et_cmc r=2k\nC1 a 0 50p\n",
            "a",
        ),
        #[cfg(feature = "veriloga-model-r3-cmc")]
        (
            "three-terminal resistor (R3_CMC)",
            "V1 in 0 SIN(0.5 1 1meg)\nR1 in a 1k\nXR a 0 0 0 r3_cmc\nC1 a 0 50p\n",
            "a",
        ),
        #[cfg(feature = "veriloga-model-hicuml0va")]
        (
            "bipolar transistor (HICUM/L0)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 XQ c b 0 0 t hicuml0va\n",
            "c",
        ),
        // The VBIC 4T et source opens a zero series resistance rather than
        // shorting it, so its default card leaves the terminals unconnected:
        // the card gives the resistances, and a thermal resistance for the
        // thermal node.
        #[cfg(feature = "veriloga-model-vbic-4t-et-cf")]
        (
            "self-heating bipolar transistor (VBIC 4T et)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 Q1 c b 0 0 t qv\n.model qv VBIC_4T_ET_CF RCX=10 RCI=10 RBX=10 RBI=10 RE=1 RBP=10 \
                 RS=10 RTH=300 CTH=1n\n",
            "c",
        ),
        #[cfg(feature = "veriloga-model-angelov")]
        (
            "GaAs FET (Angelov)",
            "VDD vdd 0 3\nV1 in 0 SIN(-0.5 0.3 1meg)\nRG in g 1k\nRD vdd d 100\n\
                 XA d g 0 angelov\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-bsimcmg110")]
        (
            "FinFET (BSIM-CMG)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 bsimcmg110\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-bsimcmg108")]
        (
            "FinFET (BSIM-CMG 108)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 bsimcmg108\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-bsimcmg107")]
        (
            "FinFET (BSIM-CMG 107)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 bsimcmg107\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-l-utsoi-832ce87d")]
        (
            "UTBB FD-SOI MOSFET (L-UTSOI)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 t l_utsoi__832ce87d\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-l-utsoi-485e0ac9")]
        (
            "UTBB FD-SOI MOSFET, NQS build (L-UTSOI)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 t l_utsoi__485e0ac9\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-epfl-hemt-10a")]
        (
            "GaN HEMT (EPFL HEMT)",
            "VDD vdd 0 10\nV1 in 0 SIN(-2 0.5 1meg)\nRG in g 1k\nRD vdd d 10\n\
                 XH d g 0 0 t EPFL_HEMT_10a\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-hisimsotb-va")]
        (
            "thin-BOX SOI MOSFET (HiSIM-SOTB)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 hisimsotb_va\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-bsimimg")]
        (
            "MOSFET (BSIM-IMG)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 t bsimimg\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-bjt504va")]
        (
            "bipolar transistor (Mextram 504)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 XQ c b 0 0 bjt504va\n",
            "c",
        ),
        #[cfg(feature = "veriloga-model-bjt504tva")]
        (
            "bipolar transistor (Mextram 504, self-heating)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 XQ c b 0 0 t bjt504tva\n",
            "c",
        ),
        #[cfg(feature = "veriloga-model-bjtd504va")]
        (
            "bipolar transistor (Mextram 504, no substrate)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 XQ c b 0 bjtd504va\n",
            "c",
        ),
        #[cfg(feature = "veriloga-model-bjtd504tva")]
        (
            "bipolar transistor (Mextram 504, no substrate, self-heating)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 XQ c b 0 t bjtd504tva\n",
            "c",
        ),
        #[cfg(feature = "veriloga-model-bjt505-va")]
        (
            "bipolar transistor (Mextram 505)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 XQ c b 0 0 bjt505_va\n",
            "c",
        ),
        #[cfg(feature = "veriloga-model-bjt505t-va")]
        (
            "bipolar transistor (Mextram 505, self-heating)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 XQ c b 0 0 t bjt505t_va\n",
            "c",
        ),
        #[cfg(feature = "veriloga-model-bjtd505-va")]
        (
            "bipolar transistor (Mextram 505, no substrate)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 XQ c b 0 bjtd505_va\n",
            "c",
        ),
        #[cfg(feature = "veriloga-model-bjtd505t-va")]
        (
            "bipolar transistor (Mextram 505, no substrate, self-heating)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 XQ c b 0 t bjtd505t_va\n",
            "c",
        ),
        #[cfg(feature = "veriloga-model-hisimhv-n4-va")]
        (
            "high-voltage MOSFET (HiSIM-HV, 4 terminals)",
            "VDD vdd 0 5\nV1 in 0 SIN(1.5 0.2 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 hisimhv_n4_va\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-hisimhv-n5-va")]
        (
            "high-voltage MOSFET (HiSIM-HV, 5 terminals)",
            "VDD vdd 0 5\nV1 in 0 SIN(1.5 0.2 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 0 hisimhv_n5_va\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-hisimhv-va")]
        (
            "high-voltage MOSFET (HiSIM-HV, self-heating)",
            "VDD vdd 0 5\nV1 in 0 SIN(1.5 0.2 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 0 t hisimhv_va\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-asmesd-dio")]
        (
            "ESD diode (ASM-ESD)",
            "V1 in 0 SIN(0.3 0.6 1meg)\nR1 in a 1k\nXD a 0 t asmesd_dio\n",
            "a",
        ),
        #[cfg(feature = "veriloga-model-asmesd")]
        (
            "ESD bipolar clamp (ASM-ESD)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 XQ c b 0 t asmesd\n",
            "c",
        ),
        #[cfg(feature = "veriloga-model-ekv3-rf")]
        (
            "MOSFET (EKV3 RF)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 ekv3_rf\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-angelov-gan")]
        (
            "GaN FET (Angelov-GaN)",
            "VDD vdd 0 3\nV1 in 0 SIN(-0.5 0.3 1meg)\nRG in g 1k\nRD vdd d 100\n\
                 XA d g 0 t r angelov_gan\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-asmhemt")]
        (
            "GaN HEMT (ASM-HEMT)",
            "VDD vdd 0 10\nV1 in 0 SIN(-1 0.5 1meg)\nRG in g 1k\nRD vdd d 100\n\
                 XH d g 0 0 t asmhemt\n",
            "d",
        ),
        // MVSG's thermal network takes rth times cth, 2.5 ms by default, to
        // settle, which no 24-period transient reaches. A 1 mK/W heat sink at
        // its thermal node (RT) settles it in a tenth of a period and holds
        // the device within a millikelvin of ambient.
        #[cfg(feature = "veriloga-model-mvsg-cmc")]
        (
            "GaN HEMT (MVSG)",
            "VDD vdd 0 10\nV1 in 0 SIN(-1 0.5 1meg)\nRG in g 1k\nRD vdd d 100\n\
             XH d g 0 0 t mvsg_cmc\nRT t 0 1m\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-bsimsoi-18c250bc")]
        (
            "SOI MOSFET (BSIM-SOI 4.7)",
            "VDD vdd 0 1\nV1 in 0 SIN(1 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 0 b t bsimsoi__18c250bc\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-vbic13")]
        (
            "bipolar transistor (VBIC 1.3)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 XQ c b 0 vbic13\n",
            "c",
        ),
        #[cfg(feature = "veriloga-model-vbic13-3t-et")]
        (
            "self-heating bipolar transistor (VBIC 1.3 3T et)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 XQ c b 0 t vbic13_3t_et\n",
            "c",
        ),
        #[cfg(feature = "veriloga-model-vbic13-4t")]
        (
            "bipolar transistor with substrate (VBIC 1.3 4T)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 XQ c b 0 0 vbic13_4t\n",
            "c",
        ),
        #[cfg(feature = "veriloga-model-hicuml2va")]
        (
            "bipolar transistor (HICUM/L2)",
            "VCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\nRB in b 10k\nRC vcc c 1k\n\
                 XQ c b 0 0 t hicuml2va\n",
            "c",
        ),
        #[cfg(feature = "veriloga-model-juncap200")]
        (
            "junction diode (JUNCAP200)",
            "V1 in 0 SIN(0.3 0.6 1meg)\nR1 in a 1k\nXD a 0 juncap200\n",
            "a",
        ),
        // EKV 2.6's and PSP 102's drain charge barely depends on the drain
        // voltage on these cards, so the drain is an algebraic node a gate
        // charge drives. The trapezoidal rule carries the inconsistent
        // derivative a start from rest (UIC) gives that charge as an
        // undamped point-to-point oscillation of about 20 mV, which the
        // shortened last step before tstop turns into a 1e-2 shift of the
        // last period's spectrum. Gear's rule damps it in a few steps.
        #[cfg(feature = "veriloga-model-ekv-va")]
        (
            "MOSFET (EKV 2.6)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 ekv_va\n.options method=gear\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-bsimbulk")]
        (
            "MOSFET (BSIM-BULK)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 t bsimbulk\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-bsimcmg111")]
        (
            "FinFET (BSIM-CMG 111)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 t bsimcmg111\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-bsimcmg-va")]
        (
            "FinFET (BSIM-CMG 112)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 t bsimcmg_va\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-hisimsoi-va-242bc21d")]
        (
            "SOI MOSFET (HiSIM-SOI, four terminals)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 hisimsoi_va__242bc21d\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-hisimsoi-va-38074d06")]
        (
            "SOI MOSFET (HiSIM-SOI, body contact)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 0 hisimsoi_va__38074d06\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-hisimsoi-va-5be18005")]
        (
            "SOI MOSFET (HiSIM-SOI, body contact and thermal node)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 0 t hisimsoi_va__5be18005\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-psp102va")]
        (
            "MOSFET (PSP 102)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 psp102va\n.options method=gear\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-psp102bva")]
        (
            "MOSFET (PSP 102, binned)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 psp102bva\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-psp102eva")]
        (
            "MOSFET (PSP 102, electrical)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 psp102eva\n",
            "d",
        ),
        // Gear's rule for PSP 103 and 103t, chosen before the first
        // comparison: a start from rest gives the charges an inconsistent
        // derivative, which it damps in a few steps, as for PSP 102 above.
        #[cfg(feature = "veriloga-model-psp103va")]
        (
            "MOSFET (PSP 103)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 psp103va\n.options method=gear\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-psp103tva")]
        (
            "self-heating MOSFET (PSP 103)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 t psp103tva\n.options method=gear\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-psp104va")]
        (
            "MOSFET (PSP 104)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 psp104va\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-psp104tva")]
        (
            "self-heating MOSFET (PSP 104)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 t psp104tva\n",
            "d",
        ),
        // PSP's NQS builds carry each collocation point's channel charge as
        // an `idt` whose initial condition is the quasi-static charge at the
        // present bias; harmonic balance holds each integrand's mean at zero
        // instead, from a DC seed that holds each charge at that condition
        // (SWNQS=3 turns three of them on). Gear's rule, as for PSP 102
        // above.
        #[cfg(feature = "veriloga-model-pspnqs102va")]
        (
            "non-quasi-static MOSFET (PSP 102)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 M1 d g 0 0 nq\n.model nq PSPNQS102VA SWNQS=3\n.options method=gear\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-pspnqs102bva")]
        (
            "non-quasi-static MOSFET (PSP 102, binned)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 M1 d g 0 0 nq\n.model nq PSPNQS102BVA SWNQS=3\n.options method=gear\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-pspnqs102eva")]
        (
            "non-quasi-static MOSFET (PSP 102, electrical)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 M1 d g 0 0 nq\n.model nq PSPNQS102EVA SWNQS=3\n.options method=gear\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-pspnqs103va")]
        (
            "non-quasi-static MOSFET (PSP 103)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 M1 d g 0 0 nq\n.model nq PSPNQS103VA SWNQS=3\n.options method=gear\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-pspnqs104va")]
        (
            "non-quasi-static MOSFET (PSP 104)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 M1 d g 0 0 nq\n.model nq PSPNQS104VA SWNQS=3\n.options method=gear\n",
            "d",
        ),
    ]
}

/// Each admitted family's fixture: a model driven by one tone through a
/// resistor. Its harmonic-balance spectrum must be the spectrum of RSpice's
/// own transient once that has settled. A thermal terminal is a node of its
/// own, which the model's thermal network defines: grounding it would add a
/// second constraint where the model already holds it at ambient.
/// The larger MOSFET models need `RUST_MIN_STACK=67108864` in a debug build.
///
/// Settle test: the transient starts from rest (UIC), so no DC solve decides
/// the fixture, and runs `PERIODS` periods at a step of at most T/512; the
/// DC term and first three harmonics of its last period must differ from
/// those of the period before by at most 1e-5 of the fundamental.
/// Allowance, fixed before the first comparison: each of those four
/// coefficients of the harmonic-balance spectrum is within 1e-3 of the
/// fundamental's amplitude of the transient's, which bounds the transient's
/// own truncation error at 512 steps a period with a wide margin.
#[test]
fn generated_models_reach_the_settled_transients_steady_state() {
    let mut failures = Vec::new();
    for (family, circuit, node) in settled_fixtures() {
        check_fixture(family, circuit, node, &mut failures);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Run one fixture through harmonic balance and compare its spectrum with
/// the settled transient's, under the allowance
/// [`generated_models_reach_the_settled_transients_steady_state`] states.
fn check_fixture(family: &str, circuit: &str, node: &str, failures: &mut Vec<String>) {
    let deck = format!("* {family} periodic steady state\n{circuit}.end\n");
    let netlist = Netlist::parse(&deck).expect("parse");
    let hb = match engine().run_hb(
        &netlist,
        HbConfig::new(F0)
            .with_harmonics(HARMONICS)
            .with_tolerance(1e-9),
    ) {
        Ok(result) => spectrum(&result, node),
        Err(error) => {
            failures.push(format!("{family}: harmonic balance must run: {error}"));
            return;
        }
    };
    compare_with_settled_transient(&netlist, family, node, "harmonic balance", &hb, failures);
}

/// The Floquet multipliers of a fixture's shooting orbit, with a second loop
/// beside it, an RL whose period maps a current deviation by
/// exp(−T·R/L) = exp(−1): shooting must carry that multiplier and find every
/// multiplier inside the unit circle, the fixture's settled transient being
/// stable. A model shooting refuses before solving is its own refusal.
fn check_multipliers(family: &str, circuit: &str, failures: &mut Vec<String>) {
    let deck = format!(
        "* {family} periodic stability\n{circuit}VPSTB pstb 0 SIN(0 1 1meg)\n\
         RPSTB pstb qpstb 100\nLPSTB qpstb 0 100u\n.end\n"
    );
    let netlist = Netlist::parse(&deck).expect("parse");
    let point = match engine().run_pss_operating_point_with_abort(
        &netlist,
        PssConfig::new(F0)
            .with_points_per_period(512)
            .with_tolerance(1e-9),
        &rspice_core::NoAbort,
    ) {
        Ok(point) => point,
        Err(rspice_core::SimulationError::UnsupportedCapability(refusal))
            if refusal.detail.ends_with(CARRIED_SITE) =>
        {
            return;
        }
        Err(error) => {
            failures.push(format!("{family}: the shooting orbit must solve: {error}"));
            return;
        }
    };
    let multipliers: &[Complex64] = &point.analysis().result.floquet_multipliers;
    let probe = (-1.0_f64).exp();
    if !multipliers
        .iter()
        .any(|value| (value - probe).norm() <= 1.0e-3 * probe)
    {
        failures.push(format!(
            "{family}: the multipliers must hold the second loop's exp(-1): {multipliers:?}"
        ));
    }
    if let Some(unstable) = multipliers.iter().find(|value| value.norm() >= 1.0) {
        failures.push(format!(
            "{family}: shooting finds {unstable} outside the unit circle of a settled orbit: \
             {multipliers:?}"
        ));
    }
}

/// The offsets [`check_pnoise`] reads noise at, in hertz.
const PNOISE_OFFSETS: [f64; 2] = [0.13 * F0, 0.37 * F0];

/// The drive [`check_pnoise`] scales a fixture's to for its near-linear
/// reference.
const GENTLE_DRIVE: f64 = 1e-3;

/// `netlist`'s shooting orbit, the carrier [`check_pnoise`] reads beside
/// harmonic balance's.
fn pnoise_shooting_orbit(netlist: &Netlist) -> Result<PssOperatingPoint, String> {
    engine()
        .run_pss_operating_point_with_abort(
            netlist,
            PssConfig::new(F0)
                .with_points_per_period(512)
                .with_tolerance(1e-9),
            &rspice_core::NoAbort,
        )
        .map_err(|error| format!("shooting must solve: {error}"))
}

/// `netlist`'s two periodic-noise carriers: its harmonic-balance orbit at
/// `harmonics` and its shooting orbit.
fn pnoise_carriers(
    netlist: &Netlist,
    harmonics: usize,
) -> Result<(HbAnalysisResult, PssOperatingPoint), String> {
    let hb = engine()
        .run_hb(
            netlist,
            HbConfig::new(F0)
                .with_harmonics(harmonics)
                .with_tolerance(1e-9),
        )
        .map_err(|error| format!("harmonic balance must run: {error}"))?;
    Ok((hb, pnoise_shooting_orbit(netlist)?))
}

/// The periodic noise of V(`node`) at output sideband `output` and
/// [`PNOISE_OFFSETS`], with input sideband 0 and sidebands up to 4 folded.
fn pnoise_request(node: &str, output: i32) -> rspice_core::engine::PeriodicNoiseRequest<'_> {
    rspice_core::engine::PeriodicNoiseRequest {
        sampling: None,
        offsets: &PNOISE_OFFSETS,
        output_node: node,
        output_ref: None,
        input_source: None,
        max_sideband: 4,
        sidebands: rspice_core::engine::PeriodicNoiseSidebands { input: 0, output },
    }
}

/// Periodic noise of V(`node`) at output sideband `output` and
/// [`PNOISE_OFFSETS`] on each of `carriers`, harmonic balance's and then
/// shooting's.
fn pnoise_on(
    netlist: &Netlist,
    node: &str,
    output: i32,
    (hb, point): &(HbAnalysisResult, PssOperatingPoint),
) -> [Result<Vec<f64>, String>; 2] {
    use rspice_core::NoAbort;
    let request = pnoise_request(node, output);
    [
        engine()
            .run_pnoise_from_hb_request_with_abort(netlist, &request, &hb.operating_point, &NoAbort)
            .map(|result| result.output_noise)
            .map_err(|error| format!("pnoise must run on harmonic balance's carrier: {error}")),
        engine()
            .run_pnoise_from_pss_request_with_abort(netlist, &request, point, &NoAbort)
            .map(|result| result.output_noise)
            .map_err(|error| format!("pnoise must run on shooting's carrier: {error}")),
    ]
}

/// Periodic noise of V(`node`) at output sidebands `outputs` and
/// [`PNOISE_OFFSETS`], on `deck`'s harmonic-balance carrier at `harmonics`
/// and on its shooting carrier, per sideband in that order.
fn pnoise_on_both_carriers(
    deck: &str,
    node: &str,
    outputs: &[i32],
    harmonics: usize,
) -> Result<Vec<[Vec<f64>; 2]>, String> {
    let netlist = Netlist::parse(deck).expect("parse");
    let carriers = pnoise_carriers(&netlist, harmonics)?;
    outputs
        .iter()
        .map(|&output| {
            let [balanced, shot] = pnoise_on(&netlist, node, output, &carriers);
            Ok([balanced?, shot?])
        })
        .collect()
}

/// `circuit` with the amplitude of its `V1 ... SIN(offset amplitude f)`
/// drive scaled by `scale`.
fn with_drive_scaled(circuit: &str, scale: f64) -> Option<String> {
    let start = circuit.find("V1 in 0 SIN(")? + "V1 in 0 SIN(".len();
    let end = start + circuit[start..].find(')')?;
    let mut words = circuit[start..end].split_whitespace();
    let (offset, amplitude, frequency) = (words.next()?, words.next()?, words.next()?);
    let amplitude: f64 = amplitude.parse().ok()?;
    Some(format!(
        "{}{offset} {:e} {frequency}{}",
        &circuit[..start],
        amplitude * scale,
        &circuit[end..]
    ))
}

/// How [`check_pnoise`] reads one model's periodic noise: the harmonics of
/// its harmonic-balance carrier, and the scale of its gentle drive.
#[derive(Clone, Copy)]
struct PnoiseCheck {
    harmonics: usize,
    gentle: f64,
}

/// The check most models take: the walk's harmonics, and [`GENTLE_DRIVE`].
const PNOISE_CHECK: PnoiseCheck = PnoiseCheck {
    harmonics: HARMONICS,
    gentle: GENTLE_DRIVE,
};

/// The shipped models whose periodic noise the walk reads other than by
/// [`PNOISE_CHECK`], each with its check.
///
/// Both carriers must solve the same sidebands. Periodic noise solves its
/// folding window, -4 to 4, grown on each side by the steady state's
/// conversion reach at RELTOL, within the harmonics the carrier holds. The
/// 512-point shooting orbit holds all the reach asks for; a harmonic-balance
/// carrier of H harmonics solves at most H + 1 sidebands, so it solves what
/// shooting's does only from H = 2 * (4 + reach). Below that the two parted
/// by more than this check allows, all of it the harmonic-balance carrier's
/// narrower solve:
///
/// * MVSG converts across 10 harmonics, so shooting's carrier solves -14 to
///   14 and the harmonic-balance carrier takes 28. Its noise sat 2.9e-3 from
///   shooting's at 16 harmonics (sidebands -8 to 8), 2.0e-4 at 24 (-12 to 12),
///   1.1e-7 at 28 and 1.6e-8 at 32.
/// * ASM-HEMT converts across 14, so shooting's solves -18 to 18 and the
///   harmonic-balance carrier takes 36: 8.1e-3 at 16, 1.2e-3 at 24, 2.0e-4 at
///   32 and 1.4e-7 at 36. Its drain carries 2.9e-3 of the fundamental at
///   harmonic 12 and 1.2e-3 at 16, which a carrier of 8 could not hold even
///   when the solve spanned the folding window alone (its eighth harmonic
///   then sat 7.5e-3 of the fundamental from shooting's, oversampled two to
///   sixteen times alike).
const PNOISE_CHECKS: &[(&str, PnoiseCheck)] = &[
    (
        "mvsg_cmc",
        PnoiseCheck {
            harmonics: 28,
            gentle: GENTLE_DRIVE,
        },
    ),
    (
        "asmhemt",
        PnoiseCheck {
            harmonics: 36,
            gentle: GENTLE_DRIVE,
        },
    ),
];

/// The shipped models whose periodic noise could not be checked, each with
/// the words of the reason periodic noise refuses it by on either carrier
/// (see [`check_pnoise_refusal`]). Every other model with a settled-transient
/// fixture has its periodic noise checked (see [`check_pnoise`]).
const PNOISE_REFUSED_MODELS: &[(&str, &str)] = &[];

/// Periodic noise of a fixture's V(`node`) on both carriers, checked two
/// ways:
///
/// * driven as the fixture is, shooting's carrier must give at output
///   sidebands 0 and 1 the noise harmonic balance's gives at
///   `check.harmonics`, within 1e-3 of the larger at each offset: both fold
///   the same model noise, each sampled at its own orbit's node voltages and
///   carried operator outputs, which the fixtures hold to the settled
///   transient within 1e-4 of the fundamental;
/// * driven `check.gentle` as hard, near linear, both carriers must give at
///   sideband 0 the model's own `.noise` at the fixture's bias, within 1e-4
///   at each offset: the noise sources then move by about that fraction of
///   their bias over the period, and the folding departs from `.noise` at
///   second order in it (at most 7.5e-6 measured, MVSG's).
fn check_pnoise(
    family: &str,
    circuit: &str,
    node: &str,
    check: PnoiseCheck,
    failures: &mut Vec<String>,
) {
    let deck = format!("* {family} periodic noise\n{circuit}.end\n");
    match pnoise_on_both_carriers(&deck, node, &[0, 1], check.harmonics) {
        Ok(sidebands) => {
            for (output, [balanced, shot]) in [0, 1].into_iter().zip(&sidebands) {
                for (offset, (b, s)) in PNOISE_OFFSETS.iter().zip(balanced.iter().zip(shot)) {
                    let gap = (b - s).abs() / b.abs().max(s.abs());
                    eprintln!(
                        "{family}: pnoise sideband {output} at {offset:e} Hz: harmonic balance \
                         {b:e}, shooting {s:e}, gap {gap:.3e}"
                    );
                    if gap.is_nan() || gap > 1e-3 {
                        failures.push(format!(
                            "{family}: pnoise at sideband {output}, {offset:e} Hz: shooting {s:e} \
                             against harmonic balance's {b:e}"
                        ));
                    }
                }
            }
        }
        Err(error) => {
            failures.push(format!("{family}: {error}"));
            return;
        }
    }
    let Some(gentle) = with_drive_scaled(circuit, check.gentle) else {
        failures.push(format!(
            "{family}: the fixture has no V1 SIN drive to scale"
        ));
        return;
    };
    let deck = format!("* {family} near-linear periodic noise\n{gentle}.end\n");
    let netlist = Netlist::parse(&deck).expect("parse");
    let reference = match engine().build_circuit(&netlist).and_then(|circuit| {
        let output = circuit
            .get_node_by_name(node)
            .unwrap_or_else(|| panic!("node {node} present"));
        engine().run_noise(&netlist, output, &PNOISE_OFFSETS, 300.15)
    }) {
        Ok(points) => points
            .iter()
            .map(|point| point.output_noise_density)
            .collect::<Vec<_>>(),
        Err(error) => {
            failures.push(format!("{family}: .noise must run: {error}"));
            return;
        }
    };
    let [balanced, shot] = match pnoise_on_both_carriers(&deck, node, &[0], check.harmonics) {
        Ok(mut sidebands) => sidebands.remove(0),
        Err(error) => {
            failures.push(format!("{family}, driven gently: {error}"));
            return;
        }
    };
    for (carrier, values) in [("harmonic balance", &balanced), ("shooting", &shot)] {
        for ((offset, value), expected) in PNOISE_OFFSETS.iter().zip(values).zip(&reference) {
            let gap = (value - expected).abs() / expected.abs();
            eprintln!(
                "{family}: near-linear pnoise at {offset:e} Hz on {carrier}'s carrier \
                 {value:e}, .noise {expected:e}, gap {gap:.3e}"
            );
            if gap.is_nan() || gap > 1e-4 {
                failures.push(format!(
                    "{family}: near-linear pnoise at {offset:e} Hz on {carrier}'s carrier \
                     {value:e} against the model's .noise {expected:e}"
                ));
            }
        }
    }
}

/// Periodic noise of a fixture's V(`node`) must refuse its model on both
/// carriers as colored noise, by a reason containing `reason`. Harmonic
/// balance's refuses before it solves an orbit, so it is asked without one;
/// shooting's is asked of its orbit.
fn check_pnoise_refusal(
    family: &str,
    circuit: &str,
    node: &str,
    reason: &str,
    failures: &mut Vec<String>,
) {
    use rspice_core::NoAbort;
    let netlist =
        Netlist::parse(&format!("* {family} periodic noise\n{circuit}.end\n")).expect("parse");
    let balanced = engine()
        .run_pnoise_with_abort(&netlist, F0, &PNOISE_OFFSETS, node, None, None, 4, &NoAbort)
        .map(drop)
        .map_err(|error| error.to_string());
    let shot = pnoise_shooting_orbit(&netlist).and_then(|point| {
        engine()
            .run_pnoise_from_pss_request_with_abort(
                &netlist,
                &pnoise_request(node, 0),
                &point,
                &NoAbort,
            )
            .map(drop)
            .map_err(|error| error.to_string())
    });
    for (carrier, outcome) in [("harmonic balance", balanced), ("shooting", shot)] {
        match outcome {
            Err(error)
                if error.contains("[analysis.pnoise.colored_noise]") && error.contains(reason) => {}
            Err(error) => failures.push(format!(
                "{family}: periodic noise on {carrier}'s carrier must refuse it for '{reason}': \
                 {error}"
            )),
            Ok(()) => failures.push(format!(
                "{family}: periodic noise on {carrier}'s carrier ran, but must refuse it for \
                 '{reason}'"
            )),
        }
    }
}

/// Compare `periodic`, a steady-state spectrum of V(`node`), with the
/// spectrum of RSpice's own transient of `netlist` once it has settled, under
/// the allowance [`generated_models_reach_the_settled_transients_steady_state`]
/// states.
fn compare_with_settled_transient(
    netlist: &Netlist,
    family: &str,
    node: &str,
    method: &str,
    periodic: &[Complex64],
    failures: &mut Vec<String>,
) {
    const PERIODS: f64 = 24.0;
    const SAMPLES: usize = 512;
    let tstop = PERIODS / F0;
    let tran = match engine().run_tran_with_startup_mode_and_abort(
        netlist,
        tstop,
        1.0 / (F0 * SAMPLES as f64),
        TransientStartupMode::Uic,
        &rspice_core::NoAbort,
    ) {
        Ok(tran) => tran,
        Err(error) => {
            failures.push(format!(
                "{family}: transient must run: {error}; {method} V({node}) {:?}",
                &periodic[..4]
            ));
            return;
        }
    };
    let waveform = tran
        .try_voltage_waveform_named(node)
        .unwrap_or_else(|| panic!("{family}: V({node}) present"));
    let last = period_spectrum(&tran.time, waveform, tstop, SAMPLES);
    let before = period_spectrum(&tran.time, waveform, tstop - 1.0 / F0, SAMPLES);
    let fundamental = last[1].norm();
    for k in 0..=3 {
        if (last[k] - before[k]).norm() > 1e-5 * fundamental {
            failures.push(format!(
                "{family}: V({node}) harmonic {k} has not settled: {} then {}",
                before[k], last[k]
            ));
        }
        if (periodic[k] - last[k]).norm() > 1e-3 * fundamental {
            failures.push(format!(
                "{family}: V({node}) harmonic {k}: {method} {} against the settled transient {} \
                 (fundamental {fundamental})",
                periodic[k], last[k]
            ));
        }
    }
    let worst = (0..=3)
        .map(|k| (periodic[k] - last[k]).norm() / fundamental)
        .fold(0.0, f64::max);
    eprintln!(
        "{family}: V({node}) {method} worst {worst:.3e} of the fundamental; {method} {:?} \
         transient {:?}",
        &periodic[..4],
        &last[..4]
    );
}

/// Each admitted family whose transient cannot settle within a fixture's
/// run, with shooting as its oracle. BSIM-SOI e2aff994's floating body
/// charges only as 1/t: after 384 periods its fundamental still moves by
/// 1.4e-4 of itself each period, so no settled transient exists to compare
/// with. Shooting solves the period map's fixed point directly and needs
/// none. The gate swings about 1 V so that the device conducts; about the
/// 0.6 V of the other MOSFET fixtures it is nearly off, and its drain moves
/// by 6 µV. About 0.8 V the body's Floquet multiplier is 0.99996, so the
/// period map's step noise, magnified 3e4 times in the body, stalled
/// shooting short of its tolerance until its steps settled to rounding.
///
/// Allowance, fixed before the first comparison: the standing one, each of
/// the DC term and first three harmonics of the harmonic-balance spectrum
/// within 1e-3 of the fundamental's amplitude of shooting's.
fn shooting_oracle_fixtures() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![
        #[cfg(feature = "veriloga-model-bsimsoi-e2aff994")]
        (
            "SOI MOSFET (BSIM-SOI e2aff994)",
            "VDD vdd 0 1\nV1 in 0 SIN(1.0 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 0 t bsimsoi__e2aff994\n",
            "d",
        ),
        #[cfg(feature = "veriloga-model-bsimsoi-e2aff994")]
        (
            "SOI MOSFET (BSIM-SOI e2aff994, 0.8 V gate)",
            "VDD vdd 0 1\nV1 in 0 SIN(0.8 0.1 1meg)\nRG in g 1k\nRD vdd d 1k\n\
                 XM d g 0 0 0 t bsimsoi__e2aff994\n",
            "d",
        ),
    ]
}

#[test]
fn generated_models_whose_transient_cannot_settle_reach_shootings_orbit() {
    let mut failures = Vec::new();
    for (family, circuit, node) in shooting_oracle_fixtures() {
        check_against_shooting(family, circuit, node, &mut failures);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Shooting carries each of PSP's non-quasi-static `idt` charges as a
/// coordinate of its own, harmonic balance as an unknown of its own; both
/// reach one orbit, under the shooting oracle's allowance.
#[test]
fn shooting_and_harmonic_balance_agree_on_a_generated_models_integrals() {
    let mut failures = Vec::new();
    for (family, circuit, node) in settled_fixtures() {
        if family.starts_with("non-quasi-static MOSFET (PSP") {
            check_against_shooting(family, circuit, node, &mut failures);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Run one shooting-oracle fixture through harmonic balance and shooting and
/// compare their spectra under the allowance [`shooting_oracle_fixtures`]
/// states.
fn check_against_shooting(family: &str, circuit: &str, node: &str, failures: &mut Vec<String>) {
    let deck = format!("* {family} periodic steady state\n{circuit}.end\n");
    let netlist = Netlist::parse(&deck).expect("parse");
    let hb = match engine().run_hb(
        &netlist,
        HbConfig::new(F0)
            .with_harmonics(HARMONICS)
            .with_tolerance(1e-9),
    ) {
        Ok(result) => spectrum(&result, node),
        Err(error) => {
            failures.push(format!("{family}: harmonic balance must run: {error}"));
            return;
        }
    };
    let pss = match engine().run_pss(
        &netlist,
        PssConfig::new(F0)
            .with_points_per_period(512)
            .with_tolerance(1e-9),
    ) {
        Ok(result) => result.result,
        Err(error) => {
            failures.push(format!("{family}: shooting must run: {error}"));
            return;
        }
    };
    let output = pss
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("{family}: V({node}) present"));
    let end = *pss.time.last().expect("a periodic waveform");
    let orbit = period_spectrum(&pss.time, &pss.waveforms[output].values, end, 512);
    let fundamental = orbit[1].norm();
    for k in 0..=3 {
        if (hb[k] - orbit[k]).norm() > 1e-3 * fundamental {
            failures.push(format!(
                "{family}: V({node}) harmonic {k}: harmonic balance {} against shooting {} \
                 (fundamental {fundamental})",
                hb[k], orbit[k]
            ));
        }
    }
    let worst = (0..=3)
        .map(|k| (hb[k] - orbit[k]).norm() / fundamental)
        .fold(0.0, f64::max);
    eprintln!(
        "{family}: V({node}) harmonic balance worst {worst:.3e} of shooting's fundamental; \
         harmonic balance {:?} shooting {:?}",
        &hb[..4],
        &orbit[..4]
    );
}

/// Why shooting refuses a generated model that carries both a `ddt` and an
/// `idt` as unknowns of their own.
const CARRIED_SITE: &str = "harmonic balance carries both a `ddt` and an `idt` of it as \
                            unknowns of their own, and a shooting period starts its integrals \
                            from a hold that would not seed the `ddt`'s charge";

/// Shooting reaches the same settled transient for every fixture harmonic
/// balance does, under the same allowance: the period map integrates each
/// generated model's charges, its `ddt` operands among them, from the state
/// the period starts at, with the nodes its own source branches tie taken as
/// one, and carries each `idt` (PSP's non-quasi-static charges) and each
/// source branch's stored flux (Angelov-GaN's delay line) as a coordinate of
/// its own.
#[test]
fn generated_models_reach_the_settled_transients_steady_state_by_shooting() {
    let mut failures = Vec::new();
    for (family, circuit, node) in settled_fixtures() {
        let deck = format!("* {family} periodic steady state\n{circuit}.end\n");
        let netlist = Netlist::parse(&deck).expect("parse");
        let pss = match engine().run_pss(
            &netlist,
            PssConfig::new(F0)
                .with_points_per_period(512)
                .with_tolerance(1e-9),
        ) {
            Ok(result) => result.result,
            // A model of which harmonic balance carries both a `ddt` and an
            // `idt` as unknowns of their own is refused before solving, by name
            // and reason; no shipped model is.
            Err(rspice_core::SimulationError::UnsupportedCapability(refusal))
                if refusal.detail.ends_with(CARRIED_SITE) =>
            {
                eprintln!("{family}: shooting refuses it: {}", refusal.detail);
                continue;
            }
            Err(error) => {
                failures.push(format!("{family}: shooting must run: {error}"));
                continue;
            }
        };
        let output = pss
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .unwrap_or_else(|| panic!("{family}: V({node}) present"));
        let end = *pss.time.last().expect("a periodic waveform");
        let spectrum = period_spectrum(&pss.time, &pss.waveforms[output].values, end, 512);
        compare_with_settled_transient(
            &netlist,
            family,
            node,
            "shooting",
            &spectrum,
            &mut failures,
        );
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Shooting carries a self-heating generated model's temperature as a state
/// of the period: ASM-HEMT's thermal node closes over the orbit. Read as the
/// tie its disabled-self-heating arm (`Temp(dt) <+ 0`) makes, the node was
/// solved afresh at each period start, 0.242 K above ambient against the
/// period end's 0.261 K.
#[cfg(feature = "veriloga-model-asmhemt")]
#[test]
fn shooting_carries_a_self_heating_models_temperature_through_the_period() {
    let deck = "* ASM-HEMT self-heating orbit\nVDD vdd 0 10\nV1 in 0 SIN(-1 0.5 1meg)\n\
                RG in g 1k\nRD vdd d 100\nXH d g 0 0 t asmhemt\n.end\n";
    let netlist = Netlist::parse(deck).expect("parse");
    let pss = engine()
        .run_pss(
            &netlist,
            PssConfig::new(F0)
                .with_points_per_period(512)
                .with_tolerance(1e-9),
        )
        .expect("shooting solves ASM-HEMT")
        .result;
    let node = pss
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("t"))
        .expect("the thermal node");
    let temperature = &pss.waveforms[node].values;
    let (start, end) = (temperature[0], temperature[temperature.len() - 1]);
    assert!(
        end > 0.25 && (end - start).abs() <= 1e-6 * end,
        "the thermal node closes over the period: {start} K at its start, {end} K at its end"
    );
}

/// A generated model whose harmonics neither a settled transient nor shooting
/// has confirmed is refused before solving, by instance and module, with
/// what is missing (BSIM-SOI 4.6.1), as is one whose generator could not
/// prove its residual `F(x) + dQ(x)/dt`, with the generator's reason; the
/// generator proves every shipped model's.
#[test]
fn harmonic_balance_refuses_a_generated_model_by_its_reason() {
    let failures: Vec<String> = refused_models()
        .into_iter()
        .filter_map(|(card, instance, module, reason)| {
            check_refusal(card, instance, module, reason)
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Every model harmonic balance refuses: a card that instantiates it from
/// the driven node `d`, its instance and module, and the reason its refusal
/// ends with.
fn refused_models() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
    vec![
        #[cfg(feature = "veriloga-model-bsimsoi-va")]
        (
            "XM d d 0 0 bsimsoi_va",
            "XM",
            "bsimsoi_va",
            "shooting, which needs no settled transient, cannot place the body: its Floquet \
             multiplier is within 1e-8 of one, so the period map's steps, which settle to 1e-11 \
             V, leave it 1e-3 V apart",
        ),
    ]
}

/// Run harmonic balance on `card` driven through a resistor; what is wrong
/// unless it refuses `instance` of `module` before solving, naming the
/// analysis and ending with `reason`.
fn check_refusal(card: &str, instance: &str, module: &str, reason: &str) -> Option<String> {
    use rspice_core::identity::AnalysisKind;
    use rspice_core::{SimulationError, UnsupportedCapabilityError};
    let deck =
        format!("* refused generated model\nV1 in 0 SIN(0 1 1meg)\nR1 in d 1k\n{card}\n.end\n");
    let netlist = Netlist::parse(&deck).expect("parse");
    let error = match engine().run_hb(&netlist, HbConfig::new(F0).with_harmonics(2)) {
        Ok(_) => return Some(format!("{module}: harmonic balance must refuse it")),
        Err(error) => error,
    };
    let SimulationError::UnsupportedCapability(refusal) = &error else {
        return Some(format!(
            "{module}: expected a capability refusal, got {error}"
        ));
    };
    let UnsupportedCapabilityError {
        capability,
        analysis_kind,
        instance: refused_instance,
        module: refused_module,
        detail,
        ..
    } = refusal.as_ref();
    let named = *capability == "analysis.hb.veriloga_operator"
        && *analysis_kind == Some(AnalysisKind::HarmonicBalance)
        && refused_instance.as_deref() == Some(instance)
        && refused_module
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(module))
        && detail.contains("harmonic-balance analysis")
        && detail.ends_with(reason);
    (!named).then(|| {
        format!(
            "{module}: the refusal must name the analysis, instance, module and reason: {error}"
        )
    })
}

/// Every shipped model this build compiles, walked by name: an admitted one
/// must reach its fixture's settled transient, or shooting's orbit where no
/// transient settles, its shooting orbit must carry the multipliers (see
/// [`check_multipliers`]), periodic noise must meet its references on every
/// fixture, or refuse its model by name (see [`check_pnoise`] and
/// [`check_pnoise_refusal`]), a refused one must give
/// its named reason, and one with neither a fixture nor a named refusal
/// fails, so a model the generator newly admits cannot go unchecked. A
/// fixture or refusal names its model as a word of its deck. It needs every
/// model feature, which only the nightly builds, so ordinary runs skip it.
#[test]
#[ignore = "nightly: needs every model feature"]
fn every_shipped_model_reaches_its_fixture_or_names_its_refusal() {
    use rspice_core::device::veriloga_builtins::builtins;
    let names_model = |deck: &str, name: &str| {
        deck.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(|word| word.eq_ignore_ascii_case(name))
    };
    let fixtures = settled_fixtures();
    let oracle_fixtures = shooting_oracle_fixtures();
    let refused = refused_models();
    let mut failures = Vec::new();
    let mut pnoise_unread: Vec<&str> = PNOISE_CHECKS
        .iter()
        .map(|&(model, _)| model)
        .chain(PNOISE_REFUSED_MODELS.iter().map(|&(model, _)| model))
        .collect();
    for &name in builtins::builtin_names() {
        if let Some(&(card, instance, module, reason)) =
            refused.iter().find(|(card, ..)| names_model(card, name))
        {
            failures.extend(check_refusal(card, instance, module, reason));
        } else if let Some(&(family, circuit, node)) = fixtures
            .iter()
            .find(|(_, circuit, _)| names_model(circuit, name))
        {
            check_fixture(family, circuit, node, &mut failures);
            check_multipliers(family, circuit, &mut failures);
            pnoise_unread.retain(|model| !model.eq_ignore_ascii_case(name));
            if let Some(&(_, reason)) = PNOISE_REFUSED_MODELS
                .iter()
                .find(|(model, _)| model.eq_ignore_ascii_case(name))
            {
                check_pnoise_refusal(family, circuit, node, reason, &mut failures);
            } else {
                let check = PNOISE_CHECKS
                    .iter()
                    .find(|(model, _)| model.eq_ignore_ascii_case(name))
                    .map_or(PNOISE_CHECK, |&(_, check)| check);
                check_pnoise(family, circuit, node, check, &mut failures);
            }
        } else if let Some(&(family, circuit, node)) = oracle_fixtures
            .iter()
            .find(|(_, circuit, _)| names_model(circuit, name))
        {
            check_against_shooting(family, circuit, node, &mut failures);
        } else {
            failures.push(format!(
                "{name}: harmonic balance admits it, but it has no settled-transient fixture"
            ));
        }
    }
    failures.extend(pnoise_unread.into_iter().map(|model| {
        format!("{model}: its periodic noise is read on a settled-transient fixture it lacks")
    }));
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Shooting carries each source branch that stores flux as a coordinate of
/// its own, the branch's current: Angelov and Angelov-GaN with a 1 mH drain
/// inductance, each diode-connected behind 1 kΩ, which sets the inductance's
/// time constant within a period so that the transient settles, reach the
/// settled transient and harmonic balance under the standing allowances.
/// Shooting refused them before; admitted with node voltages for its only
/// state, Angelov settled 0.18 V off the transient's DC level.
#[cfg(any(
    feature = "veriloga-model-angelov",
    feature = "veriloga-model-angelov-gan"
))]
#[test]
fn shooting_carries_a_generated_models_stored_flux() {
    let fixtures: Vec<(&str, &str)> = vec![
        #[cfg(feature = "veriloga-model-angelov")]
        (
            "GaAs FET (Angelov, 1 mH drain inductance)",
            "V1 in 0 SIN(0 1 1meg)\nR1 in d 1k\nMA d d 0 am\n.model am angelov ld=1m\n",
        ),
        #[cfg(feature = "veriloga-model-angelov-gan")]
        (
            "GaN FET (Angelov-GaN, 1 mH drain inductance)",
            "V1 in 0 SIN(0 1 1meg)\nR1 in d 1k\nMA d d 0 ag\n.model ag angelov_gan ld=1m\n",
        ),
    ];
    let mut failures = Vec::new();
    for (family, circuit) in fixtures {
        let deck = format!("* {family} periodic steady state\n{circuit}.end\n");
        let netlist = Netlist::parse(&deck).expect("parse");
        let pss = match engine().run_pss(
            &netlist,
            PssConfig::new(F0)
                .with_points_per_period(512)
                .with_tolerance(1e-9),
        ) {
            Ok(result) => result.result,
            Err(error) => {
                failures.push(format!("{family}: shooting must run: {error}"));
                continue;
            }
        };
        let output = pss
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("d"))
            .unwrap_or_else(|| panic!("{family}: V(d) present"));
        let end = *pss.time.last().expect("a periodic waveform");
        let spectrum = period_spectrum(&pss.time, &pss.waveforms[output].values, end, 512);
        compare_with_settled_transient(&netlist, family, "d", "shooting", &spectrum, &mut failures);
        check_against_shooting(family, circuit, "d", &mut failures);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Periodic AC from the small-signal source `vrf` into sidebands -2..=2 of
/// `V(a)` at three offsets, and the periodic transfer function from it into
/// the upper first sideband, on the deck's harmonic-balance carrier: once
/// solved by periodic AC itself and once retained from `.hb`.
#[cfg(any(
    feature = "veriloga-model-r2-cmc",
    feature = "veriloga-model-bjt504va",
    feature = "veriloga-model-angelov",
    feature = "veriloga-model-pspnqs102va",
    feature = "veriloga-model-pspnqs102bva",
    feature = "veriloga-model-pspnqs102eva",
    feature = "veriloga-model-pspnqs103va",
    feature = "veriloga-model-pspnqs104va"
))]
fn hb_carrier_transfers(deck: &str) -> Vec<Complex64> {
    use rspice_core::NoAbort;
    use rspice_core::analysis::pac::{PacConfig, PacSweepType};
    use rspice_core::netlist::{FreqVariation, PeriodicSourceSelector, PeriodicSweep, PxfCard};
    let (start, stop) = (0.13 * F0, 0.37 * F0);
    let netlist = Netlist::parse(deck).expect("parse");
    let config = PacConfig::new()
        .with_fundamental(F0)
        .with_sweep(start, stop, 3)
        .with_sweep_type(PacSweepType::Linear)
        .with_sidebands(-2, 2)
        .with_input_source("vrf")
        .with_output_node("a");
    let card = PxfCard {
        sweep: PeriodicSweep {
            variation: FreqVariation::Lin,
            points: 3,
            start_freq: start,
            stop_freq: stop,
        },
        input_source: "vrf".into(),
        input_sideband: 0,
        output_node: "a".into(),
        output_ref: None,
        output_sideband: 1,
        max_sideband: 2,
        reltol: Some(1e-9),
        abstol: Some(1e-15),
        source: PeriodicSourceSelector::Preceding,
    };
    let hb = run_hb(deck);
    let fresh = engine()
        .run_pac(&netlist, config.clone())
        .unwrap_or_else(|error| panic!("PAC must run: {error}\n{deck}"));
    let retained = engine()
        .run_pac_from_hb_with_abort(&netlist, config, &hb.operating_point, &NoAbort)
        .unwrap_or_else(|error| panic!("PAC on the HB carrier must run: {error}\n{deck}"));
    let pxf = engine()
        .run_pxf_card_from_hb_with_abort(&netlist, &card, &hb.operating_point, &NoAbort)
        .unwrap_or_else(|error| panic!("PXF on the HB carrier must run: {error}\n{deck}"));
    let mut transfers = Vec::new();
    for pac in [&fresh, &retained] {
        for offset in 0..3 {
            for sideband in -2..=2 {
                transfers.push(
                    pac.result
                        .conversion_matrix
                        .get(offset, sideband, 0)
                        .expect("sideband present"),
                );
            }
        }
    }
    transfers.extend(pxf.points.iter().map(|point| point.transfer));
    assert_eq!(transfers.len(), 2 * 3 * 5 + 3);
    transfers
}

/// A pumped diode mixer whose load resistor is native or the generated
/// R2_CMC.
#[cfg(feature = "veriloga-model-r2-cmc")]
fn pumped_mixer(resistor: &str) -> String {
    format!(
        "* pumped diode mixer\nVLO lo 0 SIN(0.6 0.4 1meg)\nR1 lo a 1k\nVRF rf 0 DC 0\n\
         R2 rf a 10k\n{resistor}\nD1 a 0 dm\nC1 a 0 50p\n.model dm D IS=1e-14 CJO=2p\n.end\n"
    )
}

/// Periodic AC and periodic transfer functions on a harmonic-balance carrier
/// linearize harmonic balance's own samples of a generated model, so the
/// generated R2_CMC in a pumped mixer gives every sideband transfer its native
/// twin gives. Allowance: 1e-6 of the largest native transfer, at each of
/// three offsets, on a carrier periodic AC solves itself and on one retained
/// from `.hb`.
#[cfg(feature = "veriloga-model-r2-cmc")]
#[test]
fn a_generated_resistor_mixes_its_native_twins_sidebands() {
    let native = hb_carrier_transfers(&pumped_mixer("R3 a 0 2k"));
    let twin = hb_carrier_transfers(&pumped_mixer("XR3 a 0 r2_cmc r=2k"));
    let scale = native.iter().map(|value| value.norm()).fold(0.0, f64::max);
    for (index, (twin_value, native_value)) in twin.iter().zip(&native).enumerate() {
        assert!(
            (twin_value - native_value).norm() <= 1e-6 * scale,
            "transfer {index}: generated {twin_value} against native {native_value}"
        );
    }
    assert!(
        native[1].norm() > 1e-3 * scale && native[3].norm() > 1e-3 * scale,
        "the pumped diode must convert into the first sidebands: {native:?}"
    );
}

/// Periodic noise of `V(a)` at output sidebands -2..=2 and two offsets on the
/// deck's harmonic-balance carrier: each sideband's total at each offset,
/// then the part the sources whose labels name `device` contribute.
#[cfg(all(feature = "veriloga-model-r2-cmc", feature = "veriloga-builtins-noise"))]
fn pnoise_by_sideband(deck: &str, device: &str) -> Vec<(Vec<f64>, Vec<f64>)> {
    use rspice_core::NoAbort;
    use rspice_core::engine::{PeriodicNoiseRequest, PeriodicNoiseSidebands};
    let netlist = Netlist::parse(deck).expect("parse");
    let hb = run_hb(deck);
    let offsets = [0.13 * F0, 0.37 * F0];
    (-2..=2)
        .map(|output| {
            let result = engine()
                .run_pnoise_from_hb_request_with_abort(
                    &netlist,
                    &PeriodicNoiseRequest {
                        sampling: None,
                        offsets: &offsets,
                        output_node: "a",
                        output_ref: None,
                        input_source: None,
                        max_sideband: 4,
                        sidebands: PeriodicNoiseSidebands { input: 0, output },
                    },
                    &hb.operating_point,
                    &NoAbort,
                )
                .unwrap_or_else(|error| panic!("pnoise must run: {error}\n{deck}"));
            let mut part = vec![0.0; offsets.len()];
            for (label, values) in &result.contributors {
                let label = label.to_ascii_lowercase();
                if label
                    .strip_prefix(device)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', ':']))
                {
                    for (sum, value) in part.iter_mut().zip(values) {
                        *sum += value;
                    }
                }
            }
            (result.output_noise, part)
        })
        .collect()
}

/// Periodic noise samples a generated model's noise processes over the orbit
/// and folds them as the native twin's, so the generated R2_CMC in a pumped
/// mixer gives each output sideband's noise, and its own part of it, that
/// the native resistor gives. Allowance: 2e-6 of the largest native total at
/// that sideband: R2_CMC's thermal noise uses its NIST 2004 Boltzmann
/// constant, 1.38065050e-23, which is 1.09e-6 above the circuit's CODATA
/// 2018 one.
#[cfg(all(feature = "veriloga-model-r2-cmc", feature = "veriloga-builtins-noise"))]
#[test]
fn a_generated_resistors_noise_folds_as_its_native_twins() {
    let native = pnoise_by_sideband(&pumped_mixer("R3 a 0 2k"), "r3");
    let twin = pnoise_by_sideband(&pumped_mixer("XR3 a 0 r2_cmc r=2k"), "xr3");
    for (sideband, ((native_total, native_part), (twin_total, twin_part))) in
        (-2..=2).zip(native.iter().zip(&twin))
    {
        let scale = native_total.iter().copied().fold(0.0, f64::max);
        for (index, (native_value, twin_value)) in native_total
            .iter()
            .chain(native_part)
            .zip(twin_total.iter().chain(twin_part))
            .enumerate()
        {
            assert!(
                (twin_value - native_value).abs() <= 2.0e-6 * scale,
                "sideband {sideband} value {index}: generated {twin_value:e} against native \
                 {native_value:e}"
            );
        }
        assert!(
            native_part.iter().all(|&value| value > 1.0e-3 * scale),
            "R3 must contribute at sideband {sideband}: {native_part:?} of {native_total:?}"
        );
    }
}

/// On a steady state in which a switch changes, periodic noise adds a
/// generated model's processes up as it does a native device's: the generated
/// R2_CMC that a switch charges a capacitor across gives the noise, and its
/// own part of it, that the native resistor gives. PNOISE halves its steps
/// until the output's noise in V/√Hz is settled to RELTOL, twice that in V²/Hz,
/// and each deck settles by itself, so the allowance is four times RELTOL of
/// the total.
#[cfg(all(feature = "veriloga-model-r2-cmc", feature = "veriloga-builtins-noise"))]
#[test]
fn a_generated_resistors_noise_adds_up_where_switches_change() {
    use rspice_core::NoAbort;
    use rspice_core::engine::{PeriodicNoiseRequest, PeriodicNoiseSidebands};
    const RELTOL: f64 = 1.0e-3;
    let noise = |resistor: &str, device: &str| {
        let deck = format!(
            "* switched divider\nV1 in 0 DC 1\nVC ck 0 PULSE(0 1 0 1n 1n 0.4u 1u)\n\
             S1 in a ck 0 sm\n{resistor}\nC1 a 0 200p\n\
             .model sm SW VT=0.5 VH=0.1 RON=100 ROFF=1g\n.end\n"
        );
        let netlist = Netlist::parse(&deck).expect("parse");
        let point = engine()
            .run_pss_operating_point_with_abort(
                &netlist,
                PssConfig::new(F0).with_tstab(5.0 / F0),
                &NoAbort,
            )
            .unwrap_or_else(|error| panic!("shooting must run: {error}\n{deck}"));
        let result = engine()
            .run_pnoise_from_pss_request_with_abort(
                &netlist,
                &PeriodicNoiseRequest {
                    sampling: None,
                    offsets: &[0.01 * F0, 0.37 * F0],
                    output_node: "a",
                    output_ref: None,
                    input_source: None,
                    max_sideband: 4,
                    sidebands: PeriodicNoiseSidebands::default(),
                },
                &point,
                &NoAbort,
            )
            .unwrap_or_else(|error| panic!("pnoise must run: {error}\n{deck}"));
        let mut part = vec![0.0; 2];
        for (label, values) in &result.contributors {
            let label = label.to_ascii_lowercase();
            if label.split([' ', ':']).next() == Some(device) {
                for (sum, value) in part.iter_mut().zip(values) {
                    *sum += value;
                }
            }
        }
        (result.output_noise, part)
    };
    let native = noise("R3 a 0 2k", "r3");
    let twin = noise("XR3 a 0 r2_cmc r=2k", "xr3");
    for index in 0..2 {
        let total = native.0[index];
        assert!(
            native.1[index] > 0.1 * total,
            "R3 must contribute: {:e} of {total:e}",
            native.1[index]
        );
        for (twin, native) in [(twin.0[index], total), (twin.1[index], native.1[index])] {
            assert!(
                (twin - native).abs() <= 4.0 * RELTOL * total,
                "offset {index}: generated {twin:e} against native {native:e}"
            );
        }
    }
}

/// Periodic AC from `vrf` into sidebands -2..=2 of `V(a)` at three offsets,
/// and the periodic transfer function into the upper first sideband, on the
/// deck's shooting carrier.
#[cfg(any(
    feature = "veriloga-model-r2-cmc",
    feature = "veriloga-model-bjt504va",
    feature = "veriloga-model-angelov",
    feature = "veriloga-model-pspnqs102va",
    feature = "veriloga-model-pspnqs102bva",
    feature = "veriloga-model-pspnqs102eva",
    feature = "veriloga-model-pspnqs103va",
    feature = "veriloga-model-pspnqs104va"
))]
fn shooting_carrier_transfers(deck: &str) -> Vec<Complex64> {
    use rspice_core::NoAbort;
    use rspice_core::analysis::pac::{PacConfig, PacSweepType};
    use rspice_core::netlist::{FreqVariation, PeriodicSourceSelector, PeriodicSweep, PxfCard};
    let (start, stop) = (0.13 * F0, 0.37 * F0);
    let netlist = Netlist::parse(deck).expect("parse");
    let point = engine()
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(F0)
                .with_harmonics(HARMONICS)
                .with_points_per_period(256)
                .with_tolerance(1e-9),
            &NoAbort,
        )
        .unwrap_or_else(|error| panic!("shooting must run: {error}\n{deck}"));
    let config = PacConfig::new()
        .with_fundamental(F0)
        .with_sweep(start, stop, 3)
        .with_sweep_type(PacSweepType::Linear)
        .with_sidebands(-2, 2)
        .with_input_source("vrf")
        .with_output_node("a");
    let card = PxfCard {
        sweep: PeriodicSweep {
            variation: FreqVariation::Lin,
            points: 3,
            start_freq: start,
            stop_freq: stop,
        },
        input_source: "vrf".into(),
        input_sideband: 0,
        output_node: "a".into(),
        output_ref: None,
        output_sideband: 1,
        max_sideband: 2,
        reltol: Some(1e-9),
        abstol: Some(1e-15),
        source: PeriodicSourceSelector::Preceding,
    };
    let pac = engine()
        .run_pac_from_pss_with_abort(&netlist, config, &point, &NoAbort)
        .unwrap_or_else(|error| panic!("PAC on the shooting carrier must run: {error}\n{deck}"));
    let pxf = engine()
        .run_pxf_card_from_pss_with_abort(&netlist, &card, &point, &NoAbort)
        .unwrap_or_else(|error| panic!("PXF on the shooting carrier must run: {error}\n{deck}"));
    let mut transfers = Vec::new();
    for offset in 0..3 {
        for sideband in -2..=2 {
            transfers.push(
                pac.result
                    .conversion_matrix
                    .get(offset, sideband, 0)
                    .expect("sideband present"),
            );
        }
    }
    transfers.extend(pxf.points.iter().map(|point| point.transfer));
    assert_eq!(transfers.len(), 3 * 5 + 3);
    transfers
}

/// A shooting carrier now carries a generated model's charges, and periodic
/// AC and periodic transfer functions linearize its projected orbit through
/// harmonic balance's own samples, so the generated R2_CMC in a pumped mixer
/// gives every sideband transfer its native twin gives on that carrier.
/// Allowance: 1e-6 of the largest native transfer, as on the HB carrier.
#[cfg(feature = "veriloga-model-r2-cmc")]
#[test]
fn a_generated_resistor_mixes_its_native_twins_sidebands_on_a_shooting_carrier() {
    let native = shooting_carrier_transfers(&pumped_mixer("R3 a 0 2k"));
    let twin = shooting_carrier_transfers(&pumped_mixer("XR3 a 0 r2_cmc r=2k"));
    let scale = native.iter().map(|value| value.norm()).fold(0.0, f64::max);
    for (index, (twin_value, native_value)) in twin.iter().zip(&native).enumerate() {
        assert!(
            (twin_value - native_value).norm() <= 1e-6 * scale,
            "transfer {index}: generated {twin_value} against native {native_value}"
        );
    }
    assert!(
        native[1].norm() > 1e-3 * scale && native[3].norm() > 1e-3 * scale,
        "the pumped diode must convert into the first sidebands: {native:?}"
    );
}

/// A non-quasi-static PSP stage pumped at its gate, with the small-signal
/// source `vrf` behind 10 kΩ, of model card `model` at `SWNQS=swnqs`.
#[cfg(any(
    feature = "veriloga-model-pspnqs102va",
    feature = "veriloga-model-pspnqs102bva",
    feature = "veriloga-model-pspnqs102eva",
    feature = "veriloga-model-pspnqs103va",
    feature = "veriloga-model-pspnqs104va"
))]
fn pumped_non_quasi_static_stage(model: &str, swnqs: u32) -> String {
    format!(
        "* pumped non-quasi-static stage\nVDD vdd 0 1\nV1 in 0 SIN(0.6 0.1 1meg)\n\
         RG in g 1k\nVRF rf 0 DC 0\nR2 rf g 10k\nRD vdd a 1k\nM1 a g 0 0 nq\n\
         .model nq {model} SWNQS={swnqs}\n.options method=gear\n.end\n"
    )
}

/// Periodic AC and periodic transfer functions read PSP's non-quasi-static
/// charges, each an `idt` carried as an unknown of its own, on either
/// carrier, and give in a pumped stage every sideband transfer on a shooting
/// orbit they give on harmonic balance's. Its 275-unknown sideband system
/// takes the Krylov route, whose candidate failed the componentwise
/// certificate on PSP's noise nodes, which no stimulus reaches (SWNQS=3), or
/// stalled at a normwise residual of 1.2e-9 (SWNQS=9), and the analyses
/// refused the integrals by name. Allowance: 1e-4 of the largest transfer,
/// as for a carried `ddt`.
#[cfg(any(
    feature = "veriloga-model-pspnqs102va",
    feature = "veriloga-model-pspnqs102bva",
    feature = "veriloga-model-pspnqs102eva",
    feature = "veriloga-model-pspnqs103va",
    feature = "veriloga-model-pspnqs104va"
))]
#[test]
fn periodic_small_signal_reads_a_generated_models_carried_integrals_on_either_carrier() {
    let stages: Vec<(&str, &str, u32)> = vec![
        #[cfg(feature = "veriloga-model-pspnqs102va")]
        ("PSP 102 non-quasi-static, SWNQS=3", "PSPNQS102VA", 3),
        #[cfg(feature = "veriloga-model-pspnqs102va")]
        ("PSP 102 non-quasi-static, SWNQS=9", "PSPNQS102VA", 9),
        #[cfg(feature = "veriloga-model-pspnqs102bva")]
        ("PSP 102 non-quasi-static, binned", "PSPNQS102BVA", 3),
        #[cfg(feature = "veriloga-model-pspnqs102eva")]
        ("PSP 102 non-quasi-static, electrical", "PSPNQS102EVA", 3),
        #[cfg(feature = "veriloga-model-pspnqs103va")]
        ("PSP 103 non-quasi-static", "PSPNQS103VA", 3),
        #[cfg(feature = "veriloga-model-pspnqs104va")]
        ("PSP 104 non-quasi-static", "PSPNQS104VA", 3),
    ];
    for (name, model, swnqs) in stages {
        assert_carriers_agree(name, &pumped_non_quasi_static_stage(model, swnqs));
    }
}

/// Periodic noise reads PSP's non-quasi-static charges, each an `idt`
/// carried as an unknown of its own, on either carrier: in a pumped stage
/// shooting's carrier gives the noise harmonic balance's gives, and driven
/// gently both give the model's own `.noise` (see [`check_pnoise`]). Both
/// carriers refused the stage by name before, its noise evaluation reading
/// no carried output.
#[cfg(feature = "veriloga-model-pspnqs102va")]
#[test]
fn periodic_noise_reads_a_generated_models_carried_integrals_on_either_carrier() {
    let deck = pumped_non_quasi_static_stage("PSPNQS102VA", 3);
    let circuit = deck
        .strip_prefix("* pumped non-quasi-static stage\n")
        .and_then(|body| body.strip_suffix(".end\n"))
        .expect("the stage's body");
    let mut failures = Vec::new();
    check_pnoise(
        "PSP 102 non-quasi-static",
        circuit,
        "a",
        PNOISE_CHECK,
        &mut failures,
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Periodic AC and periodic transfer functions on a shooting orbit read a
/// generated model's carried `ddt` (Mextram 504's) off the model over the
/// orbit, and give in a pumped common-emitter stage every sideband transfer
/// they give on harmonic balance's carrier. Allowance: 1e-4 of the largest
/// transfer.
#[cfg(feature = "veriloga-model-bjt504va")]
#[test]
fn periodic_small_signal_on_a_shooting_orbit_reads_a_generated_models_carried_derivative() {
    assert_carriers_agree(
        "Mextram 504",
        "* pumped common-emitter stage\nVCC vcc 0 3\nV1 in 0 SIN(0.8 0.02 1meg)\n\
         RB in b 10k\nVRF rf 0 DC 0\nR2 rf b 10k\nRC vcc a 1k\nXQ a b 0 0 bjt504va\n.end\n",
    );
}

/// Periodic AC and periodic transfer functions on a shooting orbit read a
/// generated model's stored flux, which the orbit carries as a coordinate:
/// Angelov with a 1 mH drain inductance, diode-connected in a pumped stage,
/// gives every sideband transfer it gives on harmonic balance's carrier.
/// Allowance: 1e-4 of the largest transfer.
#[cfg(feature = "veriloga-model-angelov")]
#[test]
fn periodic_small_signal_on_a_shooting_orbit_reads_a_generated_models_stored_flux() {
    assert_carriers_agree(
        "Angelov, 1 mH drain inductance",
        "* pumped diode-connected FET\nV1 in 0 SIN(0.5 0.05 1meg)\nR1 in a 1k\nVRF rf 0 DC 0\n\
         R2 rf a 10k\nMA a a 0 am\n.model am angelov ld=1m\n.end\n",
    );
}

/// Every sideband transfer and periodic transfer function of `deck` on its
/// shooting carrier within 1e-4 of the largest of those on its
/// harmonic-balance carrier.
#[cfg(any(
    feature = "veriloga-model-bjt504va",
    feature = "veriloga-model-angelov",
    feature = "veriloga-model-pspnqs102va",
    feature = "veriloga-model-pspnqs102bva",
    feature = "veriloga-model-pspnqs102eva",
    feature = "veriloga-model-pspnqs103va",
    feature = "veriloga-model-pspnqs104va"
))]
fn assert_carriers_agree(name: &str, deck: &str) {
    let harmonic_balance = hb_carrier_transfers(deck);
    let shooting = shooting_carrier_transfers(deck);
    let retained = &harmonic_balance[15..];
    let scale = retained
        .iter()
        .map(|value| value.norm())
        .fold(0.0, f64::max);
    let worst = shooting
        .iter()
        .zip(retained)
        .map(|(shot, balanced)| (shot - balanced).norm())
        .fold(0.0, f64::max);
    eprintln!(
        "{name}: shooting carrier worst {:.3e} of the largest transfer",
        worst / scale
    );
    for (index, (shot, balanced)) in shooting.iter().zip(retained).enumerate() {
        assert!(
            (shot - balanced).norm() <= 1e-4 * scale,
            "{name}: transfer {index}: shooting carrier {shot} against harmonic balance's \
             {balanced}"
        );
    }
}

/// The multipliers of `deck`'s orbit that do not vanish within a period,
/// largest first.
#[cfg(any(
    feature = "veriloga-model-r2-cmc",
    feature = "veriloga-model-diode-cmc"
))]
fn lasting_multipliers(deck: &str, config: PssConfig) -> Vec<Complex64> {
    let netlist = Netlist::parse(deck).expect("parse");
    let point = engine()
        .run_pss_operating_point_with_abort(&netlist, config, &rspice_core::NoAbort)
        .unwrap_or_else(|error| panic!("PSS must solve: {error}\n{deck}"));
    let mut multipliers: Vec<Complex64> = point
        .analysis()
        .result
        .floquet_multipliers
        .iter()
        .copied()
        .filter(|value| value.norm() > 1.0e-12)
        .collect();
    multipliers.sort_by(|a, b| b.norm().total_cmp(&a.norm()));
    assert!(
        !point
            .shooting_state_basis()
            .first()
            .is_some_and(|name| name.starts_with("event:")),
        "native shooting solves {deck}"
    );
    multipliers
}

/// Shooting's period map reads a generated compact model's charges where it
/// carries them. The generated R2_CMC is the native resistor of its value, so an RL
/// through either maps a current deviation over the period by
/// exp(−T·R/L) = exp(−1) at R = 100 Ω, L = 100 µH.
#[cfg(feature = "veriloga-model-r2-cmc")]
#[test]
fn shooting_maps_a_generated_resistors_rl_as_its_native_twins() {
    let deck = |resistor: &str| {
        format!("* pstb of an RL\nV1 in 0 SIN(0 1 1meg)\n{resistor}\nL1 a 0 100u\n.end\n")
    };
    let config = || {
        PssConfig::new(F0)
            .with_points_per_period(512)
            .with_tolerance(1e-9)
    };
    let native = lasting_multipliers(&deck("R1 in a 100"), config());
    let generated = lasting_multipliers(&deck("XR1 in a r2_cmc r=100"), config());
    let expected = (-1.0_f64).exp();
    eprintln!("RL: R2_CMC {generated:?}, native {native:?}, exp(-1) = {expected}");
    assert_eq!(generated.len(), 1, "{generated:?}");
    assert!(
        (generated[0].re / expected - 1.0).abs() <= 1.0e-4,
        "{generated:?}"
    );
    for (a, b) in generated.iter().zip(&native) {
        assert!((a - b).norm() <= 1.0e-9, "R2_CMC {a} against native {b}");
    }
}

/// Shooting's period map reads the generated DIODE_CMC's junction charge
/// where native shooting carries it. Held in reverse bias (V(b) between −1.5 and −0.5 V)
/// behind R1 = 10 kΩ, the junction is its depletion capacitance
/// `CJORBOT·AB·(1 − V/VBIRBOT)^(−PBOT)`, 1 nF at zero bias with a 1 mm²
/// bottom area, no edges and the reference temperature the circuit's; its
/// currents there are below a nanoampere against the milliamperes that
/// charge it. The native twin is the SPICE diode with that capacitance law,
/// CJO = 1 nF, VJ = 1 V, M = 0.5, and the same saturation current, whose
/// multiplier exp(∮∂f/∂v dt) over the RC's orbit is 0.868124; a probe loop
/// beside them adds the RL's exp(−1). DIODE_CMC's junction reads 0.869087
/// there, 1.1e-3 above its twin: its charge function is not the SPICE law to
/// a part in a thousand. The spectra agree to 2e-3.
#[cfg(feature = "veriloga-model-diode-cmc")]
#[test]
fn shooting_maps_a_generated_diodes_junction_as_its_native_twins() {
    let deck = |junction: &str| {
        format!(
            "* pstb of a reverse-biased junction\nV1 in 0 SIN(-1 0.5 1meg)\nR1 in b 10k\n\
             {junction}\nV2 p 0 SIN(0 1 1meg)\nR2 p q 100\nL2 q 0 100u\n.end\n"
        )
    };
    let config = || {
        PssConfig::new(F0)
            .with_points_per_period(512)
            .with_tolerance(1e-9)
    };
    let native = lasting_multipliers(
        &deck("D1 b 0 dj\n.model dj d is=1e-18 cjo=1n vj=1 m=0.5"),
        config(),
    );
    let generated = lasting_multipliers(
        &deck("D9 b 0 dcm ab=1e-6 ls=0 lg=0\n.model dcm diode_cmc trj=27"),
        config(),
    );
    eprintln!("junction: DIODE_CMC {generated:?}, native {native:?}");
    assert_eq!(generated.len(), 2, "{generated:?}");
    assert_eq!(native.len(), 2, "{native:?}");
    assert!(
        (generated[1].re / (-1.0_f64).exp() - 1.0).abs() <= 1.0e-4,
        "{generated:?}"
    );
    for (a, b) in generated.iter().zip(&native) {
        assert!(
            (a - b).norm() <= 2.0e-3 * b.norm(),
            "DIODE_CMC {a} against native {b}"
        );
    }
}

/// The two-tone common-emitter stage of the quasi-periodic acceptance deck:
/// tones at 1 MHz and 1.3 MHz, 10 mV each, into VBIC 1.3 with `card`'s
/// parameters, then `analyses`.
#[cfg(feature = "veriloga-model-vbic13")]
fn two_tone_vbic(card: &str, analyses: &str) -> String {
    format!(
        "* two-tone VBIC amplifier\nVCC vcc 0 5\nV1 b1 0 SIN(0.78 10m 1MEG)\n\
         V2 b1 b2 SIN(0 10m 1.3MEG)\nRB b2 b 100\nRC vcc c 2k\nCC c 0 1p\nQ1 c b 0 qn\n\
         .model qn npn (level=11 is=1e-16 ibei=1e-18 nei=1 {card})\n\
         .QPSS 1MEG 1.3MEG HARMS=4\n{analyses}.end\n"
    )
}

/// The full card of the two-tone stage: parasitic resistances, junction
/// charges and transit time.
#[cfg(feature = "veriloga-model-vbic13")]
const TWO_TONE_VBIC_CARD: &str = "rbx=10 rbi=40 re=2 rcx=10 rci=20 cje=1e-13 cjc=5e-14 tf=1e-11";

/// An engine in the Xyce dialect, where LEVEL=504 is the generated Mextram
/// 504, or in RSpice's own. LEVEL=11 is the generated VBIC 1.3 in both.
#[cfg(any(feature = "veriloga-model-vbic13", feature = "veriloga-model-bjt504va"))]
fn dialect_engine(xyce: bool) -> Engine {
    Engine::new(SimulationConfig {
        spice_dialect: if xyce {
            rspice_core::engine::SpiceDialect::Xyce
        } else {
            SimulationConfig::default().spice_dialect
        },
        ..SimulationConfig::default()
    })
}

/// The deck's `.QPSS` card.
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-bjt504va",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-pspnqs102va"
))]
fn qpss_config(netlist: &Netlist) -> rspice_core::engine::QpssConfig {
    use rspice_core::netlist::AnalysisCommand;
    let card = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Qpss(card) => Some(card.clone()),
            _ => None,
        })
        .expect("a .QPSS card");
    rspice_core::engine::QpssConfig::from_qpss_card(&card).expect("the card configures")
}

/// The deck's `.QPSS`, solved by `engine`.
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-bjt504va",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-pspnqs102va"
))]
fn run_qpss(engine: &Engine, netlist: &Netlist) -> rspice_core::engine::QpssOperatingPoint {
    engine
        .run_qpss_with_abort(netlist, qpss_config(netlist), &rspice_core::NoAbort)
        .unwrap_or_else(|error| panic!("QPSS must converge: {error}"))
}

/// Node `name`'s coefficient at every line of the orbit's lattice, with the
/// line's tone tuple, in lattice order.
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-bjt504va",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-pspnqs102va"
))]
fn qpss_lines(
    point: &rspice_core::engine::QpssOperatingPoint,
    name: &str,
) -> Vec<(Vec<i32>, Complex64)> {
    let grid = rspice_core::analysis::quasi_periodic::QuasiPeriodicGrid::new_with_abort(
        point.resolved_grid_config().expect("the orbit's grid"),
        &rspice_core::ResourceLimits::default(),
        &rspice_core::NoAbort,
    )
    .expect("the orbit's grid");
    let row = point
        .node_names()
        .iter()
        .position(|node| node.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} present"));
    grid.indices()
        .iter()
        .cloned()
        .zip(point.spectra()[row].iter().copied())
        .collect()
}

/// The coefficient of `lines` at `tuple`.
#[cfg(any(feature = "veriloga-model-vbic13", feature = "veriloga-model-bjt504va"))]
fn line_at(lines: &[(Vec<i32>, Complex64)], tuple: [i32; 2]) -> Complex64 {
    lines
        .iter()
        .find(|(line, _)| line[..] == tuple)
        .map(|(_, value)| *value)
        .unwrap_or_else(|| panic!("line {tuple:?} retained"))
}

/// Each `(tuple, magnitude, tolerance)` of an oracle within `tolerance` of
/// its magnitude.
#[cfg(any(feature = "veriloga-model-vbic13", feature = "veriloga-model-bjt504va"))]
fn assert_oracle_lines(
    what: &str,
    lines: &[(Vec<i32>, Complex64)],
    oracle: &[([i32; 2], f64, f64)],
) {
    for &(tuple, magnitude, tolerance) in oracle {
        let value = line_at(lines, tuple).norm();
        assert!(
            (value - magnitude).abs() <= tolerance * magnitude,
            "{what} at {tuple:?}: {value:e} against Xyce 7.10's {magnitude:e}"
        );
    }
}

/// Every line of V(c) and V(b) of `xyce`, the Xyce dialect's orbit, within
/// 1e-6 of `default`'s, the default dialect's, plus 1e-9 V.
#[cfg(feature = "veriloga-model-vbic13")]
fn assert_same_lines_in_both_dialects(
    xyce: &rspice_core::engine::QpssOperatingPoint,
    default: &rspice_core::engine::QpssOperatingPoint,
) {
    for node in ["c", "b"] {
        for ((tuple, twin), (_, reference)) in qpss_lines(xyce, node)
            .into_iter()
            .zip(qpss_lines(default, node))
        {
            assert!(
                (twin - reference).norm() <= 1e-6 * reference.norm() + 1e-9,
                "V({node}) at {tuple:?}: Xyce dialect {twin} against default dialect {reference}"
            );
        }
    }
}

/// Quasi-periodic analysis samples the generated VBIC 1.3 on its lattice of
/// independent tone phases. On the two-tone stage's full card its orbit in
/// the Xyce dialect is its orbit in the default dialect, every line of V(c)
/// and V(b) within 1e-6 plus 1e-9 V, and it meets Xyce 7.10's multi-tone
/// harmonic balance (`numfreq=9,9 intmodmax=8`): the DC term and the tones
/// to its seven printed digits, the 0.3 MHz difference to 1e-6 and IM3 at
/// 0.7 MHz to 2e-5 (both are 1.8e-5 above it).
#[cfg(feature = "veriloga-model-vbic13")]
#[test]
fn a_generated_vbic_gives_the_same_quasi_periodic_spectrum_in_both_dialects() {
    let netlist = Netlist::parse(&two_tone_vbic(TWO_TONE_VBIC_CARD, "")).expect("parse");
    let generated = run_qpss(&dialect_engine(true), &netlist);
    assert_same_lines_in_both_dialects(&generated, &run_qpss(&dialect_engine(false), &netlist));
    assert_oracle_lines(
        "the full card's V(c)",
        &qpss_lines(&generated, "c"),
        &[
            ([0, 0], 2.7349148, 1e-6),
            ([1, 0], 3.7191879e-1, 1e-6),
            ([0, 1], 3.7188724e-1, 1e-6),
            ([-1, 1], 5.3399175e-2, 1e-6),
            ([2, -1], 2.7005936e-3, 2e-5),
        ],
    );
}

/// QPAC and QPXF linearize quasi-periodic analysis's own samples of the
/// generated VBIC 1.3, so on the two-tone stage's orbit every transfer in
/// the Xyce dialect is the default dialect's: QPAC from the 1.3 MHz source
/// to V(c) at the 1 MHz line and QPXF from every source to V(c) at the
/// 0.3 MHz line, at three offsets each, within 1e-6 of the largest transfer. QPAC's
/// default 1 pA KCL tolerance is below what either model's 1 V drive leaves
/// on this orbit, so its card accepts 1 nA.
#[cfg(feature = "veriloga-model-vbic13")]
#[test]
fn a_generated_vbic_gives_the_same_quasi_periodic_transfers_in_both_dialects() {
    use rspice_core::NoAbort;
    use rspice_core::netlist::AnalysisCommand;
    let netlist = Netlist::parse(&two_tone_vbic(
        TWO_TONE_VBIC_CARD,
        ".QPAC LIN 3 10k 100k SOURCE=V2 OUT=V(c) INLATTICE=(0,0) OUTLATTICE=(1,0) \
         IABSTOL=1e-9\n\
         .QPXF LIN 3 10k 100k OUT=V(c) OUTLATTICE=(-1,1)\n",
    ))
    .expect("parse");
    let qpac = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Qpac(card) => Some(card.as_ref().clone()),
            _ => None,
        })
        .expect("a .QPAC card");
    let qpxf = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Qpxf(card) => Some(card.as_ref().clone()),
            _ => None,
        })
        .expect("a .QPXF card");
    let transfers = |xyce: bool| {
        let engine = dialect_engine(xyce);
        let point = run_qpss(&engine, &netlist);
        let qpac = engine
            .run_qpac_card_from_qpss_with_abort(&netlist, &qpac, &point, &NoAbort)
            .unwrap_or_else(|error| panic!("QPAC must run: {error}"));
        let qpxf = engine
            .run_qpxf_card_from_qpss_with_abort(&netlist, &qpxf, &point, &NoAbort)
            .unwrap_or_else(|error| panic!("QPXF must run: {error}"));
        let mut values = qpac.output_transfer;
        values.extend(
            qpxf.transfers
                .iter()
                .flat_map(|transfer| transfer.values.iter().copied()),
        );
        values
    };
    let (xyce, default) = (transfers(true), transfers(false));
    assert_eq!(xyce.len(), default.len());
    assert!(default.len() > 3, "{default:?}");
    let scale = default.iter().map(|value| value.norm()).fold(0.0, f64::max);
    for (index, (twin, reference)) in xyce.iter().zip(&default).enumerate() {
        assert!(
            (twin - reference).norm() <= 1e-6 * scale,
            "transfer {index}: Xyce dialect {twin} against default dialect {reference}"
        );
    }
}

/// The output noise of each of the deck's `.QPNOISE` outputs at each of
/// its offsets, offset by offset, on `engine`'s QPSS of the deck, and the
/// names of the noise contributors it reports.
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va"
))]
fn qpnoise_spectra(engine: &Engine, netlist: &Netlist) -> (Vec<f64>, Vec<String>) {
    use rspice_core::NoAbort;
    use rspice_core::netlist::AnalysisCommand;
    let card = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Qpnoise(card) => Some(card.as_ref().clone()),
            _ => None,
        })
        .expect("a .QPNOISE card");
    let point = run_qpss(engine, netlist);
    let result = engine
        .run_qpnoise_card_from_qpss_with_abort(netlist, &card, &point, &NoAbort)
        .unwrap_or_else(|error| panic!("QPNOISE must run: {error}"));
    let noise = result
        .total_covariances
        .iter()
        .flat_map(|covariance| {
            (0..covariance.outputs)
                .map(move |output| covariance.values[output * covariance.outputs + output].re)
        })
        .collect::<Vec<_>>();
    assert!(
        !noise.is_empty() && noise.iter().all(|value| value.is_finite() && *value > 0.0),
        "{noise:?}"
    );
    let sources = result
        .contributors()
        .into_iter()
        .map(|contributor| contributor.name)
        .collect();
    (noise, sources)
}

/// The largest gap between `values` and `references`, each relative to its
/// reference.
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va"
))]
fn largest_relative_gap(values: &[f64], references: &[f64]) -> f64 {
    assert_eq!(values.len(), references.len());
    values
        .iter()
        .zip(references)
        .map(|(value, reference)| (value - reference).abs() / reference.abs())
        .fold(0.0, f64::max)
}

/// Periodic noise of V(`output`) at `offsets` on harmonic balance's orbit of
/// the deck at `fundamental`, folding `sidebands` sidebands, with the twice
/// as many harmonics that needs.
#[cfg(any(feature = "veriloga-model-ekv-va", feature = "veriloga-model-bjt504va"))]
fn periodic_noise_on_harmonic_balance(
    netlist: &Netlist,
    fundamental: f64,
    output: &str,
    offsets: &[f64],
    sidebands: i32,
) -> Vec<f64> {
    use rspice_core::NoAbort;
    let hb = engine()
        .run_hb(
            netlist,
            HbConfig::new(fundamental)
                .with_harmonics(2 * sidebands.unsigned_abs() as usize)
                .with_tolerance(1e-9),
        )
        .unwrap_or_else(|error| panic!("HB must run: {error}"));
    engine()
        .run_pnoise_from_hb_request_with_abort(
            netlist,
            &rspice_core::engine::PeriodicNoiseRequest {
                sampling: None,
                offsets,
                output_node: output,
                output_ref: None,
                input_source: None,
                max_sideband: sidebands,
                sidebands: rspice_core::engine::PeriodicNoiseSidebands {
                    input: 0,
                    output: 0,
                },
            },
            &hb.operating_point,
            &NoAbort,
        )
        .unwrap_or_else(|error| panic!("pnoise must run: {error}"))
        .output_noise
}

/// QPNOISE of V(c) at the DC line, the 1 MHz tone and the 0.3 MHz
/// difference, at four offsets from 10 kHz to 370 kHz. No offset is a
/// multiple of 100 kHz, so no sideband of a flicker source folds onto zero
/// frequency, where its density is singular.
#[cfg(feature = "veriloga-model-vbic13")]
const VBIC_QPNOISE: &str =
    ".QPNOISE LIN 4 10k 370k OUTS=((V(c),(0,0)),(V(c),(1,0)),(V(c),(-1,1)))\n";

/// Quasi-periodic noise samples the generated VBIC 1.3's noise processes at
/// each point of its lattice of independent tone phases, as periodic noise
/// samples them at each collocation sample. On the two-tone stage's full
/// card, and on the card with flicker noise added, the noise of V(c) at its
/// DC line, at the 1 MHz tone and at the 0.3 MHz difference in the Xyce
/// dialect is the default dialect's within 1e-3 at every offset (measured
/// 1.1e-5, and 9.8e-6 with flicker noise).
#[cfg(feature = "veriloga-model-vbic13")]
#[test]
fn a_generated_vbic_gives_the_same_quasi_periodic_noise_in_both_dialects() {
    for card in [
        TWO_TONE_VBIC_CARD.to_owned(),
        format!("{TWO_TONE_VBIC_CARD} kfn=1e-12 afn=1"),
    ] {
        let netlist = Netlist::parse(&two_tone_vbic(&card, VBIC_QPNOISE)).expect("parse");
        let (xyce, _) = qpnoise_spectra(&dialect_engine(true), &netlist);
        let (default, _) = qpnoise_spectra(&dialect_engine(false), &netlist);
        let gap = largest_relative_gap(&xyce, &default);
        eprintln!(
            "QPNOISE of the VBIC in the Xyce against the default dialect on '{card}': gap {gap:.3e}"
        );
        assert!(
            gap <= 1e-3,
            "on '{card}': Xyce dialect {xyce:?} against default dialect {default:?}"
        );
    }
}

/// A generated VBIC 1.3 of multiplicity 2 is two instances in parallel: the
/// model defines `__VAMS_COMPACT_MODELING__`, so its multiplicity scales
/// each noise power once. On the two-tone stage with half the load, which
/// keeps each device's bias, QPNOISE of V(c) at multiplicity 2 equals that
/// of two instances within 1e-6 at every output and offset (measured
/// 8.8e-10). Native VBIC 1.3 and Xyce scale the power by the square of the
/// multiplicity, so neither is the reference.
#[cfg(feature = "veriloga-model-vbic13")]
#[test]
fn a_generated_vbic_of_multiplicity_two_is_two_instances_in_quasi_periodic_noise() {
    let stage =
        two_tone_vbic(TWO_TONE_VBIC_CARD, VBIC_QPNOISE).replace("RC vcc c 2k", "RC vcc c 1k");
    let multiple =
        Netlist::parse(&stage.replace("Q1 c b 0 qn\n", "Q1 c b 0 qn m=2\n")).expect("parse");
    let pair = Netlist::parse(&stage.replace("Q1 c b 0 qn\n", "Q1 c b 0 qn\nQ2 c b 0 qn\n"))
        .expect("parse");
    let (multiple, _) = qpnoise_spectra(&dialect_engine(true), &multiple);
    let (pair, _) = qpnoise_spectra(&dialect_engine(true), &pair);
    let gap = largest_relative_gap(&multiple, &pair);
    eprintln!("QPNOISE of the generated VBIC at m=2 against two instances: gap {gap:.3e}");
    assert!(
        gap <= 1e-6,
        "m=2 {multiple:?} against two instances {pair:?}"
    );
}

/// QPSP's noise waves sample the generated VBIC 1.3's noise as QPNOISE
/// does. On the two-tone stage with a 50 Ohm port at its base and one at
/// its collector, every noise-wave correlation between the ports at the DC
/// line and the 1 MHz tone in the Xyce dialect is the default dialect's
/// within 1e-3 of the largest (measured 9.1e-6).
#[cfg(feature = "veriloga-model-vbic13")]
#[test]
fn a_generated_vbic_gives_the_same_quasi_periodic_port_noise_in_both_dialects() {
    use rspice_core::NoAbort;
    use rspice_core::netlist::AnalysisCommand;
    let netlist = Netlist::parse(&two_tone_vbic(
        TWO_TONE_VBIC_CARD,
        "P1 in 0 portnum=1 z0=50\nCIN in b 1n\nP2 out 0 portnum=2 z0=50\nCOUT c out 1n\n\
         .QPSP LIN 2 10k 100k LATTICES=((0,0),(1,0)) DONOISE=YES\n",
    ))
    .expect("parse");
    let card = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Qpsp(card) => Some(card.as_ref().clone()),
            _ => None,
        })
        .expect("a .QPSP card");
    let correlations = |xyce: bool| {
        let engine = dialect_engine(xyce);
        let point = run_qpss(&engine, &netlist);
        engine
            .run_qpsp_card_from_qpss_with_abort(&netlist, &card, &point, &NoAbort)
            .unwrap_or_else(|error| panic!("QPSP must run: {error}"))
            .noise_correlations
            .expect("the noise waves")
            .concat()
    };
    let (xyce, default) = (correlations(true), correlations(false));
    assert_eq!(xyce.len(), default.len());
    let scale = default.iter().map(|value| value.norm()).fold(0.0, f64::max);
    assert!(scale > 0.0);
    let gap = xyce
        .iter()
        .zip(&default)
        .map(|(twin, reference)| (twin - reference).norm() / scale)
        .fold(0.0, f64::max);
    eprintln!(
        "QPSP noise waves of the VBIC in the Xyce against the default dialect: gap {gap:.3e}"
    );
    assert!(
        gap <= 1e-3,
        "Xyce dialect {xyce:?} against default dialect {default:?}"
    );
}

/// A common-source EKV 2.6 stage with tones at `f1` and `f2`, the second of
/// `second` volts, through 10 kOhm into the gate, then `analysis`.
#[cfg(feature = "veriloga-model-ekv-va")]
fn two_tone_ekv(f1: f64, f2: f64, second: f64, analysis: &str) -> String {
    format!(
        "* two-tone EKV stage\nVDD vdd 0 1\nV1 g1 0 SIN(0.6 0.05 {f1})\n\
         V2 g1 g2 SIN(0 {second} {f2})\nRG g2 g 10k\nRD vdd d 1k\nXM d g 0 0 ekv_va\n\
         {analysis}.end\n"
    )
}

/// Quasi-periodic analysis samples the generated EKV 2.6, which carries no
/// operator site: each `ddt` takes one terminal's own charge, so its
/// generated `HB_PERIODIC_SITES` is empty. With the second tone at zero
/// amplitude the orbit is harmonic balance's at the first:
/// each line (k, 0) of V(d) and V(g) is half harmonic k, the DC term the
/// DC term, within 1e-6 of the fundamental, at a low tone ratio (1.3) and
/// at a high one (1000), where the charge probe steps over 1/ω of a line
/// a thousand times above harmonic balance's fundamental. With the second
/// tone driven the solve converges at both ratios.
#[cfg(feature = "veriloga-model-ekv-va")]
#[test]
fn quasi_periodic_analysis_of_a_generated_ekv_with_one_tone_is_harmonic_balance() {
    for (f1, f2) in [(100.0e6, 130.0e6), (1.0e6, 1.0e9)] {
        let analysis = format!(".QPSS {f1} {f2} HARMS=(8,1)\n");
        let quiet = Netlist::parse(&two_tone_ekv(f1, f2, 0.0, &analysis)).expect("parse");
        let point = run_qpss(&engine(), &quiet);
        let hb = engine()
            .run_hb(
                &quiet,
                HbConfig::new(f1).with_harmonics(8).with_tolerance(1e-9),
            )
            .unwrap_or_else(|error| panic!("HB must run: {error}"));
        for node in ["d", "g"] {
            let harmonics = spectrum(&hb, node);
            let scale = harmonics[1].norm();
            for (tuple, value) in qpss_lines(&point, node) {
                let expected = match (tuple[0], tuple[1]) {
                    (0, 0) => harmonics[0],
                    (k, 0) if k > 0 => harmonics[k as usize] / 2.0,
                    (k, 0) => harmonics[(-k) as usize].conj() / 2.0,
                    _ => Complex64::new(0.0, 0.0),
                };
                assert!(
                    (value - expected).norm() <= 1e-6 * scale,
                    "f2/f1 = {}: V({node}) at {tuple:?}: QPSS {value} against harmonic balance's \
                     {expected}",
                    f2 / f1
                );
            }
        }
        let driven = Netlist::parse(&two_tone_ekv(f1, f2, 0.05, &analysis)).expect("parse");
        let point = run_qpss(&engine(), &driven);
        assert!(point.normalized_residual() <= 1.0);
        let output = qpss_lines(&point, "d");
        assert!(
            output
                .iter()
                .any(|(tuple, value)| tuple[..] == [1, 1] && value.norm() > 1e-6),
            "the stage must mix the tones for the solve to mean anything"
        );
    }
}

/// Quasi-periodic noise samples the generated EKV 2.6's thermal and flicker
/// noise at each point of its lattice; LEVEL=260 routes the MOSFET card to
/// it. The model carries no operator site (its generated
/// `HB_PERIODIC_SITES` is empty), so no carried operator enters the sampled
/// frames here. On the two-tone stage with noiseless resistors and the
/// second tone silent, the noise of V(d) at the DC line is periodic noise's
/// on harmonic balance's orbit within 1e-6 at each offset (measured
/// 3.5e-16). With both tones driven, an instance of multiplicity 2, whose M
/// the route passes as the engine's multiplicity, is two instances in
/// parallel within 1e-6 at every output and offset (measured 1.7e-16).
#[cfg(feature = "veriloga-model-ekv-va")]
#[test]
fn quasi_periodic_noise_samples_a_generated_models_noise() {
    let (f1, f2) = (100.0e6, 130.0e6);
    let analyses = format!(
        ".QPSS {f1} {f2} HARMS=(8,1)\n\
         .QPNOISE LIN 4 10k 370k OUTS=((V(d),(0,0)),(V(d),(1,0)),(V(d),(-1,1)))\n"
    );
    let stage = |second: f64, devices: &str| {
        two_tone_ekv(f1, f2, second, &analyses)
            .replace("RG g2 g 10k\n", "RG g2 g 10k noisy=0\n")
            .replace("RD vdd d 1k\n", "RD vdd d 1k noisy=0\n")
            .replace(
                "XM d g 0 0 ekv_va\n",
                &format!("{devices}.model nm nmos (level=260 kf=1e-24)\n"),
            )
    };
    let quiet = Netlist::parse(&stage(0.0, "M1 d g 0 0 nm\n")).expect("parse");
    let (quasi_periodic, sources) = qpnoise_spectra(&engine(), &quiet);
    for mechanism in ["thermal", "flicker"] {
        assert!(
            sources.iter().any(|name| {
                let name = name.to_ascii_lowercase();
                name.starts_with("m1:") && name.contains(mechanism)
            }),
            "the EKV's {mechanism} noise among {sources:?}"
        );
    }
    let periodic = periodic_noise_on_harmonic_balance(
        &quiet,
        f1,
        "d",
        &[10.0e3, 130.0e3, 250.0e3, 370.0e3],
        8,
    );
    let at_dc = quasi_periodic
        .iter()
        .step_by(3)
        .copied()
        .collect::<Vec<_>>();
    let gap = largest_relative_gap(&at_dc, &periodic);
    eprintln!("EKV QPNOISE at the DC line against PNOISE: gap {gap:.3e}");
    assert!(gap <= 1e-6, "QPNOISE {at_dc:?} against PNOISE {periodic:?}");

    let multiple = Netlist::parse(&stage(0.05, "M1 d g 0 0 nm m=2\n")).expect("parse");
    let pair = Netlist::parse(&stage(0.05, "M1 d g 0 0 nm\nM2 d g 0 0 nm\n")).expect("parse");
    let (multiple, _) = qpnoise_spectra(&engine(), &multiple);
    let (pair, _) = qpnoise_spectra(&engine(), &pair);
    let gap = largest_relative_gap(&multiple, &pair);
    eprintln!("EKV QPNOISE at m=2 against two instances: gap {gap:.3e}");
    assert!(
        gap <= 1e-6,
        "m=2 {multiple:?} against two instances {pair:?}"
    );
}

/// Quasi-periodic analysis carries PSP's non-quasi-static charges, each an
/// `idt` carried as an unknown of its own and tied at every lattice
/// frequency, and refuses after the solve an orbit in which one keeps a
/// mean. With the RF port's tone at zero amplitude the pumped stage's orbit
/// is harmonic balance's at the pump: each line (k, 0) of V(a) is half
/// harmonic k, the DC term the DC term, within 1e-6 of the fundamental.
#[cfg(feature = "veriloga-model-pspnqs102va")]
#[test]
fn quasi_periodic_analysis_carries_a_generated_models_integrals() {
    let deck = pumped_non_quasi_static_stage("PSPNQS102VA", 3)
        .replace("VRF rf 0 DC 0", "VRF rf 0 SIN(0 0 1.3meg)")
        .replace(".end\n", ".QPSS 1meg 1.3meg HARMS=(8,1)\n.end\n");
    let netlist = Netlist::parse(&deck).expect("parse");
    let point = run_qpss(&engine(), &netlist);
    let hb = engine()
        .run_hb(
            &netlist,
            HbConfig::new(1.0e6).with_harmonics(8).with_tolerance(1e-9),
        )
        .unwrap_or_else(|error| panic!("HB must run: {error}"));
    let harmonics = spectrum(&hb, "a");
    let scale = harmonics[1].norm();
    for (tuple, value) in qpss_lines(&point, "a") {
        let expected = match (tuple[0], tuple[1]) {
            (0, 0) => harmonics[0],
            (k, 0) if k > 0 => harmonics[k as usize] / 2.0,
            (k, 0) => harmonics[(-k) as usize].conj() / 2.0,
            _ => Complex64::new(0.0, 0.0),
        };
        assert!(
            (value - expected).norm() <= 1e-6 * scale,
            "V(a) at {tuple:?}: QPSS {value} against harmonic balance's {expected}"
        );
    }
}

/// The two-tone stage with the generated Mextram 504 (four terminals, its
/// default card) meets Xyce 7.10's multi-tone harmonic balance on the same
/// deck (`numfreq=9,9 intmodmax=8`) to its seven printed digits on the DC
/// term, the tones, the 0.3 MHz difference and IM3 at 0.7 MHz.
#[cfg(feature = "veriloga-model-bjt504va")]
#[test]
fn a_generated_mextram_reaches_xyces_quasi_periodic_orbit() {
    let netlist = Netlist::parse(
        "* two-tone Mextram amplifier
VCC vcc 0 5
V1 b1 0 SIN(0.78 10m 1MEG)
         V2 b1 b2 SIN(0 10m 1.3MEG)
RB b2 b 100
RC vcc c 2k
CC c 0 1p
Q1 c b 0 0 qm
         .model qm npn (level=504)
.QPSS 1MEG 1.3MEG HARMS=4
.end
",
    )
    .expect("parse");
    assert_oracle_lines(
        "Mextram's V(c)",
        &qpss_lines(&run_qpss(&dialect_engine(true), &netlist), "c"),
        &[
            ([0, 0], 4.4452494, 1e-6),
            ([1, 0], 9.6382763e-2, 1e-6),
            ([0, 1], 9.6374569e-2, 1e-6),
            ([-1, 1], 1.5667059e-2, 1e-6),
            ([2, -1], 1.0979210e-3, 1e-6),
        ],
    );
}

/// Quasi-periodic noise samples the generated Mextram 504 beside the `ddt`
/// of its noise node's voltage, which harmonic balance carries as an
/// operator site of its own: each point of the lattice reads that site's
/// row, and with KC=1 the noise node's current reaches the base through the
/// carried `ddt`, scaled by the noise transit time over the orbit. On a
/// two-tone stage pumped at 1 GHz with noiseless resistors, KC=1 changes the
/// noise of V(c) by at least 1e-3 (measured 7.2e-3); with the second tone
/// silent, the noise of V(c) at the DC line is periodic noise's on harmonic
/// balance's orbit within 1e-9 at each offset (measured 3.1e-13); and with
/// both tones driven, an instance of multiplicity 2 is two instances in
/// parallel within 1e-9 at every output and offset (measured 1.3e-13). The
/// site is zero over the orbit, as the noise node carries no large signal,
/// and the model's noise powers do not read it. The base-emitter branch's
/// two unlabelled flicker calls are one contributor, as `.NOISE` reports
/// them, and no contributor's name carries an ordinal.
#[cfg(feature = "veriloga-model-bjt504va")]
#[test]
fn quasi_periodic_noise_samples_a_generated_models_noise_beside_its_carried_derivative() {
    let (f1, f2) = (1.0e9, 1.3e9);
    let stage = |second: f64, kc: u8, devices: &str| {
        format!(
            "* two-tone Mextram stage\nVCC vcc 0 5\nV1 b1 0 SIN(0.78 10m {f1})\n\
             V2 b1 b2 SIN(0 {second} {f2})\nRB b2 b 100 noisy=0\nRC vcc c 2k noisy=0\n\
             {devices}.model qm mextram504 (kc={kc})\n.QPSS {f1} {f2} HARMS=(4,1)\n\
             .QPNOISE LIN 4 10k 370k OUTS=((V(c),(0,0)),(V(c),(1,0)),(V(c),(-1,1)))\n.end\n"
        )
    };
    let quiet = Netlist::parse(&stage(0.0, 1, "Q1 c b 0 0 qm\n")).expect("parse");
    let (quasi_periodic, sources) = qpnoise_spectra(&engine(), &quiet);
    // The noise node's own source; the base-emitter branch's two unlabelled
    // flicker calls under the one name `.NOISE` gives them.
    for (source, count) in [("q1:white_noi_gnd", 1), ("q1:flicker_b2_e1", 1)] {
        assert_eq!(
            sources
                .iter()
                .filter(|name| name.eq_ignore_ascii_case(source))
                .count(),
            count,
            "{source} among {sources:?}"
        );
    }
    assert!(
        !sources.iter().any(|name| name.contains('#')),
        "an ordinal among {sources:?}"
    );
    let uncorrelated = Netlist::parse(&stage(0.0, 0, "Q1 c b 0 0 qm\n")).expect("parse");
    let (uncorrelated, _) = qpnoise_spectra(&engine(), &uncorrelated);
    let correlation = largest_relative_gap(&quasi_periodic, &uncorrelated);
    eprintln!("Mextram QPNOISE at KC=1 against KC=0: gap {correlation:.3e}");
    assert!(
        correlation >= 1e-3,
        "KC=1 {quasi_periodic:?} against KC=0 {uncorrelated:?}"
    );

    let periodic = periodic_noise_on_harmonic_balance(
        &quiet,
        f1,
        "c",
        &[10.0e3, 130.0e3, 250.0e3, 370.0e3],
        4,
    );
    let at_dc = quasi_periodic
        .iter()
        .step_by(3)
        .copied()
        .collect::<Vec<_>>();
    let gap = largest_relative_gap(&at_dc, &periodic);
    eprintln!("Mextram QPNOISE at the DC line against PNOISE: gap {gap:.3e}");
    assert!(gap <= 1e-9, "QPNOISE {at_dc:?} against PNOISE {periodic:?}");

    let multiple = Netlist::parse(&stage(0.01, 1, "Q1 c b 0 0 qm m=2\n")).expect("parse");
    let pair = Netlist::parse(&stage(0.01, 1, "Q1 c b 0 0 qm\nQ2 c b 0 0 qm\n")).expect("parse");
    let (multiple, _) = qpnoise_spectra(&engine(), &multiple);
    let (pair, _) = qpnoise_spectra(&engine(), &pair);
    let gap = largest_relative_gap(&multiple, &pair);
    eprintln!("Mextram QPNOISE at m=2 against two instances: gap {gap:.3e}");
    assert!(
        gap <= 1e-9,
        "m=2 {multiple:?} against two instances {pair:?}"
    );
}

/// On the two-tone stage's bare card, whose zero parasitic resistances VBIC
/// 1.3 holds at its 1 mOhm floor, the generated model converges and its
/// orbit in the Xyce dialect is its orbit in the default dialect: every line
/// of V(c) and V(b) within 1e-6 plus 1e-9 V.
#[cfg(feature = "veriloga-model-vbic13")]
#[test]
fn a_generated_vbic_on_its_bare_card_gives_the_same_quasi_periodic_spectrum_in_both_dialects() {
    let netlist = Netlist::parse(&two_tone_vbic("", "")).expect("parse");
    assert_same_lines_in_both_dialects(
        &run_qpss(&dialect_engine(true), &netlist),
        &run_qpss(&dialect_engine(false), &netlist),
    );
}
