//! Engine pins for Verilog-A transient timestep control.
//!
//! `$bound_step` caps the step the engine takes while the device is
//! active, so a transient over a quiet circuit must produce steps no
//! larger than the bound (the stepper would otherwise stride far wider).

use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::Netlist;
use rspice_veriloga_runtime::GENERATED_DDT_TIMESTEP_FLOOR;
use std::io::Write;

fn write_model(name: &str, source: &str) -> String {
    let dir = std::env::temp_dir().join("rspice_va_timestep_tests");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join(name);
    let mut file = std::fs::File::create(&path).expect("create model file");
    file.write_all(source.as_bytes()).expect("write model");
    path.display().to_string().replace('\\', "/")
}

const BOUNDED_RES: &str = r#"
`include "disciplines.vams"
module bres(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1000.0 from (0:inf);
    parameter real maxstep = 1.0e-7 from [0:inf);
    analog begin
        $bound_step(maxstep);
        I(p, n) <+ V(p, n) / r;
    end
endmodule
"#;

#[test]
fn timer_tolerance_is_checked_after_instance_overrides() {
    let model = write_model(
        &format!("event_tt_{}.va", std::process::id()),
        "module event_tt(q); inout q; electrical q;
           parameter real tt=2p;
           integer count;
           analog begin
             @(timer(1n,1n,tt-1p,1)) count=count+1;
             V(q)<+count;
           end endmodule",
    );
    let run = |value| {
        let deck = Netlist::parse(&format!(
            "event constraints\nX1 out event_tt tt={value}\n.va \"{model}\" event_tt\n.end\n"
        ))
        .unwrap();
        Engine::new(SimulationConfig::default()).run_tran(&deck, 2.5e-9, 300e-12)
    };
    for value in ["2p", "1p"] {
        let waveform = run(value).unwrap();
        for tick in [1e-9, 2e-9] {
            assert!(
                waveform.time.iter().any(|&t| (t - tick).abs() < 1e-22),
                "{value}: {:?}",
                waveform.time
            );
        }
    }
    let error = run("0.5p").unwrap_err().to_string();
    assert!(
        error.contains("timer time_tol") && error.contains("nonnegative"),
        "{error}"
    );
    let _ = std::fs::remove_file(model);
}

#[test]
fn gated_timer_restart_before_at_and_after_arming_and_firing() {
    let model = write_model(
        &format!("gated_restart_{}.va", std::process::id()),
        "module clock(q,stamp,noise); output q,stamp,noise; electrical q,stamp,noise;
           integer armed,hits,seed,sample; real tc;
           analog begin
             @(initial_step) seed=91;
             @(timer(1.022n)) armed=1;
             @(timer(1.021n,1n,0,armed)) begin
               hits=hits+1; tc=$abstime; sample=$random(seed);
             end
             V(q)<+hits; V(stamp)<+tc*1e9; V(noise)<+sample*1e-9;
           end endmodule",
    );
    let deck = format!("gated checkpoint\nX1 q stamp noise clock\n.va \"{model}\" clock\n.end\n");
    let stop = 2.5e-9;
    let step = 300e-12;
    let reference = Engine::new(SimulationConfig::default())
        .run_tran(&Netlist::parse(&deck).unwrap(), stop, step)
        .unwrap();
    let node = |name: &str| {
        reference
            .node_names
            .iter()
            .position(|s| s.eq_ignore_ascii_case(name))
            .unwrap()
    };
    assert_eq!(reference.voltages[node("q")].last(), Some(&1.0));
    assert!((reference.voltages[node("stamp")].last().unwrap() - 2.021).abs() < 1e-12);
    for edge in [1.022e-9, 2.021e-9] {
        let i = reference
            .time
            .iter()
            .position(|&t| (t - edge).abs() < 1e-22)
            .unwrap();
        for &split in &reference.time[i - 1..=i + 1] {
            let baseline = super::transient_checkpoint::assert_scheduled_deck_resumes_exactly(
                "gated timer",
                &deck,
                stop,
                split,
                step,
                SimulationConfig::default(),
            );
            assert_eq!(baseline.time, reference.time);
            assert_eq!(baseline.voltages, reference.voltages);
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn zero_tolerance_timer_pairs_use_the_physical_clock_floor() {
    let ulp = 1.0_f64.next_up() - 1.0;
    // At the 1 s binade the physical clock reserves eight representable
    // increments. With TMAX=100 us this exceeds the 1e-15 s dialect minimum.
    // At equality the second deadline must remain independently reachable.
    for (maximum, offset) in [(100e-6_f64, 4), (100e-6, 8), (0.1, 32)] {
        let target = 1.0 + offset as f64 * ulp;
        let minimum = (maximum * 1e-11).max(8.0 * ulp);
        let model = write_model(
            &format!("adjacent_{}_{offset}.va", std::process::id()),
            &format!(
                "module pair(a,b,order); output a,b,order; electrical a,b,order;
                 real first=1.0,second=1.0; integer hits;
                 analog begin
                   @(timer({target:.17e},0,0)) begin second=$abstime; hits=10*hits+2; end
                   @(timer(1.0,0,0)) begin first=$abstime; hits=10*hits+1; end
                   V(a)<+(first-1.0)*4503599627370496.0;
                   V(b)<+(second-1.0)*4503599627370496.0;
                   V(order)<+hits;
                 end endmodule"
            ),
        );
        let deck = Netlist::parse(&format!(
            "adjacent clocks\nX1 a b order pair\n.va \"{model}\" pair\n.end\n"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, 1.01, maximum);
        let _ = std::fs::remove_file(model);
        if target - 1.0 < minimum {
            let error = result.unwrap_err().to_string();
            for expected in [
                "resolution".to_owned(),
                format!("{target:.17e}"),
                "achievable".to_owned(),
                format!("{minimum:.17e}"),
            ] {
                assert!(error.contains(&expected), "{error}");
            }
        } else {
            assert_eq!(target - 1.0, minimum);
            let result = result.unwrap();
            assert!(result.time.contains(&1.0) && result.time.contains(&target));
            for (name, expected) in [("a", 0.0), ("b", offset as f64), ("order", 12.0)] {
                let node = result
                    .node_names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case(name))
                    .unwrap();
                assert_eq!(
                    result.voltages[node].last(),
                    Some(&expected),
                    "{name}, minimum={minimum:.17e} s"
                );
            }
        }
    }
}

#[test]
fn deferred_newton_hint_costs_one_extra_iteration_at_the_timer() {
    for step_hint in [false, true] {
        let cost = |retry: bool| {
            let newton = if retry { "$discontinuity(-1);" } else { "" };
            let transient = if step_hint { "$discontinuity(0);" } else { "" };
            let model = write_model(
                &format!("event_retry_{}_{retry}_{step_hint}.va", std::process::id()),
                &format!(
                    "module event_retry(p); inout p; electrical p;
                         analog begin
                            @(timer(1.0)) begin $bound_step(0.5); {newton} {transient} end
                            I(p)<+V(p);
                         end endmodule"
                ),
            );
            let deck = Netlist::parse(&format!(
                "event retry\nX1 out event_retry\nI1 0 out 1\n.va \"{model}\" event_retry\n.end\n"
            ))
            .unwrap();
            let engine = Engine::new(SimulationConfig::default());
            let result = engine.run_tran(&deck, 2.0, 0.25).unwrap();
            let _ = std::fs::remove_file(model);
            assert!(result.time.contains(&1.0));
            let quality = engine.convergence_quality();
            (
                result.time,
                quality.total_iterations,
                quality.timestep_reductions,
            )
        };
        let (points, iterations, reductions) = cost(false);
        let (after, retried, rejected) = cost(true);
        assert_eq!(
            points, after,
            "Newton-only effects do not introduce time points"
        );
        assert_eq!(retried, iterations + 1, "exactly one Newton retry");
        assert_eq!(rejected, reductions);
    }
}

#[test]
fn a_timer_caps_exactly_the_outgoing_interval() {
    let model = write_model(
        &format!("event_cap_{}.va", std::process::id()),
        "module event_cap(p); inout p; electrical p;
         analog begin
            $bound_step(0.5);
            @(timer(1.0)) $bound_step(1e-5);
            I(p)<+V(p);
         end endmodule",
    );
    let deck = Netlist::parse(&format!(
        "event cap\nX1 out event_cap\nI1 0 out 1\n.va \"{model}\" event_cap\n.end\n"
    ))
    .unwrap();
    for spice_dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let result = Engine::new(SimulationConfig {
            spice_dialect,
            ..SimulationConfig::default()
        })
        .run_tran(&deck, 2.0, 0.25)
        .unwrap();
        let at = result
            .time
            .iter()
            .position(|time| *time == 1.0)
            .expect("timer landing");
        let dt = result.time[at + 1] - result.time[at];
        assert!(
            dt > 0.0 && dt <= 1e-5 + f64::EPSILON,
            "{spice_dialect:?}: dt={dt}"
        );
        assert!(
            result.time[at + 1..].windows(2).any(|w| w[1] - w[0] > 1e-4),
            "cap did not expire"
        );
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn switch_branch_currents_follow_both_transient_mode_changes() {
    let model = write_model(
        &format!("switch_modes_{}.va", std::process::id()),
        "module switched(p,c); inout p,c; electrical p,c; analog if(V(c)>0.5) V(p)<+2*I(p); else I(p)<+3*V(p); endmodule",
    );
    let netlist=Netlist::parse(&format!("* switched source transient\nI1 0 out DC 1\nVC control 0 PWL(0 0 1n 0 1.01n 1 2n 1 2.01n 0 3n 0)\nX1 out control switched\n.va \"{model}\" switched\n.end\n")).unwrap();
    for spice_dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let result = Engine::new(SimulationConfig {
            spice_dialect,
            ..SimulationConfig::default()
        })
        .run_tran(&netlist, 3e-9, 1e-10)
        .unwrap_or_else(|error| panic!("{spice_dialect:?}: {error}"));
        let out = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .unwrap();
        let control = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("control"))
            .unwrap();
        let mut modes = [false; 2];
        for (voltage, control) in result.voltages[out].iter().zip(&result.voltages[control]) {
            let potential = *control > 0.5;
            modes[usize::from(potential)] = true;
            let expected = if potential { 2.0 } else { 1.0 / 3.0 };
            assert!(
                (voltage - expected).abs() < 1e-8,
                "{spice_dialect:?}: control={control}, output={voltage}, expected {expected}"
            );
        }
        assert_eq!(modes, [true, true]);
        assert!((result.voltages[out].last().unwrap() - 1.0 / 3.0).abs() < 1e-8);
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn nonconvergence_stops_at_the_veriloga_integration_floor() {
    let model = write_model(
        &format!("floor_recovery_{}.va", std::process::id()),
        "module floor_recovery(p); inout p; electrical p; analog begin if ($abstime >= 1e-9) I(p)<+V(p)*V(p)+V(p)+1; else I(p)<+V(p); end endmodule\n",
    );
    let netlist = Netlist::parse(&format!(
        "integration floor\nX1 p floor_recovery\n.va \"{model}\" floor_recovery\n.end\n"
    ))
    .unwrap();
    for spice_dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let error = Engine::new(SimulationConfig {
            spice_dialect,
            ..SimulationConfig::default()
        })
        .run_tran(&netlist, 3e-9, 1e-10)
        .expect_err("the post-switch equation has no real equilibrium");
        assert!(
            matches!(error, rspice_core::SimulationError::ConvergenceFailed(_)),
            "{spice_dialect:?} recovery must stop before requesting unsupported integration coefficients: {error}"
        );
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn gated_timer_callbacks_and_left_limits_are_stable_across_step_sizes() {
    let gate = "@(timer(1.022n)) enabled=1;";
    let timers = "@(timer(1.021n,1n,0,enabled)) begin n=n+1; fired=$abstime; end
                  @(timer(1.021n,0,0,enabled)) n=n+10;
                  @(timer(1.023n,1n,0,enabled)) begin m=m+1; other=$abstime; end";
    for (variant, events) in [format!("{gate} {timers}"), format!("{timers} {gate}")]
        .into_iter()
        .enumerate()
    {
        let model = write_model(
            &format!("gated_timer_{}_{variant}.va", std::process::id()),
            &format!(
                "module gated(q,t,c,u); inout q,t,c,u; electrical q,t,c,u;
                 integer n,m,enabled; real fired,other;
                 analog begin {events}
                    V(q)<+n; V(t)<+fired*1e12; V(c)<+m; V(u)<+other*1e12;
                 end endmodule"
            ),
        );
        let deck = Netlist::parse(&format!(
            "gated timer\n.va \"{model}\"\nX1 q t c u gated\n.end\n"
        ))
        .unwrap();
        for max_step in [300e-12, 20e-12, 0.5e-12] {
            let result = Engine::default().run_tran(&deck, 2.5e-9, max_step).unwrap();
            let trace = |name: &str| {
                let index = result
                    .node_names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case(name))
                    .unwrap();
                &result.voltages[index]
            };
            for (count, callback, expected) in
                [("q", "t", &[2021.0][..]), ("c", "u", &[1023.0, 2023.0][..])]
            {
                // Check the callback captured in the event body independently
                // from the first solved point showing the new output value.
                let (levels, stamps) = (trace(count), trace(callback));
                let mut hits = 0;
                for i in 1..result.time.len() {
                    if levels[i] - levels[i - 1] > 0.5 {
                        let nominal = expected[hits];
                        assert!((result.time[i - 1] * 1e12 - nominal).abs() < 1e-8);
                        assert!((stamps[i] - nominal).abs() < 1e-8);
                        assert!((levels[i - 1] - hits as f64).abs() < 1e-10);
                        hits += 1;
                    }
                    assert!((levels[i] - hits as f64).abs() < 1e-10);
                }
                assert_eq!(
                    hits,
                    expected.len(),
                    "site {count}, maximum step {max_step:e}"
                );
            }
        }
        let _ = std::fs::remove_file(model);
    }
}

#[test]
fn a_live_timer_enable_is_sampled_inside_the_trial_at_each_nominal_deadline() {
    for (index, gate, expected) in [
        (0, "V(a)>1.020999 && V(a)<1.021001", 1021.0),
        (1, "$abstime>2.020999n && $abstime<2.021001n", 2021.0),
        (2, "V(a)>1.0215", 2021.0),
    ] {
        let model = write_model(
            &format!("live_timer_{}_{index}.va", std::process::id()),
            &format!(
                "module gated(a,q,t); inout a,q,t; electrical a,q,t;
                 integer enabled,n; real fired;
                 analog begin
                    enabled={gate};
                    @(timer(1.021n,1n,0,enabled)) begin n=n+1; fired=$abstime; end
                    V(q)<+n; V(t)<+fired*1e12;
                 end endmodule"
            ),
        );
        let deck = Netlist::parse(&format!(
            "live gate\n.va \"{model}\"\nV1 a 0 pwl(0 0 2.5n 2.5)\nX1 a q t gated\n.end\n"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, 2.5e-9, 300e-12).unwrap();
        let _ = std::fs::remove_file(model);
        for (name, value) in [("q", 1.0), ("t", expected)] {
            let index = result
                .node_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case(name))
                .unwrap();
            let actual = result.voltages[index].last().unwrap();
            assert!(
                (actual - value).abs() < 1e-8,
                "{gate}: {name}={actual}, expected {value}"
            );
        }
    }
}

#[test]
fn analog_timer_near_the_model_floor_lands_without_an_invalid_equalized_step() {
    let model = write_model(
        &format!("floor_timer_{}.va", std::process::id()),
        "module floor_timer(p); inout p; electrical p; integer q; analog begin @(initial_step) q=0; @(timer(2.5e-20)) begin q=1; $discontinuity(0); end V(p)<+q; end endmodule",
    );
    let deck = Netlist::parse(&format!(
        "floor timer\nX1 out floor_timer\nR1 out 0 1k\n.va \"{model}\" floor_timer\n.end\n"
    ))
    .unwrap();
    let floor = GENERATED_DDT_TIMESTEP_FLOOR;
    for spice_dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let result = Engine::new(SimulationConfig {
            spice_dialect,
            ..SimulationConfig::default()
        })
        .run_tran(&deck, 5.0 * floor, 1.25 * floor)
        .unwrap_or_else(|error| panic!("{spice_dialect:?}: {error}"));
        let event = 2.5e-20;
        let point = result
            .time
            .iter()
            .position(|time| *time == event)
            .expect("exact timer landing");
        let out = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .unwrap();
        // The timer's own point solves the left limit; the value its body
        // sets is solved from the next point on, one floor step later and
        // well inside the 1 ps edge completion.
        assert!(
            result.voltages[out][..=point]
                .iter()
                .all(|v| v.abs() < 1e-10)
        );
        assert!(
            result.voltages[out][point + 1..]
                .iter()
                .all(|v| (*v - 1.0).abs() < 1e-10)
        );
        for dt in result.step_sizes.iter().skip(1) {
            assert!(
                *dt >= floor && *dt <= 1.25 * floor,
                "{spice_dialect:?}: dt={dt:.18e}"
            );
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn explicit_zero_timer_rejects_a_skipped_cycle_but_not_a_future_deadline() {
    for (start, period, stop, step, missed) in [
        (
            0.0_f64,
            1e-15_f64,
            1e-3_f64,
            1e-3_f64,
            Some((1e-15_f64, 1e-14_f64)),
        ),
        (1.0, 1e-13, 1.0, 0.1, None),
        (1.0, 1e-13, 1.0 + 1e-14, 0.1, Some((1.0, 1.0 + 1e-14))),
    ] {
        let gate = if start == 0.0 {
            "$abstime < 5e-14"
        } else {
            "1"
        };
        let model = write_model(
            &format!("strict_march_{}.va", std::process::id()),
            &format!(
                "module strict_march(p); output p; electrical p; integer q;
                analog begin @(timer({start:.17e},{period:.17e},0,{gate})) q=q+1;
                    V(p)<+q; end endmodule"
            ),
        );
        let deck = Netlist::parse(&format!(
            "strict march\nX1 out strict_march\n.va \"{model}\" strict_march\n.end\n"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, stop, step);
        let _ = std::fs::remove_file(model);
        if let Some((requested, achievable)) = missed {
            let error = result.unwrap_err().to_string();
            assert!(
                error.contains("lost time resolution")
                    && error.contains(&format!("requested {requested:.17e} s"))
                    && error.contains(&format!("achievable {achievable:.17e} s")),
                "{error}"
            );
        } else {
            let result = result.unwrap();
            assert_eq!(result.time.last().copied(), Some(start));
        }
    }
}

/// Without an explicit tolerance, a re-arming timer finer than the solver's
/// floor paces the analysis at that floor and reaches a round `tstop`.
///
/// `timer(0, 1f)` asks for another activation a femtosecond after every point
/// the solver lands on, and ngspice's floor for a millisecond run under a
/// millisecond maximum step is ten femtoseconds (`delmin = 1e-11 x tmax`,
/// `tmax` no longer than `tstop`), so no analog instant separates the accepted
/// point from the target and every one of them is landed on the floor
/// instead. Ten thousand of those floor points is exactly the hundred
/// picoseconds the timer stays enabled for; the rest of the millisecond is a
/// few long steps.
///
/// The timer also bounds the step it asks for, so the solver's candidate
/// maximum is the floor as well, and that is what made this deck end three
/// points in. Deriving each landing from the point before it and nudging it up
/// until the interval measures a floor *by subtraction* puts it a couple of ulps
/// beyond one floor, and a bound pinned at the floor has no step that reaches
/// it — one falls short of the target and two overshoot by a whole floor:
/// `cannot integrate to mandatory time 3.0000000000000005e-14s from
/// 2.0000000000000000e-14s: interval 1.0000000000000005e-14s cannot satisfy
/// model minimum 1.0000000000000000e-14s, maximum 1.0000000000000000e-3s and
/// current bound 1.0000000000000000e-14s` — an interval that looks exactly like
/// the floor it is said not to satisfy. The same nudge accumulates about half an
/// ulp per point over a long march, which is what used to leave a round `tstop`
/// unreachable; both are the chain, and the landings are points on one grid
/// instead.
///
/// The module's own output is deliberately constant: this is about the width
/// of the steps, not about anything the timer does when it fires.
#[test]
fn a_sub_minimum_analog_timer_marches_to_a_round_stop_time() {
    const WINDOW: f64 = 1.0e-10;
    const TSTOP: f64 = 1.0e-3;
    const MAX_STEP: f64 = TSTOP;
    // `delmin = 1e-11 x tmax`, and the timer's stretch is exactly this many of
    // them.
    let floor = MAX_STEP.min(TSTOP) * 1.0e-11;
    assert_eq!(WINDOW / floor, 10_000.0);

    // Enabled through the point on the window's end, half a floor short of
    // the next one.
    let model = write_model(
        &format!("floor_march_{}.va", std::process::id()),
        "module floor_march(p); inout p; electrical p; integer q, armed; \
         analog begin @(initial_step) q = 1; armed = $abstime < 1.00005e-10; \
         @(timer(0.0, 1.0e-15, , armed)) q = 1; V(p) <+ q; end endmodule\n",
    );
    let deck = Netlist::parse(&format!(
        "floor march\nX1 out floor_march\nR1 out 0 1k\n.va \"{model}\" floor_march\n.end\n"
    ))
    .expect("the deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&deck, TSTOP, MAX_STEP)
        .unwrap_or_else(|error| panic!("the femtosecond timer must reach tstop: {error}"));

    let last = result.time.last().copied().unwrap_or(0.0);
    assert!(
        last >= TSTOP - floor,
        "the run must reach tstop {TSTOP:e}s, it stopped at {last:e}s"
    );
    // One accepted point per floor step, which is what makes this a march
    // rather than a handful of landings: a different floor would show up here
    // as a different count long before the residual below.
    let marched: Vec<f64> = result
        .time
        .iter()
        .copied()
        .filter(|time| *time <= WINDOW + 0.5 * floor)
        .collect();
    assert!(
        (9_000..=11_000).contains(&marched.len()),
        "the timer's stretch must be paced at the {floor:e}s floor, it took {} accepted points",
        marched.len()
    );
    // The accepted points are the floor grid the run started on, so the residual
    // against `k x delmin` never leaves the ulps of one multiply-add.
    let drifted = marched
        .iter()
        .map(|time| (time, (time / floor).round()))
        .filter(|(_, index)| *index >= 1.0)
        .map(|(time, index)| (time, time - index * floor))
        .max_by(|(_, left), (_, right)| left.abs().total_cmp(&right.abs()));
    if let Some((time, residual)) = drifted {
        let ulp = time.next_up() - time;
        println!(
            "worst floor-grid residual: {residual:+.3e}s ({:+.1} ulps)",
            residual / ulp
        );
        assert!(
            residual.abs() <= 64.0 * f64::EPSILON * WINDOW,
            "a floor march may not drift off its grid, saw {residual:+.3e}s at t={time:e}s"
        );
    }
    let _ = std::fs::remove_file(model);
}

/// The solver floor is 10 fs. The second timer can be delivered on the
/// horizon 15 fs after the first, even if its original target was only 1 fs
/// later. An explicit 11 fs cap cannot be stretched to that same horizon.
#[test]
fn coalescing_a_timer_at_the_horizon_preserves_explicit_step_limits() {
    for (gap, limit, fits) in [
        (1, "", true),
        (14, "", true),
        (14, "if ($abstime>=0.01) $bound_step(15f);", true),
        (14, "if ($abstime>=0.01) $bound_step(11f);", false),
    ] {
        let model = write_model(
            &format!(
                "timer_bound_{}_{}_{fits}_{}.va",
                std::process::id(),
                gap,
                limit.len()
            ),
            &format!(
                "module timer_bound(p); inout p; electrical p; integer n; analog begin \
                 @(timer(0.01)) n=1; @(timer(0.0100000000000{gap:02})) n=n+1; \
                 {limit} V(p)<+n; end endmodule\n"
            ),
        );
        let deck = Netlist::parse(&format!(
            "timer bound\n.va \"{model}\"\nX1 out timer_bound\n.end\n"
        ))
        .unwrap();
        let stop = 0.010000000000015;
        let result = Engine::default().run_tran(&deck, stop, 0.001);
        let _ = std::fs::remove_file(model);
        if fits {
            assert!(result.unwrap().time.ends_with(&[0.01, stop]));
        } else {
            let error = result.expect_err("two floor steps do not fit inside 15 fs");
            assert!(
                error
                    .to_string()
                    .contains("cannot integrate to mandatory time"),
                "{error}"
            );
        }
    }
}

#[test]
fn bound_step_at_or_below_the_integration_floor_uses_the_minimum() {
    let model = write_model(
        &format!("floor_bound_{}.va", std::process::id()),
        BOUNDED_RES,
    );
    let floor = GENERATED_DDT_TIMESTEP_FLOOR;
    for spice_dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        for (bound, maximum) in [
            (0.0, 10.0 * floor),
            (0.5 * floor, 10.0 * floor),
            (floor, 10.0 * floor),
            (1e-7, floor),
        ] {
            let netlist = Netlist::parse(&format!(
                "bounded minimum\nv1 in 0 dc 1\nr1 in out 1k\nX1 out 0 bres maxstep={bound:e}\n.va \"{model}\" bres\n.end\n"
            ))
            .unwrap();
            let result = Engine::new(SimulationConfig {
                spice_dialect,
                ..SimulationConfig::default()
            })
            .run_tran(&netlist, 100.0 * floor, maximum)
            .unwrap_or_else(|error| panic!("{spice_dialect:?}, bound={bound:e}: {error}"));
            assert_eq!(result.time.last(), Some(&(100.0 * floor)));
            assert!(result.time.len() >= 100, "{:?}", result.time);
            for pair in result.time.windows(2) {
                let dt = pair[1] - pair[0];
                assert!((dt / floor - 1.0).abs() < 1e-10, "dt={dt:e}");
            }
            let out = result
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("out"))
                .unwrap();
            for voltage in &result.voltages[out] {
                assert!((voltage - 0.5).abs() < 1e-8, "{voltage}");
            }
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn unsupported_maximum_and_locked_intervals_are_refused() {
    let model = write_model(
        &format!("floor_grid_{}.va", std::process::id()),
        BOUNDED_RES,
    );
    let netlist = Netlist::parse(&format!(
        "minimum grid\nv1 p 0 dc 1\nX1 p 0 bres\n.va \"{model}\" bres\n.end\n"
    ))
    .unwrap();
    let floor = GENERATED_DDT_TIMESTEP_FLOOR;
    for spice_dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let error = Engine::new(SimulationConfig {
            spice_dialect,
            ..SimulationConfig::default()
        })
        .run_tran(&netlist, 20.0 * floor, 0.5 * floor)
        .expect_err("the requested maximum cannot fit a supported interval");
        assert!(error.to_string().contains("maximum timestep"), "{error}");

        let error = Engine::new(SimulationConfig {
            spice_dialect,
            locked_time_grid: Some(std::sync::Arc::new(vec![0.5 * floor, 20.0 * floor])),
            ..SimulationConfig::default()
        })
        .run_tran(&netlist, 20.0 * floor, 10.0 * floor)
        .expect_err("the locked target must not be silently skipped");
        assert!(error.to_string().contains("cannot integrate"), "{error}");

        let error = Engine::new(SimulationConfig {
            spice_dialect,
            ..SimulationConfig::default()
        })
        .run_tran(&netlist, 20.5 * floor, floor)
        .expect_err("a genuinely short final interval must not be enlarged");
        assert!(error.to_string().contains("cannot integrate"), "{error}");
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn bound_step_caps_transient_steps() {
    let model = write_model("bres.va", BOUNDED_RES);
    let deck = format!(
        "* bounded steps over a quiet divider\n\
         v1 in 0 dc 1.0\n\
         r1 in out 1k\n\
         X1 out 0 bres r=1k maxstep=1e-7\n\
         .va \"{model}\" bres\n\
         .end\n"
    );

    let netlist = Netlist::parse(&deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let result = engine
        .run_tran(&netlist, 5e-6, 1e-6)
        .expect("transient completes");

    // Every accepted step after startup must respect the bound (allow
    // a tolerance for the very first ramp-in steps)
    let times = &result.time;
    assert!(
        times.len() >= 40,
        "bound forces many steps: {}",
        times.len()
    );
    let mut max_step: f64 = 0.0;
    for pair in times.windows(2).skip(3) {
        max_step = max_step.max(pair[1] - pair[0]);
    }
    assert!(
        max_step <= 1.0e-7 * 1.5,
        "largest accepted step {max_step:.3e} exceeds the $bound_step cap"
    );
}

#[test]
fn discontinuity_newton_hint_prevents_false_dc_convergence() {
    let model = write_model(
        &format!("newton_hint_{}.va", std::process::id()),
        "module hint(p,n); inout p,n; electrical p,n; parameter real degree=0; analog begin $discontinuity(degree); I(p,n)<+V(p,n); end endmodule",
    );
    for spice_dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        for degree in [0, 1, -1] {
            let netlist = Netlist::parse(&format!(
                "Newton convergence hint\nI1 0 p 1\nX1 p 0 hint degree={degree}\n.va \"{model}\" hint\n.end\n"
            )).unwrap();
            let result = Engine::new(SimulationConfig {
                spice_dialect,
                ..SimulationConfig::default()
            })
            .run_dc_op(&netlist);
            if degree == -1 {
                let error = result.expect_err(
                    "the active hint must prevent convergence even with zero KCL residual",
                );
                // Every operating-point aid fails too, and the last one to
                // run reports which aid stopped and where.
                assert!(
                    matches!(
                        error,
                        rspice_core::SimulationError::ConvergenceFailed(_)
                            | rspice_core::SimulationError::ContinuationFailed(_)
                    ),
                    "{spice_dialect:?}: {error}"
                );
            } else {
                let point = result.unwrap();
                let node = point
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("p"))
                    .unwrap();
                assert!(
                    (point.node_voltages[node] - 1.0).abs() < 1e-8,
                    "{spice_dialect:?}, degree={degree}: {:?}",
                    point.node_voltages
                );
            }
        }
    }
    let _ = std::fs::remove_file(model);
}

/// A timer whose target falls a hair before a source corner fires instead of
/// ending the run.
///
/// `timer(0, per)` with `per` an ulp to 10 as short of 10 us asks for an event
/// just before the PULSE corner at 10 us. The device bounded each step to end
/// on its event, the breakpoint schedule halved every such step to equalize
/// the approach to the corner, and the run crept up on the corner until it was
/// within the merge tolerance and was snapped onto it, past the event. The
/// next scheduling query then aborted the run: `event 0.0000099999999999999
/// is not strictly after accepted time 0.00001`. Now an event at least one
/// floor (1e-18 s here) short of the corner is landed on, and one closer than
/// that is the corner's instant and fires on it.
///
/// The count is the analytic one: the timer fires at `k * per` for every
/// `k * per` in `[0, 100 us]`, eleven times, so `V(g)` steps from 1 to 11; and
/// the approach to each corner takes a handful of points, not a creep.
#[test]
fn a_timer_target_just_before_a_source_corner_fires_at_the_corner() {
    let model = write_model(
        &format!("corner_timer_{}.va", std::process::id()),
        "`include \"disciplines.vams\"\n\
         module corner_timer(ramp, g); input ramp; output g; electrical ramp, g;\n\
         integer q; parameter real per = 1e-5;\n\
         analog begin @(initial_step) q = 0; @(timer(0, per)) q = q + 1; V(g) <+ q; end\n\
         endmodule\n",
    );
    // 1e-19 s, one ulp, 3e-18 s and 1e-17 s short of the corner.
    for per in [
        9.9999999999999e-6,
        9.999_999_999_999_999e-6,
        9.999999999997e-6,
        9.99999999999e-6,
    ] {
        let deck = Netlist::parse(&format!(
            "corner timer\nvr ramp 0 pulse(0 1 0 9.9u 0.1u 0 10u)\n\
             X1 ramp g corner_timer per={per:e}\nRL g 0 1k\n\
             .va \"{model}\" corner_timer\n.end\n"
        ))
        .expect("the deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_tran(&deck, 100e-6, 0.1e-6)
            .unwrap_or_else(|error| panic!("per={per:e}: the run must complete: {error}"));
        let g = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("g"))
            .expect("node g");
        assert_eq!(result.time.last(), Some(&100e-6), "per={per:e}");
        for (time, level) in result.time.iter().zip(&result.voltages[g]) {
            let cycles = time / per;
            if (cycles - cycles.round()).abs() < 1e-6 {
                // At a firing (or the corner it moved to) either side may be
                // sampled; the count is checked strictly between them.
                continue;
            }
            // `V(g) <+ q` is solved by Newton's correction, so its last bit
            // is the solve's rounding: without the nodal floor one point
            // reads 9.000000000000002 (one ulp) where the floor gave 9.
            let count = cycles.floor() + 1.0;
            assert!(
                (*level - count).abs() <= 2.0 * f64::EPSILON * count,
                "per={per:e}: V(g) = {level} at t={time:e} counts the firings so far, {count}"
            );
        }
        // The eleventh firing reads its left limit at its own instant. A
        // target closer to the stop time than the floor (1e-18 s here) is the
        // stop time's instant, as it is a corner's, so the run ends on that
        // left limit; any other is landed on before the stop time.
        let last_firing = 10.0 * per;
        let expected = if 100e-6 - last_firing < 1e-18 {
            10.0
        } else {
            11.0
        };
        let last = *result.voltages[g].last().expect("points");
        assert!(
            (last - expected).abs() <= 2.0 * f64::EPSILON * expected,
            "per={per:e}: V(g) ends at {last}, expected {expected}"
        );
        let creep = result
            .time
            .iter()
            .filter(|time| {
                let to_corner = (*time / 1e-5).ceil() * 1e-5 - *time;
                to_corner > 0.0 && to_corner < 1e-12
            })
            .count();
        // Landing the event takes a point or two per corner (37 in all at
        // 1e-17 s). Halving towards each corner took about sixteen per corner
        // inside the last picosecond.
        assert!(
            creep <= 60,
            "per={per:e}: {creep} points crept up on the ten corners"
        );
    }
    let _ = std::fs::remove_file(model);
}

/// A `cross` event that steps a linear output by 20 V, with or without a
/// timer elsewhere in the module.
fn event_step_model(name: &str, timer: &str, contribution: &str, step: f64) -> String {
    write_model(
        &format!("{name}_{}.va", std::process::id()),
        &format!(
            "`include \"disciplines.vams\"\n\
             module ev(in, o1); input in; output o1; electrical in, o1;\n\
             real ta, tt;\n\
             analog begin\n\
             @(initial_step) begin ta = 0; tt = 0; end\n\
             @(cross(V(in) - 0.9, +1)) ta = {step:e};\n\
             {timer}\n\
             {contribution}\n\
             end\n\
             endmodule\n"
        ),
    )
}

fn run_event_step(model: &str) -> (rspice_core::engine::TransientResult, Engine) {
    let deck = Netlist::parse(&format!(
        "cross step\nv1 in 0 sin(0 1 1k)\nX1 in o1 ev\n.va \"{model}\" ev\n.end\n"
    ))
    .expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let result = engine
        .run_tran(&deck, 1.5e-3, 10e-6)
        .unwrap_or_else(|error| panic!("{model}: the run must complete: {error}"));
    (result, engine)
}

/// B-4. `@(cross(V(in) - 0.9, +1)) ta = 20; V(o1) <+ ta;` on a 1 kHz, 1 V sine
/// is a linear circuit, but with any `@(timer(...))` in the module the run
/// failed with "Convergence failed after 103 iterations" at
/// t = 178.2168534356 us. Each refinement that moves a straddling candidate
/// back onto the root counted as a Newton recovery retry; the second one armed
/// the global nodal trust region, whose 0.2 V-per-iteration clamp walks o1 at
/// most 16.5 V in the 100-iteration budget, so the landing failed Newton every
/// time it took two refinements and the chase died at the 1e-16 s floor. The
/// timer only offset the step grid. The Norton form failed the same way.
///
/// The root is analytic: sin(2 pi 1k t) = 0.9 at t = asin(0.9) / (2000 pi)
/// = 178.2168534356 us. o1 is 0 V before it and 20 V from it on.
#[test]
fn a_twenty_volt_cross_step_lands_on_its_root_with_or_without_a_timer() {
    let root = 0.9_f64.asin() / (2000.0 * std::f64::consts::PI);
    for (form, contribution) in [
        ("thevenin", "V(o1) <+ ta;"),
        ("norton", "I(o1) <+ -ta / 1k; I(o1) <+ V(o1) / 1k;"),
    ] {
        for timer in ["", "@(timer(10u)) tt = 1;", "@(timer(1u)) tt = 1;"] {
            let model = event_step_model(&format!("cross_step_{form}"), timer, contribution, 20.0);
            let (result, _) = run_event_step(&model);
            let o1 = result
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("o1"))
                .expect("node o1");
            assert_eq!(result.time.last(), Some(&1.5e-3), "{form} {timer}");
            for (time, level) in result.time.iter().zip(&result.voltages[o1]) {
                let expected = if *time < root - 1e-12 {
                    0.0
                } else if *time > root + 1e-12 {
                    20.0
                } else {
                    continue;
                };
                assert!(
                    (level - expected).abs() < 1e-9,
                    "{form} {timer}: V(o1) at t={time:e} is {level}, expected {expected}"
                );
            }
            // The event fires at a landing strictly past the root, inside the
            // crossing's default tolerance (64 ulps of the root's scale), and
            // that point solves the left limit; 20 V is first solved at the
            // edge completion one picosecond on.
            let step = result.voltages[o1]
                .iter()
                .position(|level| (*level - 20.0).abs() < 1e-9)
                .expect("o1 reaches 20 V");
            let event = result.time[step - 1];
            let completion = result.time[step];
            assert!(
                event > root && event - root <= 64.0 * f64::EPSILON * root,
                "{form} {timer}: the event lands at {event:e}, the root is {root:e}"
            );
            assert!(
                result.voltages[o1][step - 1].abs() < 1e-9,
                "{form} {timer}: the event's own point reads the left limit"
            );
            assert!(
                (completion - event - 1e-12).abs() <= 4.0 * f64::EPSILON * completion,
                "{form} {timer}: 20 V is solved at {completion:e}, the event is at {event:e}"
            );
            let _ = std::fs::remove_file(model);
        }
    }
}

/// B-4, the passing case: without a timer the same module completed, but it
/// landed the crossing through nine Newton failures, each spending the whole
/// 100-iteration budget under the trust region. A converged candidate moved
/// onto an event root is not a Newton failure, and neither is the landing:
/// a 178 V step costs exactly the iterations and rejections a 1 mV step does.
#[test]
fn a_cross_step_costs_no_newton_failure_whatever_its_size() {
    let cost = |step: f64| {
        let model = event_step_model("cross_step_cost", "", "V(o1) <+ ta;", step);
        let (result, engine) = run_event_step(&model);
        let quality = engine.convergence_quality();
        let _ = std::fs::remove_file(model);
        (
            result.time.len(),
            quality.total_iterations,
            quality.timestep_reductions,
        )
    };
    let (points, iterations, reductions) = cost(178.0);
    // Before the fix: (216, 1164, 37) against (164, 196, 21).
    assert_eq!((points, iterations, reductions), cost(1e-3));
    // One failed attempt alone spends the whole 100-iteration ngspice budget;
    // the run, operating point included, spends fewer than one per point
    // beyond that.
    assert!(
        iterations < points + 100,
        "{iterations} Newton iterations for {points} points"
    );
}

#[test]
fn saturated_crossing_timestamps_remain_inside_both_windows() {
    // A loose expression window accepts the entire positive tail. Only
    // re-evaluating the actual monitor on both sides constrains the time.
    let root_ns = 0.25 + 10_000.0_f64.ln() / 50.0;
    let curved = "1e-4-exp(-50.0*max(V(a)-0.25,0.0))";
    for (shape, signal, direction, tolerance) in [
        ("rising", curved, 1, 1e-3),
        ("falling", curved, -1, 1e-3),
        ("tight", curved, 1, 1e-9),
        ("linear", "(V(a)-0.4342068074395237)*0.005", 1, 1e-3),
    ] {
        let model = write_model(
            &format!("saturated_cross_{shape}_{}.va", std::process::id()),
            &format!(
                r#"module sat(o,n,a); output o,n; input a; electrical o,n,a;
               real tc; integer hits;
               analog begin
                 @(cross({direction}*({signal}),{direction},1p,{tolerance:e})) begin
                   tc=$abstime; hits=hits+1;
                 end
                 V(o)<+tc*1e9;
                 V(n)<+hits;
               end endmodule"#
            ),
        );
        let deck=Netlist::parse(&format!(
            "independent event windows\nV1 a 0 PWL(0 0 2n 2)\nX1 o n a sat\n.va \"{model}\" sat\n.end\n"
        )).unwrap();
        for step_ps in [1000.0, 500.0, 300.0, 200.0, 100.0, 50.0, 20.0, 5.0, 0.5] {
            let result = Engine::new(SimulationConfig::default())
                .run_tran(&deck, 1.5e-9, step_ps * 1e-12)
                .unwrap();
            let final_voltage = |name: &str| {
                let index = result
                    .node_names
                    .iter()
                    .position(|node| node.eq_ignore_ascii_case(name))
                    .unwrap();
                *result.voltages[index].last().unwrap()
            };
            assert_eq!(final_voltage("n"), 1.0, "{shape}, {step_ps} ps");
            let event_ns = final_voltage("o");
            let residual = if shape == "linear" {
                (event_ns - root_ns) * 0.005
            } else {
                1e-4 - (-50.0 * (event_ns - 0.25).max(0.0)).exp()
            };
            assert!(
                (root_ns - 1e-15..=root_ns + 1e-3 + 1e-15).contains(&event_ns)
                    && (-1e-16..=tolerance + 1e-16).contains(&residual),
                "{shape} {step_ps} ps -> {event_ns:e} ns ({root_ns:e}), residual {residual:e}"
            );
        }
        let _ = std::fs::remove_file(model);
    }
}

#[test]
fn default_cross_and_above_do_not_accept_a_rounded_far_endpoint() {
    let root_ns = 0.25 + 1e20_f64.ln() / 2500.0;
    let monitor = "1e-20-exp(-2500.0*max(V(a)-0.25,0.0))";
    for (i, event) in [
        format!("cross({monitor},1)"),
        format!("cross(-({monitor}),-1,0,1m)"),
        format!("cross({monitor},1,1e-30,1m)"),
        format!("above({monitor})"),
    ]
    .iter()
    .enumerate()
    {
        let model = write_model(
            &format!("flat_cross_{i}_{}.va", std::process::id()),
            &format!(
                "module flat(a,q,n);
            input a; output q,n; electrical a,q,n;
            parameter real offset=0; real stamp; integer hits;
            analog begin
              @({event}) begin stamp=$abstime-offset; hits=hits+1; end
              V(q)<+stamp*1e9;
              V(n)<+hits;
            end endmodule"
            ),
        );
        let observe = |run: &rspice_core::engine::TransientResult| {
            let final_voltage = |name: &str| {
                let node = run
                    .node_names
                    .iter()
                    .position(|s| s.eq_ignore_ascii_case(name))
                    .unwrap();
                *run.voltages[node].last().unwrap()
            };
            assert_eq!(final_voltage("n"), 1.0, "{event}");
            final_voltage("q")
        };
        let deck = Netlist::parse(&format!(
            "default event tolerance\nV1 a 0 PWL(0 0 1n 1)\n\
             X1 a q n flat\n.va \"{model}\" flat\n.end\n"
        ))
        .unwrap();
        for step in [1e-9, 300e-12, 100e-12, 20e-12] {
            let run = Engine::default().run_tran(&deck, 1e-9, step).unwrap();
            let stamp = observe(&run);
            // The solver's minimum step dominates the default clock
            // window on this scale.
            assert!(
                (root_ns - 1e-15..=root_ns + 1e-11 * step * 1e9 + 1e-14).contains(&stamp),
                "{event}, {step:e}: {stamp:e} ns vs {root_ns:e}"
            );
        }
        let late = Netlist::parse(&format!(
            "late default event\nV1 a 0 PWL(0 0 1 0 1.000000001 1)\n\
             X1 a q n flat offset=1\n.va \"{model}\" flat\n.end\n"
        ))
        .unwrap();
        for step in [0.1_f64, 0.001] {
            let stop = 1.000000001_f64;
            let run = Engine::default().run_tran(&late, stop, step).unwrap();
            let actual = observe(&run) * 1e-9;
            let expected = (stop - 1.0) * root_ns;
            let error = actual - expected;
            let window = (1e-11 * step).max(64.0 * f64::EPSILON);
            assert!(
                (-f64::EPSILON..=window + f64::EPSILON).contains(&error),
                "late {event}, {step:e}: error {error:e}, window {window:e}"
            );
        }
        let _ = std::fs::remove_file(model);
    }
}

#[test]
fn nearby_opposite_crossings_resume_from_verified_brackets() {
    let model = write_model(
        &format!("near_cross_{}.va", std::process::id()),
        "module pair(rise,fall,seq,a); output rise,fall,seq; input a;
           electrical rise,fall,seq,a; integer order; real tr,tf;
           analog begin
             @(cross(exp(-50*max(V(a)-0.2504,0))-1e-4,-1,1f,1m)) begin
               order=10*order+2; tf=$abstime;
             end
             @(cross(1e-4-exp(-50*max(V(a)-0.25,0)),1,1f,1m)) begin
               order=10*order+1; tr=$abstime;
             end
             V(rise)<+tr*1e9; V(fall)<+tf*1e9; V(seq)<+order;
           end endmodule",
    );
    let deck = format!(
        "nearby crossing checkpoint\nV1 a 0 PWL(0 0 2n 2)\nX1 rise fall seq a pair\n.va \"{model}\" pair\n.end\n"
    );
    let root_ns = 0.25 + 10_000.0_f64.ln() / 50.0;
    for split_ns in [root_ns - 0.00001, root_ns, root_ns + 0.0002] {
        let result = super::transient_checkpoint::assert_scheduled_deck_resumes_exactly(
            "nearby crossings",
            &deck,
            0.75e-9,
            split_ns * 1e-9,
            300e-12,
            SimulationConfig::default(),
        );
        let final_voltage = |name: &str| {
            let i = result
                .node_names
                .iter()
                .position(|s| s.eq_ignore_ascii_case(name))
                .unwrap();
            *result.voltages[i].last().unwrap()
        };
        assert_eq!(final_voltage("seq"), 12.0);
        for (name, root) in [("rise", root_ns), ("fall", root_ns + 0.0004)] {
            let observed = final_voltage(name);
            assert!(
                (root - 1e-15..=root + 1e-6 + 1e-15).contains(&observed),
                "{name}: {observed} ns vs. {root} ns"
            );
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn live_cross_and_above_controls_are_sampled_at_the_root() {
    // 1 V/ns through a 2 uV window: every tested ceiling can straddle
    // both ends, and a disabled trial endpoint is inconclusive.
    let gate = "(V(a)>0.450999 && V(a)<0.451001)";
    // The same root, with a monitor saturated inside the declared
    // 1 ps window. Its time and expression tolerances alone cannot
    // guarantee that direction and enable were read at the crossing.
    let knee = 0.451 - 1e20_f64.ln() / 250_000.0;
    let flat = format!("1e-20-exp(-250000.0*max(V(a)-{knee:.17},0.0))");
    for (kind, control, expected) in [
        ("flat", format!("cross({flat},1,1p,10n,{gate})"), 1.0),
        ("tight", format!("cross({flat},1,1p,1e-25)"), 1.0),
        ("flat_inverse", format!("above({flat},1p,10n,!{gate})"), 0.0),
        (
            "flat_direction",
            format!("cross({flat},{gate}?1:-1,1p)"),
            1.0,
        ),
        ("enabled", format!("cross(V(a)-0.451,1,1p,10n,{gate})"), 1.0),
        ("above", format!("above(V(a)-0.451,1p,10n,{gate})"), 1.0),
        (
            "direction",
            format!("cross(V(a)-0.451,{gate}?1:-1,1p,10n)"),
            1.0,
        ),
        (
            "inverse",
            format!("cross(V(a)-0.451,1,1p,10n,!{gate})"),
            0.0,
        ),
    ] {
        let model = write_model(
            &format!("edge_control_{kind}_{}.va", std::process::id()),
            &format!(
                "module edge_control(a,q,stamp,root); input a; output q,stamp,root;
                electrical a,q,stamp,root; integer hits; real tc,interpolated;
                analog begin
                  interpolated=last_crossing(V(a)-0.451,1);
                  @({control}) begin hits=hits+1; tc=$abstime; $discontinuity(0); $bound_step(1p); end
                  V(q)<+hits; V(stamp)<+tc*1e9; V(root)<+max(0.0,interpolated)*1e9;
                end endmodule"
            ),
        );
        let deck = Netlist::parse(&format!(
            "gated crossing\nV1 a 0 PWL(0 0 1n 1)\nX1 a q stamp root edge_control\n.va \"{model}\" edge_control\n.end\n"
        ))
        .unwrap();
        for step in [300e-12, 5e-12, 0.5e-12] {
            let result = Engine::default()
                .run_tran(&deck, 0.9e-9, step)
                .unwrap_or_else(|error| panic!("{kind} {step:e}: {error}"));
            let final_value = |name: &str| {
                let node = result
                    .node_names
                    .iter()
                    .position(|x| x.eq_ignore_ascii_case(name))
                    .unwrap();
                *result.voltages[node].last().unwrap()
            };
            assert_eq!(final_value("q"), expected, "{kind}: {step}");
            assert!((final_value("root") - 0.451).abs() < 1e-12);
            let stamp = final_value("stamp");
            if expected == 0.0 {
                assert_eq!(stamp, 0.0);
                continue;
            }
            assert!(
                (0.451 - 1e-15..=0.451 + 1e-8).contains(&stamp),
                "{kind} {step} -> {stamp}"
            );
            if kind == "tight" {
                let value = 1e-20 - (-250_000.0 * (stamp - knee)).exp();
                assert!(value.abs() <= 1e-25, "{step:e}: residual {value:e}");
            }
            let point = result
                .time
                .iter()
                .position(|&t| (t - stamp * 1e-9).abs() < 1e-22)
                .unwrap();
            assert!(result.time[point + 1] - result.time[point] <= 1.000001e-12);
        }
        let _ = std::fs::remove_file(model);
    }
}

/// A smooth root that its landings stop short of still fires, inside its
/// expression tolerance.
///
/// `exp(t / tau) - 2` is convex, so a chord across its root meets zero before
/// the expression does, and a landing on the chord's root stops short and
/// fires nothing. The step after such a landing resumes the chase inside the
/// bracket its rejected candidates measured, not from the step the root
/// interrupted, so that bracket has to hold the root: the event fires once, at
/// a point where the expression has crossed and is within `etol` of zero.
/// `time_tol` is wide so that `expr_tol` alone decides convergence.
#[test]
fn a_convex_root_its_landings_stop_short_of_fires_once_inside_expr_tol() {
    let tau = 1.0e-6_f64;
    let etol = 1.0e-9_f64;
    let root = tau * std::f64::consts::LN_2;
    let model = write_model(
        &format!("convex_root_{}.va", std::process::id()),
        &format!(
            "`include \"disciplines.vams\"\n\
             module convex(o, n); output o, n; electrical o, n;\n\
             real tc, fired;\n\
             analog begin\n\
             @(initial_step) begin tc = 0; fired = 0; end\n\
             @(cross(exp($abstime / {tau:e}) - 2, +1, 1e-6, {etol:e})) begin\n\
             tc = $abstime; fired = fired + 1;\n\
             end\n\
             V(o) <+ tc;\n\
             V(n) <+ fired;\n\
             end\n\
             endmodule\n"
        ),
    );
    let deck = Netlist::parse(&format!(
        "convex root\nX1 o n convex\n.va \"{model}\" convex\n.end\n"
    ))
    .expect("the deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&deck, 2e-6, 1e-7)
        .unwrap_or_else(|error| panic!("the run must complete: {error}"));
    let node = |name: &str| {
        result
            .node_names
            .iter()
            .position(|node| node.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("node {name}"))
    };
    let fired = &result.voltages[node("n")];
    assert_eq!(fired.last(), Some(&1.0), "the root fires exactly once");
    let landed = result.voltages[node("o")]
        .iter()
        .copied()
        .find(|tc| *tc != 0.0)
        .expect("the event records its time");
    let residual = (landed / tau).exp() - 2.0;
    assert!(
        (-1e-15..=etol).contains(&residual),
        "the event fired at {landed:e} (root {root:e}), where the expression is {residual:e}"
    );
    let _ = std::fs::remove_file(model);
}

/// B-4, the power-electronics case: a clocked PWM (timer sets the gate, the
/// ramp crossing the control resets it) driving 20 or 24 V failed with
/// "Convergence failed after 118 iterations" while 12 V passed. The ramp
/// rises 0 to 1 V over 9.9 us of each 10 us period, so the 0.43 V control is
/// crossed at 4.257 us into every cycle: the gate is vdrv on [k*10u, k*10u +
/// 4.257u) and 0 V for the rest of the cycle.
#[test]
fn a_clocked_pwm_drives_twenty_four_volts_every_cycle() {
    let model = write_model(
        &format!("pwm_{}.va", std::process::id()),
        "`include \"disciplines.vams\"\n\
         module pwm(ctl, ramp, g); input ctl, ramp; output g; electrical ctl, ramp, g;\n\
         parameter real vdrv = 20; parameter real period = 10u;\n\
         integer q;\n\
         analog begin\n\
         @(initial_step) q = 0;\n\
         @(timer(0, period)) q = 1;\n\
         @(cross(V(ramp) - V(ctl), +1)) q = 0;\n\
         V(g) <+ vdrv * q;\n\
         end\n\
         endmodule\n",
    );
    for vdrv in [12.0, 20.0, 24.0] {
        let deck = Netlist::parse(&format!(
            "pwm\nvr ramp 0 pulse(0 1 0 9.9u 0.1u 0 10u)\nvc ctl 0 0.43\n\
             X1 ctl ramp g pwm vdrv={vdrv}\nrl g 0 1k\n.va \"{model}\" pwm\n.end\n"
        ))
        .expect("the deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_tran(&deck, 100e-6, 0.1e-6)
            .unwrap_or_else(|error| panic!("vdrv={vdrv}: the run must complete: {error}"));
        let g = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("g"))
            .expect("node g");
        assert_eq!(result.time.last(), Some(&100e-6), "vdrv={vdrv}");
        let mut high = 0;
        for (time, level) in result.time.iter().zip(&result.voltages[g]) {
            let phase = time - (time / 10e-6).floor() * 10e-6;
            let expected = if phase > 1e-12 && phase < 4.257e-6 - 1e-12 {
                high += 1;
                vdrv
            } else if phase > 4.257e-6 + 1e-12 && phase < 10e-6 - 1e-12 {
                0.0
            } else {
                continue;
            };
            assert!(
                (level - expected).abs() < 1e-9,
                "vdrv={vdrv}: V(g) at t={time:e} is {level}, expected {expected}"
            );
        }
        assert!(high >= 10, "vdrv={vdrv}: the gate is high in every cycle");
    }
    let _ = std::fs::remove_file(model);
}

/// `cross(V(x) - 0.9, +1)` on 0.9 + 1.2 sin(2 pi 10 MHz t) fires once at each
/// rising root, every 100 ns, past the root (to the ulp the computed sine
/// crosses its analytic root within) and inside its time tolerance. With no `expr_tol` that is the default window, 64 ulps of
/// the root's scale. Under a 1e-30 s `time_tol` it is the first instant past
/// the root the solver can take: the next float, or one solver floor (9.8e-20
/// s in this run) past a landing that stopped a float short of the root.
///
/// With no `expr_tol`, the chase never resolved at the landing it aimed for,
/// ran on to the float grid and stepped back one float per trial to a point
/// on the threshold or a float short of it; each event then fired one solver
/// floor past that point, up to 4400 ulps past its root. With the 1e-30 s
/// `time_tol` and a 1 mV `expr_tol`, a point within 1 mV of the root was taken
/// for the root, and the chase crept up to the real one a solver floor per
/// accepted point until the run was refused at the second root with its
/// timestep pinned at the minimum.
#[test]
fn a_cross_on_a_sine_fires_inside_its_time_tolerance_past_every_root() {
    let window = |root: f64| 64.0 * f64::EPSILON * root;
    let solver_floor = |_: f64| 2.0e-19;
    let variants: [(&str, &dyn Fn(f64) -> f64); 2] =
        [("", &window), (", 1e-30, 1e-3", &solver_floor)];
    for (index, (arguments, latest)) in variants.into_iter().enumerate() {
        let model = write_model(
            &format!("sine_cross_{index}_{}.va", std::process::id()),
            &format!(
                "`include \"disciplines.vams\"\n\
                 module sine_cross(x, n); input x; output n; electrical x, n;\n\
                 integer count;\n\
                 analog begin\n\
                 @(initial_step) count = 0;\n\
                 @(cross(V(x) - 0.9, +1{arguments})) count = count + 1;\n\
                 V(n) <+ count;\n\
                 end\n\
                 endmodule\n"
            ),
        );
        let deck = Netlist::parse(&format!(
            "sine cross\nvs x 0 sin(0.9 1.2 10meg)\nX1 x n sine_cross\n\
             .va \"{model}\" sine_cross\n.end\n"
        ))
        .expect("the deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_tran(&deck, 10.02e-6, 1e-9)
            .unwrap_or_else(|error| panic!("cross{arguments}: the run must complete: {error}"));
        let n = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("n"))
            .expect("node n");
        let count = &result.voltages[n];
        // The event's own point solves the left limit; the count is first
        // solved at the edge completion after it.
        let events: Vec<f64> = (1..count.len())
            .filter(|&point| count[point] != count[point - 1])
            .map(|point| result.time[point - 1])
            .collect();
        assert_eq!(events.len(), 100, "cross{arguments}: {events:?}");
        assert_eq!(count.last(), Some(&100.0), "cross{arguments}");
        for (index, event) in events.iter().enumerate() {
            let root = (index + 1) as f64 * 100.0e-9;
            assert!(
                event - root >= -f64::EPSILON * root && event - root <= latest(root),
                "cross{arguments}: event {} fired at {event:e}, {:.1} ulps of its root past it",
                index + 1,
                (event - root) / (f64::EPSILON * root)
            );
        }
        let _ = std::fs::remove_file(model);
    }
}
