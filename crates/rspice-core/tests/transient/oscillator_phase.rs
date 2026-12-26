//! Phase and amplitude at the points the solver actually accepted. A
//! lossless trapezoidal integrator can conserve energy and still lose a turn.

use rspice_core::{Engine, Netlist, config::PhaseTimings, engine::SimulationConfig};
use std::{f64::consts::TAU, sync::Arc};

#[derive(Debug)]
struct Errors {
    phase: f64,
    amplitude: f64,
    energy: f64,
    endpoint: f64,
    crossings: usize,
    period: Option<f64>,
}

fn measure(
    time: &[f64],
    volts: &[f64],
    amps: &[f64],
    omega: f64,
    impedance: f64,
    loss: f64,
) -> Option<Errors> {
    if time.len() < 2 || time.len() != volts.len() || time.len() != amps.len() {
        return None;
    }
    let mut errors = Errors {
        phase: 0.0,
        amplitude: 0.0,
        energy: 0.0,
        endpoint: 0.0,
        crossings: 0,
        period: None,
    };
    let mut angle = 0.0;
    let mut previous = 0.0;
    let mut first = None;
    let damped = omega * (1.0 - loss * loss).sqrt();
    for (n, &t) in time.iter().enumerate() {
        let v = volts[n];
        let z = impedance * amps[n];
        if !t.is_finite() || !v.is_finite() || !z.is_finite() {
            return None;
        }
        // In a parallel RLC, loss = Z/(2R). Undo the known decay and
        // shear to recover cosine and sine of the damped mode.
        let envelope = (-loss * omega * t).exp();
        let x = (v + loss * z) / envelope;
        let y = z * (damped / omega) / envelope;
        let phase = y.atan2(x);
        if n == 0 {
            angle = phase;
        } else {
            let dt = t - time[n - 1];
            let increment = phase - previous;
            let turn = increment - TAU * (increment / TAU).round();
            // A skipped rotation must fail even if atan2 wraps to the
            // expected value. Require four or more samples per period.
            if dt <= 0.0 || damped * dt > TAU / 4.0 || turn.abs() > TAU / 4.0 {
                return None;
            }
            angle += turn;
            if volts[n - 1] > 0.0 && v <= 0.0 {
                let crossing = time[n - 1] + dt * volts[n - 1] / (volts[n - 1] - v);
                if let Some(start) = first {
                    errors.period = Some((crossing - start) / errors.crossings as f64);
                } else {
                    first = Some(crossing);
                }
                errors.crossings += 1;
            }
        }
        previous = phase;
        errors.phase = errors.phase.max((angle - damped * t).abs());
        errors.amplitude = errors.amplitude.max((x.hypot(y) - 1.0).abs());
        // The physical stored energy, normalized to the initial energy.
        let expected_i = (damped * t).sin() * omega / damped;
        let expected_v = (damped * t).cos() - loss * expected_i;
        let expected_energy = envelope.powi(2) * (expected_v.powi(2) + expected_i.powi(2));
        errors.energy = errors
            .energy
            .max(((v * v + z * z) / expected_energy - 1.0).abs());
        errors.endpoint = (v - expected_v * envelope).abs();
    }
    Some(errors)
}

#[test]
fn phase_checks_detect_a_missed_cycle_with_perfect_endpoint_and_energy() {
    let time = (0..=40).map(|n| n as f64 / 20.0).collect::<Vec<_>>();
    let v = time
        .iter()
        .map(|t| (0.5 * TAU * t).cos())
        .collect::<Vec<_>>();
    let i = time
        .iter()
        .map(|t| (0.5 * TAU * t).sin())
        .collect::<Vec<_>>();
    let errors = measure(&time, &v, &i, TAU, 1.0, 0.0).unwrap();
    assert!(errors.energy < 1e-12 && errors.endpoint < 1e-12);
    assert!((errors.phase - TAU).abs() < 1e-12);
    assert_eq!(errors.crossings, 1);
    assert!(measure(&[0.0, 2.0], &[1.0, 1.0], &[0.0, 0.0], TAU, 1.0, 0.0).is_none());
}

