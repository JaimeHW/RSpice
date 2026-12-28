//! Public transient convergence contract: rejected Newton iterates must never
//! be committed as waveform points.

use std::sync::Arc;

use rspice_core::ConvergenceConfig;
use rspice_core::engine::{Engine, SimulationConfig, SimulationError, SpiceDialect};
use rspice_core::netlist::Netlist;

#[test]
fn active_current_sources_can_cancel_without_any_voltage_motion() {
    let netlist = Netlist::parse(
        "canceling sources\nI1 0 out PWL(0 0 1n 1 2n 1 3n 0)\nI2 out 0 PWL(0 0 1n 1 2n 1 3n 0)\nR1 out 0 1\n.end\n"
    ).unwrap();
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        let result = engine.run_tran(&netlist, 4e-9, 1e-9).unwrap();
        assert_eq!(result.time.last().copied(), Some(4e-9));
        assert!(
            result
                .try_voltage_waveform_named("out")
                .unwrap()
                .iter()
                .all(|value| value.abs() < 1e-14)
        );
        assert_eq!(engine.convergence_quality().force_accepted_points, 0);
    }
}

#[test]
fn transient_current_values_do_not_cancel_against_their_dc_specification() {
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        for load in [
            "",
            "D1 0 out dm\n.model dm D(IS=1e-14)",
            "M1 out 0 0 0 mm\n.model mm NMOS(LEVEL=1 VTO=1)",
        ] {
            let netlist = Netlist::parse(&format!(
                "independent DC and transient current\nI1 0 out DC 1e100 PWL(0 1 1n 2 2n 2)\nI2 0 out 3\nR1 out 0 1\n{load}\n.end\n"
            )).unwrap();
            let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
            let result = engine.run_tran(&netlist, 2e-9, 1e-9).unwrap();
            assert_eq!(result.time.last().copied(), Some(2e-9));
            for (time, actual) in result
                .time
                .iter()
                .zip(result.try_voltage_waveform_named("out").unwrap())
            {
                let expected = 4.0 + (*time / 1e-9).min(1.0);
                assert!(
                    (actual - expected).abs() < 1e-10,
                    "{dialect:?}, {load}, at {time}: {actual} versus {expected}"
                );
            }
            assert_eq!(engine.convergence_quality().force_accepted_points, 0);
        }
    }
}
#[test]
fn current_shunts_are_qualified_by_kcl_instead_of_a_source_to_voltage_ratio() {
    let netlist =
        Netlist::parse("current shunt\nI1 0 out PWL(0 0 1n 1 2n 1 3n 0)\nR1 out 0 1u\n.end\n")
            .unwrap();
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        let result = engine.run_tran(&netlist, 4e-9, 1e-9).unwrap();
        assert_eq!(result.time.last().copied(), Some(4e-9));
        for (time, actual) in result
            .time
            .iter()
            .zip(result.try_voltage_waveform_named("out").unwrap())
        {
            let current = if *time < 1e-9 {
                *time / 1e-9
            } else if *time <= 2e-9 {
                1.0
            } else if *time < 3e-9 {
                (3e-9 - time) / 1e-9
            } else {
                0.0
            };
            assert!(
                (actual - current * 1e-6).abs() < 1e-14,
                "{dialect:?} at {time}: {actual}"
            );
        }
        assert_eq!(engine.convergence_quality().force_accepted_points, 0);
    }
}

