//! Monte Carlo Analysis for Statistical Circuit Simulation
//!
//! Provides statistical analysis with component tolerances, supporting:
//! - Gaussian and uniform distributions
//! - Lot and device tolerances
//! - Statistical output (mean, std, min, max, histograms)
//! - Reproducible runs via seeding

use super::error::SimulationError;
use crate::Value;
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::config::SimulationConfigError;
use crate::resource::{ResourceKind, ResourceLimitError, ResourceLimits};
use std::collections::{BTreeMap, HashMap};

mod confidence;
mod moments;
pub(crate) use confidence::validate_request as validate_mean_confidence_request;
pub use confidence::{MeanConfidenceInterval, MeanConfidenceMethod, MonteCarloConfidence};
use moments::{sample_mean, standard_deviation, statistical_location_scale};

//=============================================================================
// Distribution Types
//=============================================================================

/// Statistical distribution for component variation
#[derive(Debug, Clone, Copy)]
pub enum Distribution {
    /// Gaussian (normal) distribution: mean ± sigma
    /// 3-sigma corresponds to 99.7% of values
    Gaussian {
        /// Relative standard deviation (e.g., 0.01 for 1%)
        sigma: Value,
    },

    /// Uniform distribution: value ± tolerance
    Uniform {
        /// Relative half-width (e.g., 0.05 for ±5%)
        tolerance: Value,
    },

    /// Worst-case two-point distribution: value is always nominal ± tolerance.
    WorstCase {
        /// Relative half-width (e.g., 0.05 for ±5%)
        tolerance: Value,
    },
}

impl From<&crate::netlist::MonteCarloCommand> for Distribution {
    /// The spread a `.MC` card gives the circuit's parameters.
    fn from(card: &crate::netlist::MonteCarloCommand) -> Self {
        use crate::netlist::MonteCarloDistribution;
        match card.distribution {
            MonteCarloDistribution::Gaussian => Self::Gaussian {
                sigma: card.relative_spread,
            },
            MonteCarloDistribution::Uniform => Self::Uniform {
                tolerance: card.relative_spread,
            },
            MonteCarloDistribution::WorstCase => Self::WorstCase {
                tolerance: card.relative_spread,
            },
        }
    }
}

impl Distribution {
    /// Create a Gaussian distribution with given sigma
    pub fn gaussian(sigma: Value) -> Self {
        Distribution::Gaussian { sigma }
    }

    /// Create a uniform distribution with given tolerance
    pub fn uniform(tolerance: Value) -> Self {
        Distribution::Uniform { tolerance }
    }

    pub(crate) fn validate(self) -> Result<(), SimulationConfigError> {
        let spread = match self {
            Self::Gaussian { sigma } => sigma,
            Self::Uniform { tolerance } | Self::WorstCase { tolerance } => tolerance,
        };
        if !spread.is_finite() || spread < 0.0 {
            return Err(SimulationConfigError::InvalidValue {
                field: "monte_carlo.spread",
                value: spread,
                requirement: "finite and non-negative",
            });
        }
        Ok(())
    }

    /// Sample a validated distribution about a finite nominal value.
    /// Relative spread scales with the nominal magnitude, including negative
    /// parameters. Batch entry points validate inputs before calling this.
    pub fn sample(&self, rng: &mut Xorshift128Plus, nominal: Value) -> Value {
        let magnitude = nominal.abs();
        // Keep both the draw count and the original order of multiplication
        // for ordinary seeded trials.
        let (first, second) = match *self {
            Distribution::Gaussian { sigma } => (rng.next_gaussian(), sigma),
            Distribution::Uniform { tolerance } => (tolerance, 2.0 * rng.next_f64() - 1.0),
            Distribution::WorstCase { tolerance } => {
                let sign = if (rng.next_u64() & 1) == 0 { -1.0 } else { 1.0 };
                (tolerance, sign)
            }
        };
        let product = first * magnitude;
        let sample = nominal + product * second;
        if sample.is_finite() && (product.is_normal() || first == 0.0 || magnitude == 0.0) {
            return sample;
        }
        // A large Gaussian draw can overflow before even a zero sigma is
        // applied. A wide uniform interval can also have finite draws when
        // its half-width is outside the range of a double.
        rspice_veriloga_runtime::arithmetic::sum_triple_products_ratio(
            [[nominal, 1.0, 1.0], [magnitude, first, second]],
            [[1.0; 3]],
        )
        .unwrap_or(sample)
    }
}

