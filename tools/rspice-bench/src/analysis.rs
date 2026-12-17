//! Time public analysis kernels on prepared inputs. Keep the operating-point
//! solve, fixture construction, numerical oracles and reporting outside the timer.

use crate::error::BenchError;
use clap::{Args, ValueEnum};
use rspice_core::analysis::evaluate_fft_measurements_with_abort;
use rspice_core::analysis::harmonic_balance::{HbConfig, HbSolver, NonlinearDeviceInstance};
use rspice_core::analysis::noise::PhysicalConstants;
use rspice_core::analysis::quasi_periodic::{
    QuasiPeriodicGrid, QuasiPeriodicGridConfig, QuasiPeriodicNoiseSpectrum, QuasiPeriodicSampling,
};
use rspice_core::analysis::transient::{TransientFftBin, TransientFftResult, TransientFftStatus};
use rspice_core::netlist::FftOutput;
use rspice_core::{Complex64, Netlist, NoAbort, ResourceLimits};
use serde_json::json;
use std::fmt::Display;
use std::hint::black_box;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq)]
enum Workload {
    Fft,
    Qpnoise,
}

#[derive(Debug, Args)]
pub struct AnalysisArgs {
    /// Measure just one family. By default run both.
    #[arg(long)]
    workload: Option<Workload>,
    /// Timed calls after one untimed warmup per case.
    #[arg(long, default_value_t = 9, value_parser = clap::value_parser!(u16).range(1..))]
    samples: u16,
}

fn error(message: impl Display) -> BenchError {
    BenchError::BenchmarkPolicy {
        message: format!("analysis benchmark: {message}"),
    }
}

fn median_us<T, E: Display>(
    samples: u16,
    operation: impl Fn() -> Result<T, E>,
) -> Result<f64, BenchError> {
    let mut times = Vec::with_capacity(samples.into());
    for _ in 0..samples {
        let start = Instant::now();
        drop(black_box(operation().map_err(error)?));
        times.push(start.elapsed().as_secs_f64() * 1e6);
    }
    times.sort_by(f64::total_cmp);
    Ok((times[(times.len() - 1) / 2] + times[times.len() / 2]) / 2.0)
}

fn spectrum(points: usize) -> TransientFftResult {
    // 2 Hz signal, second harmonic at -20 dBc and a 7 Hz spur at -40 dBc.
    let bins = (0..=points / 2)
        .map(|index| {
            let magnitude = match index {
                2 => 1.0,
                4 => 0.1,
                7 => 0.01,
                _ => 0.0,
            };
            TransientFftBin {
                index,
                frequency: index as f64,
                real: magnitude,
                imaginary: 0.0,
                magnitude,
                phase_degrees: 0.0,
            }
        })
        .collect();
    TransientFftResult {
        output: FftOutput::Probe("V(in)".into()),
        output_name: "V(in)".into(),
        physical_type: "voltage",
        status: TransientFftStatus::Complete,
        start_time: 0.0,
        stop_time: 1.0,
        sample_interval: 1.0 / points as f64,
        point_count: points,
        accurate_sampling: true,
        format: Default::default(),
        mode: Default::default(),
        window: Default::default(),
        window_name: "RECT".into(),
        alpha: 1.0,
        coherent_gain: 1.0,
        frequency_resolution: 1.0,
        fundamental_bin: 2,
        minimum_metric_bin: 0,
        maximum_metric_bin: points / 2,
        bins,
        metrics: None,
    }
}

fn fft_deck() -> Result<Netlist, BenchError> {
    Netlist::parse(
        "* measurements\n.meas fft combined SNDR V(in)\n.meas fft distortion THD V(in)\n\
         .meas fft spur SFDR V(in)\n.meas fft noise SNR V(in)\n.meas fft bits ENOB V(in)\n.end\n",
    )
    .map_err(error)
}

fn fft(samples: u16, points: usize) -> Result<(), BenchError> {
    let spectrum = spectrum(points);
    let sndr = -10.0 * 0.0101_f64.log10();
    let expected = [sndr, -20.0, 20.0, 40.0, (sndr - 1.76) / 6.02];
    let mut deck = fft_deck()?;
    // Use the same statement for the one-metric run and the first of five.
    for count in [5, 1] {
        deck.measurements.truncate(count);
        let read = || {
            evaluate_fft_measurements_with_abort(&deck, std::slice::from_ref(&spectrum), &NoAbort)
        };
        let warm = read().map_err(error)?;
        if warm.len() != count
            || !warm
                .iter()
                .zip(expected)
                .all(|(m, value)| m.passed && m.value.is_some_and(|x| (x - value).abs() < 1e-10))
        {
            return Err(error(format!("unexpected FFT results {warm:?}")));
        }
        let us = median_us(samples, read)?;
        println!(
            "{}",
            json!({"case":"fft", "points":points, "metrics":count, "samples":samples, "median_us":us})
        );
    }
    Ok(())
}

