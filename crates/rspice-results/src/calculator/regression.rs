//! End-to-end numerical checks for the in-memory and stored evaluators.
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use super::evaluator::{EvaluationError, evaluate};
use super::parser::try_parse;
use super::retained::WaveformsContext;
use super::value::{CalcValue, RealValue};
use crate::waveform::{ColumnSource, RetainedWaveform, StoredWindow, WaveformValues, WindowLead};

struct Counted {
    values: Vec<f64>,
    reads: AtomicUsize,
}

impl ColumnSource for Counted {
    fn name(&self) -> &str {
        "v(s)"
    }
    fn store(&self) -> String {
        "counted.rsr".to_owned()
    }
    fn rows(&self) -> u64 {
        self.values.len() as u64
    }
    fn read(&self, start: u64, out: &mut [f64]) -> Result<(), String> {
        self.reads.fetch_add(out.len(), Ordering::Relaxed);
        out.copy_from_slice(&self.values[start as usize..start as usize + out.len()]);
        Ok(())
    }
}

fn column(values: Vec<f64>) -> (Arc<Counted>, WaveformValues) {
    let rows = values.len() as u64;
    let counted = Arc::new(Counted {
        values,
        reads: AtomicUsize::default(),
    });
    let data = WaveformValues::stored(
        counted.clone(),
        StoredWindow {
            first: 0,
            rows,
            lead: WindowLead::None,
        },
    )
    .unwrap();
    (counted, data)
}

struct Signal {
    memory: [RetainedWaveform; 1],
    stored: [RetainedWaveform; 1],
    columns: [Arc<Counted>; 2],
}

impl Signal {
    fn new(name: &str, x: Vec<f64>, y: Vec<f64>) -> Self {
        let memory = [RetainedWaveform::new(name, x.clone(), y.clone())];
        let (axis, xs) = column(x);
        let (data, ys) = column(y);
        Self {
            memory,
            stored: [RetainedWaveform::new(name, xs, ys)],
            columns: [axis, data],
        }
    }

    fn eval(&self, text: &str) -> Result<RealValue, EvaluationError> {
        for col in &self.columns {
            col.reads.store(0, Ordering::Relaxed);
        }
        let expr = try_parse(text, |s| s.parse::<f64>().map_err(|e| e.to_string())).unwrap();
        let read = |traces: &[RetainedWaveform]| evaluate(&expr, &WaveformsContext::new(traces));
        let memory = read(&self.memory);
        let stored = read(&self.stored);
        match (&memory, &stored) {
            (Err(a), Err(b)) => assert_eq!(a.to_string(), b.to_string(), "{text}"),
            (
                Ok(CalcValue::Real(RealValue::Waveform(ax, ay))),
                Ok(CalcValue::Real(RealValue::Waveform(bx, by))),
            ) => {
                assert_eq!(ax, bx, "{text}");
                assert_eq!(ay.len(), by.len(), "{text}");
                for (i, (a, b)) in ay.iter().zip(by).enumerate() {
                    assert!(
                        a == b || (a.is_nan() && b.is_nan()),
                        "{text} [{i}]: {a}, {b}"
                    );
                }
            }
            (Ok(a), Ok(b)) => assert_eq!(a, b, "{text}"),
            _ => panic!("{text} differs between memory and storage"),
        }
        match memory? {
            CalcValue::Real(value) => Ok(value),
            other => panic!("{text}: {other:?}"),
        }
    }

    fn close(&self, text: &str, expected: f64, tolerance: f64) {
        let RealValue::Scalar(actual) = self.eval(text).unwrap() else {
            panic!("{text} needs a scalar")
        };
        assert!(
            (actual - expected).abs() <= tolerance,
            "{text}: {actual:e}, expected {expected:e}"
        );
    }

    fn trace(&self, text: &str) -> (Vec<f64>, Vec<f64>) {
        let RealValue::Waveform(x, y) = self.eval(text).unwrap() else {
            panic!("{text} needs a waveform")
        };
        (x, y)
    }

    fn unavailable(&self, text: &str) {
        let err = self.eval(text).expect_err(text);
        assert!(
            matches!(err, EvaluationError::MathError(_)),
            "{text}: {err}"
        );
    }
}

