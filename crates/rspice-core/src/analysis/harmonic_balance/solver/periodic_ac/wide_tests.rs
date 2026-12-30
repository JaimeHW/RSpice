//! A wide window's product, preconditioner and check, on switched stages.

use super::period_steps::{PeriodSteps, SteppedPeriod};
use super::product::ConversionProduct;
use super::wide_window::{PeriodMemory, WideWindow};
use super::*;
use crate::abort_signal::NoAbort;
use crate::numerics::krylov::KrylovPreconditioner;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const FUNDAMENTAL: Value = 1.0e6;

/// Stages of a supply that feeds a drain through an inductor, a switch from
/// the drain to ground that is closed for half of every period, its junction
/// capacitance, and a coupling capacitor into a loaded output. A stage's
/// output feeds the next stage's through a resistor. A lossless line may join
/// the last output to a mismatched load.
struct Stages {
    nodes: usize,
    g: Vec<(usize, usize, Value)>,
    c: Vec<(usize, usize, Value)>,
    branches: Vec<ExactMnaBranch>,
    networks: Vec<ExactPeriodicNetwork>,
    g_spectra: Vec<PeriodicSpectrum>,
    c_spectra: Vec<PeriodicSpectrum>,
    output: usize,
}

fn spectrum(count: usize, waveform: impl Fn(Value) -> Value) -> Vec<Complex64> {
    let samples = 8 * count.next_power_of_two();
    let mut values = (0..samples)
        .map(|index| Complex64::new(waveform(index as Value / samples as Value), 0.0))
        .collect::<Vec<_>>();
    rustfft::FftPlanner::new()
        .plan_fft_forward(samples)
        .process(&mut values);
    values.truncate(count);
    values
        .iter_mut()
        .for_each(|value| *value /= samples as Value);
    values[0].im = 0.0;
    values
}

impl Stages {
    fn new(stages: usize, sidebands: usize, line: bool) -> Self {
        let mut this = Self {
            nodes: 3 * stages + usize::from(line),
            g: Vec::new(),
            c: Vec::new(),
            branches: Vec::new(),
            networks: Vec::new(),
            g_spectra: Vec::new(),
            c_spectra: Vec::new(),
            output: 3 * stages - 1,
        };
        let conductance = |entries: &mut Vec<_>, a: usize, b: usize, value: Value| {
            entries.extend([(a, a, value), (b, b, value), (a, b, -value), (b, a, -value)]);
        };
        for stage in 0..stages {
            let (supply, drain, output) = (3 * stage, 3 * stage + 1, 3 * stage + 2);
            // A smooth edge of a fiftieth of a period between 5 ohms and
            // 100 megohms.
            let phase = 0.07 * stage as Value;
            let closed = move |t: Value| 0.5 + 0.5 * ((2.0 * PI * (t + phase)).sin() * 16.0).tanh();
            this.g_spectra.push((
                drain,
                drain,
                spectrum(sidebands, |t| 1.0e-8 + 0.2 * closed(t)),
            ));
            this.c_spectra.push((
                drain,
                drain,
                spectrum(sidebands, |t| 2.0e-10 * (1.0 + 3.0 * closed(t))),
            ));
            conductance(&mut this.c, drain, output, 1.0e-9);
            this.g.push((output, output, 0.02));
            if stage + 1 < stages {
                conductance(&mut this.g, output, output + 3, 5.0e-3);
            }
            this.branches.push(ExactMnaBranch::VoltageSource {
                branch_ordinal: this.branches.len() + 1,
                node_pos: supply + 1,
                node_neg: 0,
                source_index: stage,
                source: None,
            });
            this.branches.push(ExactMnaBranch::Inductor {
                branch_ordinal: this.branches.len() + 1,
                node_pos: supply + 1,
                node_neg: drain + 1,
                inductance: 2.0e-6,
            });
        }
        if line {
            let (near, far) = (this.output + 1, 3 * stages + 1);
            for node in [near, far] {
                this.branches.push(ExactMnaBranch::ConstitutivePort {
                    branch_ordinal: this.branches.len() + 1,
                    node_pos: node,
                    node_neg: 0,
                });
            }
            this.g.push((far - 1, far - 1, 1.0 / 30.0));
            let ports = this.nodes + this.branches.len();
            this.networks.push(ExactPeriodicNetwork::ScalarWave {
                name: "T1".into(),
                node1_pos: near,
                node1_neg: 0,
                node2_pos: far,
                node2_neg: 0,
                branch1: ports - 2,
                branch2: ports - 1,
                impedance: 50.0,
                delay: 1.37e-7,
                attenuation: 1.0,
            });
        }
        this
    }

