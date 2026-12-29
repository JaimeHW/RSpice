//! Oracles for `.ACMATCH`.
//!
//! No free simulator runs an AC mismatch analysis, so every expectation is
//! one RSpice can check on its own terms, computed in the test from the deck
//! it just ran:
//!
//! - the DC limit: far below every pole a contribution is the derivative of
//!   the matching `.DCMATCH` contribution with respect to the DC value of the
//!   source the AC stimulus drives, which for a divider is the contribution
//!   itself;
//! - a mismatch-only Monte Carlo population of the AC response, whose sample
//!   spreads of magnitude and phase agree within their own sampling error;
//! - closed forms for an RC low-pass and a lossy one, which fix every spread,
//!   every share and the contributors' rank at every frequency.

use super::*;
use crate::abort_signal::{AtomicAbort, NoAbort};
use crate::analysis::dcmatch::DcMatchResult;
use crate::engine::{MonteCarloStudyConfig, SimulationConfig};
use crate::netlist::{
    AnalysisCommand, DcMatchCard, FreqVariation, SpectreCorrelation, SpectreDistribution,
    SpectreSpread, SpectreStatisticsPlan, SpectreVariation, SpectreVariationScope,
};
use std::f64::consts::PI;

/// One `vary` declaration, as the Spectre adapter would have lowered it.
fn variation(scope: SpectreVariationScope, parameter: &str, std: &str) -> SpectreVariation {
    SpectreVariation {
        bounds: None,
        line: 2,
        scope,
        parameter: parameter.to_owned(),
        distribution: SpectreDistribution::Gaussian,
        spread: SpectreSpread::StandardDeviation(std.to_owned()),
        percent: false,
    }
}

/// Mismatch spreads, one per `(parameter, std)` pair.
fn mismatch(spreads: &[(&str, &str)]) -> SpectreStatisticsPlan {
    SpectreStatisticsPlan {
        variations: spreads
            .iter()
            .map(|(parameter, std)| variation(SpectreVariationScope::Mismatch, parameter, std))
            .collect(),
        correlations: Vec::new(),
        ..Default::default()
    }
}

/// Splice a lowered statistics plan into a deck the way the include
/// expander does, and parse it.
fn deck(plan: &SpectreStatisticsPlan, body: &str) -> Netlist {
    Netlist::parse(&format!(
        "ACMATCH fixture\n.RSPICE_SPECTRE_STAT {}\n{body}\n.end\n",
        plan.encode_internal()
    ))
    .expect("statistical deck parses")
}

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

/// Every contributor listed, whatever its share.
fn every_contributor(report: DcMatchCard) -> DcMatchCard {
    DcMatchCard {
        contributor_limit: 0,
        threshold: 0.0,
        ..report
    }
}

fn sweep(
    variation: FreqVariation,
    points: usize,
    start: Value,
    stop: Value,
    report: DcMatchCard,
) -> AcMatchCard {
    AcMatchCard {
        variation,
        points,
        start_freq: start,
        stop_freq: stop,
        report,
    }
}

/// One frequency, for the DC limit.
fn at(frequency: Value, report: DcMatchCard) -> AcMatchCard {
    sweep(FreqVariation::Lin, 1, frequency, frequency, report)
}

fn entry<'a>(result: &'a AcMatchResult, instance: &str, parameter: &str) -> &'a AcMatchContributor {
    result
        .contributors
        .iter()
        .find(|entry| {
            entry.instance.eq_ignore_ascii_case(instance)
                && entry.parameter.eq_ignore_ascii_case(parameter)
        })
        .unwrap_or_else(|| panic!("no contributor {instance} {parameter}: {result:?}"))
}

fn relative(actual: Value, expected: Value) -> Value {
    (actual - expected).abs() / expected.abs()
}

//=============================================================================
// The DC limit
//=============================================================================

/// The slope of every `.DCMATCH` contribution with respect to `u`, the DC
/// value of the source the AC stimulus drives, by a central difference.
///
/// Each displaced design of either analysis is a full re-solve, so the AC
/// contribution at zero frequency is `(dV/du(p + s) - dV/du(p - s)) / 2`,
/// which is exactly this slope's limit. For a circuit linear in `u` the
/// difference is exact; for a biased one its error is the step's square.
fn dc_contribution_slopes(
    deck: &dyn Fn(Value) -> Netlist,
    u: Value,
    step: Value,
    report: &DcMatchCard,
) -> Vec<(String, String, Value)> {
    let at = |value: Value| -> DcMatchResult {
        engine()
            .run_dc_match_with_abort(&deck(value), report, &NoAbort)
            .expect("the DC mismatch solves")
    };
    let above = at(u + step);
    let below = at(u - step);
    assert_eq!(above.contributors.len(), below.contributors.len());
    above
        .contributors
        .iter()
        .map(|high| {
            let low = below
                .contributors
                .iter()
                .find(|low| {
                    low.scope == high.scope
                        && low.instance == high.instance
                        && low.parameter == high.parameter
                })
                .expect("both displaced designs evaluate the same contributors");
            (
                high.instance.clone(),
                high.parameter.clone(),
                (high.contribution - low.contribution) / (2.0 * step),
            )
        })
        .collect()
}