//=============================================================================
// Tolerance Specification
//=============================================================================

/// Component tolerance specification
#[derive(Debug, Clone)]
pub struct Tolerance {
    /// Lot-to-lot variation (same per Monte Carlo run)
    /// Models manufacturing batch differences
    pub lot: Option<Distribution>,

    /// Device-to-device variation (different for each component instance)
    /// Models variation within a single production batch
    pub dev: Option<Distribution>,
}

impl Tolerance {
    /// Create a simple uniform tolerance
    pub fn uniform(pct: Value) -> Self {
        Self {
            lot: None,
            dev: Some(Distribution::Uniform {
                tolerance: pct / 100.0,
            }),
        }
    }

    /// No tolerance (use nominal value)
    pub fn none() -> Self {
        Self {
            lot: None,
            dev: None,
        }
    }
}

impl Default for Tolerance {
    fn default() -> Self {
        Self::none()
    }
}

//=============================================================================
// Monte Carlo Configuration
//=============================================================================

/// Configuration for Monte Carlo analysis
#[derive(Debug, Clone)]
pub struct MonteCarloConfig {
    /// Number of simulation runs
    pub num_runs: usize,

    /// Random seed for reproducibility. None requests OS/browser host entropy;
    /// the resolved seed is retained in the result for replay.
    pub seed: Option<u64>,

    /// Maximum number of histogram bins for the output distribution.
    /// Coincident rounded edges are collapsed to avoid empty intervals.
    pub histogram_bins: usize,

    /// Confidence interval percentage (95 = 95%)
    pub confidence_pct: Value,
    /// Mean-uncertainty estimator. Each method has explicit distributional
    /// assumptions; see `MeanConfidenceMethod`.
    pub confidence_method: MeanConfidenceMethod,
    /// Limits enforced before simulation and before retaining outputs.
    pub resource_limits: ResourceLimits,
}

impl MonteCarloConfig {
    /// Create new configuration with specified number of runs
    pub fn new(num_runs: usize) -> Self {
        Self {
            num_runs,
            seed: None,
            histogram_bins: 50,
            confidence_pct: 95.0,
            confidence_method: MeanConfidenceMethod::StudentT,
            resource_limits: ResourceLimits::default(),
        }
    }
}

impl Default for MonteCarloConfig {
    fn default() -> Self {
        Self::new(100)
    }
}

//=============================================================================
// Monte Carlo Results
//=============================================================================

/// Statistics for a single output variable
#[derive(Debug, Clone)]
pub struct VariableStatistics {
    /// Variable name
    pub name: String,
    /// All sampled values
    pub samples: Vec<Value>,
    /// Computed mean
    pub mean: Value,
    /// Computed standard deviation
    pub std_dev: Value,
    /// Minimum value
    pub min: Value,
    /// Maximum value
    pub max: Value,
    /// Histogram bin counts. Intervals include their lower edge; only the
    /// final interval includes its upper edge as well.
    pub histogram: Vec<usize>,
    /// Histogram bin edges
    pub bin_edges: Vec<Value>,
    /// None when no estimator was requested; otherwise finite limits or an
    /// explicit reason they are unavailable.
    pub mean_confidence: Option<MeanConfidenceInterval>,
}

impl VariableStatistics {
    /// Create from samples
    pub fn from_samples(name: &str, samples: Vec<Value>, num_bins: usize) -> Self {
        if samples.is_empty() || samples.iter().any(|value| !value.is_finite()) {
            return Self {
                name: name.to_string(),
                samples,
                mean: Value::NAN,
                std_dev: Value::NAN,
                min: Value::NAN,
                max: Value::NAN,
                histogram: Vec::new(),
                bin_edges: Vec::new(),
                mean_confidence: None,
            };
        }

        // Min/max
        let min = samples.iter().cloned().fold(f64::INFINITY, f64::min);
        let max = samples.iter().cloned().fold(f64::NEG_INFINITY, f64::max);

        // Center before scaling so tightly clustered large values retain
        // their low bits; scale before squaring to protect extreme moments.
        let (anchor, scale) = statistical_location_scale(&samples, min, max);
        let mean = sample_mean(samples.iter().copied());
        let std_dev = standard_deviation(&samples, anchor, scale, &NoAbort)
            .map(|value| value.binary64())
            .unwrap_or(Value::NAN);

        // Histogram
        let (histogram, bin_edges) = Self::compute_histogram(&samples, num_bins, min, max);

        Self {
            name: name.to_string(),
            samples,
            mean,
            std_dev,
            min,
            max,
            histogram,
            bin_edges,
            mean_confidence: None,
        }
    }