#[test]
fn interval_period_reuses_extrema_and_matches_the_calculator_through_gaps() {
    use crate::measurements::measure_interval_values;

    let n = 4097;
    let signal = Signal::new(
        "V(s)",
        (0..n).map(|i| i as f64).collect(),
        (0..n)
            .map(|i| match i {
                900..=951 => f64::NAN,
                _ => [0.0, 3.0, 2.0, 1.0][i % 4],
            })
            .collect(),
    );
    for (window, expression) in [
        (None, "period(V(s))"),
        (Some((889.25, 974.75)), "period(clip(V(s),889.25,974.75))"),
        (Some((100.25, 100.75)), "period(clip(V(s),100.25,100.75))"),
    ] {
        let expected = signal.eval(expression).ok().map(|value| {
            let RealValue::Scalar(period) = value else {
                panic!()
            };
            period
        });
        for wave in [&signal.memory[0], &signal.stored[0]] {
            let stats = measure_interval_values(&wave.x, &wave.y, 0..n, window).unwrap();
            for col in &signal.columns {
                col.reads.store(0, Ordering::Relaxed);
            }
            let period = super::period_of_interval(&wave.x, &wave.y, window, &stats);
            assert_eq!(period, expected, "{expression}");
            for col in &signal.columns {
                let count = col.reads.load(Ordering::Relaxed);
                let bound = if window.is_none() { n + 2 } else { 256 };
                assert!(
                    count <= bound,
                    "{expression} read {count} values, expected <= {bound}"
                );
            }
        }
    }
}

#[test]
fn unknown_logic_breaks_the_current_pulse_and_period() {
    let clock = |at_three| {
        Signal::new(
            "V(clk)",
            (0..7).map(|i| i as f64 * 1e-6).collect(),
            vec![0., 1., 1., at_three, 0., 1., 0.],
        )
    };
    let slow = clock(0.5);
    let fast = clock(0.);
    let logic = "digital(V(clk),0.75,0.25,0.0000006)";
    for func in ["duty", "period", "freq", "pulsewidth"] {
        slow.unavailable(&format!("{func}({logic})"));
    }
    slow.close(&format!("pulsewidth({logic},0.5,\"high\",2)"), 1e-6, 1e-20);
    fast.close(&format!("duty({logic})"), 50., 1e-12);
    fast.close(&format!("period({logic})"), 4e-6, 1e-20);
    fast.close(&format!("pulsewidth({logic})"), 2e-6, 1e-20);
}

#[test]
fn cycle_readings_use_every_whole_cycle_and_only_those() {
    let signal = Signal::new(
        "V(s)",
        (0..10).map(|i| i as f64 * 1e-6).collect(),
        vec![0., 1., 1., f64::NAN, 0., 1., 0., 1., 0., 1.],
    );
    for (func, expected) in [("duty", 50.), ("period", 2e-6), ("freq", 5e5)] {
        signal.close(&format!("{func}(V(s))"), expected, expected * 1e-14);
        let (x, y) = signal.trace(&format!("{func}(V(s),\"plot\")"));
        assert_eq!(y.len(), 2);
        for ((at, value), time) in x.into_iter().zip(y).zip([6.5e-6, 8.5e-6]) {
            assert!((at - time).abs() < 1e-20 && (value - expected).abs() < expected * 1e-14);
        }
    }
    signal.close("period(V(s),2)", 2e-6, 1e-20);
    signal.unavailable("period(V(s),3)");
    signal.unavailable("period(clip(V(s),0,0.000005))");
    signal.close(
        "delay(V(s),V(s),0.5,\"rising\",1,0.5,\"rising\",2)",
        4e-6,
        1e-20,
    );
}

#[test]
fn disjoint_thresholds_do_not_form_an_edge() {
    for (name, y) in [
        ("rise", vec![0., 0.4, f64::NAN, 0.6, 1.]),
        ("fall", vec![1., 0.6, f64::NAN, 0.4, 0.]),
    ] {
        let signal = Signal::new("V(s)", vec![0., 1., 2., 3., 4.], y);
        for func in [name, "slewrate"] {
            signal.unavailable(&format!("{func}(V(s))"));
            signal.unavailable(&format!("{func}(V(s),\"plot\")"));
        }
    }
}

#[test]
fn charge_survives_cancellation_and_redundant_samples() {
    for n in [1, 16_384] {
        for sign in [-1., 1.] {
            let mut x = vec![0., 0.001];
            let mut y = vec![sign, sign];
            for i in 0..=n {
                x.push(0.001 + 0.001 * i as f64 / n as f64);
                y.push(sign * 1e-12);
            }
            x.extend([0.002, 0.003]);
            y.extend([-sign, -sign]);
            let signal = Signal::new("I(V1)", x.clone(), y);
            let (at, charge) = signal.trace("integ(I(V1))");
            assert_eq!(at, x);
            assert_eq!(&charge[..3], &[0., sign * 0.001, sign * 0.001]);
            let last = *charge.last().unwrap();
            assert!(
                (last - sign * 1e-15).abs() < 1e-26,
                "n={n}, charge={last:e}"
            );
            signal.close("avg(I(V1))*0.003", sign * 1e-15, 1e-26);
        }
    }
}