/// Every AC contribution at the card's one frequency against its DC slope,
/// each within `tolerance` of the total spread, and the total against the
/// slopes' quadrature sum. Prints the largest discrepancy it found.
fn assert_dc_limit(result: &AcMatchResult, slopes: &[(String, String, Value)], tolerance: Value) {
    let [point] = result.points.as_slice() else {
        panic!("the DC limit is read at one frequency");
    };
    assert_eq!(result.evaluated_contributors, slopes.len());
    let total = point.sigma_deviation;
    let mut worst: Value = 0.0;
    for (instance, parameter, slope) in slopes {
        let contribution = entry(result, instance, parameter).contributions[0];
        let error = (contribution.re - slope).abs().max(contribution.im.abs()) / total;
        worst = worst.max(error);
        assert!(
            error < tolerance,
            "{instance} {parameter}: AC contribution {contribution} against the DC slope \
             {slope} (error {error:e} of the total {total:e})"
        );
    }
    let expected = libm::sqrt(slopes.iter().map(|(_, _, slope)| slope * slope).sum());
    let error = relative(total, expected);
    assert!(
        error < tolerance,
        "AC deviation {total:e} against the DC slopes' quadrature sum {expected:e} ({error:e})"
    );
    println!(
        "{}: DC limit holds to {:.2e} (contributions) and {error:.2e} (total {total:.6e})",
        result.output, worst
    );
}

/// `V1 -- R1 -- out -- R2 || C1 -- 0`, both resistances varied, with the AC
/// stimulus on the source the DC solution scales with.
fn divider(u: Value) -> Netlist {
    deck(
        &mismatch(&[("r1v", "10"), ("r2v", "10")]),
        &format!(
            ".param r1v=1k r2v=2k\nV1 in 0 DC {u} AC 1\nR1 in out {{r1v}}\nR2 out 0 {{r2v}}\n\
             C1 out 0 1n"
        ),
    )
}

#[test]
fn both_match_analyses_use_the_realized_parameter_span() {
    // A contributes 1 V and B contributes 10 mV. If A's spread rounds
    // away, reporting only B would silently understate the total.
    let report = every_contributor(DcMatchCard {
        process: true,
        mismatch: false,
        ..DcMatchCard::voltage_probe("out")
    });
    for sigma in ["1e-15", "1e-17"] {
        let plan = SpectreStatisticsPlan {
            variations: vec![
                variation(SpectreVariationScope::Process, "a", sigma),
                variation(SpectreVariationScope::Process, "b", "1"),
            ],
            ..Default::default()
        };
        let design = deck(
            &plan,
            &format!(
                ".param a=1 b=0\nV1 in 0 DC 1 AC 1\nE1 out 0 in 0 {{(a-1)/{sigma}+0.01*b}}\nR1 out 0 1k"
            ),
        );
        let dc = engine()
            .run_dc_match_with_abort(&design, &report, &NoAbort)
            .map(|r| r.sigma_total);
        let ac = engine()
            .run_ac_match_with_abort(&design, &at(1.0, report.clone()), &NoAbort)
            .map(|r| r.points[0].sigma_deviation);
        for result in [dc, ac] {
            if sigma == "1e-15" {
                assert!((result.unwrap() - 1.0_f64.hypot(0.01)).abs() < 1e-12);
            } else {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("distinct one-sigma")
                );
            }
        }
    }
}

#[test]
fn far_below_its_pole_a_divider_reports_what_dcmatch_reports() {
    // The pole is at 1/(2 pi (R1 || R2) C1), about 239 kHz.
    let report = every_contributor(DcMatchCard::voltage_probe("OUT"));
    let result = engine()
        .run_ac_match_with_abort(&divider(1.0), &at(1.0e-3, report.clone()), &NoAbort)
        .expect("AC mismatch solves");
    let dc = engine()
        .run_dc_match_with_abort(&divider(1.0), &report, &NoAbort)
        .expect("DC mismatch solves");

    // V(out) is the source times the divider ratio, so with the source at
    // 1 V DC and 1 V AC the two analyses state the same numbers.
    let point = result.points[0];
    assert!(relative(point.sigma_deviation, dc.sigma_total) < 1.0e-9);
    assert!(relative(point.sigma_magnitude.unwrap(), dc.sigma_total) < 1.0e-9);
    assert!(point.sigma_phase_degrees.unwrap() < 1.0e-6);
    for contributor in &dc.contributors {
        let ac = entry(&result, &contributor.instance, &contributor.parameter);
        assert!(
            (ac.contributions[0].re - contributor.contribution).abs() < 1.0e-9 * dc.sigma_total,
            "{} {}: {} against {}",
            contributor.instance,
            contributor.parameter,
            ac.contributions[0],
            contributor.contribution
        );
        assert!((ac.shares[0] - contributor.share).abs() < 1.0e-9);
    }

    // And the general statement. The slope is exact here, because V(out) is
    // linear in the source; what remains is the capacitor's first-order
    // quadrature term, f/f_pole = 4e-9 of each contribution at 1 mHz.
    let slopes = dc_contribution_slopes(&divider, 1.0, 0.25, &report);
    assert_dc_limit(&result, &slopes, 1.0e-7);
}

