//! Stamp-throughput benchmark for the generated Verilog-A built-ins.
//!
//! `rspice-bench` has a gate for the native JIT and one for generated source
//! size, but nothing measured the thing the generated Rust actually exists to
//! do: evaluate a device and stamp its contributions inside the Newton loop.
//! Without that number, a change to the emitted stamp code cannot be justified
//! or regression-gated, so this module supplies it.
//!
//! Devices are driven directly rather than through a netlist. A compact model
//! needs a full model card to be physically meaningful, and no fixture like
//! that exists for all forty-two built-ins; what the backend's cost depends on
//! is the emitted operation count and derivative width, which default
//! parameters exercise faithfully. Every terminal is left ungrounded so the
//! Jacobian block is dense, which is the worst case and, more importantly, the
//! same case for every model and every revision.
//!
//! Results are per-stamp nanoseconds reported as median/p95/min over samples.
//! The median is the comparison statistic; p95 is retained because a stamp that
//! is usually fast and occasionally slow still stalls a Newton iteration.

use std::time::Instant;

use rspice_core::Value;
use rspice_core::device::veriloga_builtins::{
    BuiltinVerilogAInstance, GeneratedAnalysisKind, GeneratedSimulationParameters, builtins,
};
use rspice_core::solver::StaticMatrix;

/// Bias applied to every ungrounded node, in volts.
///
/// Small enough to keep exponential junction terms in range for every built-in,
/// large enough to leave the models off their exact-zero fast paths.
pub(super) const BENCH_NODE_BIAS: Value = 0.35;

/// Move off the warm-up bias on the first call and keep walking across
/// sample boundaries, including runs with one iteration per sample.
#[inline]
pub(super) fn next_stamp_bias(step: &mut usize) -> Value {
    *step = (*step + 1) % 64;
    BENCH_NODE_BIAS + *step as Value * 1.0e-5
}

/// Seed current for branch unknowns, in amperes.
const BENCH_BRANCH_CURRENT: Value = 1.0e-6;

#[derive(Debug, Clone)]
pub struct GeneratedStampBenchConfig {
    /// Stamp calls per timed sample.
    pub iterations: usize,
    /// Timed samples. Reported statistics are taken across these.
    pub samples: usize,
    /// Restrict the run to these model names; empty means every built-in.
    pub models: Vec<String>,
}

impl Default for GeneratedStampBenchConfig {
    fn default() -> Self {
        Self {
            iterations: 2_000,
            samples: 7,
            models: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct GeneratedStampBenchResult {
    pub model_name: &'static str,
    pub node_count: usize,
    pub branch_count: usize,
    /// CSC locations the device writes through, after linking.
    pub linked_slot_count: usize,
    pub ns_per_stamp_median: f64,
    pub ns_per_stamp_p95: f64,
    pub ns_per_stamp_min: f64,
}

#[derive(Debug, Clone)]
pub enum GeneratedStampBenchError {
    UnknownModel(String),
    Setup {
        model_name: String,
        detail: String,
    },
    /// The stamp produced nothing, so the timing would measure an empty path.
    NoContribution {
        model_name: String,
    },
    /// The stamp reported a runtime evaluation failure at the bench bias.
    Evaluation {
        model_name: String,
        detail: String,
    },
}

impl std::fmt::Display for GeneratedStampBenchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownModel(name) => {
                write!(f, "'{name}' is not a compiled-in generated built-in")
            }
            Self::Setup { model_name, detail } => {
                write!(f, "{model_name}: benchmark setup failed: {detail}")
            }
            Self::NoContribution { model_name } => write!(
                f,
                "{model_name}: stamp wrote no matrix or right-hand-side entries at the benchmark bias; the timing would be meaningless"
            ),
            Self::Evaluation { model_name, detail } => {
                write!(f, "{model_name}: stamp reported {detail}")
            }
        }
    }
}

impl std::error::Error for GeneratedStampBenchError {}

