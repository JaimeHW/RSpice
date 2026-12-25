//! Serial HB kernel profile, deliberately excluding setup and solver I/O.

use super::*;

#[allow(dead_code)]
#[path = "../../../../../tests/common/allocations.rs"]
mod allocations;

fn profile<T>(label: &str, mut operation: impl FnMut() -> T) -> T {
    drop(operation());
    let (result, stats) = allocations::measured_stats(&mut operation);
    let mut times = std::array::from_fn::<_, 7, _>(|_| {
        let start = std::time::Instant::now();
        let value = std::hint::black_box(operation());
        let elapsed = start.elapsed();
        drop(value);
        elapsed
    });
    times.sort_unstable();
    if label == "device stamps" {
        assert_eq!(stats.calls, 0, "the compact-device loop allocated");
    }
    eprintln!(
        "{label} calls={} bytes={} peak={} us={}",
        stats.calls,
        stats.bytes,
        stats.peak,
        times[3].as_micros()
    );
    result
}

#[test]
fn hb_nonlinear_allocation_profile() {
    use std::hint::black_box;
    let mut mos = NonlinearDeviceInstance::nmos(0, 1, 2, 2, 0.5, 1e-3, 0.01);
    mos.params.cox_wl = 5e-12;
    for (label, mut prototype, copies) in [
        ("diode", NonlinearDeviceInstance::diode(0, 2, 1e-12, 1.), 1),
        (
            "jfet",
            NonlinearDeviceInstance::njfet(0, 1, 2, -1.5, 1e-3, 0.01, 1e-14),
            1,
        ),
        ("mos64", mos, 64),
    ] {
        prototype.params.cap_a = DepletionCap::new(1e-12, 1., 0.5, 0.5);
        let mut solver = HbSolver::new(HbConfig::new(1e6).with_harmonics(8), 3);
        for _ in 0..copies {
            solver.add_nonlinear_device(prototype.clone());
        }
        let mut state = HbSolverState::new(3, 8);
        state.x[0][0] = Complex64::new(0.35, 0.);
        state.x[1][0] = Complex64::new(0.6, 0.);
        state.x[0][1] = Complex64::new(0.04, -0.02);
        state.x[1][1] = Complex64::new(-0.025, 0.002);
        let initial = state.x.clone();
        eprintln!("HB {label}, {} time samples", solver.fft.size());
        let v = [0.35, 0.6, 0.];
        profile("device stamps", || {
            for device in &solver.nonlinear_devices {
                black_box(device.evaluate(black_box(&v)));
                black_box(device.charge(black_box(&v)));
                black_box(device.jacobian(black_box(&v)));
                black_box(device.charge_jacobian(black_box(&v)));
            }
        });
        profile("residual", || {
            solver
                .compute_full_residual_with_gmin(&mut state, 0., 1.)
                .unwrap()
        });
        let residual = state.residual.clone();
        let jacobian = profile("Jacobian", || solver.build_full_jacobian(&state).unwrap());
        solver
            .compute_full_residual_with_gmin(&mut state, 0., 1.)
            .unwrap();
        assert_eq!(state.residual, residual);
        assert_eq!(state.x, initial);
        assert_eq!(solver.build_full_jacobian(&state).unwrap(), jacobian);
        // A real DC perturbation has no negative-frequency image, so the
        // full Jacobian's DC columns give this directional derivative.
        let direction = [0.3, -0.2, 0.1];
        let mut shifted = |step: f64| {
            let mut trial = HbSolverState::new(3, 8);
            trial.x.clone_from(&state.x);
            for (values, delta) in trial.x.iter_mut().zip(direction) {
                values[0].re += step * delta;
            }
            solver
                .compute_full_residual_with_gmin(&mut trial, 0., 1.)
                .unwrap();
            trial.residual
        };
        let delta = 1e-6;
        let (plus, minus) = (shifted(delta), shifted(-delta));
        for (row, (&high, &low)) in jacobian
            .iter()
            .zip(plus.iter().flatten().zip(minus.iter().flatten()))
        {
            let predicted: Complex64 = direction
                .iter()
                .enumerate()
                .map(|(node, &v)| row[node * 9] * v)
                .sum();
            let measured = (high - low) / (2. * delta);
            assert!(
                (measured - predicted).norm() <= 1e-10 + predicted.norm() * 1e-6,
                "{label}: {measured} vs {predicted}"
            );
        }
        // The private compact-device path must retain the public order
        // including repeated entries from coincident terminals.
        for device in &solver.nonlinear_devices {
            assert_eq!(
                device.evaluate(&v).into_iter().collect::<Vec<_>>(),
                prototype.evaluate(&v)
            );
            assert_eq!(
                device.charge(&v).into_iter().collect::<Vec<_>>(),
                prototype.charge(&v)
            );
            assert_eq!(
                device.jacobian(&v).into_iter().collect::<Vec<_>>(),
                prototype.jacobian(&v)
            );
            assert_eq!(
                device.charge_jacobian(&v).into_iter().collect::<Vec<_>>(),
                prototype.charge_jacobian(&v)
            );
        }
        let fingerprint = residual
            .iter()
            .chain(&jacobian)
            .flatten()
            .fold(0u64, |h, c| {
                h.rotate_left(5) ^ c.re.to_bits() ^ c.im.to_bits().rotate_left(17)
            });
        eprintln!("{label} residual and Jacobian fingerprint={fingerprint:x}");
    }
}