/// A resistively loaded NMOS pair with a resistor tail, both gates on one
/// node at `vcm`, each device's threshold varied by the Pelgrom spread.
fn differential_pair(vcm: Value) -> Netlist {
    deck(
        &mismatch(&[("dvth", "avt/sqrt(wum*lum)")]),
        &format!(
            ".param avt=10m wum=10 lum=1 dvth=0 vth0=0.7\n\
             .param w={{wum*1e-6}} l={{lum*1e-6}}\n\
             .model nch nmos level=1 vto={{vth0+dvth}} kp=100u lambda=0 gamma=0\n\
             VDD vdd 0 3\n\
             VG g 0 DC {vcm} AC 1\n\
             M1 d1 g s 0 nch W={{w}} L={{l}}\n\
             M2 d2 g s 0 nch W={{w}} L={{l}}\n\
             RL1 vdd d1 20k\n\
             RL2 vdd d2 20k\n\
             RSS s 0 10k"
        ),
    )
}

#[test]
fn a_statistical_spread_can_be_the_only_expression_that_reads_temperature() {
    let engine = Engine::new_with_resolved_config(SimulationConfig {
        temperature: 348.15,
        ..Default::default()
    });
    for (scope, flags) in [
        (SpectreVariationScope::Mismatch, "MISMATCH=YES PROCESS=NO"),
        (SpectreVariationScope::Process, "MISMATCH=NO PROCESS=YES"),
    ] {
        for (binding, spread) in [("", 75.0), (".param TEMP=42", 42.0)] {
            let plan = SpectreStatisticsPlan {
                variations: vec![variation(scope, "rtop", "TEMP")],
                ..Default::default()
            };
            let mut netlist = deck(
                &plan,
                &format!(
                    ".options temp=40\n{binding}\n.param rtop=1k\nV1 in 0 1 AC 1\n\
                 R1 in out {{rtop}}\nR2 out 0 1k\n.dcmatch OUT=V(out) {flags}"
                ),
            );
            let [AnalysisCommand::DcMatch(card)] = netlist.analyses.as_slice() else {
                unreachable!()
            };
            let ac = engine
                .run_ac_match_with_abort(&netlist, &at(1.0, card.as_ref().clone()), &NoAbort)
                .unwrap();
            let sigma = 500.0 / (2000.0 - spread) - 500.0 / (2000.0 + spread);
            assert!(relative(ac.points[0].sigma_deviation, sigma) < 1e-10);

            // A seeded trial must use the same spread as the moment calculation.
            netlist.spectre_statistical_coordinate =
                Some(crate::netlist::SpectreStatisticalCoordinate {
                    temperature_celsius: 75.0,
                    seed: 17,
                    ..Default::default()
                });
            let sample = |deck: &Netlist| {
                engine
                    .run_dc_op(deck)
                    .unwrap()
                    .try_voltage_named("out")
                    .unwrap()
            };
            let actual = sample(&netlist);
            netlist.spectre_statistics.variations[0].spread =
                SpectreSpread::StandardDeviation(spread.to_string());
            assert_eq!(actual, sample(&netlist));
            assert!((actual - 0.5).abs() > 1e-6);
        }
    }
}

#[test]
fn mismatch_displacements_follow_the_selected_run_temperature() {
    let engine = Engine::new(SimulationConfig {
        temperature: 348.15,
        ..Default::default()
    });
    for (scope, flags) in [
        (SpectreVariationScope::Mismatch, "MISMATCH=YES PROCESS=NO"),
        (SpectreVariationScope::Process, "MISMATCH=NO PROCESS=YES"),
    ] {
        let plan = SpectreStatisticsPlan {
            variations: vec![variation(scope, "dr", "0.01")],
            ..Default::default()
        };
        let body = format!(
            ".param dr=0\nV1 in 0 1 AC 1\nR1 in out {{100*(1+dr)}}\nR2 out 0 {{TEMP}}\n\
             .dcmatch OUT=V(out) {flags}"
        );
        for attached in [false, true] {
            let netlist = if attached {
                let mut plain = Netlist::parse(&format!("Thermal match\n{body}\n.end")).unwrap();
                plain.spectre_statistics = plan.clone();
                plain
            } else {
                deck(&plan, &body)
            };
            let [AnalysisCommand::DcMatch(card)] = netlist.analyses.as_slice() else {
                unreachable!()
            };
            let dc = engine
                .run_dc_match_with_abort(&netlist, card, &NoAbort)
                .unwrap();
            let ac = engine
                .run_ac_match_with_abort(&netlist, &at(1.0, card.as_ref().clone()), &NoAbort)
                .unwrap();
            // At 75 C the 100-ohm arm takes 99 and 101 ohms at +/- one sigma.
            let sigma = 0.5 * (75.0 / 174.0 - 75.0 / 176.0);
            for (nominal, spread) in [
                (dc.nominal_value, dc.sigma_total),
                (ac.points[0].nominal.re, ac.points[0].sigma_deviation),
            ] {
                assert!(relative(nominal, 75.0 / 175.0) < 1e-12);
                assert!(relative(spread, sigma) < 1e-10);
            }
        }
    }
}

