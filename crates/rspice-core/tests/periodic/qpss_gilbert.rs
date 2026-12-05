//! The Gilbert cell mixer of tests/xyce/Netlists/HB/gilbert_cell_hb.cir as a
//! two-tone .QPSS: an LO at the deck's 50 mV and a 10 mV RF tone, with the
//! deck's PTF excess phase, which .HB and .QPSS carry as an exact delay.

use rspice_core::Complex64;
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::analysis::quasi_periodic::QuasiPeriodicGrid;
use rspice_core::engine::{Engine, QpssConfig, SimulationConfig, SimulationError};
use rspice_core::netlist::{AnalysisCommand, Netlist};

fn deck(rf: &str, analysis: &str) -> String {
    format!(
        "Gilbert cell mixer\n\
R5 1 2 100\nQ3 3 2 4 QB2T2222\nQ4 5 6 4 QB2T2222\nQ5 3 6 8 QB2T2222\nQ6 5 2 8 QB2T2222\n\
R6 2 1 100\nVLO 6 2 DC 0 SIN(0 0.05 1MEG)\nQ1 4 10 11 QB2T2222\nR1 11 12 10\nR2 12 13 10\n\
I1 12 0 DC 1.8mA\nQ2 8 15 13 QB2T2222\nR4 15 16 1500\nR3 16 10 1500\nV1 16 0 DC 1.8V\n\
V5 15 10 {rf}\nR7 5 17 1500\nR8 3 17 1500\nV3 17 0 DC 8V\nV2 1 0 DC 6V\n\
.MODEL QB2T2222 NPN(IS=3.136905E-14 BF=189 NF=0.9977664 VAF=29.7280913 IKF=0.7405619 \
ISE=8.49314E-15 NE=1.3186316 BR=38.9531224 NR=0.9833179 VAR=28.5119855 IKR=4.632395E-3 \
ISC=4.624043E-14 NC=1.225899 RB=2.0158781 IRB=0.0227681 RBM=0.9730261 RE=0.0501513 RC=0.6333 \
CJE=2.369655E-11 VJE=0.6884357 MJE=0.3054743 TF=5.3E-10 XTF=48.5321578 VTF=5.3020062 ITF=1.1 \
PTF=14.6099207 CJC=8.602583E-12 VJC=0.4708887 MJC=0.3063885 XCJC=1 TR=74E-9 CJS=1e-12 VJS=.75 MJS=0 \
XTB=0.87435 EG=1.11 XTI=5.825 KF=0 AF=1 FC=0.5)\n{analysis}\n.end\n"
    )
}

fn run_qpss(
    rf: &str,
    card: &str,
) -> Result<rspice_core::engine::QpssOperatingPoint, SimulationError> {
    let netlist = Netlist::parse(&deck(rf, card)).expect("deck parses");
    let card = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Qpss(card) => Some(card.clone()),
            _ => None,
        })
        .expect("a .QPSS card");
    let config = QpssConfig::from_qpss_card(&card).expect("card configures");
    Engine::new(SimulationConfig::default()).run_qpss_with_abort(&netlist, config, &NoAbort)
}

fn node_row(names: &[String], node: &str) -> usize {
    names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} in {names:?}"))
}

/// From the default start, the DC operating point, the mixer's QPSS
/// converges and mixes: the IF at fLO - fRF carries the product of the tones.
#[test]
fn the_gilbert_mixer_qpss_converges_from_its_default_start() {
    let point = run_qpss(
        "DC 0 SIN(0 10m 0.9MEG)",
        ".QPSS 1MEG 0.9MEG HARMS=(3,1) POINTS=(8,4) SOLVER=DIRECT",
    )
    .expect("the Gilbert QPSS converges from the DC operating point");
    assert!(point.normalized_residual() <= 1.0);
    let grid = QuasiPeriodicGrid::new_with_abort(
        point.resolved_grid_config().unwrap(),
        &rspice_core::ResourceLimits::default(),
        &NoAbort,
    )
    .unwrap();
    let names = point.node_names();
    let (p, n) = (node_row(names, "5"), node_row(names, "3"));
    let output = |tuple: [i32; 2]| -> Complex64 {
        let bin = grid.index_of(&tuple).unwrap();
        point.spectra()[p][bin] - point.spectra()[n][bin]
    };
    // The differential output's IF and RF+LO sidebands are both present
    // and far above the solve's resolution.
    assert!(output([1, -1]).norm() > 1e-4, "{:?}", output([1, -1]));
    assert!(output([1, 1]).norm() > 1e-4, "{:?}", output([1, 1]));
}

