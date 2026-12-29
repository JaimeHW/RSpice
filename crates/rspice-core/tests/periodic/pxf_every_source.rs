//! The every-source form of `.PXF` on a harmonic-balance steady state, held to
//! what it must equal: periodic AC driven from each source in turn, on the
//! dense solve and on the matrix-free one; ordinary AC when nothing pumps the
//! steady state; the closed-form conversion of a multiplier, a square-law
//! transconductor and a switch; and its own sweep re-indexed relative to a
//! harmonic. Then the decks and cards it refuses, each with what to change.

use num_complex::Complex64;
use rspice_core::ResourceLimits;
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::ac::AcResult;
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::analysis::hbxf::{HbxfFrequencyAxis, HbxfQuantity, HbxfResult};
use rspice_core::analysis::pac::{PacConfig, PacResult, PacSweepType};
use rspice_core::engine::{Engine, HbAnalysisResult, SimulationError};
use rspice_core::execution::DeckPlan;
use rspice_core::netlist::{AnalysisCommand, HbxfCard, HbxfOutput, Netlist};
use std::f64::consts::PI;

const F0: f64 = 1.0e6;

/// Tight enough that neither operating point's own convergence shows.
const TIGHT: &str = ".options reltol=1e-10 vntol=1e-12 abstol=1e-15\n";

/// The tolerances every card here states, so that the every-source solve and
/// the periodic AC it is checked against widen their windows alike.
const CARD_TOLERANCES: &str = "reltol=1e-10 abstol=1e-15";

fn deck(body: &str) -> Netlist {
    Netlist::parse(&format!("{body}{TIGHT}.end\n")).expect("deck parses")
}

fn card(netlist: &Netlist) -> HbxfCard {
    netlist
        .analyses
        .iter()
        .rev()
        .find_map(|command| match command {
            AnalysisCommand::Hbxf(card) => Some(card.as_ref().clone()),
            _ => None,
        })
        .expect("the deck carries an every-source .PXF")
}

fn steady_state(netlist: &Netlist, harmonics: usize) -> HbAnalysisResult {
    solved_steady_state(netlist, HbConfig::new(F0).with_harmonics(harmonics))
}

fn solved_steady_state(netlist: &Netlist, config: HbConfig) -> HbAnalysisResult {
    Engine::default()
        .run_hb(netlist, config.with_tolerance(1e-10))
        .expect("harmonic balance solves")
}

fn every_source(
    netlist: &Netlist,
    carrier: &HbAnalysisResult,
    card: &HbxfCard,
) -> Result<HbxfResult, SimulationError> {
    Engine::default().run_hbxf_card_from_hb_with_abort(
        netlist,
        card,
        &carrier.operating_point,
        &NoAbort,
    )
}

fn solved(netlist: &Netlist, carrier: &HbAnalysisResult, card: &HbxfCard) -> HbxfResult {
    every_source(netlist, carrier, card).expect("every-source .PXF solves")
}

fn refusal(netlist: &Netlist, carrier: &HbAnalysisResult, card: &HbxfCard) -> String {
    match every_source(netlist, carrier, card).expect_err("the card is refused") {
        SimulationError::Circuit(message) => message,
        other => panic!("a circuit refusal, got {other:?}"),
    }
}

fn source_index(result: &HbxfResult, name: &str) -> usize {
    result
        .sources
        .iter()
        .position(|source| source.name.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("no source {name} in {:?}", result.sources))
}

fn sideband_index(result: &HbxfResult, sideband: i32) -> usize {
    result
        .sidebands
        .iter()
        .position(|&reported| reported == sideband)
        .unwrap_or_else(|| panic!("sideband {sideband} not in {:?}", result.sidebands))
}

fn transfer(result: &HbxfResult, point: usize, source: &str, sideband: i32) -> Complex64 {
    result
        .transfer(
            point,
            source_index(result, source),
            sideband_index(result, sideband),
        )
        .expect("transfer is reported")
}

//=============================================================================
// Against periodic AC driven from each source in turn
//=============================================================================

/// A diode mixer with a bias current, a zero-volt probe in series with its
/// load and a reference node, so the output can be read as a node voltage, a
/// differential voltage and a current, and every source kind is driven.
const DIODE_MIXER: &str = "* diode mixer\nvlo lo 0 sin(0.6 0.1 1meg)\nvrf in lo dc 0\n\
     ib 0 a dc 10u\nrs in a 100\nd1 a out dm\nvp out x dc 0\nrl x 0 1k\n\
     cl out ref 100p\nrr ref 0 50\n.model dm d(is=1e-14 cjo=1p)\n";

/// A hard-switching MOS mixer, whose pump stays above tolerance at every
/// harmonic the steady state holds, with the same additions.
pub(crate) const MOS_SWITCHING_MIXER: &str = "* MOS switching mixer\nvlo lo 0 sin(0.6 0.6 1meg)\n\
     vrf rf 0 dc 0\nrs rf s 50\nib 0 s dc 1u\nm1 out lo s 0 nm w=10u l=1u\nvp out x dc 0\n\
     rl x 0 1k\ncl out ref 10p\nrr ref 0 50\n\
     .model nm nmos level=1 vto=0.5 kp=100u lambda=0.02 cgso=1e-10 cgdo=1e-10\n";

const MAX_SIDEBAND: i32 = 3;