#[test]
fn a_plan_attached_to_a_plain_divider_reaches_dc_and_ac_match() {
    for (scope, flags) in [
        (SpectreVariationScope::Mismatch, "MISMATCH=YES PROCESS=NO"),
        (SpectreVariationScope::Process, "MISMATCH=NO PROCESS=YES"),
    ] {
        let mut netlist = Netlist::parse(&format!(
            "late match\n.param rtop=1k\nV1 in 0 1 AC 1\nR1 in out {{rtop}}\nR2 out 0 1k\n.dcmatch OUT=V(out) {flags}\n.end"
        )).unwrap();
        netlist
            .spectre_statistics
            .variations
            .push(variation(scope, "rtop", "100"));
        let [AnalysisCommand::DcMatch(card)] = netlist.analyses.as_slice() else {
            unreachable!()
        };
        let engine = Engine::default();
        let dc = engine
            .run_dc_match_with_abort(&netlist, card, &NoAbort)
            .unwrap();
        let ac = engine
            .run_ac_match_with_abort(&netlist, &at(1.0, card.as_ref().clone()), &NoAbort)
            .unwrap();
        let sigma = 500. / 1900. - 500. / 2100.;
        assert!(relative(dc.sigma_total, sigma) < 1e-10);
        assert!(relative(ac.points[0].sigma_deviation, sigma) < 1e-10);
    }
}

#[test]
fn ac_match_keeps_spread_across_a_weakly_loaded_differential_port() {
    let netlist = deck(
        &mismatch(&[("dr", "0.01")]),
        ".param dr=0\nI1 a b 0 AC 2\nR1 a b 1\nR2 a c 1e18\nR3 b d 1e18\n\
         R4 c d {1+dr}\nR5 a 0 1e18\nR6 c 0 1e18\n.ACMATCH LIN 1 1 1 OUT=V(c,d)",
    );
    let [AnalysisCommand::AcMatch(card)] = netlist.analyses.as_slice() else {
        unreachable!()
    };
    let result = engine()
        .run_ac_match_with_abort(&netlist, card, &NoAbort)
        .unwrap();
    // H(r) = -2 r / (1 + r + 5e18/3). A 1% displacement of the
    // one-ohm arm changes the drop by 1% to the precision shown.
    let point = result.points[0];
    assert!(relative(point.nominal.re, -1.2e-18) < 1e-9);
    assert!(relative(point.sigma_deviation, 1.2e-20) < 1e-9);
}

#[test]
fn a_differential_pairs_common_mode_mismatch_is_the_slope_of_its_dc_offset() {
    // The common-mode gain to V(d1,d2) is zero for a matched pair: the
    // response exists only through mismatch, which is what an AC mismatch
    // analysis of rejection measures. Each device's contribution is the
    // slope of its DC offset contribution against the common-mode level,
    // because a threshold shift unbalances the currents the tail sets.
    let report = every_contributor(DcMatchCard {
        reference_node: Some("D2".to_owned()),
        ..DcMatchCard::voltage_probe("D1")
    });
    let result = engine()
        .run_ac_match_with_abort(&differential_pair(1.5), &at(1.0, report.clone()), &NoAbort)
        .expect("AC mismatch solves");
    let slopes = dc_contribution_slopes(&differential_pair, 1.5, 10.0e-3, &report);
    assert_dc_limit(&result, &slopes, 1.0e-2);

    // The matched devices own the spread equally, with opposite signs.
    let m1 = entry(&result, "M1", "DVTH");
    let m2 = entry(&result, "M2", "DVTH");
    assert!((m1.shares[0] - 0.5).abs() < 1.0e-6 && (m2.shares[0] - 0.5).abs() < 1.0e-6);
    assert!(m1.contributions[0].re * m2.contributions[0].re < 0.0);

    // A zero nominal response has no magnitude or phase to spread: only the
    // deviation is stated.
    let point = result.points[0];
    assert!(point.nominal.norm() < 1.0e-9 * point.sigma_deviation);
    assert_eq!(point.sigma_magnitude, None);
    assert_eq!(point.sigma_phase_degrees, None);
}

/// A non-inverting amplifier of gain 1 + rf/rg around a single-pole op-amp
/// macromodel: a 1e4 open-loop gain with its pole at 100 Hz, an input
/// offset source and a unity buffer. Every resistance, the gain and the
/// offset are varied.
fn op_amp_in_feedback(u: Value) -> Netlist {
    deck(
        &mismatch(&[("vos", "1m"), ("a0", "1000"), ("rf", "90"), ("rg", "10")]),
        &format!(
            ".param vos=0 a0=1e4 rf=9k rg=1k\n\
             VIN in 0 DC {u} AC 1\n\
             VOS inp in DC {{vos}}\n\
             EOP x 0 inp inn {{a0}}\n\
             RP x y 1k\n\
             CP y 0 1.5915494309189535u\n\
             EBUF out 0 y 0 1\n\
             RF out inn {{rf}}\n\
             RG inn 0 {{rg}}"
        ),
    )
}

#[test]
fn an_op_amp_in_feedback_meets_the_dc_limit_and_drops_its_offset() {
    let report = every_contributor(DcMatchCard::voltage_probe("OUT"));
    let result = engine()
        .run_ac_match_with_abort(
            &op_amp_in_feedback(0.1),
            &at(1.0e-3, report.clone()),
            &NoAbort,
        )
        .expect("AC mismatch solves");
    let slopes = dc_contribution_slopes(&op_amp_in_feedback, 0.1, 0.05, &report);
    assert_dc_limit(&result, &slopes, 1.0e-6);

    // The input offset moves the DC output by the closed-loop gain times its
    // spread, but it is a DC value: it does not move the small-signal
    // response at all, so it contributes nothing here.
    let dc = engine()
        .run_dc_match_with_abort(&op_amp_in_feedback(0.1), &report, &NoAbort)
        .expect("DC mismatch solves");
    let offset = dc
        .contributors
        .iter()
        .find(|entry| entry.instance == "VOS" && entry.parameter == "VOS")
        .expect("the offset contributes at DC");
    assert!(relative(offset.contribution.abs(), 1.0e-3 * 10.0) < 1.0e-2);
    let offset = entry(&result, "VOS", "VOS");
    assert_eq!(offset.contributions[0], Complex64::new(0.0, 0.0));
    assert_eq!(offset.shares[0], 0.0);
}

