//! A legacy Gummel-Poon BJT's PTF excess phase in .HB and .QPSS: the
//! forward transport current delayed by exactly TF*PTF*pi/180, as the
//! transient's default exact-delay operator delays it.

use num_complex::Complex64;
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::engine::{Engine, HbAnalysisResult, QpssConfig, SimulationConfig};
use rspice_core::netlist::{AnalysisCommand, Netlist};
use std::f64::consts::TAU;

/// A common-emitter stage driven hard enough to make harmonics. With `rc`
/// the model has collector resistance; without it the delayed transport
/// current reaches the collector lead directly.
fn stage(f0: f64, ptf: &str, rc: &str) -> Netlist {
    Netlist::parse(&format!(
        "GP delayed amplifier\nVCC vcc 0 5\nRL vcc out 1k\nQ1 out b e QM\nRE e 0 20\n\
         VB in 0 DC 0.8 SIN(0.8 60m {f0})\nRB in b 100\nCL out 0 0.2p\n\
         .model QM NPN(IS=1e-16 BF=100 BR=1 VAF=30 IKF=20m TF=1n CJE=0.5p CJC=.2p RB=20{rc}{ptf})\n\
         .options reltol=1e-9 abstol=1e-15 vntol=1e-12\n.end\n"
    ))
    .expect("stage deck parses")
}

fn steady_state(netlist: &Netlist, f0: f64) -> HbAnalysisResult {
    Engine::default()
        .run_hb(
            netlist,
            HbConfig::new(f0).with_harmonics(16).with_tolerance(1e-10),
        )
        .expect("harmonic balance converges")
}

fn spectrum<'a>(hb: &'a HbAnalysisResult, node: &str) -> &'a [Complex64] {
    &hb.result
        .spectral_voltages
        .iter()
        .find(|row| row.node_name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("HB has node {node}"))
        .coefficients
}

fn lead<'a>(hb: &'a HbAnalysisResult, probe: &str) -> &'a [Complex64] {
    &hb.device_currents
        .iter()
        .find(|row| row.probe.eq_ignore_ascii_case(probe))
        .unwrap_or_else(|| panic!("HB has current {probe}"))
        .coefficients
}

/// HB keeps the DC term and peak phasors: x(t) = sum Re(c_k exp(jk w0 t)).
fn at(coefficients: &[Complex64], f0: f64, time: f64) -> f64 {
    coefficients
        .iter()
        .enumerate()
        .map(|(k, c)| (c * Complex64::from_polar(1.0, TAU * f0 * k as f64 * time)).re)
        .sum()
}

/// The largest gap between the HB output and the transient's over the last
/// of `periods` periods, at the transient's own time points.
fn transient_gap(
    netlist: &Netlist,
    hb: &HbAnalysisResult,
    f0: f64,
    periods: f64,
    steps_per_period: f64,
) -> f64 {
    let period = f0.recip();
    let tstop = periods * period;
    let tran = Engine::default()
        .run_tran(netlist, tstop, period / steps_per_period)
        .expect("the transient runs");
    let wave = tran.try_voltage_waveform_named("out").unwrap();
    let coefficients = spectrum(hb, "out");
    tran.time
        .iter()
        .zip(wave)
        .filter(|(time, _)| **time >= tstop - period)
        .map(|(&time, &value)| (value - at(coefficients, f0, time)).abs())
        .fold(0.0, f64::max)
}

/// The transient delays the whole nonlinear forward current by TF*PTF*pi/180
/// on its own time grid; HB delays each harmonic by its phase. Their steady
/// states agree to 1e-5 of the fundamental, both for a delay of a twentieth
/// of a period (measured 2.2e-7) and for one longer than the period, where
/// each harmonic's phase wraps (measured 2.5e-6). At 1 GHz the transient
/// runs 50 periods: after 20 it is still settling, 5e-3 away. Leaving the
/// delay out moves the output by far more than either gap.
#[test]
fn hb_carries_the_ptf_delay_the_transient_carries() {
    for (f0, ptf, periods, steps) in [
        (1.0e8, " PTF=30", 20.0, 2000.0),
        (1.0e9, " PTF=90", 50.0, 500.0),
    ] {
        let delayed = stage(f0, ptf, " RC=2");
        let hb = steady_state(&delayed, f0);
        let amplitude = spectrum(&hb, "out")[1].norm();
        let gap = transient_gap(&delayed, &hb, f0, periods, steps);
        assert!(
            gap <= 1e-5 * amplitude,
            "f0={f0:e}{ptf}: HB and the transient differ by {gap:e} V on {amplitude:e} V"
        );
        let undelayed = steady_state(&stage(f0, "", " RC=2"), f0);
        let effect = spectrum(&hb, "out")
            .iter()
            .zip(spectrum(&undelayed, "out"))
            .map(|(with, without)| (with - without).norm())
            .fold(0.0, f64::max);
        assert!(
            effect >= 20.0 * gap,
            "f0={f0:e}{ptf}: the delay moves the output by {effect:e} V, the oracle resolves {gap:e} V"
        );
    }
}