/// Periodic AC from one source on the same sweep, window and tolerances,
/// read at one node or node pair.
fn forward(
    netlist: &Netlist,
    carrier: &HbAnalysisResult,
    source: &str,
    node: &str,
    reference: Option<&str>,
) -> PacResult {
    let mut config = PacConfig::new()
        .with_fundamental(F0)
        .with_sweep(0.13 * F0, 0.37 * F0, 3)
        .with_sweep_type(PacSweepType::Linear)
        .with_sidebands(-MAX_SIDEBAND, MAX_SIDEBAND)
        .with_input_source(source)
        .with_output_node(node)
        .with_tolerances(1e-10, 1e-15);
    if let Some(reference) = reference {
        config = config.with_output_ref(reference);
    }
    Engine::default()
        .run_pac_from_hb_with_abort(netlist, config, &carrier.operating_point, &NoAbort)
        .expect("periodic AC on the harmonic-balance steady state")
        .result
}

/// The worst disagreement, relative to each source's largest transfer, of
/// every source at every sideband and sweep point between the transposed
/// solve and periodic AC driven from that source: the output at sideband 0
/// from an input at sideband k is periodic AC's `H[0, k]`. Both solves run
/// on the path the steady state's configuration picks; sixteen harmonics keep
/// either mixer's lifted system below the size that picks the matrix-free
/// one by itself, so `krylov` alone decides.
fn worst_against_forward(mixer: &str, krylov: bool) -> f64 {
    let netlist = deck(&format!(
        "{mixer}.pxf lin 3 1.3e5 3.7e5 out=v(out) sources=all maxsideband={MAX_SIDEBAND} \
         {CARD_TOLERANCES}\n"
    ));
    let mut config = HbConfig::new(F0).with_harmonics(16).with_verbose(true);
    config.use_krylov = krylov;
    let carrier = solved_steady_state(&netlist, config);
    let authored = card(&netlist);
    // Each output is read off the forward solve the same way: a node, a node
    // pair, and the probe's current as its load's voltage over 1k.
    let outputs = [
        (
            HbxfOutput::Voltage {
                node: "OUT".into(),
                reference: None,
            },
            "out",
            None,
            1.0,
        ),
        (
            HbxfOutput::Voltage {
                node: "OUT".into(),
                reference: Some("REF".into()),
            },
            "out",
            Some("ref"),
            1.0,
        ),
        (
            HbxfOutput::Current {
                source: "VP".into(),
            },
            "x",
            None,
            1.0e-3,
        ),
    ];
    let mut worst = 0.0_f64;
    for (output, node, reference, scale_to_output) in outputs {
        let card = HbxfCard {
            output: output.clone(),
            ..authored.clone()
        };
        let (result, lines) = rspice_core_log_capture(|| solved(&netlist, &carrier, &card));
        let uncertified: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("was not certified") || line.contains("uncertified"))
            .collect();
        assert!(
            uncertified.is_empty(),
            "{output:?}: a matrix-free solve fell back: {uncertified:?}"
        );
        assert_eq!(
            lines
                .iter()
                .any(|line| line.starts_with("Periodic matrix-free adjoint:")),
            krylov,
            "the transposed solve took the {} path: {lines:?}",
            if krylov { "matrix-free" } else { "dense" }
        );
        assert_eq!(
            result.sidebands,
            (-MAX_SIDEBAND..=MAX_SIDEBAND).collect::<Vec<_>>()
        );
        assert_eq!(
            result
                .sources
                .iter()
                .map(|source| source.name.as_str())
                .collect::<Vec<_>>(),
            ["IB", "VLO", "VP", "VRF"],
            "every independent source, in name order"
        );
        for (source_at, source) in result.sources.iter().enumerate() {
            let pac = forward(&netlist, &carrier, &source.name, node, reference);
            assert_eq!(pac.frequencies, result.output_frequencies_hz);
            let expected = |point: usize, sideband: i32| {
                pac.conversion_matrix.get(point, 0, sideband).unwrap() * scale_to_output
            };
            let largest = (0..pac.frequencies.len())
                .flat_map(|point| result.sidebands.iter().map(move |&k| (point, k)))
                .map(|(point, k)| expected(point, k).norm())
                .fold(0.0, f64::max);
            assert!(largest > 0.0, "{} reaches the output", source.name);
            for point in 0..pac.frequencies.len() {
                for (at, &sideband) in result.sidebands.iter().enumerate() {
                    let adjoint = result.transfer(point, source_at, at).unwrap();
                    let error = (adjoint - expected(point, sideband)).norm() / largest;
                    assert!(
                        error <= 1e-9,
                        "{output:?} from {} at sideband {sideband}, point {point}: transposed \
                         {adjoint}, periodic AC {}, relative error {error:e}",
                        source.name,
                        expected(point, sideband)
                    );
                    worst = worst.max(error);
                }
            }
        }
    }
    worst
}

/// The log lines the closure produces, at debug level and above.
fn rspice_core_log_capture<T>(body: impl FnOnce() -> T) -> (T, Vec<String>) {
    crate::log_capture::lines_logged(log::LevelFilter::Debug, body)
}

#[test]
fn every_source_matches_periodic_ac_from_each_source_on_the_dense_solve() {
    for (name, mixer) in [
        ("diode mixer", DIODE_MIXER),
        ("MOS switching mixer", MOS_SWITCHING_MIXER),
    ] {
        let worst = worst_against_forward(mixer, false);
        println!("{name}, dense: worst adjoint-vs-forward error {worst:e}");
    }
}