//=============================================================================
// Against Monte Carlo
//=============================================================================

/// `V1 -- R1 -- out -- R2 || C1 -- 0`: `H = 1 / (1 + R1/R2 + j w R1 C)`,
/// with its pole at `(1/R1 + 1/R2) / (2 pi C)`, 318 Hz at the nominal parts.
fn lossy_low_pass(spreads: &[(&str, &str)], card: &str) -> Netlist {
    deck(
        &mismatch(spreads),
        &format!(
            ".param r1v=1k r2v=1k cv=1u\nV1 in 0 AC 1\nR1 in out {{r1v}}\nR2 out 0 {{r2v}}\n\
             C1 out 0 {{cv}}\n{card}"
        ),
    )
}

#[test]
fn magnitude_and_phase_spreads_match_a_mismatch_only_monte_carlo_population() {
    const RUNS: usize = 2000;
    // Small spreads, so the population is the linearization's own: 1 % on
    // each resistance and 2 % on the capacitance.
    let netlist = lossy_low_pass(&[("r1v", "10"), ("r2v", "10"), ("cv", "20n")], "");
    let card = sweep(
        FreqVariation::Dec,
        1,
        10.0,
        10.0e3,
        every_contributor(DcMatchCard::voltage_probe("OUT")),
    );
    let linearized = engine()
        .run_ac_match_with_abort(&netlist, &card, &NoAbort)
        .expect("AC mismatch solves");
    let frequencies = linearized
        .points
        .iter()
        .map(|point| point.frequency)
        .collect::<Vec<_>>();
    assert_eq!(frequencies.len(), 4);

    // The same statistics block, sampled: the Monte Carlo driver draws what
    // the block declares, and each trial runs the plain AC sweep.
    let names = (0..frequencies.len())
        .flat_map(|index| [format!("mag{index}"), format!("phase{index}")])
        .collect::<Vec<_>>();
    let mut config = SimulationConfig::default();
    config.resource_limits.max_parallel_workers = 4;
    let population = Engine::new(config)
        .run_monte_carlo_measurements_with_abort(
            &netlist,
            &MonteCarloStudyConfig::new(RUNS, 20_261_202, names),
            &NoAbort,
            |engine, trial, _, abort| {
                let points = engine.run_ac_with_abort(trial, &frequencies, abort)?;
                Ok(points
                    .iter()
                    .flat_map(|point| {
                        let out = point
                            .node_names
                            .iter()
                            .position(|name| name.eq_ignore_ascii_case("out"))
                            .expect("the trial has node out");
                        let response = point.voltages[out];
                        [response.norm(), response.arg().to_degrees()]
                    })
                    .collect())
            },
        )
        .expect("the Monte Carlo population solves");
    assert_eq!(population.num_failures, 0);

    // A standard deviation estimated from N draws has relative standard
    // error 1/sqrt(2 (N - 1)): 1.58 % at N = 2000, so three of them is
    // 4.75 %. The linearization's own error at these spreads is of order
    // their square, 4e-4.
    let bound = 3.0 / libm::sqrt(2.0 * (RUNS as Value - 1.0));
    for (index, point) in linearized.points.iter().enumerate() {
        for (name, expected) in [
            (format!("mag{index}"), point.sigma_magnitude.unwrap()),
            (format!("phase{index}"), point.sigma_phase_degrees.unwrap()),
        ] {
            let sampled = population
                .std_dev(&name)
                .expect("the population reports it");
            let error = relative(sampled, expected);
            println!(
                "{name} at {:.0} Hz: sampled {sampled:.6e}, linearized {expected:.6e}, \
                 relative error {error:.4} (3-sigma bound {bound:.4})",
                point.frequency
            );
            assert!(
                error < bound,
                "{name} at {} Hz: sampled {sampled} against linearized {expected} \
                 (relative error {error}, 3-sigma sampling bound {bound})",
                point.frequency
            );
        }
    }
}

//=============================================================================
// Hand-computed cases
//=============================================================================