#[test]
fn finite_linear_voltage_and_branch_states_are_not_clipped_to_global_rails() {
    let netlist = Netlist::parse(
        "scaled divider\nV1 in 0 PWL(0 0 1n 1e100 2n 1e100)\nR1 in out 1\nR2 out 0 1\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let result = engine.run_tran(&netlist, 2e-9, 1e-9).unwrap();
    assert_eq!(result.time.last().copied(), Some(2e-9));
    for (time, actual) in result
        .time
        .iter()
        .zip(result.try_voltage_waveform_named("out").unwrap())
    {
        let expected = 0.5 * (*time / 1e-9).min(1.0);
        assert!(
            (actual / 1e100 - expected).abs() < 1e-12,
            "at {time}: {actual}"
        );
    }
    assert_eq!(engine.convergence_quality().force_accepted_points, 0);
}

#[test]
fn finite_nonlinear_voltage_and_branch_states_are_not_clipped_to_global_rails() {
    for (bias, resistance) in [(5000.0_f64, 1000.0), (-5000.0, 1000.0), (5.0, 1e-14)] {
        let diode_nodes = if bias > 0.0 { "0 out" } else { "out 0" };
        let netlist = Netlist::parse(&format!(
            "reverse diode divider\nV1 in 0 PWL(0 {bias} 1n {end} 2n {end})\nR1 in out {resistance}\nR2 out 0 {resistance}\nD1 {diode_nodes} dm\n.model dm D(IS=1e-14)\n.end\n",
            end = 2.0 * bias,
        )).unwrap();
        for dialect in [
            SpiceDialect::BestAvailable,
            SpiceDialect::Ngspice,
            SpiceDialect::Xyce,
        ] {
            let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
            let dc = engine
                .run_dc_op(&netlist)
                .expect("finite reverse-bias operating point");
            assert!((dc.try_voltage_named("out").unwrap() / bias - 0.5).abs() < 1e-8);
            let result = engine
                .run_tran(&netlist, 2e-9, 1e-9)
                .unwrap_or_else(|error| {
                    panic!("{dialect:?}, bias={bias}, R={resistance}: {error}")
                });
            assert_eq!(result.time.last().copied(), Some(2e-9));
            for (time, actual) in result
                .time
                .iter()
                .zip(result.try_voltage_waveform_named("out").unwrap())
            {
                let expected = 0.5 * (1.0 + (*time / 1e-9).min(1.0));
                assert!(
                    (actual / bias - expected).abs() < 1e-8,
                    "{dialect:?}, at {time}: {actual}"
                );
            }
            assert_eq!(engine.convergence_quality().force_accepted_points, 0);
        }
    }
}

#[test]
fn forward_diode_solution_is_invariant_under_large_common_mode_shifts() {
    let grid = Arc::new(vec![0.0, 0.5e-9, 1e-9, 1.5e-9, 2e-9]);
    let mut reference: Option<Vec<f64>> = None;
    for common_mode in [0.0, 5000.0, -5000.0] {
        let netlist = Netlist::parse(&format!(
            "translated diode\nV0 base 0 {common_mode}\nV1 in base PWL(0 1 1n 2 2n 2)\nR1 in out 1k\nD1 out base dm\n.model dm D(IS=1e-14)\n.end\n"
        )).unwrap();
        let engine = Engine::new(SimulationConfig {
            locked_time_grid: Some(grid.clone()),
            convergence_config: ConvergenceConfig {
                gmin_target: 0.0,
                junction_gmin_target: 0.0,
                ..Default::default()
            },
            ..Default::default()
        });
        let result = engine.run_tran(&netlist, 2e-9, 0.5e-9).unwrap();
        assert_eq!(result.time, *grid);
        let junction: Vec<_> = result
            .try_voltage_waveform_named("out")
            .unwrap()
            .iter()
            .map(|value| value - common_mode)
            .collect();
        if let Some(expected) = &reference {
            for (actual, expected) in junction.iter().zip(expected) {
                assert!(
                    (actual - expected).abs() < 1e-8,
                    "common mode {common_mode}: {actual} versus {expected}"
                );
            }
        } else {
            reference = Some(junction);
        }
        assert_eq!(engine.convergence_quality().force_accepted_points, 0);
    }
}

const UNSATISFIABLE_TRANSIENT: &str = "\
* No real transient operating point: v^2 + v + 1 = 0
 B1 n 0 I={V(n)*V(n)+1}
 R1 n 0 1
 .tran 1u 2u uic
 .end
";

#[test]
fn nested_voltage_comparisons_keep_both_edges_of_a_short_current_pulse() {
    for (drive, predicate) in [
        ("PWL(0 0 1m 1)", "IF(V(in)>0.5001,IF(V(in)<0.5005,1,0),0)"),
        (
            "PULSE(0 1 0 1m 1m 1m 3m)",
            "IF(V(in)>0.5001,IF(V(in)<0.5005,1,0),0)",
        ),
        ("PWL(0 1 1m 0)", "IF(0.4995<V(in),IF(0.4999>V(in),1,0),0)"),
        ("PWL(0 0 500.1u 1 500.5u 1 1m 0)", "IF(V(in)>=1,1,0)"),
        ("PWL(0 0 1m 1)", "IF(TIME>500.1u,IF(TIME<500.5u,1,0),0)"),
    ] {
        let netlist = Netlist::parse(&format!(
            "* narrow current pulse\nVin in 0 {drive}\nB1 0 out I={predicate}\n\
             C1 out 0 1u\nR1 out 0 1meg\n.tran 10u 1m\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&netlist, 1e-3, 10e-6).unwrap();
        let out = result.try_voltage_waveform_named("out").unwrap();
        let expected = -1e6 * (-400e-9_f64).exp_m1() * (-499.5e-6_f64).exp();
        assert!(
            (out.last().unwrap() - expected).abs() < 1e-4,
            "{predicate}, V(out)={:?}",
            out.last()
        );
        for edge in [500.1e-6, 500.5e-6] {
            assert!(
                result.time.iter().any(|time| (time - edge).abs() < 1e-15),
                "missing edge {edge}"
            );
        }
    }
}

#[test]
fn short_voltage_pulse_sets_a_hysteretic_switch_only_after_the_rising_edge() {
    // The zero-volt control before and after the pulse is inside the
    // hysteresis band. The switch must remember the pulse, and a trial
    // crossing must never leak into a shorter retried step before the edge.
    let netlist = Netlist::parse(
        "* hysteretic gate\nVin in 0 PWL(0 0 1m 1)\nVS supply 0 1\n\
         B1 gate 0 V=IF(V(in)>0.5001,IF(V(in)<0.5005,1,0),0)\n\
         S1 supply out gate 0 latch OFF\n.model latch SW(RON=0.1 ROFF=1e9 VT=0.4 VH=0.5)\n\
         R1 out 0 1k\n.tran 10u 1m\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&netlist, 1e-3, 10e-6).unwrap();
    let gate = result.try_voltage_waveform_named("gate").unwrap();
    let out = result.try_voltage_waveform_named("out").unwrap();
    assert!(gate.iter().any(|&v| v > 0.9));
    assert!(gate.last().unwrap().abs() < 1e-9);
    for (&time, &v) in result.time.iter().zip(out) {
        if time < 500.1e-6 {
            assert!(v < 2e-6, "premature switch at {time}: {v}");
        } else if time > 500.5e-6 {
            assert!(v > 0.999, "lost switch state at {time}: {v}");
        }
    }
}

#[test]
fn a_grazing_pwl_control_does_not_open_a_strict_behavioral_gate() {
    let netlist = Netlist::parse(
        "* grazing threshold\nVin in 0 PWL(0 0 0.5m 0.5 1m 0)\n\
         B1 0 out I=IF(V(in)>0.5,1,0)\nC1 out 0 1u\nR1 out 0 1meg\n.tran 10u 1m\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&netlist, 1e-3, 10e-6).unwrap();
    assert!(
        result
            .try_voltage_waveform_named("out")
            .unwrap()
            .iter()
            .all(|out| out.abs() < 1e-12)
    );
}

#[test]
fn a_single_inclusive_pwl_touch_has_no_resolvable_pulse_area() {
    for (peak, condition) in [(1, "V(in)>=1"), (-1, "-1>=V(in)")] {
        let netlist = Netlist::parse(&format!(
            "* isolated equality\nVin in 0 PWL(0 0 0.5m {peak} 1m 0)\n\
             B1 0 out I=IF({condition},1,0)\nC1 out 0 1u\nR1 out 0 1meg\n.tran 10u 1m\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&netlist, 1e-3, 10e-6).unwrap();
        let out = result.try_voltage_waveform_named("out").unwrap();
        // The comparator is true at one instant. A 10 nV allowance covers
        // 10 fs at 1 A, allowing for numerical resolution at the touch.
        assert!(
            out.iter().all(|v| v.abs() < 1e-8),
            "{condition}, V(out)={:?}",
            out.last()
        );
    }
}

#[test]
fn xyce_nox_uses_the_candidate_time_for_behavioral_convergence() {
    let mut counts = Vec::new();
    for (nox, ramp) in [(false, "TIME*1e6"), (true, "TIME*1e6"), (true, "V(input)")] {
        let source = if ramp == "V(input)" {
            "Vin input 0 PWL(0 0 1u 1)"
        } else {
            ""
        };
        let netlist = Netlist::parse(&format!(
            "* behavioral ramp\n{source}\nB1 out 0 V={ramp}+0.1*V(out)\nR1 out 0 1k\n.tran 10n 1u\n.end\n"
        )).unwrap();
        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            numerical_policy: Some(rspice_core::config::NumericalPolicy::XYCE),
            transient_nonlinear_nox: Some(nox),
            ..SimulationConfig::default()
        });
        let result = engine.run_tran(&netlist, 1e-6, 1e-7).unwrap();
        assert_eq!(result.time.last().copied(), Some(1e-6));
        for (&time, &out) in result
            .time
            .iter()
            .zip(result.try_voltage_waveform_named("out").unwrap())
        {
            assert!(
                (out - time * 1e6 / 0.9).abs() < 1e-8,
                "{ramp}, NOX={nox}: {out} at {time}"
            );
        }
        assert_eq!(engine.convergence_quality().timestep_reductions, 0);
        counts.push(result.time.len());
    }
    assert!(
        counts[1] <= 2 * counts[0].max(counts[2]),
        "point counts {counts:?}"
    );
}

fn assert_rejected_newton_iterate_is_not_published(dialect: SpiceDialect, nox: bool) {
    let netlist = Netlist::parse(UNSATISFIABLE_TRANSIENT).expect("contract deck parses");
    let mut config = SimulationConfig::default().with_spice_dialect(dialect);
    config.transient_nonlinear_nox = Some(nox);
    config.transient_max_iterations = 2;
    config.transient_nonlinear_max_iterations = Some(2);
    config.transient_initial_timestep = Some(1.0e-6);
    config.min_timestep = 1.0e-6;
    config.max_timestep = 1.0e-6;
    let engine = Engine::new(config);

    let error = engine
        .run_tran(&netlist, 2.0e-6, 1.0e-6)
        .expect_err("an equation with no real root must fail transient convergence");
    assert!(
        matches!(error, SimulationError::ConvergenceFailed(_)),
        "unexpected error for {dialect:?}: {error}"
    );

    let quality = engine.convergence_quality();
    assert_eq!(quality.force_accepted_points, 0, "dialect={dialect:?}");
    assert!(
        quality.force_accepted_indices.is_empty(),
        "dialect={dialect:?}"
    );
}

#[test]
fn every_dialect_rejects_nonconverged_newton_points() {
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        assert_rejected_newton_iterate_is_not_published(dialect, false);
    }
    assert_rejected_newton_iterate_is_not_published(SpiceDialect::Xyce, true);
}

fn gmin_rescue_fixture() -> (Engine, Netlist) {
    let netlist = Netlist::parse(
        "cubic continuation rescue\n\
         .options gmin=0\n\
         I1 0 n PULSE(0 -2 0 1f 1f 10n 20n)\n\
         B1 n 0 I={V(n)*V(n)*V(n)-2*V(n)}\n\
         .tran 0 1f uic\n\
         .end\n",
    )
    .expect("cubic continuation fixture parses");
    let engine = Engine::new(SimulationConfig {
        spice_dialect: SpiceDialect::Xyce,
        numerical_policy: Some(rspice_core::config::NumericalPolicy::XYCE),
        transient_nonlinear_max_iterations: Some(8),
        convergence_config: ConvergenceConfig {
            gmin_initial: 10.0,
            gmin_target: 1.0e-15,
            junction_gmin_target: 0.0,
            ..Default::default()
        },
        locked_time_grid: Some(Arc::new(vec![0.0, 1.0e-15])),
        ..Default::default()
    });

    (engine, netlist)
}

#[test]
fn gmin_rescue_observes_cancellation_inside_continuation() {
    let (engine, netlist) = gmin_rescue_fixture();
    // This two-point fixture previously completed with just 51 polls, all
    // outside rescue. Cancellation at poll 65 requires checks in the walk.
    let abort = rspice_core::abort_signal::CountingAbort::new(64);
    let error = engine
        .run_tran_with_abort(&netlist, 1.0e-15, 1.0e-15, &abort)
        .expect_err("cancel a running GMIN continuation");
    assert!(matches!(error, SimulationError::Aborted), "{error}");
    assert_eq!(abort.observed_at(), Some(65));
    assert_eq!(abort.polls_after_abort(), 0);
    assert_eq!(engine.convergence_quality().force_accepted_points, 0);
}

#[test]
fn successful_gmin_rescue_is_not_counted_as_a_rejected_timestep() {
    let (engine, netlist) = gmin_rescue_fixture();
    let result = engine
        .run_tran(&netlist, 1.0e-15, 1.0e-15)
        .expect("GMIN continuation recovers the nonlinear endpoint");
    assert_eq!(
        result.time.last().expect("terminal sample").to_bits(),
        1.0e-15_f64.to_bits()
    );
    assert!(
        result
            .voltages
            .iter()
            .flatten()
            .all(|value| value.is_finite()),
        "the rescued physical solution is finite"
    );

    let voltage = *result
        .try_voltage_waveform_named("n")
        .unwrap()
        .last()
        .unwrap();
    assert!(
        (voltage + 1.769_292_354_238_631_4).abs() < 1e-6,
        "cubic root: {voltage}"
    );
    let quality = engine.convergence_quality();
    assert_eq!(
        quality.timestep_reductions, 1,
        "only the first terminal Newton rejection reduces a timestep; the second plain-Newton failure is rescued in-step"
    );
    assert_eq!(quality.force_accepted_points, 0);
}

fn coupled_edge(k: f64) -> Netlist {
    Netlist::parse(&format!(
        "force accepted edge\n.options reltol=1e-9 abstol=1e-12\nV1 in 0 PULSE(0 1 0.5 1p 1p 10 20)\nR1 in out 1k\nC1 out 0 1n\nD1 0 out dm\n.model dm D(IS=1e-14)\nR3 in p 1k\nL1 p 0 1\nL2 s 0 1\nK1 L1 L2 {k}\nR4 s 0 1k\n.end\n",
    )).unwrap()
}

#[test]
fn a_full_rank_inductance_matrix_keeps_flux_control_at_a_sharp_edge() {
    let engine = Engine::new(SimulationConfig::default());
    let result = engine.run_tran(&coupled_edge(0.5), 1.0, 1.0).unwrap();
    assert_eq!(result.time.last().copied(), Some(1.0));
    assert_eq!(engine.convergence_quality().force_accepted_points, 0);
}

/// A diode driven through a transformer's equivalent leakage inductance.
/// Adding mutual coupling to an unrelated idle pair used to force the
/// voltage predictor onto the rectifier and stall it at diode turnoff.
#[test]
fn an_idle_coupled_pair_does_not_collapse_the_step_at_diode_turnoff() {
    let run = |coupling| {
        let netlist = Netlist::parse(&format!(
            "turnoff
V1 src 0 PWL(0 0 0.1u 0 0.12u 11.988 1u 11.988 1.02u -11.988 2u -11.988)
Ls s src 49.975n
D1 s out rect
.model rect D(Is=1n N=1.05)
RL out 0 10
L1 a 0 100u
L2 b 0 25u
R1 a 0 1k
R2 b 0 1k
{coupling}
.tran 10n 2u 0 10n
.end\n"
        ))
        .unwrap();
        let engine = Engine::new(SimulationConfig::default());
        let result = engine.run_tran(&netlist, 2e-6, 10e-9).unwrap();
        assert_eq!(engine.convergence_quality().force_accepted_points, 0);
        let out = result.try_voltage_waveform_named("out").unwrap();
        assert!((out.iter().copied().fold(0.0, f64::max) - 11.42158).abs() < 1e-3);
        assert!(out.last().unwrap().abs() < 2e-8);
        result
            .time
            .windows(2)
            .map(|w| w[1] - w[0])
            .fold(f64::INFINITY, f64::min)
    };
    let control = run("");
    let coupled = run("K1 L1 L2 0.5");
    assert!(
        coupled > control / 10.0,
        "minimum step {coupled:e} vs {control:e}"
    );
}

/// A force-accept arms the conservative step-recovery caps for two recovery
/// events, not for the rest of the run. The cooldown used to be decremented
/// only inside the Newton non-convergence arm, so a timepoint force-accepted
/// out of LTE exhaustion in a run that never failed Newton again held the
/// accepted-step growth limit at 1.5x all the way to `tstop`.
///
/// The deck reaches that path without a single Newton failure, and three things
/// put it there:
///
/// * the perfectly coupled pair keeps the stressed node off ngspice device-local
///   truncation, so the generic voltage LTE is the acceptance authority there.
///   On any node a device limit covers, that limit rejects the candidate before
///   the voltage LTE is even formed, so this branch is unreachable;
/// * the 1 ps edge at t = 0.5 s leaves curvature on that node four decades
///   sharper than anything else in the run; and
/// * `reltol` 1e-9 with `abstol` 1e-12 puts the width that curvature demands
///   below this deck's integration floor of 1.0e-11 s. The tolerances are
///   load-bearing, not decoration: a predictor with an order is entitled to an
///   estimate that falls with a power of the width, so it always satisfies a
///   default `reltol` somewhere above the floor — at the defaults this same
///   deck refines to 4.4e-7 s and accepts.
///
/// The deck used to reach the floor at the default tolerances for a reason that
/// is no longer a rejection at all: after the edge's breakpoint the predictor
/// was restarted to a single point, and a constant cannot follow a ramp at any
/// width, so the demand was `abstol/slope`. R2.24 stopped forming a verdict
/// where the predictor is a constant, which is why the provocation here has to
/// be a curvature demand the tolerances cannot meet.
///
/// The diode keeps the deck nonlinear, which is what puts the growth limit on
/// the cooldown instead of on the strictly linear fast-recovery path.
#[test]
fn a_force_accepted_edge_does_not_cap_step_growth_for_the_rest_of_the_run() {
    let netlist = coupled_edge(1.0);
    let engine = Engine::new(SimulationConfig::default());
    let result = engine.run_tran(&netlist, 1.0, 1.0).unwrap();
    let quality = engine.convergence_quality();
    let last_force_accept = quality
        .force_accepted_indices
        .iter()
        .copied()
        .max()
        .expect("the 1 ps edge exhausts LTE recovery at the integration floor");
    // The provocation has to be the edge rather than anything else in a one
    // second run, and it has to be LTE exhaustion rather than a rescued Newton
    // failure - the arm this pins is the one the old cooldown never reached.
    let force_accepted_time = result.time[last_force_accept];
    assert!(
        (force_accepted_time - 0.5).abs() < 1.0e-6,
        "the force-accepted point is at {force_accepted_time} rather than on the 1 ps edge at 0.5 s"
    );
    assert_eq!(
        (quality.gmin_stepping_count, quality.source_stepping_count),
        (0, 0),
        "no convergence aid may run: a Newton failure would decay the cooldown \
         under the old rule too, and the case would stop discriminating"
    );
    let widths: Vec<f64> = result.time.windows(2).map(|w| w[1] - w[0]).collect();
    // Two accepted points after the last force-accept the budget is spent, so
    // the widest growth in the remaining tail is the ordinary 2x limit. While
    // the cooldown was stuck the same tail grew by exactly 1.5x per step.
    let widest_growth = widths
        .windows(2)
        .skip(last_force_accept + 2)
        .map(|w| w[1] / w[0])
        .fold(0.0_f64, f64::max);
    assert!(
        widest_growth > 1.9,
        "growth after the force-accepted edge peaked at {widest_growth}: the recovery caps never \
         disarmed (1.5 is the armed accepted-step growth limit)"
    );
}

/// Xyce's `.OPTIONS TIMEINT NLNEARCONV=1` makes a near-converged transient
/// Newton solve succeed with +3 and leaves the step to LTE control
/// (N_NLS_Manager.C:277-283; N_NLS_NOX_XyceTests.C:468-481 and :570-583).
/// CircuitSim90's MOS2 NAND sets it under NOX. Ignoring the option rejected
/// every near-converged solve at the 50.11 ns edge, where the internal
/// series-NMOS nodes sit at vds ~ 0, and the step collapsed to 1e-20 s; Xyce
/// 7.10 takes 357 steps over the run.
#[test]
fn xyce_nlnearconv_accepts_the_mos2_nand_near_converged_edge() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/xyce/Netlists/CircuitSim90/MOS2/nand.cir");
    let netlist = Netlist::parse_file(&path).expect("CircuitSim90 MOS2 NAND parses");
    assert_eq!(netlist.options.timeint_nl_near_convergence, Some(true));
    let engine = Engine::new(rspice_core::engine::resolve_simulation_config(
        &SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            classic_mos_model: rspice_core::config::ClassicMosModel::Xyce,
            numerical_policy: Some(rspice_core::config::NumericalPolicy::XYCE),
            ..SimulationConfig::default()
        },
        Some(&netlist.options),
        &Default::default(),
    ));
    let result = engine
        .run_tran(&netlist, 100.0e-9, 10.0e-9)
        .expect("the NAND transient passes its near-converged edge");
    assert_eq!(result.time.last().copied(), Some(100.0e-9));
    assert_eq!(engine.convergence_quality().force_accepted_points, 0);
}

/// A latch of a CMOS inverter and a resistor-load NMOS inverter, with a PMOS
/// strike device that pulls Q high from 10 ns to 15 ns. Xyce's DCOP Newton
/// starts from zero and takes its full limited step, which leaves the
/// sources' 0..5 V box on the way, and settles with Q low. Projecting each
/// iterate onto that box settled on the metastable point instead (QB 3.48 V,
/// Q 2.25 V), and a transient started there failed to converge at the
/// strike's edge, just after 10 ns.
const STRUCK_LATCH: &str = "struck latch
.model nch nmos level=3 vto=1.2 uo=700 nsub=1.1e17 nfs=1.8e12 kappa=0.02 phi=0.81
+ theta=0.06 gamma=1.74 vmax=1.9e5 eta=0.4 tox=31.5n xj=0.3u tpg=1 js=1e-7
+ cj=9.8e-4 pb=0.97 rsh=41
.model pch pmos level=3 vto=-1.17 uo=350 nsub=5.5e15 nfs=1.7e12 kappa=0.02 phi=1.2
+ theta=0.15 gamma=0.62 vmax=2.8e5 eta=1.58 tox=31.5n xj=0.3u tpg=-1 js=1e-7
+ cj=2.3e-4 pb=0.89 rsh=150
vdd vdd 0 5
vstrike g 0 pwl(0 5 10n 5 10.1n 0 15n 0 15.1n 5)
mp1 q qb vdd vdd pch w=30u l=2u as=25p ad=50p nrs=0.22 nrd=0.22
mn1 q qb 0 0 nch w=3u l=2u as=25p ad=50p nrs=0.22 nrd=0.22
mn2 qb fb 0 0 nch w=9u l=2u as=25p ad=12p nrs=0.22 nrd=0.22
rload qb vdd 10k
rfb q fb 200k
mstrike vdd g q vdd pch w=100u l=2u as=0.01p ad=0.01p
.tran 0.1n 25n
.end
";

#[test]
fn the_xyce_zero_start_settles_a_latch_where_xyce_does_and_crosses_its_strike() {
    let netlist = Netlist::parse(STRUCK_LATCH).unwrap();
    let engine = Engine::new(SimulationConfig {
        spice_dialect: SpiceDialect::Xyce,
        classic_mos_model: rspice_core::config::ClassicMosModel::Xyce,
        numerical_policy: Some(rspice_core::config::NumericalPolicy::XYCE),
        ..Default::default()
    });
    // Xyce 7.10, `Xyce latch.cir` with `.print tran precision=12 v(qb) v(q) v(fb)`.
    let xyce_start = [("qb", 4.999997925822), ("q", 3.637040550404e-4)];
    let xyce_end = [
        ("qb", 5.110108178196e-1),
        ("q", 4.999466602576),
        ("fb", 4.897405720226),
    ];

    let op = engine
        .run_dc_op(&netlist)
        .expect("the latch's operating point converges");
    for (node, xyce) in xyce_start {
        let voltage = op.try_voltage_named(node).unwrap();
        assert!(
            (voltage - xyce).abs() <= 1e-6,
            "DC V({node}) = {voltage} V, Xyce {xyce} V"
        );
    }

    let result = engine
        .run_tran(&netlist, 25.0e-9, 2.5e-9)
        .expect("the transient crosses the strike");
    assert_eq!(result.time.last().copied(), Some(25.0e-9));
    for (node, xyce) in xyce_start {
        let voltage = node_series(&result, node)[0];
        assert!(
            (voltage - xyce).abs() <= 1e-6,
            "initial V({node}) = {voltage} V, Xyce {xyce} V"
        );
    }
    // The strike flips the latch, and it holds Q high once the strike ends.
    for (node, xyce) in xyce_end {
        let voltage = *node_series(&result, node).last().unwrap();
        assert!(
            (voltage - xyce).abs() <= 1e-4,
            "final V({node}) = {voltage} V, Xyce {xyce} V"
        );
    }
}

/// Run a Xyce regression deck with its own solver and options, at
/// Xyce's default ceiling of a tenth of the window.
fn run_xyce_regression_deck(
    relative: &str,
    tstop: f64,
) -> Result<rspice_core::engine::TransientResult, SimulationError> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/xyce/Netlists")
        .join(relative);
    let netlist = Netlist::parse_file(&path).expect("Xyce regression deck parses");
    let engine = Engine::new(rspice_core::engine::resolve_simulation_config(
        &SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            numerical_policy: Some(rspice_core::config::NumericalPolicy::XYCE),
            ..SimulationConfig::default()
        },
        Some(&netlist.options),
        &Default::default(),
    ));
    engine.run_tran(&netlist, tstop, 0.1 * tstop)
}