    fn compute_histogram(
        samples: &[Value],
        num_bins: usize,
        min: Value,
        max: Value,
    ) -> (Vec<usize>, Vec<Value>) {
        if num_bins <= 1 || min == max {
            return (vec![samples.len()], vec![min, max]);
        }

        // Publish the exact extrema and classify against those same rounded
        // edges. A separate width-based quotient can disagree at boundaries,
        // and min + bins * width can stop short of the largest sample.
        let mut bin_edges = vec![min];
        for index in 1..num_bins {
            // Form the convex combination before rounding. Subtracting the
            // extrema can overflow, while separately rounded products can
            // displace even an exactly representable boundary.
            let edge = rspice_veriloga_runtime::arithmetic::sum_products_ratio(
                [(min, (num_bins - index) as Value), (max, index as Value)].into_iter(),
                std::iter::once((num_bins as Value, 1.0)),
            )
            .expect("a convex combination of finite extrema is representable");
            // There may be fewer representable boundaries than requested
            // bins, especially in a narrow range at a large offset.
            if edge > *bin_edges.last().expect("the minimum edge is present") && edge < max {
                bin_edges.push(edge);
            }
        }
        bin_edges.push(max);
        let mut histogram = vec![0usize; bin_edges.len() - 1];

        for &sample in samples {
            let bin = bin_edges.partition_point(|&edge| edge <= sample) - 1;
            let bin = bin.min(histogram.len() - 1);
            histogram[bin] += 1;
        }

        (histogram, bin_edges)
    }

    /// Lower order statistic at a percentage clamped to 0–100.
    pub fn percentile(&self, pct: Value) -> Value {
        if !pct.is_finite()
            || self.samples.is_empty()
            || self.samples.iter().any(|value| !value.is_finite())
        {
            return Value::NAN;
        }

        let mut samples = self.samples.clone();
        let pct = pct.clamp(0.0, 100.0);
        let last = samples.len() - 1;
        // Dividing first rounds 29% of a 100-interval sample below rank
        // 29. Check the rounded boundary in the same units as the caller.
        let mut idx = ((pct * last as Value / 100.0) as usize).min(last);
        let boundary = |i: usize| 100.0 * i as Value / last as Value;
        if idx > 0 && pct < boundary(idx) {
            idx -= 1;
        } else if idx < last && pct >= boundary(idx + 1) {
            idx += 1;
        }
        *samples.select_nth_unstable_by(idx, f64::total_cmp).1
    }
}

/// One quantity a study varied, in words for its report: `QN BF: Gaussian,
/// 10 % (1 sigma, cut off at 3 sigma), for each device`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariedSpread {
    /// What varied, as the circuit names it.
    pub quantity: String,
    /// The law it followed and how wide.
    pub law: String,
    /// What shares one number of it.
    pub shared: String,
}

impl std::fmt::Display for VariedSpread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}, {}", self.quantity, self.law, self.shared)
    }
}