    fn operator(&self, sidebands: usize, offset_hz: Value) -> PeriodicConversionOperator<'_> {
        let operator = PeriodicConversionOperator {
            num_nodes: self.nodes,
            num_sidebands: sidebands,
            sideband_min: -(sidebands as i32 / 2),
            offset_hz,
            fundamental_hz: FUNDAMENTAL,
            g_matrix: &self.g,
            c_matrix: &self.c,
            l_matrix: &[],
            mna_branches: &self.branches,
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &self.networks,
            g_spectra: &self.g_spectra,
            c_spectra: &self.c_spectra,
        };
        operator
            .validate("switched stages")
            .expect("the stages are well formed");
        operator
    }
}

/// A repeatable vector whose parts lie between -1 and 1.
fn noise(count: usize, seed: u64) -> Vec<Complex64> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64 ^ (seed << 17);
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as Value / (1_u64 << 52) as Value - 1.0
    };
    (0..count).map(|_| Complex64::new(next(), next())).collect()
}

fn largest(values: impl IntoIterator<Item = Complex64>) -> Value {
    values.into_iter().map(|v| v.norm()).fold(0.0, Value::max)
}

/// `sum(left * right)` without conjugation: the pairing under which a matrix
/// and its transpose are adjoint.
fn paired(left: &[Complex64], right: &[Complex64]) -> Complex64 {
    left.iter().zip(right).map(|(a, b)| a * b).sum()
}

/// The product through the time points is the one over every pair of
/// sidebands, for the matrix and for its transpose, and leaves in no equation
/// more than the rounding it states.
#[test]
fn the_product_through_time_points_is_the_pairwise_product_within_its_rounding() {
    for sidebands in [64, 129, 200] {
        let stages = Stages::new(2, sidebands, true);
        let operator = stages.operator(sidebands, 3.1e5);
        let product = ConversionProduct::new(&operator).expect("a wide window has a product");
        // Sidebands that fall off by ten orders, as a smooth response's do.
        let mut input = noise(operator.dimension(), sidebands as u64);
        for (index, value) in input.iter_mut().enumerate() {
            let away = (index % sidebands).abs_diff(sidebands / 2) as Value;
            *value *= 10.0_f64.powf(-20.0 * away / sidebands as Value);
        }
        for transpose in [false, true] {
            let mut pairwise = vec![Complex64::ZERO; input.len()];
            operator.visit_pumped_entries(|row, column, value| {
                operator.accumulate(&mut pairwise, &input, row, column, value, transpose);
            });
            let through_time = product.apply_pumped(&input, transpose);
            let rounding = product.pumped_rounding(&input, transpose);
            for (equation, (a, b)) in pairwise.iter().zip(&through_time).enumerate() {
                let apart = (a - b).re.abs() + (a - b).im.abs();
                assert!(
                    apart <= rounding[equation],
                    "{sidebands} sidebands, transpose {transpose}, equation {equation}: \
                     {apart:.2e} above {:.2e}",
                    rounding[equation]
                );
            }
            let whole = largest(operator.apply_impl(&input, transpose));
            let apart = operator.apply_impl(&input, transpose);
            let apart = largest(
                apart
                    .iter()
                    .zip(product.apply(&input, transpose))
                    .map(|(a, b)| a - b),
            );
            assert!(apart <= 1.0e-13 * whole);
        }
    }
}