/// Without collector or emitter resistance the delayed part of the forward
/// current, I_F(t - tau) - I_F(t), flows straight into the collector and out
/// of the emitter lead, so the published collector current is the load's
/// current harmonic by harmonic and the three leads still sum to zero.
#[test]
fn the_delayed_transport_current_reaches_the_leads() {
    for (f0, ptf) in [(1.0e8, " PTF=30"), (1.0e9, " PTF=90")] {
        let hb = steady_state(&stage(f0, ptf, ""), f0);
        let (ic, ib, ie) = (
            lead(&hb, "@Q1[ic]"),
            lead(&hb, "@Q1[ib]"),
            lead(&hb, "@Q1[ie]"),
        );
        let (vcc, out) = (spectrum(&hb, "vcc"), spectrum(&hb, "out"));
        let (bias, swing) = (ic[0].norm(), ic[1].norm());
        for k in 0..ic.len() {
            let load = (vcc[k] - out[k]) / 1.0e3
                - Complex64::new(0.0, TAU * f0 * k as f64 * 0.2e-12) * out[k];
            assert!(
                (ic[k] - load).norm() <= 1e-9 * swing,
                "f0={f0:e} harmonic {k}: Ic {} load {load}",
                ic[k]
            );
            let sum = (ic[k] + ib[k] + ie[k]).norm();
            assert!(
                sum <= 1e-8 * bias,
                "f0={f0:e} harmonic {k}: leads sum to {sum:e}"
            );
        }
    }
}