impl VariedSpread {
    /// The words for a quantity a trial recorded.
    pub(crate) fn of_quantity(
        quantity: &crate::statistical_draws::VariedQuantity,
        worst_case: bool,
    ) -> Self {
        use crate::statistical_draws::{DrawDistribution, DrawKind, DrawOwner};
        let size = match quantity.percent {
            Some(percent) => format!("{} %", readable(percent)),
            None => readable(quantity.spread.value()),
        };
        let law = match quantity.distribution {
            DrawDistribution::TwoPoint if worst_case => {
                format!("one of the two ends, plus or minus {size}")
            }
            DrawDistribution::TwoPoint => format!("plus or minus {size}, nothing between"),
            DrawDistribution::Gaussian => format!("Gaussian, {size} (1 sigma)"),
            DrawDistribution::Lognormal => format!("lognormal, {size} (1 sigma of its logarithm)"),
            DrawDistribution::Uniform => format!("uniform, plus or minus {size}"),
            DrawDistribution::Listed => format!("the netlist's own distribution, {size}"),
        };
        let (name, shared) = match &quantity.owner {
            DrawOwner::Global => (quantity.parameter.clone(), "once for the circuit"),
            DrawOwner::Instance(path) => (
                format!("{path} {}", quantity.parameter),
                if quantity.kind == DrawKind::Tolerance {
                    "for this part alone"
                } else {
                    "for this instance alone"
                },
            ),
            DrawOwner::Model(name) => (
                format!(
                    "{} {}",
                    crate::netlist::name_without_branches(name),
                    quantity.parameter
                ),
                "once for all devices of the model",
            ),
        };
        Self {
            quantity: name,
            law,
            shared: shared.to_owned(),
        }
    }
}

/// The lines a console shows for `varied`: a process kit draws thousands of
/// values, and the exported result lists them all.
#[must_use]
pub fn variation_summary(varied: &[VariedSpread]) -> Vec<String> {
    const SHOWN: usize = 20;
    let mut lines: Vec<String> = varied
        .iter()
        .take(SHOWN)
        .map(VariedSpread::to_string)
        .collect();
    if let Some(rest) = varied.len().checked_sub(SHOWN).filter(|rest| *rest > 0) {
        lines.push(format!("{rest} more, which the exported result lists"));
    }
    lines
}

/// What a study says when no trial differs from another.
pub const NOTHING_VARIES: &str = "Nothing in the circuit varies, so every trial solves the same \
     circuit. Write a spread in the circuit, or name parameters to vary.";

/// A size as a report writes it: up to six digits, none of them noise.
pub(crate) fn readable(value: Value) -> String {
    let rounded: Value = format!("{value:.5e}").parse().unwrap_or(value);
    if rounded == 0.0 || (1e-3..1e6).contains(&rounded.abs()) {
        format!("{rounded}")
    } else {
        format!("{rounded:e}")
    }
}

/// Seed and versioned sampling policy needed to reproduce a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonteCarloSampling {
    /// First requested trial in the original zero-based sequence.
    pub first_trial: usize,
    pub seed: u64,
    pub policy: &'static str,
}

/// Results from a complete Monte Carlo analysis
#[derive(Debug, Clone)]
pub struct MonteCarloResult {
    /// Authored zero-based trial indices aligned with each variable's samples.
    /// Absent for legacy aggregation that was not given original trial identities.
    pub successful_trial_indices: Option<Vec<usize>>,
    /// Total number of attempted runs, including failed runs.
    /// Every variable contains `num_runs - num_failures` successful samples.
    pub num_runs: usize,
    /// Statistics for each output variable
    pub variables: HashMap<String, VariableStatistics>,
    /// Whether all runs converged
    pub all_converged: bool,
    /// Number of failed runs
    pub num_failures: usize,
    /// Absent only for externally aggregated trials with no supplied provenance.
    pub sampling: Option<MonteCarloSampling>,
    /// Method, sample population, and assumptions for the mean intervals.
    pub confidence: Option<MonteCarloConfidence>,
    /// What each trial drew, failed trials among them; `None` where the run
    /// varied nothing it could name.
    pub draws: Option<crate::statistical_draws::MonteCarloDraws>,
    /// What varied from trial to trial, in words, and nothing where every
    /// trial solved the same circuit. Absent for trials aggregated outside
    /// a study, whose circuits this result does not know.
    pub varied: Option<Vec<VariedSpread>>,
}

impl MonteCarloResult {
    pub fn new() -> Self {
        Self {
            successful_trial_indices: None,
            num_runs: 0,
            variables: HashMap::new(),
            all_converged: true,
            num_failures: 0,
            sampling: None,
            confidence: None,
            draws: None,
            varied: None,
        }
    }

    /// What varied from trial to trial, one sentence or one line for each
    /// quantity. Nothing for trials whose circuits this result does not know.
    #[must_use]
    pub fn variation_report(&self) -> Vec<String> {
        match self.varied.as_deref() {
            None => Vec::new(),
            Some([]) => vec![NOTHING_VARIES.to_owned()],
            Some(varied) => varied.iter().map(VariedSpread::to_string).collect(),
        }
    }