/// An answer passes when every equation holds and is refused when any one
/// equation misses by ten times what it is allowed, a pumped equation's
/// allowance included; an equation without pumped elements is allowed what
/// the entry-by-entry check allows it.
#[test]
fn a_wide_answer_is_refused_once_an_equation_misses_by_ten_times_its_bound() {
    let sidebands = 129;
    let stages = Stages::new(2, sidebands, true);
    for offset in [0.0, 3.1e5] {
        let operator = stages.operator(sidebands, offset);
        let size = operator.dimension();
        for transpose in [false, true] {
            let memory = PeriodMemory::default();
            let window = WideWindow::new(&operator, None, transpose, &memory, 30)
                .expect("the window is wide");
            let solution = noise(size, 5);
            let rhs = operator.apply_impl(&solution, transpose);
            let judgement = window.judge(&solution, &rhs).expect("the sums are finite");
            assert!(judgement.worst() <= 1.0);
            let entries = rspice_matrix::analyze_complex_transpose_solution_by_entry_visitor(
                size,
                size,
                &solution,
                &rhs,
                |visitor| {
                    operator.visit_entries(|row, column, value| {
                        if transpose {
                            visitor(row, column, value);
                        } else {
                            visitor(column, row, value);
                        }
                    });
                },
            )
            .expect("the sums are finite");
            let pumped = |unknown: usize| {
                let of =
                    |(row, column, _): &PeriodicSpectrum| if transpose { *column } else { *row };
                stages
                    .g_spectra
                    .iter()
                    .chain(&stages.c_spectra)
                    .any(|entry| of(entry) == unknown)
            };
            for unknown in 0..size / sidebands {
                for band in [0, 1, sidebands / 2, sidebands - 1] {
                    let equation = unknown * sidebands + band;
                    let allowed = judgement.allowed[equation];
                    if !pumped(unknown) {
                        assert_eq!(allowed, entries.allowed_residual(equation));
                    }
                    let mut missed = rhs.clone();
                    missed[equation] += Complex64::new(10.0 * allowed, 0.0);
                    let judgement = window
                        .judge(&solution, &missed)
                        .expect("the sums are finite");
                    assert!(
                        judgement.worst() > 1.0,
                        "equation {equation} may miss {allowed:e} tenfold"
                    );
                }
            }
        }
    }
}

/// The transposed steps are the transpose of the forward ones: `u.(Pv)` is
/// `(Qu).v`. With the period map found through its surviving directions the
/// two agree to what those leave out.
#[test]
fn the_transposed_steps_are_the_transpose_of_the_forward_steps() {
    for (count, sidebands, line, tolerance) in [
        (1, 65, false, 1.0e-10),
        (2, 70, true, 1.0e-10),
        (12, 65, false, 1.0e-2),
    ] {
        let stages = Stages::new(count, sidebands, line);
        let operator = stages.operator(sidebands, 3.1e5);
        let product = ConversionProduct::new(&operator).expect("a wide window has a product");
        let [forward, backward] = [false, true].map(|transpose| {
            let period = PeriodSteps::build(&product, &operator, transpose, &NoAbort)
                .expect("every step factors")
                .expect("the stages have steps");
            SteppedPeriod::new(Arc::new(period), &operator)
        });
        let size = operator.dimension();
        for seed in 1..4 {
            let (u, v) = (noise(size, seed), noise(size, seed + 10));
            let forward = paired(&u, &forward.apply(&v));
            let backward = paired(&backward.apply(&u), &v);
            assert!(
                (forward - backward).norm() <= tolerance * forward.norm().max(backward.norm()),
                "{count} stages: {forward} against {backward}"
            );
        }
    }
}