#[test]
fn every_source_matches_periodic_ac_from_each_source_on_the_matrix_free_solve() {
    for (name, mixer) in [
        ("diode mixer", DIODE_MIXER),
        ("MOS switching mixer", MOS_SWITCHING_MIXER),
    ] {
        let worst = worst_against_forward(mixer, true);
        println!("{name}, matrix-free: worst adjoint-vs-forward error {worst:e}");
    }
}

/// Around a shooting steady state the transposed solve reads what periodic
/// AC around the same orbit reads from each source: the output at sideband
/// 0 from an input at sideband k is `H[0, k]` there too.
#[test]
fn every_source_around_a_shooting_steady_state_matches_periodic_ac_from_each_source() {
    // Both solves read the same orbit and widen their windows to the same
    // tolerances, so neither the orbit's accuracy nor the window's width shows
    // in their agreement; both are kept loose, which keeps the run short.
    let netlist = Netlist::parse(&format!(
        "{DIODE_MIXER}.pxf lin 3 1.3e5 3.7e5 out=v(out) sources=all maxsideband={MAX_SIDEBAND} \
         reltol=1e-6 abstol=1e-12\n.end\n"
    ))
    .expect("deck parses");
    let engine = Engine::default();
    let orbit = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            rspice_core::analysis::pss::PssConfig::new(F0).with_points_per_period(64),
            &NoAbort,
        )
        .expect("shooting solves");
    let result = engine
        .run_hbxf_card_from_pss_with_abort(&netlist, &card(&netlist), &orbit, &NoAbort)
        .expect("every-source .PXF solves around the orbit");
    assert_eq!(
        result.sidebands,
        (-MAX_SIDEBAND..=MAX_SIDEBAND).collect::<Vec<_>>()
    );
    for (source_at, source) in result.sources.iter().enumerate() {
        let config = PacConfig::new()
            .with_fundamental(F0)
            .with_sweep(0.13 * F0, 0.37 * F0, 3)
            .with_sweep_type(PacSweepType::Linear)
            .with_sidebands(-MAX_SIDEBAND, MAX_SIDEBAND)
            .with_input_source(&source.name)
            .with_output_node("out")
            .with_tolerances(1e-6, 1e-12);
        let pac = engine
            .run_pac_from_pss_with_abort(&netlist, config, &orbit, &NoAbort)
            .expect("periodic AC around the orbit")
            .result;
        assert_eq!(pac.frequencies, result.output_frequencies_hz);
        let expected =
            |point: usize, sideband: i32| pac.conversion_matrix.get(point, 0, sideband).unwrap();
        let largest = (0..pac.frequencies.len())
            .flat_map(|point| result.sidebands.iter().map(move |&k| (point, k)))
            .map(|(point, k)| expected(point, k).norm())
            .fold(0.0, f64::max);
        assert!(largest > 0.0, "{} reaches the output", source.name);
        for point in 0..pac.frequencies.len() {
            for (at, &sideband) in result.sidebands.iter().enumerate() {
                let adjoint = result.transfer(point, source_at, at).unwrap();
                let error = (adjoint - expected(point, sideband)).norm() / largest;
                assert!(
                    error <= 1e-9,
                    "from {} at sideband {sideband}, point {point}: transposed {adjoint}, \
                     periodic AC {}, relative error {error:e}",
                    source.name,
                    expected(point, sideband)
                );
            }
        }
    }
}

//=============================================================================
// With nothing pumped: ordinary AC
//=============================================================================

fn voltage(point: &AcResult, node: &str) -> Complex64 {
    let index = point
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("missing node {node:?} in {:?}", point.node_names));
    point.voltages[index]
}

/// A template with one `{name}` slot per source: blank for the steady state,
/// and `ac 1` on one source at a time for `.AC`.
fn driven(template: &str, sources: &[&str], driven: Option<&str>) -> Netlist {
    let mut body = template.to_owned();
    for source in sources {
        let value = if Some(*source) == driven { "ac 1" } else { "" };
        body = body.replace(&format!("{{{source}}}"), value);
    }
    deck(&body)
}

/// With its steady state at rest the circuit is time-invariant: each source
/// reaches the output only from sideband 0, with `.AC`'s transfer at the
/// output frequency, and from no other sideband.
fn assert_at_rest_is_ordinary_ac(template: &str, sources: &[&str], tolerance: f64) {
    let netlist = driven(
        &format!(
            "{template}.pxf lin 9 1e5 9e5 out=v(out) sources=all maxsideband=2 \
             {CARD_TOLERANCES}\n"
        ),
        sources,
        None,
    );
    let carrier = steady_state(&netlist, 8);
    let result = solved(&netlist, &carrier, &card(&netlist));
    assert_eq!(
        (result.solved_sideband_min, result.solved_sideband_max),
        (-2, 2),
        "nothing is pumped, so only the asked sidebands are solved"
    );
    let ordinary: Vec<Vec<Complex64>> = sources
        .iter()
        .map(|source| {
            Engine::default()
                .run_ac(
                    &driven(template, sources, Some(source)),
                    &result.output_frequencies_hz,
                )
                .expect("AC solves")
                .iter()
                .map(|point| voltage(point, "out"))
                .collect()
        })
        .collect();
    let overall = ordinary
        .iter()
        .flatten()
        .map(|value| value.norm())
        .fold(0.0, f64::max);
    for (source, expected) in sources.iter().zip(&ordinary) {
        let own = expected
            .iter()
            .map(|value| value.norm())
            .fold(0.0, f64::max);
        let scale = if own > 0.0 { own } else { overall };
        for (point, expected) in expected.iter().enumerate() {
            for &sideband in &result.sidebands {
                let actual = transfer(&result, point, source, sideband);
                if sideband == 0 {
                    assert!(
                        (actual - expected).norm() <= tolerance * scale,
                        "{source} at {:e} Hz: every-source {actual}, AC {expected}",
                        result.output_frequencies_hz[point]
                    );
                } else {
                    assert!(
                        actual.norm() <= 1e-12 * scale,
                        "a steady state at rest converts {source}'s sideband {sideband}: \
                         {actual}"
                    );
                }
            }
        }
    }
}