#[test]
fn steps_and_multiple_gaps_cannot_connect_distinct_pulses() {
    let s = Signal::new(
        "V(s)",
        vec![
            0., 0., 1., 1., 1., 1., 2., 2., 3., 3., 4., 5., 6., 6., 7., 7., 8.,
        ],
        vec![
            f64::NAN,
            1.,
            1.,
            0.,
            f64::NAN,
            0.,
            0.,
            1.,
            1.,
            0.,
            f64::NAN,
            0.,
            0.,
            1.,
            1.,
            0.,
            f64::NAN,
        ],
    );
    s.unavailable("pulsewidth(V(s),0.5,\"low\")");
    s.unavailable("period(V(s))");
    s.unavailable("duty(V(s))");
    s.close("pulsewidth(V(s),0.5,\"high\",2)", 1., 0.);
    let step = Signal::new(
        "V(s)",
        vec![0., 1., 1., 1., 1., 2.],
        vec![0., 0., 1., 0., 1., 1.],
    );
    step.close("pulsewidth(V(s))", 0., 0.);
    step.unavailable("freq(V(s))");
    step.unavailable("duty(V(s))");
    let reverse = Signal::new("V(s)", vec![3., 2., 1., 0.], vec![0., 1., 0., 1.]);
    for name in ["duty", "period", "freq", "pulsewidth", "rise"] {
        reverse.unavailable(&format!("{name}(V(s))"));
    }
}

#[test]
fn integration_uses_signed_defined_intervals_and_preserves_extreme_areas() {
    let s = Signal::new(
        "V(s)",
        vec![4., 3., 2., 1., 0.],
        vec![1., 1., f64::NAN, 2., 2.],
    );
    let (_, values) = s.trace("integ(V(s))");
    assert_eq!(&values[..2], &[0., -1.]);
    assert!(values[2].is_nan());
    assert_eq!(&values[3..], &[-1., -3.]);
    for (x, y, area) in [
        (
            [0., 1e308],
            [0., f64::from_bits(1)],
            5e307 * f64::from_bits(1),
        ),
        ([0., 0.5], [1e308, 1e308], 5e307),
        ([-1e308, 1e308], [0.25, 0.25], 5e307),
    ] {
        let s = Signal::new("V(s)", x.to_vec(), y.to_vec());
        assert_eq!(s.trace("integ(V(s))").1, [0., area]);
    }
}

#[test]
fn percentile_requests_are_bounded_even_at_zero() {
    let n = 20_002;
    for middle in [0., 0.5, 1e-300] {
        let signal = Signal::new(
            "V(s)",
            (0..n).map(|i| (i / 2) as f64).collect(),
            (0..n)
                .map(|i| match i {
                    0..5001 => -1.,
                    5001..15001 => middle,
                    _ => 1.,
                })
                .collect(),
        );
        for expression in ["median(V(s))", "percentile(V(s),50)"] {
            signal.close(expression, middle, 0.);
            for column in &signal.columns {
                let count = column.reads.load(Ordering::Relaxed);
                let limit = if middle == 0. { 5 } else { 70 };
                assert!(
                    count <= limit * n,
                    "{expression} level {middle:e} read {count} values"
                );
            }
        }
    }
}

#[test]
fn percentile_search_handles_disjoint_levels_and_reverse_steps() {
    // 0.55 * 100 rounds to 55.00000000000001. That one ulp must not
    // select the high plateau instead of the low one at exactly 55%.
    for (x, y) in [
        (vec![0., 55., 55., 100.], vec![0., 0., 1., 1.]),
        (vec![0., 45., 45., 100.], vec![1., 1., 0., 0.]),
        (
            vec![0., 20., 20., 65., 65., 100.],
            vec![0., 0., 1., 1., 0., 0.],
        ),
    ] {
        Signal::new("V(s)", x, y).close("percentile(V(s),55)", 0., 0.);
    }
    for peak in [0., 1e-300, -1e-300] {
        let signal = Signal::new(
            "V(s)",
            vec![0., 1., 1., 2., 2., 4.],
            vec![1., 1., -1., -1., peak, peak],
        );
        signal.close("median(V(s))", peak, 0.);
        for column in &signal.columns {
            let limit = if peak == 0. { 5 } else { 70 };
            assert!(column.reads.load(Ordering::Relaxed) <= limit * 6);
        }
        signal.close("percentile(V(s),25)", -1., 0.);
        signal.close("percentile(V(s),75)", peak, 0.);
    }
    // Descending storage order must still choose the lower level at a tie.
    let descending = Signal::new("V(s)", vec![0., 1., 1., 2.], vec![2., 2., 1., 1.]);
    descending.close("median(V(s))", 1., 0.);
    // No plateau is available as a shortcut, and this ramp is not monotone.
    let triangle = Signal::new("V(s)", vec![0., 0.25, 1.], vec![0., -1., 0.]);
    for q in [0., 12.5, 37.5, 50., 75., 99., 100.] {
        triangle.close(&format!("percentile(V(s),{q})"), q / 100. - 1., 1e-15);
        assert!(triangle.columns[1].reads.load(Ordering::Relaxed) <= 70 * 3);
    }
}

