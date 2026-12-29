//! Hand-written compact models, measured the way the generated ones are.
//!
//! The gate for the Verilog-A backend is stated against hand-written C, and
//! until this module existed that comparison lived in prose: numbers from an
//! ngspice profile on one machine set beside numbers from
//! [`super::bench`] on another, with different biases, different model cards,
//! and different definitions of "one evaluation". Nothing in the repository
//! produced both sides.
//!
//! [`Bsim4v8Device`] is a direct port of ngspice's `b4ld.c` — the same
//! equations, the same operating-point structure, hand-maintained rather than
//! emitted. Driving it through the same loop as a generated device makes
//! "versus hand-written" a number this repository can print, on whatever
//! machine is asking.
//!
//! ## What is held equal
//!
//! * **Work per call.** A generated `stamp` evaluates the model and writes its
//!   contributions in one call. The hand-written device splits that into
//!   `update` (evaluate, with limiting) and `stamp_nonlinear` (write); both are
//!   timed, and `stamp_nonlinear` reuses the operating point `update` just
//!   computed, so exactly one evaluation is charged per iteration.
//! * **Limiting.** Both sides run with Newton limiting engaged, because that is
//!   what a solver pays for.
//! * **Bias motion.** Both sides advance the bias every iteration. The
//!   reference moves the external and intrinsic drain together so that the
//!   operating point cannot be reused at a fixed channel voltage.
//! * **Model card.** Defaults on both sides, for the reason
//!   [`super::bench`] gives: what a backend's cost depends on is operation
//!   count and derivative width, which defaults exercise faithfully, and no
//!   card exists that is equally representative for forty-odd models.
//!
//! ## What is not
//!
//! BSIM4 and, say, BSIM-BULK are different models — this is a comparison
//! between a hand-written MOSFET and a generated MOSFET of comparable
//! complexity, not two implementations of one specification. Read it as an
//! order-of-magnitude reference, and read the same-model tier gap in
//! [`super::bench`] for the exact figure.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use rspice_core::NodeId;
use rspice_core::Value;
use rspice_core::device::mosfet::bsim4v8::{Bsim4v8, Bsim4v8Device, Bsim4v8Geometry, Bsim4v8Model};
use rspice_core::device::{MatrixStamper, NonlinearDevice};

use super::bench::{BENCH_NODE_BIAS, next_stamp_bias};

/// Nominal and operating temperature, in kelvin.
const REFERENCE_TEMPERATURE: Value = 300.15;

#[derive(Debug, Clone)]
pub struct ReferenceStampBenchConfig {
    pub iterations: usize,
    pub samples: usize,
}