#[test]
fn differential_current_transfers_retain_the_branch_and_its_controls() {
    for (control, expected) in [
        ("", 0.5),
        ("E1 x 0 out 0 2\nRx x 0 1k", 0.5),
        ("D1 x 0 dm\nRx x 0 1k\n.model dm D IS=1e-14", 0.5),
        ("F1 out 0 R1 2e-18", -0.5),
    ] {
        let netlist = deck(&format!(
            "weak return\nI1 a out 0\nI2 out a 0\nR1 out a 1\nR2 a 0 1e18\nR3 out 0 1e18\n\
             {control}\n.pxf lin 2 1k 2k out=v(out) sources=all maxsideband=0\n"
        ));
        let result = solved(&netlist, &steady_state(&netlist, 2), &card(&netlist));
        // For CCCS gain k and equal returns H the response is
        // H(1-kH)/(1+(2+k)H), reversed with the drive.
        for point in 0..2 {
            for (source, sign) in [("I1", 1.0), ("I2", -1.0)] {
                let actual = transfer(&result, point, source, 0);
                assert!(
                    (actual - Complex64::new(expected * sign, 0.0)).norm() < 1e-12,
                    "{control} {source}: {actual}"
                );
            }
        }
    }
}

#[test]
fn at_rest_a_linear_circuit_reads_each_source_as_ordinary_ac() {
    assert_at_rest_is_ordinary_ac(
        "* RLC with a controlled stage, its steady state at rest\n\
         vlo lo 0 dc 0 {vlo} sin(0 0 1meg)\nrlo lo 0 1k\n\
         vin in 0 dc 0 {vin}\nr1 in a 1k\nl1 a b 100u\nc1 b 0 1n\niin 0 b dc 0 {iin}\n\
         e1 out 0 b 0 2\nrout out 0 10k\n",
        &["vin", "iin", "vlo"],
        1e-9,
    );
}

#[test]
fn at_rest_a_biased_diode_and_mos_stage_read_each_source_as_ordinary_ac() {
    assert_at_rest_is_ordinary_ac(
        "* forward-biased diode, its steady state at rest\n\
         vlo lo 0 dc 0.65 {vlo} sin(0.65 0 1meg)\nvrf in lo dc 0 {vrf}\n\
         ib 0 a dc 1u {ib}\nrs in a 100\nd1 a out dm\nrl out 0 1k\ncl out 0 1n\n\
         .model dm d(is=1e-14 cjo=2p rs=5)\n",
        &["vlo", "vrf", "ib"],
        1e-6,
    );
    assert_at_rest_is_ordinary_ac(
        "* common-source stage in saturation, its steady state at rest\n\
         vdd vdd 0 dc 3 {vdd}\nvlo g0 0 dc 1.2 {vlo} sin(1.2 0 1meg)\nvrf g g0 dc 0 {vrf}\n\
         m1 out g 0 0 nm w=10u l=1u\nrd vdd out 5k\ncd out 0 2p\n\
         .model nm nmos level=1 vto=0.6 kp=100u lambda=0.02 cgso=2e-10 cgdo=2e-10 \
         cbd=0.5p cbs=0.5p\n",
        &["vdd", "vlo", "vrf"],
        1e-6,
    );
}

//=============================================================================
// Closed forms
//=============================================================================

fn assert_closed_form(
    result: &HbxfResult,
    expected: impl Fn(&str, i32) -> Complex64,
    tolerance: f64,
    scale: f64,
) {
    for point in 0..result.output_frequencies_hz.len() {
        for source in &result.sources {
            for &sideband in &result.sidebands {
                let actual = transfer(result, point, &source.name, sideband);
                let expected = expected(&source.name, sideband);
                assert!(
                    (actual - expected).norm() <= tolerance * scale,
                    "{} at sideband {sideband}: {actual}, closed form {expected}",
                    source.name
                );
            }
        }
    }
}

/// `V(out) = K*V(lo)*V(rf)` with `V(lo) = A*sin(w0*t)`: the output at f
/// hears the RF input from `f + f0` as `-K*A/(2j)` and from `f - f0` as
/// `+K*A/(2j)`, and the LO input at f itself as `K*V(rf)`, and nothing else.
#[test]
fn an_ideal_multiplier_reads_each_source_in_closed_form() {
    let netlist = deck(&format!(
        "* ideal multiplier\nvlo lo 0 sin(0 0.5 1meg)\nvrf rf 0 dc 0.3\n\
         b1 out 0 v=2*v(lo)*v(rf)\nrl out 0 1k\n\
         .pxf lin 4 1e4 3e5 out=v(out) sources=all maxsideband=2 {CARD_TOLERANCES}\n"
    ));
    let carrier = steady_state(&netlist, 8);
    let result = solved(&netlist, &carrier, &card(&netlist));
    let upper = Complex64::new(2.0 * 0.5, 0.0) / Complex64::new(0.0, 2.0);
    assert_closed_form(
        &result,
        |source, sideband| match (source, sideband) {
            ("VRF", 1) => -upper,
            ("VRF", -1) => upper,
            ("VLO", 0) => Complex64::new(2.0 * 0.3, 0.0),
            _ => Complex64::new(0.0, 0.0),
        },
        1e-9,
        upper.norm(),
    );
}