fn node_series<'a>(result: &'a rspice_core::engine::TransientResult, node: &str) -> &'a [f64] {
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} not found in {:?}", result.node_names));
    &result.voltages[index]
}

/// POWER's `5*SQRT(V(sine))` outputs have an infinite slope where the sine
/// returns to zero at the 100 ms stop, so no step that ends on the stop passes
/// the error test. Xyce 7.10 never takes one: its run is finished once the
/// clock is within 1e-10 of the span (`StepErrorControl::isFinished`,
/// N_TIA_StepErrorControl.h:158-163), and its last point is
/// 0.0999999999905671622 s, 210 steps with 35 rejected. Stretching every
/// retry back onto the stop exhausted LTE recovery at t = 0.1 s, dt = 4.5e-16.
#[test]
fn a_xyce_run_finishes_inside_its_finish_window_short_of_a_singular_stop() {
    let result = run_xyce_regression_deck("POWER/power_polarity_b_e_f_g_h_trap.cir", 0.1)
        .expect("the run finishes before the singular stop");
    let last = *result.time.last().unwrap();
    assert!(
        last < 0.1 && 0.1 - last < 1.0e-10 * 0.1,
        "the run ended at {last:e}, not inside Xyce's finish window"
    );
    // EV1 = 5*SQRT(V(bv1_1)) with BV1 = 2*sin(10*pi*t): resistive, so exact.
    let ev1 = node_series(&result, "ev1_1");
    for (index, &time) in result.time.iter().enumerate().step_by(7) {
        let exact = 5.0
            * (2.0 * (10.0 * std::f64::consts::PI * time).sin())
                .max(0.0)
                .sqrt();
        assert!(
            (ev1[index] - exact).abs() <= 1.0e-6 + 1.0e-6 * exact,
            "V(ev1_1) at {time:e} s is {}, exact {exact}",
            ev1[index]
        );
    }
}