#[test]
fn a_continuous_nonmonotone_quantile_inverts_the_local_distribution() {
    // Unequal slopes and a gap, with a uniform amplitude distribution.
    // Interior percentiles can be read directly in the first probe.
    let triangle = Signal::new(
        "V(s)",
        vec![0., 1., 3., 4., 6.],
        vec![0., 1., f64::NAN, 1., 0.],
    );
    triangle.close("percentile(V(s),73)", 0.73, 1e-15);
    assert!(triangle.columns[1].reads.load(Ordering::Relaxed) <= 5 * 5);
}

#[test]
fn zero_width_spikes_carry_no_statistical_weight() {
    let spike = Signal::new(
        "V(s)",
        vec![0., 1., 1., 1., 2.],
        vec![2., 2., 1e250, 2., 2.],
    );
    spike.close("stddev(V(s))", 0., 0.);
    spike.close("variance(V(s))", 0., 0.);
    spike.close("percentile(V(s),100)", 2., 0.);
    let ramp = Signal::new(
        "V(s)",
        vec![0., 1., 1., 1., 2.],
        vec![-1., 0., -1e250, 0., 1.],
    );
    ramp.close("skewness(V(s))", 0., 1e-15);
    ramp.close("kurtosis(V(s))", 1.8, 1e-15);
    ramp.close("percentile(V(s),0)", -1., 0.);
}

#[test]
fn percentiles_respect_plateau_ties_nonuniform_spacing_and_sign() {
    let levels = Signal::new(
        "V(s)",
        vec![4., 3., 3., 1., 1., 0.],
        vec![-2., -2., -0., 0., 2., 2.],
    );
    for (q, value) in [
        (0., -2.),
        (25., -2.),
        (25.01, 0.),
        (50., 0.),
        (75., 0.),
        (75.01, 2.),
        (100., 2.),
    ] {
        levels.close(&format!("percentile(V(s),{q})"), value, 0.);
    }
    // The normalized span is uniform, so the exact quantile is linear
    // despite unequal sample spacing or a decreasing time coordinate.
    for peak in [1., 1e-300, 1e308] {
        let ramp = Signal::new("V(s)", vec![1., 0.75, 0.], vec![-peak, -0.75 * peak, -0.]);
        let mut previous = -peak;
        for q in [0., 1., 10., 25., 50., 75., 90., 99., 100.] {
            let text = format!("percentile(V(s),{q})");
            let RealValue::Scalar(value) = ramp.eval(&text).unwrap() else {
                panic!()
            };
            assert!(
                value >= previous && (value + peak * ((100. - q) / 100.)).abs() <= 1e-14 * peak,
                "{text} = {value:e}"
            );
            previous = value;
        }
    }
}

#[test]
fn amplitude_rescaling_preserves_jitter_and_edges() {
    for peak in [f64::from_bits(1), 1., 1e308] {
        let clock = Signal::new(
            "V(s)",
            vec![0., 1., 2., 3., 4., 5., 6.],
            vec![-peak, peak, -peak, peak, -peak, peak, -peak],
        );
        let (at, values) = clock.trace("period_jitter(V(s))");
        assert_eq!(at, [2.5, 4.5]);
        assert_eq!(values, [0., 0.]);
    }
    let step = Signal::new("V(s)", vec![0., 4.], vec![-1e308, 1e308]);
    step.close("rise(V(s))", 3.2, 1e-14);
    step.close("slewrate(V(s),1,99)", 5e307, 1e294);
    step.close("cross(V(s),9e307,1)", 3.8, 1e-14);
    let ripple = Signal::new("V(s)", vec![0., 1.], vec![1e308, 1e308_f64.next_up()]);
    let dy = 1e308_f64.next_up() - 1e308;
    ripple.close("stddev(V(s))", dy / 12f64.sqrt(), dy * 1e-14);
}

#[test]
fn extreme_bipolar_ramp_has_representable_statistics_and_crossings() {
    for sign in [-1., 1.] {
        let signal = Signal::new("V(r)", vec![0., 1.], vec![-sign * 1e308, sign * 1e308]);
        signal.close("cross(V(r),0,1)", 0.5, 0.);
        signal.close("cross(digital(V(r),0),0.5,1)", 0.5, 0.);
        signal.close("median(V(r))", 0., 0.);
        signal.close("stddev(V(r))", 1e308 / 3f64.sqrt(), 1e294);
        signal.close("stddev(V(r),\"sample\")", 1e308 * 2f64.sqrt(), 2e294);
        signal.close("rms(V(r))", 1e308 / 3f64.sqrt(), 1e294);
        signal.unavailable("variance(V(r))");
    }
}