fn check_multistage_conversion(network: &str, depth: i32, harmonics: usize, expected: f64) {
    let netlist = deck(&format!(
        "* multistage conversion\nvin rf 0 0\nvlo lo 0 sin(0 1 1meg)\n{network}\nrl out 0 50\n\
         .pxf lin 2 10k 20k out=v(out) sources=(vin) maxsideband={depth} {CARD_TOLERANCES}\n\
         .pxf lin 2 10k 20k out=v(out) input=vin inputsideband=0 outsideband=0 \
             maxsideband={depth} {CARD_TOLERANCES}\n"
    ));
    let carrier = steady_state(&netlist, harmonics);
    let every = solved(&netlist, &carrier, &card(&netlist));
    let Some(AnalysisCommand::Pxf(single)) = netlist.analyses.last() else {
        panic!("expected a scalar transfer card")
    };
    let engine = Engine::default();
    let scalar = engine
        .run_pxf_card_from_hb_with_abort(&netlist, single, &carrier.operating_point, &NoAbort)
        .unwrap();
    let forward = engine
        .run_pac_from_hb_with_abort(
            &netlist,
            PacConfig::from(single.as_ref()),
            &carrier.operating_point,
            &NoAbort,
        )
        .unwrap()
        .result;
    assert_eq!(every.sidebands, (-depth..=depth).collect::<Vec<_>>());
    assert!(every.solved_sideband_max - every.solved_sideband_min <= harmonics as i32);
    for evidence in [
        every.conversion_solve,
        scalar.conversion_solve,
        forward.conversion_solve,
    ] {
        let solve = evidence.expect("all spectral results record the actual solve");
        assert_eq!(solve.carrier_harmonics, harmonics);
        assert!(solve.sideband_min <= -depth && solve.sideband_max >= depth);
        assert!(solve.windows > 1 || 2 * depth == harmonics as i32);
        assert_eq!(
            solve.stop == rspice_core::analysis::pac::ConversionStop::CarrierLimit,
            solve.sideband_max - solve.sideband_min == harmonics as i32
        );
    }
    for point in 0..2 {
        for value in [
            transfer(&every, point, "vin", 0),
            scalar.points[point].transfer,
            forward.conversion_matrix.get(point, 0, 0).unwrap(),
        ] {
            assert!(
                (value - expected).norm() < 1e-9,
                "depth {depth}, point {point}, transfer {value}, expected {expected} for {network}"
            );
        }
    }
}

#[test]
fn multistage_conversion_includes_paths_that_leave_and_return_to_the_reported_bands() {
    // The DC coefficient of sin(t)^(2n) is C(2n,n) / 4^n.
    let mut chain = String::new();
    let mut input = "rf".to_string();
    for stage in 1..=8 {
        chain.push_str(&format!("b{stage} n{stage} 0 v=v({input})*v(lo)\n"));
        input = format!("n{stage}");
        let expected = match stage {
            4 => 3.0 / 8.0,
            6 => 5.0 / 16.0,
            8 => 35.0 / 128.0,
            _ => continue,
        };
        let network = format!("{chain}bout out 0 v=v({input})");
        for depth in [0, 1] {
            check_multistage_conversion(&network, depth, 10, expected);
        }
    }
    check_multistage_conversion(
        &format!("{chain}bout out 0 v=v(n8)-0.2734375*v(rf)"),
        0,
        10,
        0.0,
    );
}

#[test]
fn multistage_conversion_resolves_feedback_against_the_full_window_and_closed_form() {
    // The mean of 1 / (1 - a sin(t)) is 1 / sqrt(1 - a²).
    let feedback = "bmix mix 0 v=0.5*v(lo)*v(out)\nbout out 0 v=v(rf)+v(mix)";
    for depth in [0, 10] {
        check_multistage_conversion(feedback, depth, 20, 2.0 / 3.0_f64.sqrt());
    }
}