/// vbicNand's subcircuit supply nodes float: picoampere junction and GMIN
/// currents set their level, so the circuit's conductance there is ~1e-12 S,
/// while each VBIC 1.3's RBP=1e-9 sits on the 1 mOhm floor (1e3 S). The
/// OneStep order-2 history 0.5*(F_prev-B_prev) took that branch through its
/// absolute companion J*x-I, whose rounding (~1e3*0.8 V*eps = 1e-13 A) it then
/// injected into every step. With no charge to damp it, the static first 2 us
/// rang with growing amplitude until LTE recovery was exhausted at 0.8 us
/// (dt 1.8e-21). Xyce 7.10 sums F from device loads; it holds V(OUT2) at
/// 0.8175760 within 1e-8 there, on a 0.2 us grid.
#[cfg(feature = "veriloga-model-vbic13")]
#[test]
fn a_xyce_vbic_history_carries_no_companion_rounding_into_a_floating_supply() {
    let result =
        run_xyce_regression_deck("Certification_Tests/BUG_1007_SON/vbicNand0.cir", 10.0e-6)
            .expect("the VBIC NAND transient holds its static interval");
    let out2 = node_series(&result, "out2");
    let plateau: Vec<(f64, f64)> = result
        .time
        .iter()
        .copied()
        .zip(out2.iter().copied())
        .filter(|(time, _)| (0.5e-6..1.9e-6).contains(time))
        .collect();
    assert!(
        plateau.len() >= 5,
        "the static interval has {} points",
        plateau.len()
    );
    for (time, voltage) in plateau {
        assert!(
            (voltage - 0.817_576_0).abs() < 1.0e-7,
            "V(OUT2) at {time:e} s is {voltage}, Xyce 0.8175760"
        );
    }
}

