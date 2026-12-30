//! A wide window's product, on switched stages.

use super::product::ConversionProduct;
use super::*;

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

/// The product through the time points is the one over every pair of
/// sidebands, for the matrix and for its transpose.
#[test]
fn the_product_through_time_points_is_the_pairwise_product() {
    for sidebands in [64, 129, 200] {
        let stages = Stages::new(2, sidebands, true);
        let operator = stages.operator(sidebands, 3.1e5);
        let product = ConversionProduct::new(&operator).expect("a wide window has a product");
        let input = noise(operator.dimension(), sidebands as u64);
        for transpose in [false, true] {
            let pairwise = operator.apply_impl(&input, transpose);
            let through_time = product.apply(&input, transpose);
            let apart = largest(pairwise.iter().zip(&through_time).map(|(a, b)| a - b));
            assert!(apart <= 1.0e-13 * largest(pairwise));
        }
    }
}