fn run(periods: usize, scale: f64, loss: f64, options: &str, ceiling: Option<f64>) -> Errors {
    let omega = 1e6 / scale;
    let period = TAU / (omega * (1.0 - loss * loss).sqrt());
    let stop = periods as f64 * period;
    let resistance = if loss > 0.0 {
        format!("R1 a 0 {:e}", 500.0 / loss)
    } else {
        String::new()
    };
    let deck = Netlist::parse(&format!(
        "* Free oscillation\nC1 a 0 {:e} IC=1\nL1 a 0 {:e} IC=0\n{resistance}\n{options}\n.tran 0 {stop:e} UIC\n.save V(a) I(L1)\n.end",
        scale * 1e-9, scale * 1e-3,
    )).unwrap();
    let timings = Arc::new(PhaseTimings::default());
    let engine = Engine::new(SimulationConfig {
        phase_timings: Some(timings.clone()),
        ..Default::default()
    });
    let result = engine
        .run_tran(&deck, stop, ceiling.unwrap_or(stop / 1024.0))
        .unwrap();
    assert_eq!(result.time.last(), Some(&stop));
    let errors = measure(
        &result.time,
        result.try_voltage_waveform_named("a").unwrap(),
        result.try_branch_current_waveform_named("L1").unwrap(),
        omega,
        1000.0,
        loss,
    )
    .expect("adequately sampled, finite oscillation");
    let work = timings.take();
    eprintln!(
        "{periods} periods, scale {scale}, loss {loss}, {options}, h_max {ceiling:?}, {errors:?}, accepted {}, rejected {}, seconds {}",
        work.transient_accepted_steps,
        work.transient_rejected_steps,
        work.transient_wall.as_secs_f64()
    );
    assert_eq!(
        work.transient_accepted_steps,
        (result.time.len() - 1) as u64
    );
    assert_eq!(errors.crossings, periods, "{errors:?}");
    if let Some(measured) = errors.period {
        assert!((measured / period - 1.0).abs() < 0.001, "{errors:?}");
    }
    errors
}

#[test]
fn trapezoidal_dispersion_converges_quadratically_with_the_step_ceiling() {
    let coarse = run(10, 1.0, 0.0, "", Some(20e-9));
    let fine = run(10, 1.0, 0.0, "", Some(10e-9));
    // For a lossless mode the per-step lag is x - 2 atan(x/2), x = omega h.
    // The two steps compare integration error independently of interpolation.
    assert!((3.8..4.2).contains(&(coarse.phase / fine.phase)));
    assert!(coarse.energy < 0.001 && fine.energy < 0.001);

    // BDF2 at the same fine ceiling introduces measurable damping and
    // roughly four times the phase lag of trapezoidal integration.
    let gear = run(10, 1.0, 0.0, ".options method=gear", Some(10e-9));
    assert!((3.8..4.2).contains(&(gear.phase / fine.phase)));
    assert!((1e-5..1e-4).contains(&gear.energy));
}

#[test]
fn independent_nonlinear_and_storage_branches_do_not_mask_lc_phase_error() {
    for neighbor in [
        "D2 b 0 dm\n.model dm d\nR2 b 0 1k",
        "C2 b 0 0\nR2 b 0 1k",
        "C2 b 0 10u IC=0\nI2 0 b 0.5",
        "C2 b 0 10n IC=100\nL2 b 0 10m IC=0",
    ] {
        let errors = run(100, 1.0, 0.0, neighbor, None);
        assert!(errors.phase <= 0.10, "{errors:?}");
        assert!(errors.energy <= 0.001, "{errors:?}");
        assert!(errors.endpoint <= 0.01, "{errors:?}");
    }
    let precision = run(
        100,
        1.0,
        0.0,
        "D2 b 0 dm\n.model dm d\nR2 b 0 1k\n.options reltol=1e-6 trtol=1",
        None,
    );
    assert!(precision.phase <= 0.05, "{precision:?}");
    assert!(precision.energy <= 0.001, "{precision:?}");
    assert!(precision.endpoint <= 0.002, "{precision:?}");
}

#[test]
fn native_lc_motion_stays_in_phase_across_time_scales() {
    for (periods, scale, loss) in [
        (1, 1.0, 0.0),
        (10, 1e-3, 0.0),
        (10, 1e3, 0.0),
        (10, 1.0, 0.002),
        (100, 1.0, 0.0),
    ] {
        let errors = run(periods, scale, loss, "", None);
        assert!(errors.phase <= 0.10, "{errors:?}");
        assert!(errors.amplitude <= 0.001, "{errors:?}");
        assert!(errors.energy <= 0.001, "{errors:?}");
        assert!(errors.endpoint <= 0.01, "{errors:?}");
    }
    let precision = run(100, 1.0, 0.0, ".options reltol=1e-6 trtol=1", None);
    assert!(precision.phase <= 0.05, "{precision:?}");
    assert!(precision.energy <= 0.001, "{precision:?}");
    assert!(precision.endpoint <= 0.002, "{precision:?}");
}