/// Stages whose switches open and close fully: the period's steps converge
/// within one cycle where the time-averaged blocks need more than one, and
/// the answer is the direct solve's, in both directions, also with a sideband
/// at zero frequency and beside a harmonic.
#[test]
fn switched_stages_are_solved_through_the_period_steps_to_the_direct_answer() {
    let sidebands = 129;
    for (count, line) in [(1, false), (2, true), (12, false)] {
        let stages = Stages::new(count, sidebands, line);
        for transpose in [false, true] {
            let memory = PeriodMemory::default();
            for offset in [3.1e5, 0.0, FUNDAMENTAL * (1.0 - 1.0e-6)] {
                let operator = stages.operator(sidebands, offset);
                let size = operator.dimension();
                let window = WideWindow::new(&operator, None, transpose, &memory, 30)
                    .expect("the window is wide");
                let mut rhs = vec![Complex64::ZERO; size];
                rhs[stages.output * sidebands + sidebands / 2] = Complex64::new(1.0e-3, 0.0);
                let solution = window
                    .solve(&rhs, &NoAbort)
                    .expect("the solve runs")
                    .expect("the window is solved without factoring it");
                if offset > 0.0 {
                    let product = ConversionProduct::new(&operator).expect("the window is wide");
                    let blocks = PeriodicPreconditioner::build(&operator, transpose)
                        .expect("the averaged blocks factor");
                    let period = PeriodSteps::build(&product, &operator, transpose, &NoAbort)
                        .expect("every step factors")
                        .expect("the stages have steps");
                    let steps = SteppedPeriod::new(Arc::new(period), &operator);
                    let converges = |preconditioner: &dyn KrylovPreconditioner| {
                        crate::numerics::krylov::gmres(
                            &|input| product.apply(input, transpose),
                            preconditioner,
                            &rhs,
                            30,
                            1,
                        )
                        .converged
                    };
                    assert!(!converges(&blocks) && converges(&steps));
                }
                let mut direct =
                    HbSolver::assemble_complex_entry_system(size, transpose, |visit| {
                        operator.visit_entries(visit);
                    })
                    .expect("the stages assemble");
                let expected = HbSolver::solve_complex_entry_system(&mut direct, &rhs)
                    .expect("the stages solve directly");
                let scale = largest(expected.iter().copied());
                let difference = largest(solution.iter().zip(&expected).map(|(a, b)| a - b));
                assert!(
                    difference <= 1.0e-9 * scale,
                    "{count} stages, transpose {transpose}, {offset} Hz: {difference:e} of {scale:e}"
                );
            }
        }
    }
}

/// Says stop from its reading number `after` on, counted from zero.
struct StopAfter {
    after: usize,
    readings: AtomicUsize,
}

impl StopAfter {
    fn new(after: usize) -> Self {
        Self {
            after,
            readings: AtomicUsize::new(0),
        }
    }
}

impl AbortSignal for StopAfter {
    fn is_aborted(&self) -> bool {
        self.readings.fetch_add(1, Ordering::Relaxed) >= self.after
    }
}

/// A stop while the steps are factored, while the period's map is found
/// through them, or anywhere else in the solve ends it as stopped: it is not
/// answered some other way, and the next solve finds nothing half built.
#[test]
fn a_stop_anywhere_in_a_wide_solve_ends_it_as_stopped() {
    let sidebands = 65;
    let steps = 256;
    // One stage's map is formed whole, twelve stages' through the directions
    // that survive the period.
    for count in [1, 12] {
        let stages = Stages::new(count, sidebands, false);
        let operator = stages.operator(sidebands, 3.1e5);
        let product = ConversionProduct::new(&operator).expect("the window is wide");
        let build = |stop: &StopAfter| PeriodSteps::build(&product, &operator, false, stop);
        let undisturbed = StopAfter::new(usize::MAX);
        build(&undisturbed).expect("nothing stops it");
        let readings = undisturbed.readings.into_inner();
        assert!(readings > steps, "the map reads the signal too");
        for after in [0, steps / 2, steps, readings - 1] {
            assert!(
                matches!(build(&StopAfter::new(after)), Err(HbError::Aborted)),
                "{count} stages, the steps stopped at reading {after} of {readings}"
            );
        }

        let mut rhs = vec![Complex64::ZERO; operator.dimension()];
        rhs[stages.output * sidebands + sidebands / 2] = Complex64::new(1.0e-3, 0.0);
        let solve = |memory: &PeriodMemory, stop: &dyn AbortSignal| {
            WideWindow::new(&operator, None, false, memory, 30)
                .expect("the window is wide")
                .solve(&rhs, stop)
        };
        let undisturbed = StopAfter::new(usize::MAX);
        let answer = solve(&PeriodMemory::default(), &undisturbed).expect("nothing stops it");
        let readings = undisturbed.readings.into_inner();
        for part in 0..6 {
            let after = part * (readings - 1) / 5;
            let memory = PeriodMemory::default();
            assert!(
                matches!(
                    solve(&memory, &StopAfter::new(after)),
                    Err(HbError::Aborted)
                ),
                "{count} stages, the solve stopped at reading {after} of {readings}"
            );
            let next = solve(&memory, &NoAbort).expect("nothing stops it");
            let (answer, next) = (answer.as_ref().unwrap(), next.expect("it is solved"));
            let apart = largest(answer.iter().zip(&next).map(|(a, b)| a - b));
            assert!(apart <= 1.0e-9 * largest(next.iter().copied()));
        }
    }
}