/// A memristor's rate, `5e7·v − 2.5e7·(|v+1.6| − |v−1.6|)`, cancels to zero
/// below its threshold, but in floating point its large terms leave their
/// rounding, about 1e-8 A, in the row of the LAPLACE integrator it drives,
/// where the matrix's own rounding floor counts none of it. The ngspice
/// controller's residual test refused candidates over that noise that the update
/// test had accepted, and a dozen such cells cut the step hundreds of times
/// in their first 0.1 ms, each refused attempt running Newton to its limit.
/// With each behavioral row allowed the rounding of its values, Newton
/// converges a step attempt in no more iterations, on average, than on a twin
/// whose rate is written without the cancellation and carries no noise;
/// without it, it takes more.
/// The last bit of thirty volts across a milliohm is that of a current of
/// several picoamperes, more than the current tolerance. Nothing but that may
/// be left of a step's balance, and the step is solved.
#[test]
fn a_diode_behind_a_milliohm_takes_every_step_at_a_high_voltage() {
    use rspice_core::config::PhaseTimings;

    for beside_the_load in ["", "CL p 0 1m\n"] {
        let netlist = Netlist::parse(&format!(
            "* power rectifier\n\
             V1 a 0 SIN(0 100 50)\n\
             D1 a p DP\n\
             RL p 0 10\n\
             {beside_the_load}.model DP D IS=1e-9 RS=1m\n\
             .end\n"
        ))
        .unwrap();
        let timings = Arc::new(PhaseTimings::default());
        let engine = Engine::new(SimulationConfig {
            phase_timings: Some(Arc::clone(&timings)),
            ..SimulationConfig::default()
        });
        let result = engine
            .run_tran(&netlist, 2e-3, 1e-6)
            .unwrap_or_else(|error| panic!("{beside_the_load:?}: {error}"));
        let work = timings.take();
        assert!(
            work.transient_rejected_steps <= 10,
            "{beside_the_load:?}: {} steps rejected",
            work.transient_rejected_steps
        );
        assert!(
            work.transient_newton_iterations <= 3 * work.transient_accepted_steps,
            "{beside_the_load:?}: {} iterations for {} steps",
            work.transient_newton_iterations,
            work.transient_accepted_steps
        );
        let across = |time: f64| 100.0 * (2.0 * std::f64::consts::PI * 50.0 * time).sin();
        let load = node_series(&result, "p");
        let (&time, &found) = result.time.iter().zip(load).next_back().unwrap();
        let drop = across(time) - found;
        assert!((0.5..0.8).contains(&drop), "{beside_the_load:?}: {drop} V");
    }
}