    /// Get mean for a variable
    pub fn mean(&self, name: &str) -> Option<Value> {
        self.variables.get(name).map(|v| v.mean)
    }

    /// Get standard deviation for a variable
    pub fn std_dev(&self, name: &str) -> Option<Value> {
        self.variables.get(name).map(|v| v.std_dev)
    }

    /// Get min/max range for a variable
    pub fn range(&self, name: &str) -> Option<(Value, Value)> {
        self.variables.get(name).map(|v| (v.min, v.max))
    }
}

impl Default for MonteCarloResult {
    fn default() -> Self {
        Self::new()
    }
}

//=============================================================================
// Random Number Generator (xoroshiro128+)
//=============================================================================

/// xoroshiro128+ (2018 transition) seeded by SplitMix64.
///
/// The historical public type name is retained for SDK compatibility.
pub struct Xorshift128Plus {
    s0: u64,
    s1: u64,
}

impl Xorshift128Plus {
    /// Create with seed
    pub fn new(seed: u64) -> Self {
        // Use splitmix64 to initialize state from single seed
        let mut state = seed;
        let s0 = Self::splitmix64(&mut state);
        let s1 = Self::splitmix64(&mut state);
        Self { s0, s1 }
    }

    fn splitmix64(state: &mut u64) -> u64 {
        *state = state.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }

    /// Generate next u64
    pub fn next_u64(&mut self) -> u64 {
        let s0 = self.s0;
        let mut s1 = self.s1;
        let result = s0.wrapping_add(s1);

        s1 ^= s0;
        self.s0 = s0.rotate_left(24) ^ s1 ^ (s1 << 16);
        self.s1 = s1.rotate_left(37);

        result
    }

    /// Generate uniform f64 in [0, 1)
    pub fn next_f64(&mut self) -> f64 {
        let u = self.next_u64();
        (u >> 11) as f64 / (1_u64 << 53) as f64
    }