/// Benchmark every requested built-in, one result (or error) per model.
///
/// A model that fails to set up or evaluate does not abort the run: the point
/// of the sweep is a table across the whole corpus, and one unusable model
/// should not hide the other forty-one.
pub fn run_generated_stamp_benchmarks(
    config: &GeneratedStampBenchConfig,
) -> Vec<Result<GeneratedStampBenchResult, GeneratedStampBenchError>> {
    let available = builtins::builtin_names();
    let selected: Vec<&'static str> = if config.models.is_empty() {
        available.to_vec()
    } else {
        let mut selected = Vec::with_capacity(config.models.len());
        for requested in &config.models {
            match available
                .iter()
                .find(|name| name.eq_ignore_ascii_case(requested))
            {
                Some(name) => selected.push(*name),
                None => {
                    // Preserve the caller's ordering by emitting the failure in
                    // place rather than collecting unknown names separately.
                    selected.push("");
                }
            }
        }
        selected
    };

    selected
        .into_iter()
        .zip(
            config
                .models
                .iter()
                .map(Some)
                .chain(std::iter::repeat(None)),
        )
        .map(|(name, requested)| {
            if name.is_empty() {
                let requested = requested.map(String::as_str).unwrap_or_default();
                return Err(GeneratedStampBenchError::UnknownModel(
                    requested.to_string(),
                ));
            }
            benchmark_model(name, config)
        })
        .collect()
}

fn benchmark_model(
    model_name: &'static str,
    config: &GeneratedStampBenchConfig,
) -> Result<GeneratedStampBenchResult, GeneratedStampBenchError> {
    let setup_error = |detail: String| GeneratedStampBenchError::Setup {
        model_name: model_name.to_string(),
        detail,
    };

    let node_count = builtins::total_node_count(model_name)
        .ok_or_else(|| setup_error("model exposes no node count".to_string()))?;
    let branch_count = builtins::branch_count(model_name).unwrap_or(0);

    // Matrix rows 0..node_count hold the ungrounded nodes; branch unknowns
    // follow, matching `GeneratedStaticStampCache`'s index convention.
    let nodes: Vec<usize> = (1..=node_count).collect();
    let branches: Vec<usize> = (1..=branch_count).collect();
    let size = node_count + branch_count;
    if size == 0 {
        return Err(setup_error("model has no unknowns".to_string()));
    }

    let mut triplets = Vec::with_capacity(size * size);
    for row in 0..size {
        for col in 0..size {
            triplets.push((row, col, 0.0));
        }
    }
    let mut matrix = StaticMatrix::from_triplets(size, size, &triplets)
        .map_err(|error| setup_error(format!("matrix assembly failed: {error}")))?;

    let mut instance = BuiltinVerilogAInstance::standalone(
        model_name,
        format!("xbench_{model_name}"),
        nodes,
        branches,
        rspice_core::constants::TEMP_REFERENCE,
        &[],
    )
    .map_err(setup_error)?;
    instance.link_static_stamps(&matrix, node_count);
    let linked_slot_count = instance.linked_slot_count();

    let mut voltages = vec![BENCH_NODE_BIAS; size];
    for value in voltages.iter_mut().skip(node_count) {
        *value = BENCH_BRANCH_CURRENT;
    }
    let mut rhs = vec![0.0 as Value; size];
    let simparams = GeneratedSimulationParameters::new();

    // Initialize and accept the first operating point outside the timer.
    // VBIC derives its temperature state in initial_step; subsequent Newton
    // iterations must read that accepted state instead of uninitialized slots.
    instance.set_analysis_step(true, false);
    instance
        .stamp(
            &mut matrix,
            &mut rhs,
            &voltages,
            node_count,
            GeneratedAnalysisKind::Dc,
            simparams,
        )
        .map_err(|error| GeneratedStampBenchError::Evaluation {
            model_name: model_name.to_string(),
            detail: error.to_string(),
        })?;

    instance.advance_state().map_err(setup_error)?;
    instance.set_analysis_step(false, false);
    validate_finite_stamp(model_name, &mut matrix, &rhs)?;

    if !stamp_produced_contribution(&mut matrix, &rhs) {
        return Err(GeneratedStampBenchError::NoContribution {
            model_name: model_name.to_string(),
        });
    }

    let samples = config.samples.max(1);
    let iterations = config.iterations.max(1);
    let mut step = 0;
    let mut per_stamp_ns = Vec::with_capacity(samples);
    for _ in 0..samples {
        let started = Instant::now();
        for _ in 0..iterations {
            voltages[0] = next_stamp_bias(&mut step);
            instance
                .stamp(
                    &mut matrix,
                    &mut rhs,
                    &voltages,
                    node_count,
                    GeneratedAnalysisKind::Dc,
                    simparams,
                )
                .map_err(|error| GeneratedStampBenchError::Evaluation {
                    model_name: model_name.to_string(),
                    detail: error.to_string(),
                })?;
        }
        let elapsed = started.elapsed();
        validate_finite_stamp(model_name, &mut matrix, &rhs)?;
        per_stamp_ns.push(elapsed.as_secs_f64() * 1.0e9 / iterations as f64);
    }

    per_stamp_ns.sort_by(f64::total_cmp);
    Ok(GeneratedStampBenchResult {
        model_name,
        node_count,
        branch_count,
        linked_slot_count,
        ns_per_stamp_median: percentile(&per_stamp_ns, 0.50),
        ns_per_stamp_p95: percentile(&per_stamp_ns, 0.95),
        ns_per_stamp_min: per_stamp_ns[0],
    })
}