#[test]
fn scalar_pxf_drives_one_signed_column_per_offset_and_preserves_delay() {
    // A positive current drawn from the 1-ohm RF input gives -1 V. The
    // differential output is across the series resistor of the RC filter.
    let netlist = deck(
        "* signed scalar path\niin rf 0 0\nrin rf 0 1\nvlo lo 0 sin(0 1 1meg)\n\
         b1 mix 0 v=v(lo)*v(rf)\nrout mix out 1k\ncout out 0 100p\n\
         .pxf lin 5 10k 50k out=v(out,mix) input=iin inputsideband=-2 outsideband=-1 maxsideband=4\n",
    );
    let carrier = steady_state(&netlist, 8);
    let Some(AnalysisCommand::Pxf(card)) = netlist.analyses.last() else {
        panic!("expected a scalar transfer card")
    };
    let engine = Engine::default();
    let forward = engine
        .run_pac_from_hb_with_abort(
            &netlist,
            PacConfig::from(card.as_ref()),
            &carrier.operating_point,
            &NoAbort,
        )
        .unwrap()
        .result;
    for (input, output) in [(-2, -1), (2, 1), (0, -1), (0, 1)] {
        let mut card = card.as_ref().clone();
        card.input_sideband = input;
        card.output_sideband = output;
        let (scalar, log) = rspice_core_log_capture(|| {
            engine
                .run_pxf_card_from_hb_with_abort(
                    &netlist,
                    &card,
                    &carrier.operating_point,
                    &NoAbort,
                )
                .unwrap()
        });
        assert!(
            log.iter()
                .any(|line| line == "PXF solved 5 drive columns for 5 offsets"),
            "{log:?}"
        );
        assert_eq!(scalar.points.len(), 5);
        let mut reference = scalar.clone();
        for (i, point) in scalar.points.iter().enumerate() {
            assert_eq!((point.sideband_in, point.sideband_out), (input, output));
            assert_eq!(point.freq_in, forward.frequencies[i]);
            assert_eq!(point.freq_out, point.freq_in + f64::from(output) * F0);
            let h = Complex64::new(1.0, 2.0 * PI * point.freq_out * 1e-7).inv();
            let expected = Complex64::new(0.0, 0.5 * f64::from(output - input)) * (h - 1.0);
            assert!((point.transfer - expected).norm() < 1e-9);
            let matrix = forward.conversion_matrix.get(i, output, input).unwrap();
            assert!((point.transfer - matrix).norm() < 1e-12);
            reference.points[i].transfer = matrix;
        }
        assert_eq!(scalar.group_delay_curve(), reference.group_delay_curve());
    }
    let mut bad = card.as_ref().clone();
    bad.input_sideband = -5;
    let error = engine
        .run_pxf_card_from_hb_with_abort(&netlist, &bad, &carrier.operating_point, &NoAbort)
        .unwrap_err();
    assert!(error.to_string().contains("sideband -5"), "{error}");
}

/// A level-1 MOS held in saturation is an exact square law: through a drain
/// resistor R the gate hears sideband 0 as `-R*KP*(W/L)*(VB - VTO)` and
/// sidebands +1 and -1 as `+/- R*KP*(W/L)*A/(2j)`, the RF and LO sources
/// alike since both drive the gate; with no channel-length modulation the
/// supply reaches the drain through R alone. A pump that reaches one
/// harmonic widens the solve by one sideband on each side and no more.
#[test]
fn a_square_law_transconductor_reads_each_source_in_closed_form() {
    let netlist = deck(&format!(
        "* square-law transconductance mixer\nvdd vdd 0 dc 5\n\
         vlo g0 0 sin(1.5 0.3 1meg)\nvrf g g0 dc 0\n\
         m1 out g 0 0 nm w=10u l=1u\nrd vdd out 2k\n\
         .model nm nmos level=1 vto=0.7 kp=100u lambda=0\n\
         .pxf lin 4 1e4 3e5 out=v(out) sources=all maxsideband=2 {CARD_TOLERANCES}\n"
    ));
    let carrier = steady_state(&netlist, 8);
    let result = solved(&netlist, &carrier, &card(&netlist));
    assert_eq!(
        (result.solved_sideband_min, result.solved_sideband_max),
        (-3, 3)
    );
    let beta = 100e-6 * 10.0;
    let resistance = 2.0e3;
    let direct = Complex64::new(-resistance * beta * (1.5 - 0.7), 0.0);
    let pumped = Complex64::new(resistance * beta * 0.3, 0.0) / Complex64::new(0.0, 2.0);
    assert_closed_form(
        &result,
        |source, sideband| match (source, sideband) {
            ("VDD", 0) => Complex64::new(1.0, 0.0),
            ("VRF" | "VLO", 0) => direct,
            ("VRF" | "VLO", 1) => pumped,
            ("VRF" | "VLO", -1) => -pumped,
            _ => Complex64::new(0.0, 0.0),
        },
        1e-6,
        direct.norm(),
    );
}

/// A series switch toggled at 50% duty passes `A = Rload/(Rload + Ron)` half
/// the time: the output hears its input from `f +/- f0` as `A/pi` and from f
/// as `A/2`, more closely the more harmonics the steady state resolves, and a
/// switch's pump reaches every harmonic it holds, so the solve spans them all.
#[test]
fn a_switched_conductance_converges_to_its_square_wave_as_the_steady_state_resolves_more() {
    let netlist = deck(&format!(
        "* series chopper\nvlo ctl 0 sin(0 1 1meg)\nvrf rfin 0 dc 0\n\
         s1 rfin out ctl 0 swmod\nrload out 0 1k\ncload out 0 1f\n\
         .model swmod sw vt=0 ron=1 roff=1e9 smooth=1m\n\
         .pxf lin 1 1e4 1e4 out=v(out) sources=(vrf) sidebands=(-1,0,1) {CARD_TOLERANCES}\n"
    ));
    let errors = |harmonics: usize| {
        let carrier = steady_state(&netlist, harmonics);
        let result = solved(&netlist, &carrier, &card(&netlist));
        let half = i32::try_from(harmonics / 2).unwrap();
        assert_eq!(
            (result.solved_sideband_min, result.solved_sideband_max),
            (-half, half)
        );
        let a = 1000.0 / 1001.0;
        let up = transfer(&result, 0, "vrf", 1).norm();
        let down = transfer(&result, 0, "vrf", -1).norm();
        let direct = transfer(&result, 0, "vrf", 0).norm();
        (
            (up - a / PI).abs().max((down - a / PI).abs()) / (a / PI),
            (direct - a / 2.0).abs() / (a / 2.0),
        )
    };
    let (coarse_first, coarse_direct) = errors(6);
    let (first, direct) = errors(32);
    assert!(first < 0.01, "sidebands +/-1 within 1% of A/pi: {first:e}");
    assert!(direct < 0.08, "sideband 0 within 8% of A/2: {direct:e}");
    assert!(
        first < coarse_first / 3.0 && direct < coarse_direct / 2.0,
        "more harmonics converge: 6 gave {coarse_first:e}/{coarse_direct:e}, \
         32 gave {first:e}/{direct:e}"
    );
}