#[test]
fn a_cancelling_behavioral_rate_converges_like_its_exact_twin() {
    use rspice_core::config::PhaseTimings;
    let deck = |rate: &dyn Fn(usize) -> String| {
        let mut deck = String::from(
            "* a dozen memristor rates on LAPLACE integrators\nvin in 0 sin(0 3 1k)\n",
        );
        for i in 1..=12 {
            let rate = rate(i);
            deck += &format!(
                "r{i} in m{i} {}\n\
                 e{i} s{i} 0 laplace {{({rate})*if({rate}>0, \
                 if(3000-v(s{i})>=10,1,if(3000-v(s{i})>0,(3000-v(s{i}))/10,0)), \
                 if(v(s{i})+6000>=1,1,if(v(s{i})+6000>0,(v(s{i})+6000)/1,0)))}} = {{1/s}}\n\
                 bm{i} m{i} 0 i=v(m{i})/(7000+v(s{i}))\n",
                1000 + i
            );
        }
        Netlist::parse(&(deck + ".end\n")).unwrap()
    };
    let cancelling = deck(&|i| format!("5e7*v(m{i})-2.5e7*(abs(v(m{i})+1.6)-abs(v(m{i})-1.6))"));
    let exact = deck(&|i| format!("5e7*(v(m{i})-max(-1.6,min(1.6,v(m{i}))))"));
    let run = |netlist: &Netlist, floor: bool| {
        rspice_core::engine::set_behavioral_rounding_floor(floor);
        let timings = Arc::new(PhaseTimings::default());
        let engine = Engine::new(SimulationConfig {
            phase_timings: Some(Arc::clone(&timings)),
            numerical_policy: Some(rspice_core::config::NumericalPolicy::NGSPICE),
            ..SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice)
        });
        engine
            .run_tran(netlist, 2e-4, 1e-6)
            .unwrap_or_else(|error| panic!("transient: {error}"));
        let work = timings.take();
        (
            work.transient_newton_iterations,
            work.transient_accepted_steps + work.transient_rejected_steps,
        )
    };
    // Whether `a` took more Newton iterations a step attempt than `b`.
    let more = |a: (u64, u64), b: (u64, u64)| a.0 * b.1 > b.0 * a.1;
    let twin = run(&exact, false);
    let noisy = run(&cancelling, false);
    let floored = run(&cancelling, true);
    rspice_core::engine::set_behavioral_rounding_floor(true);
    assert!(
        more(noisy, twin),
        "without the floor the cancelling rate takes {noisy:?} (Newton iterations, step \
         attempts), the twin {twin:?}"
    );
    assert!(
        !more(floored, twin),
        "with the floor the cancelling rate takes {floored:?} (Newton iterations, step \
         attempts), the twin {twin:?}"
    );
}