fn validate_finite_stamp(
    model_name: &str,
    matrix: &mut StaticMatrix,
    rhs: &[Value],
) -> Result<(), GeneratedStampBenchError> {
    if matrix
        .values_mut()
        .iter()
        .chain(rhs)
        .all(|value| value.is_finite())
    {
        Ok(())
    } else {
        Err(GeneratedStampBenchError::Evaluation {
            model_name: model_name.to_string(),
            detail: "matrix or RHS contains a non-finite value".to_string(),
        })
    }
}

/// Whether the device wrote anything the solver would see.
///
/// Guards against timing a model that silently evaluates to nothing at the
/// bench bias, which would otherwise report an impressively small number.
fn stamp_produced_contribution(matrix: &mut StaticMatrix, rhs: &[Value]) -> bool {
    matrix.values_mut().iter().any(|value| *value != 0.0) || rhs.iter().any(|value| *value != 0.0)
}

/// Nearest-rank percentile over an ascending slice.
pub(super) fn percentile(ascending: &[f64], fraction: f64) -> f64 {
    debug_assert!(!ascending.is_empty(), "percentile of an empty sample set");
    let rank = (fraction * ascending.len() as f64).ceil() as usize;
    ascending[rank.saturating_sub(1).min(ascending.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "veriloga-model-vbic13")]
    fn benchmark_initializes_vbic_before_timing_later_iterations() {
        let results = run_generated_stamp_benchmarks(&GeneratedStampBenchConfig {
            iterations: 3,
            samples: 2,
            models: vec!["vbic13".to_string()],
        });
        assert_eq!(results.len(), 1);
        assert!(results[0].is_ok(), "{:?}", results[0]);
    }

    #[test]
    fn non_finite_output_cannot_qualify_as_a_fast_stamp() {
        let mut matrix = StaticMatrix::from_triplets(1, 1, &[(0, 0, 1.0)]).unwrap();
        assert!(validate_finite_stamp("probe", &mut matrix, &[0.0]).is_ok());
        assert!(validate_finite_stamp("probe", &mut matrix, &[Value::NAN]).is_err());
        matrix.values_mut()[0] = Value::INFINITY;
        assert!(validate_finite_stamp("probe", &mut matrix, &[0.0]).is_err());
    }

    #[test]
    fn percentile_picks_nearest_rank() {
        let samples = [1.0, 2.0, 3.0, 4.0];
        assert_eq!(percentile(&samples, 0.50), 2.0);
        assert_eq!(percentile(&samples, 0.95), 4.0);
        assert_eq!(percentile(&samples, 0.0), 1.0);
    }

    #[test]
    fn percentile_handles_a_single_sample() {
        assert_eq!(percentile(&[7.0], 0.50), 7.0);
        assert_eq!(percentile(&[7.0], 0.95), 7.0);
    }

    #[test]
    fn unknown_model_names_are_reported_not_skipped() {
        let config = GeneratedStampBenchConfig {
            iterations: 1,
            samples: 1,
            models: vec!["definitely_not_a_builtin".to_string()],
        };
        let results = run_generated_stamp_benchmarks(&config);
        assert_eq!(results.len(), 1);
        assert!(matches!(
            results[0],
            Err(GeneratedStampBenchError::UnknownModel(_))
        ));
    }
}