//=============================================================================
// The sweep and what it is stated against
//=============================================================================

const SOFT_DIODE_MIXER: &str = "* diode mixer\nvlo lo 0 sin(0.6 0.1 1meg)\nvrf in lo dc 0\n\
     rs in a 100\nd1 a out dm\nrl out 0 1k\ncl out 0 100p\n.model dm d(is=1e-14 cjo=1p)\n";

#[test]
fn a_relative_sweep_is_the_absolute_sweep_re_indexed_and_the_axis_changes_no_number() {
    let netlist = deck(SOFT_DIODE_MIXER);
    let carrier = steady_state(&netlist, 16);
    // A retained steady state answers only the deck it was solved on, so each
    // card is read off a deck of its own and run against the carrier's.
    let read = |line: &str| {
        let authored = deck(&format!("{SOFT_DIODE_MIXER}{line} {CARD_TOLERANCES}\n"));
        solved(&netlist, &carrier, &card(&authored))
    };
    for harmonic in [1_u32, 2] {
        let shift = f64::from(harmonic) * F0;
        let absolute = read(&format!(
            ".pxf lin 5 {} {} out=v(out) sources=all maxsideband=3",
            shift + 1.0e4,
            shift + 5.0e4
        ));
        let relative = read(&format!(
            ".pxf lin 5 1e4 5e4 out=v(out) sources=all maxsideband=3 sweeptype=relative \
             relharmnum={harmonic}"
        ));
        assert_eq!(relative.relative_harmonic, Some(harmonic));
        assert_eq!(absolute.relative_harmonic, None);
        assert_eq!(relative.swept_hz, [1.0e4, 2.0e4, 3.0e4, 4.0e4, 5.0e4]);
        for (a, r) in absolute
            .output_frequencies_hz
            .iter()
            .zip(&relative.output_frequencies_hz)
        {
            assert!((a - r).abs() <= 1e-12 * shift, "output {r} against {a}");
        }
        let scale = absolute
            .transfers
            .iter()
            .map(|value| value.norm())
            .fold(0.0, f64::max);
        for (a, r) in absolute.transfers.iter().zip(&relative.transfers) {
            assert!((a - r).norm() <= 1e-12 * scale, "{r} against {a}");
        }
    }
    let input = read(".pxf lin 3 1e4 3e4 out=v(out) sources=all maxsideband=2");
    let output = read(".pxf lin 3 1e4 3e4 out=v(out) sources=all maxsideband=2 freqaxis=out");
    assert_eq!(input.frequency_axis, HbxfFrequencyAxis::AbsoluteInput);
    assert_eq!(output.frequency_axis, HbxfFrequencyAxis::Output);
    assert_eq!(input.transfers, output.transfers);
}

#[test]
fn each_source_reports_in_the_unit_its_drive_and_the_output_give_it() {
    let netlist = deck(&format!(
        "{DIODE_MIXER}.pxf lin 2 1e4 2e4 out=i(vp) sources=(vrf,ib) sidebands=(-1,1) \
         {CARD_TOLERANCES}\n"
    ));
    let carrier = steady_state(&netlist, 8);
    let result = solved(&netlist, &carrier, &card(&netlist));
    assert_eq!(result.output.quantity(), HbxfQuantity::Current);
    assert_eq!(
        result
            .sources
            .iter()
            .map(|source| (source.name.as_str(), source.quantity))
            .collect::<Vec<_>>(),
        [
            ("VRF", HbxfQuantity::Voltage),
            ("IB", HbxfQuantity::Current)
        ],
        "named sources keep the card's order"
    );
    assert_eq!(result.sidebands, [-1, 1]);
    assert_eq!(
        result.series_name(0, 0).as_deref(),
        Some("I(VP)/VRF[sb=-1]")
    );
    assert_eq!(result.series_name(1, 1).as_deref(), Some("I(VP)/IB[sb=+1]"));
    let inputs = result.input_frequencies_hz(-1);
    assert_eq!(inputs, [1.0e4 - F0, 2.0e4 - F0]);
}

//=============================================================================
// The plan binds it to a harmonic-balance steady state, or refuses it
//=============================================================================

fn plan(cards: &str) -> Result<DeckPlan, String> {
    let netlist = Netlist::parse(&format!(
        "* plan\nvrf in 0 sin(0 1 1meg)\nr1 in out 1k\n{cards}.end\n"
    ))
    .expect("deck parses");
    DeckPlan::from_netlist(&netlist, &ResourceLimits::default()).map_err(|error| error.to_string())
}