// Both conditions can be false during every proposed 10 us step. Within
// each expected window the current is 1 A, with RC = 1 s.
fn check_pwl_windows(drive: &str, predicate: &str, stop: f64, starts: &[f64]) {
    let netlist = Netlist::parse(&format!(
        "* narrow current pulse\n{drive}\nB1 0 out I={predicate}\n\
         C1 out 0 1u\nR1 out 0 1meg\n.tran 10u {stop}\n.end"
    ))
    .unwrap();
    let engine = Engine::default();
    let result = engine.run_tran(&netlist, stop, 10e-6).unwrap();
    let mut expected = 0.0;
    for &start in starts {
        for edge in [start, start + 400e-9] {
            assert!(
                result.time.iter().any(|time| (time - edge).abs() < 1e-15),
                "{drive} {predicate}: missing edge {edge}"
            );
        }
        expected += -1e6 * (-400e-9_f64).exp_m1() * (start + 400e-9 - stop).exp();
    }
    let measured = result
        .try_voltage_waveform_named("out")
        .unwrap()
        .last()
        .unwrap();
    assert!(
        (measured - expected).abs() < 1e-4 * starts.len() as f64,
        "{drive} {predicate}: {measured} V, expected {expected} V"
    );
    assert_eq!(engine.convergence_quality().force_accepted_points, 0);
}

#[test]
fn pwl_step_functions_keep_narrow_windows_on_both_slopes() {
    for gate in [
        "u(V(p)-.5001)-u(V(p)-.5005)",
        "(sgn(V(p)-.5001)-sgn(V(p)-.5005))/2",
        "gt0(V(p)-.5001)-ge0(V(p)-.5005)",
        // The 1e-12 expression tolerance moves these edges by 1 mV.
        "stp(1n*(V(p)-.4991))-stp(1n*(V(p)-.4995))",
        "eq0(5n*(V(p)-.5003))",
    ] {
        check_pwl_windows(
            "Vp p 0 PWL(0 0 1m 1 2m 0) R=0",
            gate,
            4e-3,
            &[500.1e-6, 1499.5e-6, 2500.1e-6, 3499.5e-6],
        );
    }
}

#[test]
fn pwl_voltage_driven_tables_and_clamps_keep_the_triangle_charge() {
    // V(p)-V(ref) crosses zero at 501.378 us with a slope of 1 V/ms.
    // The 1 mA triangle is only 200 ns wide, well inside one proposed step.
    for pulse in [
        "table(V(p),0,0,V(ref)-100u,0,V(ref),1,V(ref)+100u,0,1.2,0)",
        "pwl(V(p,ref),-1,0,-100u,0,0,1,100u,0,1,0)",
        "table(abs(V(p,ref)),0,1,100u,0)",
        "pwl(abs(V(p,ref)),0,1,100u,0,1,0)",
        "limit(1e4*V(p,ref)+1,0,1)-u2(1e4*V(p,ref))",
    ] {
        let net = Netlist::parse(&format!(
            "* triangle\nVp p 0 PWL(0 0 1m 1.2)\nVref ref 0 PWL(0 .501378 1m .701378)\n\
             B1 0 out I=1m*({pulse})\nR1 out 0 1G\nC1 out 0 1n\n.tran 0 1m\n.end"
        ))
        .unwrap();
        let result = Engine::default()
            .run_tran(&net, 1e-3, 1e-3 / 1024.)
            .unwrap();
        for knot in [501.278e-6, 501.378e-6, 501.478e-6] {
            assert!(
                result.time.iter().any(|t| (t - knot).abs() < 1e-15),
                "{pulse}: {knot}"
            );
        }
        let last = result
            .try_voltage_waveform_named("out")
            .unwrap()
            .last()
            .unwrap();
        let expected = 0.1 * (-498.622e-6_f64).exp();
        assert!((last - expected).abs() < 5e-5, "{pulse}: {last} V");
    }
}

#[test]
fn magnitude_windows_keep_both_crossings_of_the_control() {
    // A 100 ns window is shorter than the default step ceiling. Both
    // ends of a trial can be outside it even on a strictly linear ramp.
    for condition in [
        "abs(V(in)-0.501378)<50u",
        "50u>=abs(0.501378-V(in))",
        "(V(in)-0.501378)^2<2.5e-9",
        "2.5e-9>=sqr(V(in)-0.501378)",
    ] {
        let net = Netlist::parse(&format!(
            "* window\nVin in 0 PWL(0 0 1m 1)\nB1 0 out I=if({condition},1m,0)\n\
             R1 out 0 1G\nC1 out 0 1n\n.tran 0 1m\n.end"
        ))
        .unwrap();
        let trace = Engine::default()
            .run_tran(&net, 1e-3, 1e-3 / 1024.)
            .unwrap();
        let last = trace
            .try_voltage_waveform_named("out")
            .unwrap()
            .last()
            .unwrap();
        let expected = -1e6 * (-100e-9_f64).exp_m1() * (-498.572e-6_f64).exp();
        assert!(
            (last - expected).abs() < 1e-5,
            "{condition}: {last} V, expected {expected} V"
        );
    }

    // Only the negative control has the knot where the slope reverses.
    for condition in [
        "abs(V(p,n)-0.5003)<0.0002",
        "4e-8>pow(V(p,n)-0.5003,2)",
        "(V(p,n)-0.5003)*(V(p,n)-0.5003)<=4e-8",
    ] {
        check_pwl_windows(
            "Vp p 0 PWL(0 0 1m 1)\nVn n 0 PWL(0 0 600u 0 1m .8)",
            &format!("IF({condition},1,0)"),
            1e-3,
            &[500.1e-6, 699.5e-6],
        );
    }
}

#[test]
fn affine_and_differential_pwl_drives_keep_short_pulses() {
    // The published and physical ramp evaluations round to different
    // sides of a strict comparison at the end of this 400 ns pulse.
    check_pwl_windows(
        "Vp p 0 PWL(0 .1 1m 1.1)",
        "IF(V(p)>0.5001,IF(V(p)<0.5005,1,0),0)",
        1e-3,
        &[400.1e-6],
    );
    for (drive, input) in [
        ("Vp p 0 PWL(0 0 1m 1.2)\nVn n 0 PWL(0 0 1m 0.2)", "V(p,n)"),
        // Large common mode makes the interpolated root miss by many
        // representable times. The source evaluations must still bracket it.
        ("Vp p 0 PWL(0 0 1m 1001)\nVn n 0 PWL(0 0 1m 1000)", "V(p,n)"),
        ("Vp p 0 PWL(0 1 1m 2)\nVn n 0 1", "V(p) - V(n)"),
        ("Vp p n PWL(0 0 1m 1)\nRn n 0 1k", "V(p,n)"),
        ("Vp n p PWL(0 1 1m 0)\nRn n 0 1k", "1 + V(p,n)"),
        ("Vp p 0 PWL(0 0 1m .5)", "2 * V(p)"),
        ("Vp p 0 PWL(0 0 1m 1)\nE1 q 0 p 0 1", "V(q)"),
        (
            "Vp p 0 PWL(0 0 1m 1)\nE1 0 u 0 p 4\nE2 q 0 u 0 -2",
            "-V(q) / 8",
        ),
    ] {
        let test = format!("IF(({input})>0.5001,IF(0.5005>({input}),1,0),0)");
        check_pwl_windows(drive, &test, 1e-3, &[500.1e-6]);
    }
}