    /// Generate standard normal using Box-Muller transform
    pub fn next_gaussian(&mut self) -> f64 {
        // Box-Muller requires an open lower endpoint: ln(0) would turn a
        // valid random draw into an infinite parameter perturbation.
        let u1 = loop {
            let value = self.next_f64();
            if value > 0.0 {
                break value;
            }
        };
        let u2 = self.next_f64();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

//=============================================================================
// Variation Set (parameters for one run)
//=============================================================================

/// A set of varied parameter values for one Monte Carlo run
#[derive(Debug, Clone)]
pub struct VariationSet {
    /// Map of component name to varied value
    pub values: HashMap<String, Value>,
}

impl VariationSet {
    pub fn new() -> Self {
        Self {
            values: HashMap::new(),
        }
    }

    /// Set a varied value
    pub fn set(&mut self, name: &str, value: Value) {
        self.values.insert(name.to_string(), value);
    }

    /// Get a varied value, falling back to nominal
    pub fn get(&self, name: &str, nominal: Value) -> Value {
        *self.values.get(name).unwrap_or(&nominal)
    }
}

impl Default for VariationSet {
    fn default() -> Self {
        Self::new()
    }
}

//=============================================================================
// Monte Carlo Runner
//=============================================================================

/// Runner for Monte Carlo analysis
pub struct MonteCarloRunner {
    config: MonteCarloConfig,
    tolerances: BTreeMap<String, (Value, Tolerance)>, // stable name -> (nominal, tolerance)
}

impl MonteCarloRunner {
    /// Create runner with configuration
    pub fn new(config: MonteCarloConfig) -> Self {
        Self {
            config,
            tolerances: BTreeMap::new(),
        }
    }

    /// Register a component with tolerance
    pub fn add_component(&mut self, name: &str, nominal: Value, tolerance: Tolerance) {
        self.tolerances
            .insert(name.to_string(), (nominal, tolerance));
    }

    /// Generate variation set for one run
    fn generate_variations(
        &self,
        rng: &mut Xorshift128Plus,
        lot_values: &HashMap<String, Value>,
    ) -> VariationSet {
        let mut variations = VariationSet::new();

        for (name, (nominal, tol)) in &self.tolerances {
            let mut value = *nominal;

            // Apply lot variation (same for all instances in this run)
            if let Some(_lot) = &tol.lot
                && let Some(&lot_factor) = lot_values.get(name)
            {
                value = lot_factor;
            }

            // Apply device variation (different for each instance)
            if let Some(dev) = &tol.dev {
                value = dev.sample(rng, value);
            }

            variations.set(name, value);
        }

        variations
    }

    /// Generate lot-level variations (once per run)
    fn generate_lot_variations(&self, rng: &mut Xorshift128Plus) -> HashMap<String, Value> {
        let mut lot_values = HashMap::new();

        for (name, (nominal, tol)) in &self.tolerances {
            if let Some(lot) = &tol.lot {
                let varied = lot.sample(rng, *nominal);
                lot_values.insert(name.clone(), varied);
            }
        }

        lot_values
    }

    /// Run Monte Carlo analysis
    ///
    /// # Arguments
    /// * `run_simulation` - Closure that runs one simulation and returns output value
    ///   Takes a `&VariationSet` and returns `Result<HashMap<String, Value>, E>`
    ///
    /// # Returns
    /// Statistics, or a configuration, resource, or host-entropy error.
    pub fn run<F, E>(&self, run_simulation: F) -> Result<MonteCarloResult, SimulationError>
    where
        F: FnMut(&VariationSet) -> Result<HashMap<String, Value>, E>,
    {
        self.run_with_abort(run_simulation, &NoAbort)
    }

    /// Run with cooperative cancellation between sampling and callback steps.
    /// The callback must poll the same signal during long-running solves.
    pub fn run_with_abort<F, E>(
        &self,
        mut run_simulation: F,
        abort: &dyn AbortSignal,
    ) -> Result<MonteCarloResult, SimulationError>
    where
        F: FnMut(&VariationSet) -> Result<HashMap<String, Value>, E>,
    {
        if abort.is_aborted() {
            return Err(SimulationError::from_abort(abort));
        }
        for (field, value) in [
            ("monte_carlo.num_runs", self.config.num_runs),
            ("monte_carlo.histogram_bins", self.config.histogram_bins),
        ] {
            if value == 0 {
                return Err(SimulationConfigError::InvalidCount { field, value }.into());
            }
        }
        ResourceLimitError::ensure(
            ResourceKind::BatchRuns,
            self.config.num_runs,
            self.config.resource_limits.max_batch_runs,
        )?;
        let histogram_values = self
            .config
            .histogram_bins
            .checked_mul(2)
            .and_then(|count| count.checked_add(1))
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "Monte Carlo histogram bins overflow result cardinality".to_owned(),
                )
            })?;
        ResourceLimitError::ensure(
            ResourceKind::ResultValues,
            histogram_values,
            self.config.resource_limits.max_result_values,
        )?;
        confidence::validate_request(
            self.config.confidence_pct,
            self.config.confidence_method,
            self.config.num_runs,
            self.config.resource_limits,
        )?;
        for (name, (nominal, tolerance)) in &self.tolerances {
            if name.trim().is_empty() || !nominal.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "Monte Carlo component '{name}' requires a nonempty name and finite nominal value",
                )));
            }
            for distribution in [tolerance.lot, tolerance.dev].into_iter().flatten() {
                distribution.validate()?;
            }
        }
        let seed = match self.config.seed {
            Some(seed) => seed,
            None => {
                let mut entropy = [0; 8];
                getrandom::fill(&mut entropy).map_err(|error| {
                    SimulationError::Circuit(format!(
                        "Monte Carlo could not obtain a seed from the host: {error}",
                    ))
                })?;
                u64::from_le_bytes(entropy)
            }
        };
        let mut rng = Xorshift128Plus::new(seed);
        let mut all_outputs: HashMap<String, Vec<Value>> = HashMap::new();
        let mut output_schema: Option<Vec<String>> = None;
        let mut num_failures = 0;
        let mut successful_trial_indices = Vec::new();
        let mut sample_values = 0usize;

        for run_index in 0..self.config.num_runs {
            if abort.is_aborted() {
                return Err(SimulationError::from_abort(abort));
            }
            // Generate lot-level variations for this run
            let lot_values = self.generate_lot_variations(&mut rng);

            // Generate device-level variations
            let variations = self.generate_variations(&mut rng, &lot_values);
            if variations.values.values().any(|value| !value.is_finite()) {
                return Err(SimulationError::Circuit(
                    "Monte Carlo variation overflowed a finite parameter value".to_owned(),
                ));
            }

            // Run simulation
            let outcome = run_simulation(&variations);
            if abort.is_aborted() {
                return Err(SimulationError::from_abort(abort));
            }
            match outcome {
                Ok(outputs) => {
                    let mut names = outputs.keys().cloned().collect::<Vec<_>>();
                    names.sort();
                    let valid = !names.is_empty()
                        && outputs.values().all(|value| value.is_finite())
                        && output_schema
                            .as_ref()
                            .is_none_or(|expected| expected == &names);
                    if !valid {
                        num_failures += 1;
                        continue;
                    }
                    if output_schema.is_none() {
                        confidence::validate_request(
                            self.config.confidence_pct,
                            self.config.confidence_method,
                            self.config.num_runs,
                            self.config.resource_limits,
                        )?;
                    }
                    sample_values = sample_values.saturating_add(names.len());
                    ResourceLimitError::ensure(
                        ResourceKind::ResultValues,
                        sample_values.saturating_add(
                            names
                                .len()
                                .saturating_mul(histogram_values.saturating_add(7)),
                        ),
                        self.config.resource_limits.max_result_values,
                    )?;
                    if output_schema.is_none() {
                        output_schema = Some(names.clone());
                    }
                    successful_trial_indices.push(run_index);
                    for name in names {
                        // The schema came directly from this map, so lookup
                        // cannot fail. Keeping insertion after whole-run
                        // validation preserves equal sample cardinality.
                        let value = outputs[&name];
                        all_outputs.entry(name).or_default().push(value);
                    }
                }
                Err(_) => {
                    num_failures += 1;
                }
            }
        }

        // Compute statistics
        let variables: HashMap<String, VariableStatistics> = all_outputs
            .into_iter()
            .map(|(name, samples)| {
                if abort.is_aborted() {
                    return Err(SimulationError::from_abort(abort));
                }
                let stats =
                    VariableStatistics::from_samples(&name, samples, self.config.histogram_bins);
                Ok((name, stats))
            })
            .collect::<Result<_, SimulationError>>()?;

        if abort.is_aborted() {
            return Err(SimulationError::from_abort(abort));
        }
        let mut result = MonteCarloResult {
            successful_trial_indices: Some(successful_trial_indices),
            num_runs: self.config.num_runs,
            variables,
            all_converged: num_failures == 0,
            num_failures,
            sampling: Some(MonteCarloSampling {
                first_trial: 0,
                seed,
                policy: "component-xoroshiro128plus-2018-v2",
            }),
            confidence: None,
            draws: None,
            varied: None,
        };
        result.compute_mean_confidence(
            self.config.confidence_pct,
            self.config.confidence_method,
            self.config.resource_limits,
            abort,
        )?;
        Ok(result)
    }
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaussian_redraws_a_zero_uniform_sample() {
        let mut rng = Xorshift128Plus {
            s0: 1,
            s1: u64::MAX,
        };
        assert!(rng.next_gaussian().is_finite());
    }

    #[test]
    fn relative_draws_recover_finite_samples_without_advancing_the_stream() {
        let nominal: f64 = 1.1e308;
        let mut reference = Xorshift128Plus::new(13);
        let z = reference.next_gaussian();
        assert!((z * nominal).is_infinite());
        let next = reference.next_u64();
        for sigma in [0.0, 0.01] {
            let mut rng = Xorshift128Plus::new(13);
            let draw = Distribution::gaussian(sigma).sample(&mut rng, nominal);
            let expected = nominal.mul_add(z * sigma, nominal);
            assert!((draw / expected - 1.0).abs() <= f64::EPSILON);
            assert_eq!(rng.next_u64(), next);
        }
        let mut rng = Xorshift128Plus::new(1);
        let worst = Distribution::WorstCase { tolerance: 2.0 };
        assert_eq!(worst.sample(&mut rng, nominal), -nominal);
        let mut rng = Xorshift128Plus::new(1);
        let u = Xorshift128Plus::new(1).next_f64();
        let uniform = Distribution::uniform(2.0).sample(&mut rng, nominal);
        assert_eq!(uniform, nominal.mul_add(4.0 * u - 2.0, nominal));
    }

    #[test]
    fn percentiles_select_the_boundary_and_its_immediate_predecessor() {
        for last in [100, 125] {
            let samples = (0..=last).rev().map(f64::from).collect();
            let stats = VariableStatistics::from_samples("gain", samples, 10);
            for rank in 1..=last {
                let pct = 100.0 * f64::from(rank) / f64::from(last);
                assert_eq!(stats.percentile(pct), f64::from(rank));
                assert_eq!(stats.percentile(pct.next_down()), f64::from(rank - 1));
            }
        }
    }

    #[test]
    fn statistics_preserve_representable_moments_at_extreme_scales() {
        let cancellation =
            VariableStatistics::from_samples("cancellation", vec![1e16, 1.0, -1e16], 10);
        assert!((cancellation.mean - 1.0 / 3.0).abs() < 1e-15);
        let constant = VariableStatistics::from_samples("constant", vec![f64::MAX; 4], 10);
        assert_eq!(constant.mean, f64::MAX);
        assert_eq!(constant.std_dev, 0.0);
        let close = VariableStatistics::from_samples("close", vec![1e16, 1e16 + 2.0], 2);
        assert_eq!(close.mean, 1e16);
        assert!((close.std_dev - 2.0_f64.sqrt()).abs() < 1e-15);
        for scale in [1e-300, 1e300] {
            let statistics =
                VariableStatistics::from_samples("scaled", vec![-scale, 0.0, scale], 10);
            assert_eq!(statistics.mean, 0.0);
            assert!((statistics.std_dev / scale - 1.0).abs() < 1e-15);
            assert_eq!(statistics.histogram.iter().sum::<usize>(), 3);
        }
    }

    #[test]
    fn variable_statistics_preserve_invalid_evidence_as_invalid() {
        let statistics = VariableStatistics::from_samples("gain", vec![1.0, Value::NAN], 10);
        assert_eq!(statistics.samples.len(), 2);
        assert!(statistics.mean.is_nan());
        assert!(statistics.std_dev.is_nan());
        assert!(statistics.min.is_nan());
        assert!(statistics.max.is_nan());
        assert!(statistics.histogram.is_empty());
        assert!(statistics.bin_edges.is_empty());
        assert!(statistics.percentile(50.0).is_nan());
    }

    #[test]
    fn monte_carlo_rejects_a_whole_nonfinite_trial_without_shortening_variables() {
        let runner = MonteCarloRunner::new(MonteCarloConfig {
            seed: Some(7),
            ..MonteCarloConfig::new(3)
        });
        let mut run = 0;
        let result = runner
            .run::<_, ()>(|_| {
                let outputs = match run {
                    0 => HashMap::from([("gain".to_string(), 1.0), ("offset".to_string(), 2.0)]),
                    1 => HashMap::from([
                        ("gain".to_string(), Value::NAN),
                        ("offset".to_string(), 99.0),
                    ]),
                    _ => HashMap::from([("gain".to_string(), 3.0), ("offset".to_string(), 4.0)]),
                };
                run += 1;
                Ok(outputs)
            })
            .unwrap();

        assert_eq!(result.num_failures, 1);
        assert_eq!(
            result.successful_trial_indices.as_deref(),
            Some([0, 2].as_slice())
        );
        assert!(!result.all_converged);
        assert_eq!(result.variables["gain"].samples, vec![1.0, 3.0]);
        assert_eq!(result.variables["offset"].samples, vec![2.0, 4.0]);
    }

    #[test]
    fn monte_carlo_rejects_output_schema_drift_as_a_failed_trial() {
        let runner = MonteCarloRunner::new(MonteCarloConfig {
            seed: Some(9),
            ..MonteCarloConfig::new(2)
        });
        let mut run = 0;
        let result = runner
            .run::<_, ()>(|_| {
                run += 1;
                Ok(if run == 1 {
                    HashMap::from([("gain".to_string(), 1.0), ("offset".to_string(), 2.0)])
                } else {
                    HashMap::from([("gain".to_string(), 3.0)])
                })
            })
            .unwrap();

        assert_eq!(result.num_failures, 1);
        assert_eq!(result.variables["gain"].samples, vec![1.0]);
        assert_eq!(result.variables["offset"].samples, vec![2.0]);
    }
}