/// At rest a GP stage's periodic noise is its stationary noise. With
/// constant base charge (no VAF, VAR, IKF or IKR) the exact delay HB carries
/// and the rotation of dIc/dVbe that .NOISE inherits from .AC are one
/// transfer, so the two noise densities agree.
#[test]
fn pnoise_at_rest_with_ptf_is_the_stationary_noise() {
    let netlist = Netlist::parse(
        "GP noise at rest\nvcc vcc 0 dc 5\nvb in 0 dc 0.78 sin(0.78 0 1meg)\n\
         rb in b 200\nq1 out b 0 qm\nrl vcc out 2k\ncl out 0 1p\n\
         .model qm npn(IS=1e-16 BF=100 BR=2 TF=1n CJE=1p CJC=.5p RB=50 RC=5 RE=2 KF=1e-14 PTF=40)\n\
         .options reltol=1e-10 vntol=1e-12 abstol=1e-15\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let offsets = [1e3, 1e6, 3e7];
    let noise = engine
        .run_noise_named_with_input_source_and_abort(
            &netlist, "out", None, "vb", &offsets, 300.15, &NoAbort,
        )
        .unwrap();
    let hb = engine
        .run_hb(
            &netlist,
            HbConfig::new(1.0e6).with_harmonics(8).with_tolerance(1e-10),
        )
        .unwrap();
    let periodic = engine
        .run_pnoise_from_hb_with_abort(
            &netlist,
            &offsets,
            "out",
            None,
            Some("vb"),
            0,
            &hb.operating_point,
            &NoAbort,
        )
        .unwrap();
    for (i, point) in noise.iter().enumerate() {
        let ratio = periodic.output_noise[i] / point.output_noise_density;
        assert!(
            (ratio - 1.0).abs() <= 1e-8,
            "f={:e}: PNoise {:e} .NOISE {:e}",
            offsets[i],
            periodic.output_noise[i],
            point.output_noise_density
        );
    }
}

/// The Gilbert cell of tests/xyce/Netlists/HB/gilbert_cell_hb.cir, PTF
/// included, against Xyce's own HB spectrum of the deck. At 10 kHz the
/// 0.135 ns delay turns the 20th harmonic by 1.7e-4 rad, so this shows the
/// deck as authored runs and agrees, to 3.5e-5 of the output's largest
/// coefficient, more than it shows the delay.
#[test]
fn the_gilbert_mixer_hb_with_its_ptf_matches_xyce() {
    let netlist = Netlist::parse(&gilbert_deck()).expect("Gilbert deck parses");
    let hb = Engine::new(SimulationConfig::default())
        .run_hb(&netlist, HbConfig::new(1.0e4).with_harmonics(20))
        .expect("the Gilbert HB converges with PTF");
    assert!(hb.converged);
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/xyce/OutputData/HB/gilbert_cell_hb.cir.HB.FD.prn");
    let text = std::fs::read_to_string(path).expect("Xyce Gilbert HB spectrum");
    // Index, FREQ, then Re/Im of V(6,2), V(15,10), V(5,3) as two-sided
    // coefficients.
    let rows: Vec<Vec<f64>> = text
        .lines()
        .skip(1)
        .filter_map(|line| {
            let values: Vec<f64> = line
                .split_whitespace()
                .filter_map(|value| value.parse().ok())
                .collect();
            (values.len() == 8).then_some(values)
        })
        .collect();
    for (pos, neg, column) in [("6", "2", 2), ("15", "10", 4), ("5", "3", 6)] {
        let (p, n) = (spectrum(&hb, pos), spectrum(&hb, neg));
        let xyce = |k: usize| {
            let row = rows
                .iter()
                .find(|row| (row[1] - 1.0e4 * k as f64).abs() < 1.0)
                .expect("Xyce row");
            let value = Complex64::new(row[column], row[column + 1]);
            if k == 0 { value } else { 2.0 * value }
        };
        let scale = (0..=20).map(|k| xyce(k).norm()).fold(0.0, f64::max);
        for k in 0..=20 {
            let error = (p[k] - n[k] - xyce(k)).norm();
            assert!(
                error <= 1e-4 * scale,
                "V({pos},{neg}) harmonic {k}: RSpice {} Xyce {}",
                p[k] - n[k],
                xyce(k)
            );
        }
    }
}

fn gilbert_deck() -> String {
    "Gilbert cell mixer\n\
R5 1 2 100\nQ3 3 2 4 QB2T2222\nQ4 5 6 4 QB2T2222\nQ5 3 6 8 QB2T2222\nQ6 5 2 8 QB2T2222\n\
R6 2 1 100\nVLO 6 2 DC .05V\nQ1 4 10 11 QB2T2222\nR1 11 12 10\nR2 12 13 10\n\
I1 12 0 DC 1.8mA\nQ2 8 15 13 QB2T2222\nR4 15 16 1500\nR3 16 10 1500\nV1 16 0 DC 1.8V\n\
V5 15 10 DC 0 sin(0 .05V 1e4 0 0)\nR7 5 17 1500\nR8 3 17 1500\nV3 17 0 DC 8V\nV2 1 0 DC 6V\n\
.MODEL QB2T2222 NPN(IS=3.136905E-14 BF=189 NF=0.9977664 VAF=29.7280913 IKF=0.7405619 \
ISE=8.49314E-15 NE=1.3186316 BR=38.9531224 NR=0.9833179 VAR=28.5119855 IKR=4.632395E-3 \
ISC=4.624043E-14 NC=1.225899 RB=2.0158781 IRB=0.0227681 RBM=0.9730261 RE=0.0501513 RC=0.6333 \
CJE=2.369655E-11 VJE=0.6884357 MJE=0.3054743 TF=5.3E-10 XTF=48.5321578 VTF=5.3020062 ITF=1.1 \
PTF=14.6099207 CJC=8.602583E-12 VJC=0.4708887 MJC=0.3063885 XCJC=1 TR=74E-9 CJS=1e-12 \
VJS=.75 MJS=0 XTB=0.87435 EG=1.11 XTI=5.825 KF=0 AF=1 FC=0.5)\n.end\n"
        .to_string()
}

/// A negative PTF asks for an acausal delay. HB and QPSS refuse it with the
/// transient's words.
#[test]
fn hb_and_qpss_refuse_a_negative_ptf_as_the_transient_does() {
    let deck = |analysis: &str| {
        Netlist::parse(&format!(
            "acausal GP\nVB b 0 DC 0.7 SIN(0.7 10m 1meg)\nVC c 0 5\nQ1 c b 0 qm\n\
             .model qm npn(level=1 is=1e-16 bf=100 tf=1n ptf=-10)\n{analysis}\n.end\n"
        ))
        .unwrap()
    };
    let engine = Engine::default();
    let hb = engine
        .run_hb(&deck(""), HbConfig::new(1.0e6).with_harmonics(4))
        .expect_err("HB refuses an acausal delay")
        .to_string();
    let qpss_deck = deck(".QPSS 1MEG 0.9MEG HARMS=(2,1) POINTS=(5,3)");
    let card = qpss_deck
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Qpss(card) => Some(card.clone()),
            _ => None,
        })
        .unwrap();
    let qpss = engine
        .run_qpss_with_abort(
            &qpss_deck,
            QpssConfig::from_qpss_card(&card).unwrap(),
            &NoAbort,
        )
        .expect_err("QPSS refuses an acausal delay")
        .to_string();
    let tran = engine
        .run_tran(&deck(""), 1e-6, 1e-8)
        .expect_err("the transient refuses an acausal delay")
        .to_string();
    for message in [&hb, &qpss, &tran] {
        assert!(
            message.contains(
                "BJT 'Q1': GP PTF and nominal TF must define a finite, nonnegative causal delay"
            ),
            "{message}"
        );
    }
}