#[test]
fn only_the_negative_control_has_the_knot_between_two_short_pulses() {
    // V(p,n) starts and ends below the threshold. Splitting at n's knot
    // exposes one crossing of the narrow window in each direction.
    check_pwl_windows(
        "Vp p 0 PWL(0 0 1m 1)\nVn n 0 PWL(0 0 600u 0 1m .8)",
        "IF(V(p)>V(n)+0.5001,IF(V(p,n)<0.5005,1,0),0)",
        1e-3,
        &[500.1e-6, 699.5e-6],
    );
}

#[test]
fn file_pwl_comparisons_use_the_scaled_knots_and_repeat_seam() {
    use rspice_core::device::pwl_file::{register_table, unregister_table};

    let path = "rspice-transient-pwl-crossings.csv";
    register_table(path, Arc::from(&b"0 0\n1 .5\n2 0\n"[..]));
    let gate = "IF(abs(V(p)-.5003)<.0002,1,0)";
    check_pwl_windows(
        &format!("Vp p 0 AC 1 PWL(FILE='{path}' TSCALE=1m VSCALE=2 TD=100u)"),
        gate,
        2.1e-3,
        &[600.1e-6, 1599.5e-6],
    );
    // Both ramps now precede TD. The native dialect applies the
    // offset to the whole waveform, including the reversal at 1.1 ms.
    check_pwl_windows(
        &format!("Vp p 0 PWL(FILE='{path}' TSCALE=1m VSCALE=2 TOFFSET=-2m TD=2.1m)"),
        gate,
        2.1e-3,
        &[600.1e-6, 1599.5e-6],
    );
    check_pwl_windows(
        &format!("Vp p 0 PWL(FILE='{path}' TSCALE=1m VSCALE=2 R=0)"),
        gate,
        4e-3,
        &[500.1e-6, 1499.5e-6, 2500.1e-6, 3499.5e-6],
    );
    unregister_table(path);
}

#[test]
fn repeated_pwl_drives_keep_both_slopes_and_the_seam() {
    let test = "IF(V(p)>0.5001,IF(V(p)<0.5005,1,0),0)";
    check_pwl_windows(
        "Vp p 0 PWL(0 0 1m 1 2m 0) R=0",
        test,
        4e-3,
        &[500.1e-6, 1499.5e-6, 2500.1e-6, 3499.5e-6],
    );
    // Repeat begins inside the first segment. Its low portion expires.
    check_pwl_windows(
        "Vp p 0 PWL(0 0 1m 1 2m 0) R=0.75m",
        test,
        3.25e-3,
        &[500.1e-6, 1499.5e-6, 2749.5e-6],
    );
    // The reset discontinuity is the falling edge of the pulse.
    check_pwl_windows(
        "Vp p 0 PWL(0 0 1m 1) R=0",
        "IF(V(p)>0.9996,1,0)",
        2.5e-3,
        &[999.6e-6, 1999.6e-6],
    );
}

#[test]
fn repeated_pulse_drives_keep_nested_comparisons_on_both_slopes() {
    check_pwl_windows(
        "Vp p 0 DC 0 PULSE(0 .5 100u 1m 1m 1m 4m)\nE1 q 0 p 0 2",
        "IF(V(q)>0.5001,IF(V(q)<0.5005,1,0),0)",
        8e-3,
        &[600.1e-6, 2599.5e-6, 4600.1e-6, 6599.5e-6],
    );
}

#[test]
fn pwl_thresholds_distinguish_equalities_and_instantaneous_jumps() {
    check_pwl_windows(
        "Vp p 0 PWL(0 0 500.1u 1 500.5u 1 1m 0)",
        "IF(2*V(p)==2,1,0)",
        1e-3,
        &[500.1e-6],
    );
    check_pwl_windows(
        "Vp p 0 PWL(0 0 500.1u 0 500.1u 1 500.5u 1 500.5u 0 1m 0)",
        "IF(V(p)>0.5,1,0)",
        1e-3,
        &[500.1e-6],
    );
}

#[test]
fn ngspice_time_targets_recover_a_newton_cycle_without_losing_order() {
    // At 3 ns both circuits reduce to v + clamp(2v - 0.5, 0, 1) = 1.
    // Newton alternates between 0 and 1. The half step is the physical root.
    for load in [
        // The first GMIN shunt cancels this active load's initial slope.
        "R1 n 0 1k\nB1 n 0 I={-2m*V(n)-1m*min(max(2*V(n)-0.5,0),1)}\nI1 n 0 PWL(0 0 2n 0 3n 1m)",
        // Trapezoidal adds 2C/h = 0.5 S to 1/R. Dropping to backward
        // Euler on the retry gives 6/11 V instead of 1/2 V.
        "R1 n 0 2\nC1 n 0 0.25n\nB1 n 0 I={min(max(2*V(n)-0.5,0),1)}\nI1 0 n PWL(0 0 2n 0 3n 1)",
    ] {
        let deck = Netlist::parse(&format!("two cycle\n{load}\n.tran 1n 3n\n.end\n")).unwrap();
        let grid = Arc::new(vec![0., 1e-9, 2e-9, 3e-9]);
        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Ngspice,
            numerical_policy: Some(rspice_core::config::NumericalPolicy::NGSPICE),
            transient_nonlinear_max_iterations: Some(12),
            locked_time_grid: Some(grid.clone()),
            ..Default::default()
        });
        let result = engine.run_tran(&deck, 3e-9, 1e-9).unwrap();
        assert_eq!(&result.time, grid.as_ref());
        let voltage = result.try_voltage_waveform_named("n").unwrap()[3];
        assert!((voltage - 0.5).abs() < 1e-9, "{load}: {voltage}");
        let quality = engine.convergence_quality();
        assert_eq!(quality.force_accepted_points, 0);
        assert_eq!(quality.timestep_reductions, 0);
    }
}