#[test]
fn an_rc_low_pass_spreads_as_its_closed_form_says() {
    // H = 1 / (1 + j x), x = w R C, with R = 1k carrying a 1 ohm (0.1 %)
    // mismatch sigma s. Then, to first order in s:
    //   sigma |H|   = x^2 / (1 + x^2)^(3/2) * s
    //   sigma phase = x / (1 + x^2) * s radians
    //   deviation   = x / (1 + x^2) * s.
    // The card is read from the deck, so the authored spelling is what runs.
    let netlist = deck(
        &mismatch(&[("rv", "1")]),
        ".param rv=1k\nV1 in 0 AC 1\nR1 in out {rv}\nC1 out 0 1u\n\
         .ACMATCH DEC 5 10 100k OUT=V(out) CONTRIBUTORS=0",
    );
    let [AnalysisCommand::AcMatch(card)] = netlist.analyses.as_slice() else {
        panic!("the deck authors one .ACMATCH card");
    };
    let result = engine()
        .run_ac_match_with_abort(&netlist, card, &NoAbort)
        .expect("AC mismatch solves");
    assert_eq!(result.output, "V(OUT)");
    assert_eq!(result.points.len(), 21);
    let s = 1.0e-3;
    let mut worst: Value = 0.0;
    for point in &result.points {
        let x = 2.0 * PI * point.frequency * 1.0e3 * 1.0e-6;
        let nominal = Complex64::new(1.0, 0.0) / Complex64::new(1.0, x);
        assert!((point.nominal - nominal).norm() < 1.0e-12);
        let magnitude = x * x / (1.0 + x * x).powf(1.5) * s;
        let phase = x / (1.0 + x * x) * s;
        for (name, actual, expected) in [
            ("magnitude", point.sigma_magnitude.unwrap(), magnitude),
            (
                "phase",
                point.sigma_phase_degrees.unwrap(),
                phase.to_degrees(),
            ),
            ("deviation", point.sigma_deviation, phase),
        ] {
            let error = relative(actual, expected);
            worst = worst.max(error);
            assert!(
                error < 1.0e-5,
                "{name} at {} Hz (x = {x}): {actual:e} against {expected:e} ({error:e})",
                point.frequency
            );
        }
    }
    println!("RC low-pass: every spread within {worst:.2e} of its closed form");

    // R1 owns the whole spread at every frequency; nothing else moves it.
    let owner = &result.contributors[0];
    assert_eq!(
        (owner.instance.as_str(), owner.parameter.as_str()),
        ("R1", "RV")
    );
    assert!(
        owner
            .shares
            .iter()
            .all(|share| (share - 1.0).abs() < 1.0e-12)
    );
    for other in &result.contributors[1..] {
        assert!(
            other
                .contributions
                .iter()
                .all(|c| *c == Complex64::new(0.0, 0.0))
        );
    }
}

/// The lossy low-pass's contributions in closed form, at angular frequency
/// `w`: `dH/dp * sigma` for R1, R2 and C1, with `D = 1 + R1/R2 + j w R1 C`.
fn lossy_contributions(w: Value, sigmas: [Value; 3]) -> [Complex64; 3] {
    let (r1, r2, c) = (1.0e3, 1.0e3, 1.0e-6);
    let d = Complex64::new(1.0 + r1 / r2, w * r1 * c);
    let d2 = d * d;
    [
        -Complex64::new(1.0 / r2, w * c) / d2 * sigmas[0],
        Complex64::new(r1 / (r2 * r2), 0.0) / d2 * sigmas[1],
        -Complex64::new(0.0, w * r1) / d2 * sigmas[2],
    ]
}