impl Default for ReferenceStampBenchConfig {
    fn default() -> Self {
        Self {
            iterations: 2_000,
            samples: 7,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReferenceStampBenchResult {
    pub model_name: &'static str,
    pub node_count: usize,
    pub ns_per_stamp_median: f64,
    pub ns_per_stamp_p95: f64,
    pub ns_per_stamp_min: f64,
}

/// Dense stamp target.
///
/// A generated device writes through a linked CSC index; this writes into a
/// dense block. The difference is a handful of stores either way and is not
/// what either measurement is about, but it is the reason the two numbers
/// should be compared as ratios rather than differenced.
struct DenseStamper {
    matrix: Vec<Value>,
    rhs: Vec<Value>,
    size: usize,
}

impl DenseStamper {
    fn new(size: usize) -> Self {
        Self {
            matrix: vec![0.0; size * size],
            rhs: vec![0.0; size],
            size,
        }
    }

    fn entries(&self) -> impl Iterator<Item = &Value> {
        self.matrix.iter().chain(&self.rhs)
    }

    fn wrote_anything(&self) -> bool {
        self.entries().any(|value| *value != 0.0)
    }
}

impl MatrixStamper for DenseStamper {
    fn stamp(&mut self, row: NodeId, col: NodeId, value: Value) {
        if row > 0 && col > 0 && row <= self.size && col <= self.size {
            self.matrix[(row - 1) * self.size + (col - 1)] += value;
        }
    }

    fn stamp_rhs(&mut self, index: NodeId, value: Value) {
        if index > 0 && index <= self.size {
            self.rhs[index - 1] += value;
        }
    }
}

/// Every terminal ungrounded, matching the generated harness.
const BSIM4_NODE_COUNT: usize = 12;

fn step_drain_bias(device: &Bsim4v8Device, voltages: &mut [Value], step: &mut usize) {
    let bias = next_stamp_bias(step);
    voltages[device.node_drain_external - 1] = bias;
    voltages[device.node_drain - 1] = bias;
}

fn bsim4_default_device() -> Result<Bsim4v8Device, String> {
    // An empty card selects every BSIM4 default, which is the hand-written
    // analogue of instantiating a generated model with no overrides.
    let model = Arc::new(Bsim4v8Model::try_from_params(
        &HashMap::new(),
        false,
        REFERENCE_TEMPERATURE,
    )?);
    let geometry = Bsim4v8Geometry {
        l: 45.0e-9,
        w: 1.0e-6,
        nf: 1.0,
        m: 1.0,
        ..Bsim4v8Geometry::default()
    };
    let core = Bsim4v8::new("mref".to_string(), model, geometry, REFERENCE_TEMPERATURE)?;

    Ok(Bsim4v8Device::new(
        "mref".to_string(),
        1,  // drain external
        2,  // drain
        3,  // gate external
        4,  // gate mid
        5,  // gate
        6,  // source external
        7,  // source
        8,  // bulk external
        9,  // bulk
        10, // drain body
        11, // source body
        12, // charge deficit
        1.0,
        core,
    ))
}

/// Time the hand-written BSIM4 stamp, in the units [`super::bench`] reports.
pub fn run_reference_stamp_benchmark(
    config: &ReferenceStampBenchConfig,
) -> Result<ReferenceStampBenchResult, String> {
    let mut device = bsim4_default_device()?;
    let mut stamper = DenseStamper::new(BSIM4_NODE_COUNT);
    let mut rhs = vec![0.0; BSIM4_NODE_COUNT];
    let mut voltages = vec![BENCH_NODE_BIAS; BSIM4_NODE_COUNT];

    // One untimed pass, for the same reason the generated harness takes one:
    // it populates whatever the device caches on first evaluation, and timing
    // it would charge one-time setup to the steady-state cost.
    device.update(&voltages);
    device.stamp_nonlinear(&voltages, &mut stamper, &mut rhs);
    if !stamper.wrote_anything() {
        return Err(
            "hand-written BSIM4 wrote no contributions at the reference bias; the timing would be meaningless"
                .to_string(),
        );
    }

    let samples = config.samples.max(1);
    let iterations = config.iterations.max(1);
    let mut step = 0;
    let mut per_stamp_ns = Vec::with_capacity(samples);
    for _ in 0..samples {
        let started = Instant::now();
        for _ in 0..iterations {
            step_drain_bias(&device, &mut voltages, &mut step);
            device.update(&voltages);
            device.stamp_nonlinear(&voltages, &mut stamper, &mut rhs);
        }
        let elapsed = started.elapsed();
        if !stamper.entries().chain(&rhs).all(|value| value.is_finite()) {
            return Err("hand-written BSIM4 produced a non-finite matrix or RHS entry".into());
        }
        per_stamp_ns.push(elapsed.as_secs_f64() * 1.0e9 / iterations as f64);
    }

    per_stamp_ns.sort_by(f64::total_cmp);
    Ok(ReferenceStampBenchResult {
        model_name: "bsim4v8 (hand-written)",
        node_count: BSIM4_NODE_COUNT,
        ns_per_stamp_median: super::bench::percentile(&per_stamp_ns, 0.50),
        ns_per_stamp_p95: super::bench::percentile(&per_stamp_ns, 0.95),
        ns_per_stamp_min: per_stamp_ns[0],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reference_device_stamps_at_the_bench_bias() {
        let mut device = bsim4_default_device().expect("reference device");
        let mut stamper = DenseStamper::new(BSIM4_NODE_COUNT);
        let mut rhs = vec![0.0; BSIM4_NODE_COUNT];
        let voltages = vec![BENCH_NODE_BIAS; BSIM4_NODE_COUNT];
        device.update(&voltages);
        device.stamp_nonlinear(&voltages, &mut stamper, &mut rhs);
        assert!(
            stamper.wrote_anything(),
            "a measurement of a device that stamps nothing is not a measurement"
        );
    }

    #[test]
    fn every_timed_stamp_changes_the_intrinsic_bias() {
        let mut device = bsim4_default_device().unwrap();
        let mut voltages = vec![BENCH_NODE_BIAS; BSIM4_NODE_COUNT];
        device.update(&voltages);
        let mut step = 0;
        for _ in 0..130 {
            step_drain_bias(&device, &mut voltages, &mut step);
            assert!(!device.is_linearized_at(&voltages));
            device.update(&voltages);
            assert!(device.is_linearized_at(&voltages));
        }
    }

    #[test]
    fn the_dense_stamper_drops_ground_without_panicking() {
        let mut stamper = DenseStamper::new(2);
        stamper.stamp(0, 1, 1.0);
        stamper.stamp(1, 0, 1.0);
        stamper.stamp(9, 9, 1.0);
        stamper.stamp_rhs(0, 1.0);
        stamper.stamp_rhs(9, 1.0);
        assert!(!stamper.wrote_anything());
        stamper.stamp_rhs(2, 2.0);
        stamper.stamp_rhs(2, -0.5);
        assert_eq!(stamper.rhs, [0.0, 1.5]);
        stamper.stamp(1, 1, 1.0);
        assert_eq!(stamper.matrix[0], 1.0);
        assert!(stamper.wrote_anything());
    }
}