#[test]
fn the_plan_binds_the_every_source_form_to_the_periodic_steady_state_it_names() {
    for (cards, carrier) in [
        (
            ".hb 1meg\n.pxf lin 2 1k 2k out=v(out) sources=all\n",
            "hb-001",
        ),
        (
            ".pss fund=1meg\n.hb 1meg\n.pxf lin 2 1k 2k out=v(out) sources=all\n",
            "hb-001",
        ),
        (
            ".hb 1meg\n.pss fund=1meg\n.pxf lin 2 1k 2k out=v(out) sources=all from=hb\n",
            "hb-001",
        ),
        (
            ".pss fund=1meg\n.pxf lin 2 1k 2k out=v(out) sources=all\n",
            "pss-001",
        ),
        (
            ".hb 1meg\n.pss fund=1meg\n.pxf lin 2 1k 2k out=v(out) sources=all\n",
            "pss-001",
        ),
        (
            ".pss fund=1meg\n.hb 1meg\n.pxf lin 2 1k 2k out=v(out) sources=all from=pss\n",
            "pss-001",
        ),
    ] {
        let plan = plan(cards).unwrap_or_else(|error| panic!("{cards}: {error}"));
        let upstream = plan
            .analyses()
            .iter()
            .find(|analysis| analysis.id().tag() == carrier)
            .unwrap_or_else(|| panic!("{carrier} is planned"))
            .id();
        let every_source = plan
            .analyses()
            .iter()
            .find(|analysis| analysis.id().tag() == "hbxf-001")
            .expect("the every-source .PXF is planned");
        assert_eq!(every_source.request().upstream(), Some(upstream), "{cards}");
    }
}

#[test]
fn the_plan_refuses_the_every_source_form_without_the_steady_state_it_names() {
    for (cards, refusal) in [
        (
            ".pxf lin 2 1k 2k out=v(out) sources=all\n",
            ".PXF requires a preceding .PSS or .HB in the same deck",
        ),
        (
            ".hb 1meg\n.pxf lin 2 1k 2k out=v(out) sources=all from=pss\n",
            ".PXF requires a preceding .PSS in the same deck",
        ),
        (
            ".pss fund=1meg\n.pxf lin 2 1k 2k out=v(out) sources=all from=hb\n",
            ".PXF requires a preceding .HB in the same deck",
        ),
    ] {
        assert_eq!(plan(cards).err().as_deref(), Some(refusal), "{cards}");
    }
}

//=============================================================================
// Cards the engine refuses, each with what to change
//=============================================================================

#[test]
fn an_output_or_source_the_circuit_does_not_have_is_refused_by_name() {
    let netlist = deck(&format!(
        "{DIODE_MIXER}.pxf lin 2 1e4 2e4 out=v(out) sources=all maxsideband=1 \
         {CARD_TOLERANCES}\n"
    ));
    let carrier = steady_state(&netlist, 8);
    let authored = card(&netlist);
    let with_output = |output: HbxfOutput| HbxfCard {
        output,
        ..authored.clone()
    };
    for (card, message) in [
        (
            with_output(HbxfOutput::Voltage {
                node: "NOWHERE".into(),
                reference: None,
            }),
            ".PXF OUT names node 'NOWHERE', which is not a node of the circuit",
        ),
        (
            with_output(HbxfOutput::Voltage {
                node: "OUT".into(),
                reference: Some("NOWHERE".into()),
            }),
            ".PXF OUT names reference node 'NOWHERE', which is not a node of the circuit",
        ),
        (
            with_output(HbxfOutput::Voltage {
                node: "0".into(),
                reference: None,
            }),
            ".PXF OUT=V(0) reads ground, which carries no signal; name the node to read",
        ),
        (
            with_output(HbxfOutput::Current {
                source: "VNONE".into(),
            }),
            ".PXF OUT=I(VNONE) names no voltage source of the circuit; I() reads the current \
             through a voltage source",
        ),
        (
            with_output(HbxfOutput::Current {
                source: "IB".into(),
            }),
            ".PXF OUT=I(IB) names a current source, whose current is its own value; I() reads \
             the current through a voltage source",
        ),
    ] {
        assert_eq!(refusal(&netlist, &carrier, &card), message);
    }
    let unknown = deck(&format!(
        "{DIODE_MIXER}.pxf lin 2 1e4 2e4 out=v(out) sources=(vrf,vnone) maxsideband=1\n"
    ));
    assert_eq!(
        refusal(&netlist, &carrier, &card(&unknown)),
        ".PXF SOURCES= names 'VNONE', which is not an independent voltage or current source of \
         the circuit"
    );
}

#[test]
fn sidebands_beyond_the_steady_states_harmonics_are_refused_with_what_to_change() {
    let netlist = deck(&format!(
        "{SOFT_DIODE_MIXER}.pxf lin 1 1e4 1e4 out=v(out) sources=all maxsideband=5\n"
    ));
    let carrier = steady_state(&netlist, 8);
    assert_eq!(
        refusal(&netlist, &carrier, &card(&netlist)),
        ".PXF reads input sidebands -5 to 5, which need 10 harmonics of the harmonic-balance \
         steady state it linearizes around, but that steady state keeps 8. Give the .HB \
         analysis 10 harmonics, or keep the sidebands within -4 to 4."
    );
    // Unsaid, the widest the steady state holds is read.
    let widest = deck(&format!(
        "{SOFT_DIODE_MIXER}.pxf lin 1 1e4 1e4 out=v(out) sources=all\n"
    ));
    let result = solved(&netlist, &carrier, &card(&widest));
    assert_eq!(result.sidebands, (-4..=4).collect::<Vec<_>>());
}

#[test]
fn a_sweep_with_no_frequencies_is_refused_in_the_cards_own_name() {
    let netlist = deck(&format!(
        "{SOFT_DIODE_MIXER}.pxf lin 2 1e4 2e4 out=v(out) sources=all maxsideband=1\n"
    ));
    let carrier = steady_state(&netlist, 8);
    let mut backwards = card(&netlist);
    backwards.sweep.stop_freq = 0.5e4;
    let message = refusal(&netlist, &carrier, &backwards);
    assert!(
        message.starts_with("Invalid .PXF "),
        "the refusal names the card: {message}"
    );
}