#[test]
fn contributions_sum_in_quadrature_and_rank_as_the_closed_form_says() {
    // Three independent variables at different spreads: R1 0.1 %, R2
    // 0.08 %, C1 0.15 %. At DC C1 moves nothing and the resistances split the
    // spread; far above the pole R2's share falls as 1/w^2 and C1 leads.
    let sigmas = [1.0, 0.8, 1.5e-9];
    let netlist = lossy_low_pass(&[("r1v", "1"), ("r2v", "0.8"), ("cv", "1.5n")], "");
    let card = sweep(
        FreqVariation::Dec,
        5,
        10.0,
        100.0e3,
        every_contributor(DcMatchCard::voltage_probe("OUT")),
    );
    let result = engine()
        .run_ac_match_with_abort(&netlist, &card, &NoAbort)
        .expect("AC mismatch solves");
    // Each part reads its own parameter and the source reads none, so the
    // three pairs that can move the response are the only ones evaluated.
    assert_eq!(result.evaluated_contributors, 3);
    assert_eq!(result.contributors.len(), 3);

    let owners = [("R1", "R1V"), ("R2", "R2V"), ("C1", "CV")];
    let mut peaks = [0.0_f64; 3];
    for (index, point) in result.points.iter().enumerate() {
        let w = 2.0 * PI * point.frequency;
        let expected = lossy_contributions(w, sigmas);
        let variance: Value = expected.iter().map(|c| c.norm_sqr()).sum();
        let direction = point.nominal / point.nominal.norm();

        // The engine's own contributions sum in quadrature to its spreads:
        // all of the deviation, the in-phase parts to the magnitude, the
        // quadrature parts to |H| times the phase.
        let sum = |part: &dyn Fn(Complex64) -> Value| -> Value {
            result
                .contributors
                .iter()
                .map(|entry| part(entry.contributions[index]).powi(2))
                .sum::<Value>()
                .sqrt()
        };
        let magnitude = point.sigma_magnitude.unwrap();
        let phase = point.sigma_phase_degrees.unwrap().to_radians() * point.nominal.norm();
        assert!(relative(sum(&|c| c.norm()), point.sigma_deviation) < 1.0e-12);
        assert!(relative(sum(&|c| (c * direction.conj()).re), magnitude) < 1.0e-12);
        assert!(relative(sum(&|c| (c * direction.conj()).im), phase) < 1.0e-12);
        let shares: Value = result
            .contributors
            .iter()
            .map(|entry| entry.shares[index])
            .sum();
        assert!((shares - 1.0).abs() < 1.0e-12, "shares sum to {shares}");

        // And each contribution and share is the closed form's.
        assert!(relative(point.sigma_deviation, variance.sqrt()) < 1.0e-5);
        for (owner, (instance, parameter)) in owners.iter().enumerate() {
            let actual = entry(&result, instance, parameter);
            let error = (actual.contributions[index] - expected[owner]).norm() / variance.sqrt();
            assert!(
                error < 1.0e-5,
                "{instance} at {} Hz: {error:e}",
                point.frequency
            );
            let share = expected[owner].norm_sqr() / variance;
            assert!(
                (actual.shares[index] - share).abs() < 1.0e-5,
                "{instance} at {} Hz: share {} against {share}",
                point.frequency,
                actual.shares[index]
            );
            peaks[owner] = peaks[owner].max(share);
        }
    }
    let first = result.points.first().unwrap();
    let last = result.points.last().unwrap();
    assert!(entry(&result, "C1", "CV").shares[0] < 1.0e-2);
    assert!(entry(&result, "R2", "R2V").shares[result.points.len() - 1] < 1.0e-2);
    assert!(first.frequency < 318.0 && last.frequency > 318.0);

    // The report ranks by the share each variable peaks at, which the
    // closed form fixes.
    let mut expected = (0..3).collect::<Vec<_>>();
    expected.sort_by(|&left, &right| peaks[right].total_cmp(&peaks[left]));
    let ranked = result.contributors[..3]
        .iter()
        .map(|entry| (entry.instance.as_str(), entry.parameter.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        ranked,
        expected
            .iter()
            .map(|&owner| owners[owner])
            .collect::<Vec<_>>(),
        "closed-form peak shares {peaks:?}"
    );
    println!("lossy low-pass: ranked {ranked:?} by peak shares {peaks:?}");

    // The card's limits trim that list from the bottom.
    let trimmed = engine()
        .run_ac_match_with_abort(
            &netlist,
            &AcMatchCard {
                report: DcMatchCard {
                    contributor_limit: 2,
                    ..card.report.clone()
                },
                ..card.clone()
            },
            &NoAbort,
        )
        .unwrap();
    assert_eq!(trimmed.contributors, result.contributors[..2]);
    assert_eq!(trimmed.evaluated_contributors, 3);
    let above_half = engine()
        .run_ac_match_with_abort(
            &netlist,
            &AcMatchCard {
                report: DcMatchCard {
                    threshold: 0.5,
                    ..card.report.clone()
                },
                ..card.clone()
            },
            &NoAbort,
        )
        .unwrap();
    assert!(
        above_half
            .contributors
            .iter()
            .all(|entry| entry.peak_share() >= 0.5)
    );
    assert_eq!(
        above_half.contributors.len(),
        peaks.iter().filter(|&&peak| peak >= 0.5).count()
    );
}

#[test]
fn a_declared_correlation_enters_the_spread_exactly() {
    // Process spreads on both resistances, correlated at 0.8: the deviation
    // variance is c^H R c, and the shares still account for all of it.
    let mut plan = SpectreStatisticsPlan {
        variations: vec![
            variation(SpectreVariationScope::Process, "r1v", "10"),
            variation(SpectreVariationScope::Process, "r2v", "10"),
        ],
        ..Default::default()
    };
    plan.correlations = vec![SpectreCorrelation {
        line: 3,
        scope: SpectreVariationScope::Process,
        parameters: vec!["r1v".to_owned(), "r2v".to_owned()],
        coefficient: "0.8".to_owned(),
    }];
    let netlist = deck(
        &plan,
        ".param r1v=1k r2v=1k\nV1 in 0 AC 1\nR1 in out {r1v}\nR2 out 0 {r2v}\nC1 out 0 1u",
    );
    let card = sweep(
        FreqVariation::Dec,
        2,
        10.0,
        100.0e3,
        every_contributor(DcMatchCard {
            mismatch: false,
            process: true,
            ..DcMatchCard::voltage_probe("OUT")
        }),
    );
    let result = engine()
        .run_ac_match_with_abort(&netlist, &card, &NoAbort)
        .expect("AC mismatch solves");
    assert_eq!(result.applied_correlations_process, 1);
    let r1 = entry(&result, PROCESS_OWNER_FOR_TESTS, "R1V");
    let r2 = entry(&result, PROCESS_OWNER_FOR_TESTS, "R2V");
    for (index, point) in result.points.iter().enumerate() {
        let (a, b) = (r1.contributions[index], r2.contributions[index]);
        let correlated = a.norm_sqr() + b.norm_sqr() + 2.0 * 0.8 * (a * b.conj()).re;
        let independent = a.norm_sqr() + b.norm_sqr();
        assert!(relative(point.sigma_deviation.powi(2), correlated) < 1.0e-12);
        // Below the pole the resistances pull the divider ratio equal and
        // opposite ways, so the correlation cancels most of the spread.
        if index == 0 {
            assert!(
                correlated < 0.25 * independent,
                "{correlated} {independent}"
            );
        }
        assert!((r1.shares[index] + r2.shares[index] - 1.0).abs() < 1.0e-12);
    }
}

/// The instance name `.DCMATCH` reports a process variable under.
const PROCESS_OWNER_FOR_TESTS: &str = super::super::dcmatch::PROCESS_OWNER;

//=============================================================================
// Refusals
//=============================================================================

fn refusal(netlist: &Netlist, card: &AcMatchCard) -> String {
    engine()
        .run_ac_match_with_abort(netlist, card, &NoAbort)
        .expect_err("the card is refused")
        .to_string()
}

fn rc(spreads: &[(&str, &str)]) -> Netlist {
    lossy_low_pass(spreads, "")
}

fn decade(report: DcMatchCard) -> AcMatchCard {
    sweep(
        FreqVariation::Dec,
        2,
        10.0,
        10.0e3,
        every_contributor(report),
    )
}

#[test]
fn an_output_that_names_nothing_in_the_design_is_refused() {
    let netlist = rc(&[("r1v", "10")]);
    for (report, expected) in [
        (DcMatchCard::voltage_probe("nowhere"), ".ACMATCH output"),
        (
            DcMatchCard {
                reference_node: Some("nowhere".to_owned()),
                ..DcMatchCard::voltage_probe("OUT")
            },
            ".ACMATCH reference",
        ),
        (
            DcMatchCard {
                output_is_current: true,
                ..DcMatchCard::voltage_probe("VNOWHERE")
            },
            "names no element that carries an AC branch current",
        ),
        (
            DcMatchCard {
                output_is_current: true,
                ..DcMatchCard::voltage_probe("R2")
            },
            "names no element that carries an AC branch current",
        ),
    ] {
        let message = refusal(&netlist, &decade(report));
        assert!(message.contains(expected), "{message}");
    }

    // A source's branch current is an output, reported in amperes.
    let current = engine()
        .run_ac_match_with_abort(
            &netlist,
            &decade(DcMatchCard {
                output_is_current: true,
                ..DcMatchCard::voltage_probe("V1")
            }),
            &NoAbort,
        )
        .expect("a source current has a spread");
    assert_eq!(current.output, "I(V1)");
    assert_eq!(
        current.output_unit(),
        crate::signal_unit::SignalUnit::Ampere
    );
    assert!(
        current
            .points
            .iter()
            .all(|point| point.sigma_deviation > 0.0)
    );
}

#[test]
fn a_design_with_nothing_that_varies_its_response_says_so() {
    // No statistics at all.
    let plain = Netlist::parse("plain\nV1 in 0 AC 1\nR1 in out 1k\nC1 out 0 1u\n.end\n").unwrap();
    let message = refusal(&plain, &decade(DcMatchCard::voltage_probe("OUT")));
    assert!(
        message.contains(".ACMATCH needs a `statistics { mismatch { vary ... } }` block")
            && message.contains("none is bound to this design"),
        "{message}"
    );

    // Statistics, but none in the scope the card selects.
    let message = refusal(
        &rc(&[("r1v", "10")]),
        &decade(DcMatchCard {
            mismatch: false,
            process: true,
            ..DcMatchCard::voltage_probe("OUT")
        }),
    );
    assert!(
        message.contains(".ACMATCH has nothing to vary"),
        "{message}"
    );

    // Statistics that no instance reads, and a DC offset, which the bias
    // feels and the small-signal response does not: neither moves the AC
    // response, and the report says that rather than printing zeros.
    let offset = deck(
        &mismatch(&[("unread", "1"), ("vos", "1m")]),
        ".param unread=1 vos=0\nV1 in 0 DC {vos} AC 1\nR1 in out 1k\nC1 out 0 1u",
    );
    let message = refusal(&offset, &decade(DcMatchCard::voltage_probe("OUT")));
    assert!(
        message.contains(".ACMATCH found nothing that varies V(OUT)"),
        "{message}"
    );
}

#[test]
fn a_frequency_grid_ac_refuses_is_refused_in_acs_words() {
    let netlist = rc(&[("r1v", "10")]);
    for (variation, points, start, stop) in [
        (FreqVariation::Dec, 2, 0.0, 10.0e3),
        (FreqVariation::Lin, 3, 10.0e3, 10.0),
        (FreqVariation::Oct, 0, 10.0, 10.0e3),
        (FreqVariation::Dec, 2, Value::NAN, 10.0e3),
    ] {
        let grid = crate::analysis::ac::try_ac_sweep_frequencies_bounded_with_abort(
            variation,
            points,
            start,
            stop,
            usize::MAX,
            &NoAbort,
        )
        .expect_err("AC refuses this grid")
        .to_string();
        let message = refusal(
            &netlist,
            &sweep(
                variation,
                points,
                start,
                stop,
                every_contributor(DcMatchCard::voltage_probe("OUT")),
            ),
        );
        assert!(
            message.contains(".ACMATCH sweep") && message.contains(&grid),
            "{message} does not state AC's own refusal: {grid}"
        );
    }
}

#[test]
fn report_fields_dcmatch_refuses_are_refused_here() {
    let netlist = rc(&[("r1v", "10")]);
    for report in [
        DcMatchCard {
            mismatch: false,
            process: false,
            ..DcMatchCard::voltage_probe("OUT")
        },
        DcMatchCard {
            sigma_multiplier: 0.0,
            ..DcMatchCard::voltage_probe("OUT")
        },
    ] {
        let ac = refusal(&netlist, &decade(report.clone()));
        let dc = engine()
            .run_dc_match_with_abort(&netlist, &report, &NoAbort)
            .expect_err("DCMATCH refuses it too")
            .to_string();
        assert_eq!(ac.replace(".ACMATCH", ".DCMATCH"), dc);
    }
}

#[test]
fn a_cancelled_run_stops_as_cancelled() {
    let stop = AtomicAbort::new();
    stop.set();
    let error = engine()
        .run_ac_match_with_abort(
            &rc(&[("r1v", "10")]),
            &decade(DcMatchCard::voltage_probe("OUT")),
            &stop,
        )
        .expect_err("a set abort stops the run");
    assert!(matches!(error, SimulationError::Aborted), "{error}");
}