/// With the RF tone at zero, the QPSS is the LO's periodic steady state:
/// on .HB's own grid (8 samples for 3 harmonics) and with both solves
/// tightened, every shared harmonic agrees with .HB to 5e-9 relative. The
/// largest difference, 2.1e-9 at v(5) harmonic 2 (6e-10 without the PTF),
/// does not move when either solve is tightened to 1e-12, so it lies in the
/// two discretizations, not in convergence. A
/// harmonic five decades below its node's 6.7 V bias is resolved only to the
/// double-precision floor of that node's waveform, so each comparison also
/// allows 32 ulp of the node's largest coefficient.
#[test]
fn the_gilbert_mixer_lo_only_qpss_matches_harmonic_balance() {
    let point = run_qpss(
        "DC 0 SIN(0 0 0.9MEG)",
        ".QPSS 1MEG 0.9MEG HARMS=(3,1) POINTS=(8,4) SOLVER=DIRECT RELTOL=1e-10",
    )
    .expect("the LO-only QPSS converges");
    let grid = QuasiPeriodicGrid::new_with_abort(
        point.resolved_grid_config().unwrap(),
        &rspice_core::ResourceLimits::default(),
        &NoAbort,
    )
    .unwrap();
    let netlist = Netlist::parse(&deck("DC 0", "")).expect("deck parses");
    let mut config = HbConfig::new(1.0e6).with_harmonics(3);
    config.tolerance = 1e-10;
    let hb = Engine::new(SimulationConfig::default())
        .run_hb(&netlist, config)
        .expect("HB converges");
    assert!(hb.converged);
    for node in ["5", "3", "4", "8"] {
        let row = node_row(point.node_names(), node);
        let reference = hb
            .result
            .spectral_voltages
            .iter()
            .find(|voltage| voltage.node_name.eq_ignore_ascii_case(node))
            .expect("HB node");
        let floor = 32.0
            * f64::EPSILON
            * reference
                .coefficients
                .iter()
                .map(|value| value.norm())
                .fold(0.0, f64::max);
        for (k, expected) in reference.coefficients.iter().enumerate() {
            // QPSS keeps full signed coefficients; HB keeps peak phasors.
            let scale = if k == 0 { 1.0 } else { 2.0 };
            let actual = point.spectra()[row][grid.index_of(&[k as i32, 0]).unwrap()] * scale;
            let error = (actual - expected).norm();
            assert!(
                error <= 5e-9 * expected.norm() + floor,
                "v({node}) harmonic {k}: QPSS {actual:?} HB {expected:?} relative {:e}",
                error / expected.norm()
            );
        }
    }
}

/// A QPAC drive's Krylov solve stops once its equilibrated residual's
/// 2-norm is below the linear tolerance relative to the 1 V drive, which
/// lets it leave over 1e-12 A on KCL rows of undriven sidebands, where each
/// equation is accepted at 1e-12 A. The solve is corrected by its actual
/// residual until every equation meets its own tolerance, and its response
/// agrees with the direct solve's.
#[test]
fn the_gilbert_mixer_qpac_on_krylov_meets_every_equation_and_agrees_with_direct() {
    let netlist = Netlist::parse(&deck(
        "DC 0 SIN(0 10m 0.9MEG)",
        ".QPSS 1MEG 0.9MEG HARMS=(3,1) POINTS=(8,4) SOLVER=DIRECT\n\
         .QPAC LIN 2 1k 10k SOURCE=V5 OUT=V(5,3) INLATTICE=(0,1) OUTLATTICE=(-1,1) SOLVER=KRYLOV",
    ))
    .expect("deck parses");
    let qpss = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Qpss(card) => Some(card.clone()),
            _ => None,
        })
        .expect("a .QPSS card");
    let mut qpac = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Qpac(card) => Some(card.as_ref().clone()),
            _ => None,
        })
        .expect("a .QPAC card");
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_qpss_with_abort(
            &netlist,
            QpssConfig::from_qpss_card(&qpss).expect("card configures"),
            &NoAbort,
        )
        .expect("the Gilbert QPSS converges");
    let krylov = engine
        .run_qpac_card_from_qpss_with_abort(&netlist, &qpac, &point, &NoAbort)
        .expect("the Krylov QPAC meets every equation's tolerance");
    qpac.linear_solver = Some("DIRECT".into());
    let direct = engine
        .run_qpac_card_from_qpss_with_abort(&netlist, &qpac, &point, &NoAbort)
        .expect("the direct QPAC solves");
    for (krylov, direct) in krylov.unit_solutions.iter().zip(&direct.unit_solutions) {
        assert!(krylov.normalized_residual <= 1.0);
        let largest = direct
            .spectra
            .iter()
            .flatten()
            .map(|value| value.norm())
            .fold(0.0, f64::max);
        let difference = krylov
            .spectra
            .iter()
            .flatten()
            .zip(direct.spectra.iter().flatten())
            .map(|(a, b)| (a - b).norm())
            .fold(0.0, f64::max);
        assert!(
            difference <= 1e-9 * largest,
            "offset {} Hz: Krylov differs from direct by {difference:e} of {largest:e}",
            krylov.offset_hz
        );
    }
}

/// From zero every junction is off, and the first Newton step moves Q3's
/// internal emitter by about 5e7 V, where its forward current overflows.
/// That trial is rejected and the step halved, as .HB's line search does;
/// no halving reaches a state the BJT can evaluate, so the solve reports a
/// convergence failure, not an invalid circuit.
#[test]
fn a_trial_the_bjt_cannot_evaluate_is_rejected_not_fatal() {
    let error = run_qpss(
        "DC 0 SIN(0 10m 0.9MEG)",
        ".QPSS 1MEG 0.9MEG HARMS=(1,1) POINTS=(3,3) SOLVER=DIRECT INIT=ZERO",
    )
    .expect_err("twenty halvings of that step still overflow the BJT");
    assert!(
        matches!(error, SimulationError::ConvergenceFailed(_)),
        "{error}"
    );
}