fn qpnoise(samples: u16, nodes: usize, devices: usize, side: usize) -> Result<(), BenchError> {
    let limits = ResourceLimits::default();
    let mut cfg = QuasiPeriodicGridConfig::new(vec![1e3, 1e3 * 2_f64.sqrt()], vec![1, 1]);
    cfg.sampling = QuasiPeriodicSampling::Exact(vec![side; 2]);
    let grid = Arc::new(QuasiPeriodicGrid::new_with_abort(cfg, &limits, &NoAbort).map_err(error)?);
    let mut solver =
        HbSolver::try_new(HbConfig::new(1e3).with_harmonics(1), nodes).map_err(error)?;
    let mut orbit = vec![vec![Complex64::ZERO; grid.len()]; nodes];
    let vt = NonlinearDeviceInstance::diode(0, nodes, 1e-14, 1.0)
        .params
        .vt;
    for (node, row) in orbit.iter_mut().enumerate() {
        row[grid.dc_index()].re = vt * (2.0 + (node % 8) as f64 * 0.1);
        for (tuple, amplitude) in [([1, 0], 0.2), ([0, 1], 0.1)] {
            let index = grid.index_of(&tuple).ok_or_else(|| error("missing tone"))?;
            row[index].re = 0.5 * vt * amplitude;
            row[grid.len() - 1 - index] = row[index];
        }
    }
    let terminal = |i: usize| i * 17 % nodes;
    for i in 0..devices {
        solver.add_nonlinear_device(NonlinearDeviceInstance::diode(
            terminal(i),
            nodes,
            1e-14,
            1.0,
        ));
    }
    let constants = PhysicalConstants::CODATA_2018;
    let read = || {
        solver.quasi_periodic_device_noise_sources_with_abort(
            grid.clone(),
            &orbit,
            300.15,
            constants,
            &limits,
            &NoAbort,
        )
    };
    let warm = read().map_err(error)?;
    if warm.len() != devices {
        return Err(error("missing diode noise contributions"));
    }
    let phases: Vec<_> = (0..grid.sample_count())
        .map(|i| grid.phases(i).expect("in-range phase"))
        .collect();
    let mut total = 0.0;
    let mut sideband = 0.0;
    for (i, source) in warm.iter().enumerate() {
        let QuasiPeriodicNoiseSpectrum::White {
            density,
            binary_scale_exponent,
        } = &source.spectrum
        else {
            return Err(error("diode shot noise must be white"));
        };
        let node = terminal(i);
        if density.len() != phases.len() || source.injections != [(node, Complex64::ONE)] {
            return Err(error(format!("wrong injection or grid for source {i}")));
        }
        for (phase, &sample) in phases.iter().zip(density) {
            let bias = 2.0 + (node % 8) as f64 * 0.1 + 0.2 * phase[0].cos() + 0.1 * phase[1].cos();
            let expected = 2.0 * constants.electron_charge * 1e-14 * bias.exp_m1();
            let psd = sample * 2_f64.powi(*binary_scale_exponent);
            if !psd.is_finite() || (psd / expected - 1.0).abs() > 1e-11 {
                return Err(error(format!(
                    "source {i} at {phase:?} has PSD {psd}, expected {expected}"
                )));
            }
            total += psd;
            sideband += psd * phase[0].cos();
        }
    }
    drop(warm);
    let us = median_us(samples, read)?;
    let n = phases.len();
    println!(
        "{}",
        json!({"case":"qpnoise", "nodes":nodes, "devices":devices, "phases":n,
        "total_dc":total / n as f64, "sideband_10":sideband / n as f64,
        "samples":samples, "median_us":us})
    );
    Ok(())
}

pub fn run(args: &AnalysisArgs) -> Result<ExitCode, BenchError> {
    if args.workload != Some(Workload::Fft) {
        for (nodes, devices, side) in [(32, 128, 8), (2048, 128, 8), (32, 512, 8), (32, 128, 16)] {
            qpnoise(args.samples, nodes, devices, side)?;
        }
    }
    if args.workload != Some(Workload::Qpnoise) {
        fft(args.samples, 65_536)?;
    }
    Ok(ExitCode::SUCCESS)
}

#[test]
fn fft_rejects_zero_and_unavailable_spectra_alone_and_together() {
    let mut spectrum = spectrum(32);
    for bin in &mut spectrum.bins {
        bin.real = 0.0;
        bin.magnitude = 0.0;
    }
    for missing in [false, true] {
        if missing {
            spectrum.status = TransientFftStatus::IncompleteHistory {
                available_start: 0.5,
                available_stop: 1.0,
            };
            spectrum.bins.clear();
        }
        let mut deck = fft_deck().unwrap();
        let read = |deck: &Netlist| {
            evaluate_fft_measurements_with_abort(deck, std::slice::from_ref(&spectrum), &NoAbort)
                .unwrap()
        };
        let batch = read(&deck);
        assert_eq!(batch.len(), 5);
        for (statement, result) in std::mem::take(&mut deck.measurements)
            .into_iter()
            .zip(batch)
        {
            assert!(!result.passed && result.value.is_none());
            deck.measurements.push(statement);
            assert_eq!(read(&deck), [result]);
            deck.measurements.clear();
        }
    }
}
