//! Small-signal Volterra distortion analysis.

use super::{ServiceRunError, ServiceRunResult};
use crate::error::{ensure_not_aborted, poll_periodically};
use num_complex::Complex64;
use rspice_core::Value;
use rspice_core::abort_signal::AbortSignal;
use rspice_core::analysis::DistortionProduct;
use rspice_core::engine::Engine;
use rspice_simulation_contract::config::FrequencySweep;
use std::collections::HashSet;
use std::fmt;

/// Explicit configuration for DISTO execution.
#[derive(Debug, Clone)]
pub struct DistoRunConfig {
    pub start_freq: Value,
    pub stop_freq: Value,
    pub points_per_unit: usize,
    pub sweep: FrequencySweep,
    /// Optional secondary tone ratio for IMD estimates.
    pub f2_over_f1: Option<Value>,
}

impl DistoRunConfig {
    fn validate(&self) -> Result<(), DistoRunError> {
        if !self.start_freq.is_finite() || self.start_freq <= 0.0 {
            return Err(DistoRunError::Validation(
                "DISTO start frequency must be positive".to_string(),
            ));
        }
        if !self.stop_freq.is_finite() || self.stop_freq < self.start_freq {
            return Err(DistoRunError::Validation(
                "DISTO stop frequency must be finite and at least the start frequency".to_string(),
            ));
        }
        if self.points_per_unit == 0 {
            return Err(DistoRunError::Validation(
                "DISTO points per unit must be greater than zero".to_string(),
            ));
        }
        if let Some(ratio) = self.f2_over_f1
            && (!ratio.is_finite() || ratio <= 0.0 || ratio >= 1.0)
        {
            return Err(DistoRunError::Validation(
                "DISTO f2_over_f1 must be finite and strictly between 0 and 1".to_string(),
            ));
        }
        Ok(())
    }
}

/// One exact nonlinear product relative to the F1 response of the same
/// voltage or current quantity.
#[derive(Debug, Clone)]
pub struct DistoProductTrace {
    pub product: DistortionProduct,
    /// Complex product/F1 ratio. Retaining the linear ratio keeps exact zero
    /// representable; the results viewer owns the dBc projection. NaN, which
    /// every reader draws as a gap, where the quantity has the product and no
    /// F1 response to measure it against.
    pub ratios: Vec<Complex64>,
    /// The product itself, in the quantity's own unit.
    pub responses: Vec<Complex64>,
}

impl DistoProductTrace {
    /// Whether some frequency has the product and no ratio, so that only the
    /// product itself says how large it is there.
    pub fn has_undefined_ratio(&self) -> bool {
        self.ratios.iter().any(|ratio| ratio.re.is_nan())
    }
}

/// Per-quantity DISTO output.
#[derive(Debug, Clone)]
pub struct DistoTrace {
    pub name: String,
    pub unit: &'static str,
    pub fundamental_f1: Vec<Complex64>,
    pub fundamental_f2: Option<Vec<Complex64>>,
    pub products: Vec<DistoProductTrace>,
    /// Present only for single-tone harmonic distortion; NaN where a
    /// harmonic's ratio is.
    pub thd_percent: Option<Vec<Value>>,
}

/// DISTO analysis output.
#[derive(Debug, Clone)]
pub struct DistoData {
    pub frequencies: Vec<Value>,
    pub traces: Vec<DistoTrace>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DistoRunError {
    ResourceFailure(rspice_simulation_contract::resource_failure::ResourceFailure),
    Aborted,
    ResourceLimit(rspice_core::ResourceLimitError),
    /// A capability refusal, carried through unchanged.
    Refused(Box<crate::error::CapabilityRefusal>),
    /// An elaboration refusal, carried through unchanged.
    Elaboration(Box<rspice_core::ElaborationError>),
    Validation(String),
    Parse(String),
    Execution(String),
    Data(String),
}

impl fmt::Display for DistoRunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ResourceFailure(error) => fmt::Display::fmt(error, f),
            Self::Aborted => f.write_str("Simulation aborted"),
            Self::ResourceLimit(error) => fmt::Display::fmt(error, f),
            Self::Refused(refusal) => f.write_str(&refusal.message),
            Self::Elaboration(refusal) => fmt::Display::fmt(refusal, f),
            Self::Validation(message)
            | Self::Parse(message)
            | Self::Execution(message)
            | Self::Data(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for DistoRunError {}

impl DistoRunError {
    fn from_service(error: ServiceRunError, classify: fn(String) -> Self) -> Self {
        match error {
            ServiceRunError::ResourceFailure(error) => Self::ResourceFailure(error),
            ServiceRunError::Aborted => Self::Aborted,
            ServiceRunError::ResourceLimit(error) => Self::ResourceLimit(error),
            ServiceRunError::UnsupportedCapability(refusal) => Self::Refused(refusal),
            ServiceRunError::Elaboration(refusal) => Self::Elaboration(refusal),
            ServiceRunError::Failure(message) => classify(message),
            ServiceRunError::Staged { account, .. } => classify(account),
        }
    }

    fn from_core(error: rspice_core::SimulationError) -> Self {
        match ServiceRunError::from(error) {
            ServiceRunError::ResourceFailure(error) => Self::ResourceFailure(error),
            ServiceRunError::Aborted => Self::Aborted,
            ServiceRunError::ResourceLimit(error) => Self::ResourceLimit(error),
            ServiceRunError::UnsupportedCapability(refusal) => Self::Refused(refusal),
            ServiceRunError::Elaboration(refusal) => Self::Elaboration(refusal),
            ServiceRunError::Failure(message) => Self::Execution(message),
            ServiceRunError::Staged { account, .. } => Self::Execution(account),
        }
    }

    fn into_service(self) -> ServiceRunError {
        match self {
            Self::ResourceFailure(error) => ServiceRunError::ResourceFailure(error),
            Self::Aborted => ServiceRunError::Aborted,
            Self::ResourceLimit(error) => ServiceRunError::ResourceLimit(error),
            Self::Refused(refusal) => ServiceRunError::UnsupportedCapability(refusal),
            Self::Elaboration(refusal) => ServiceRunError::Elaboration(refusal),
            other => ServiceRunError::Failure(other.to_string()),
        }
    }
}

#[inline]
fn ensure_disto_not_aborted(abort: &dyn AbortSignal) -> Result<(), DistoRunError> {
    ensure_not_aborted(abort).map_err(|_| DistoRunError::Aborted)
}

#[inline]
fn poll_disto_periodically(abort: &dyn AbortSignal, index: usize) -> Result<(), DistoRunError> {
    poll_periodically(abort, index).map_err(|_| DistoRunError::Aborted)
}

/// Execute distortion analysis under an explicit host resource policy.
///
/// Execution retains the dedicated circuit-wide Volterra solver's second- and
/// third-order products. Excitation comes only from authored
/// `DISTOF1`/`DISTOF2` source annotations.
fn run_disto_analysis_with_context(
    netlist_text: &str,
    config: &DistoRunConfig,
    context: super::ServiceContext<'_>,
) -> ServiceRunResult<DistoData> {
    run_disto_analysis_typed(netlist_text, config, context).map_err(DistoRunError::into_service)
}

/// Execute around `bias`, returning the time of the transient state it
/// linearized at, if any. Around a state the deck's `.DISTO` card runs there
/// over its own grid, which the task's configuration states, and its result
/// is converted as a run at the operating point is.
pub(crate) fn run_disto_analysis_with_bias(
    netlist_text: &str,
    config: &DistoRunConfig,
    bias: super::Bias<'_>,
    context: super::ServiceContext<'_>,
) -> ServiceRunResult<(DistoData, Option<Value>)> {
    let super::Bias::TransientState { checkpoint } = bias else {
        return run_disto_analysis_with_context(netlist_text, config, context)
            .map(|data| (data, None));
    };
    run_disto_analysis_at_state(netlist_text, config, checkpoint, context)
        .map_err(DistoRunError::into_service)
}

fn run_disto_analysis_at_state(
    netlist_text: &str,
    config: &DistoRunConfig,
    checkpoint: Option<&rspice_core::engine::TransientCheckpoint>,
    context: super::ServiceContext<'_>,
) -> Result<(DistoData, Option<Value>), DistoRunError> {
    let abort = context.abort;
    ensure_disto_not_aborted(abort)?;
    let validation = config.validate();
    ensure_disto_not_aborted(abort)?;
    validation?;
    let netlist = context
        .parse_around(netlist_text, super::Bias::TransientState { checkpoint })
        .map_err(|error| DistoRunError::from_service(error, DistoRunError::Parse))?;
    let engine = Engine::new(context.engine_config(&netlist));
    let state = super::linearize_at_state(
        &engine,
        &netlist,
        super::StateCard::Distortion,
        checkpoint,
        abort,
    )
    .map_err(|error| DistoRunError::from_service(error.into_service(), DistoRunError::Execution))?;
    let rspice_core::engine::SmallSignalCardResult::Distortion(result) = state.result else {
        return Err(DistoRunError::Data(
            "A .DISTO card around a transient state returned another analysis's result".to_owned(),
        ));
    };
    // The card ran over its own grid, which is the task's: read it off the
    // result rather than rebuild it.
    let frequencies: Vec<Value> = result
        .points
        .iter()
        .map(|point| point.fundamental_f1.frequency)
        .collect();
    let traces = convert_distortion_result(&frequencies, config.f2_over_f1, *result, abort)?;
    ensure_disto_not_aborted(abort)?;
    Ok((
        DistoData {
            frequencies,
            traces,
        },
        Some(state.state_time),
    ))
}

fn run_disto_analysis_typed(
    netlist_text: &str,
    config: &DistoRunConfig,
    context: super::ServiceContext<'_>,
) -> Result<DistoData, DistoRunError> {
    let abort = context.abort;
    ensure_disto_not_aborted(abort)?;
    let validation = config.validate();
    ensure_disto_not_aborted(abort)?;
    validation?;

    run_disto_analysis_volterra(netlist_text, config, context)
}

fn run_disto_analysis_volterra(
    netlist_text: &str,
    config: &DistoRunConfig,
    context: super::ServiceContext<'_>,
) -> Result<DistoData, DistoRunError> {
    let abort = context.abort;
    ensure_disto_not_aborted(abort)?;
    let netlist = context
        .parse(netlist_text)
        .map_err(|error| DistoRunError::from_service(error, DistoRunError::Parse))?;
    let engine = Engine::new(context.engine_config(&netlist));

    let frequencies = super::helpers::generate_freq_points_with_limit_and_abort(
        config.start_freq,
        config.stop_freq,
        config.points_per_unit,
        config.sweep.runner_keyword(),
        context.limits.max_result_values,
        abort,
    )
    .map_err(|error| DistoRunError::from_service(error, DistoRunError::Data))?;
    ensure_disto_not_aborted(abort)?;
    let result = engine
        .run_distortion_with_abort(&netlist, &frequencies, config.f2_over_f1, abort)
        .map_err(DistoRunError::from_core)?;
    let traces = convert_distortion_result(&frequencies, config.f2_over_f1, result, abort)?;

    ensure_disto_not_aborted(abort)?;
    Ok(DistoData {
        frequencies,
        traces,
    })
}

struct DistoAccumulator {
    name: String,
    unit: &'static str,
    is_voltage: bool,
    value_index: usize,
    fundamental_f1: Vec<Complex64>,
    fundamental_f2: Option<Vec<Complex64>>,
    products: Vec<DistoProductTrace>,
    thd_percent: Option<Vec<Value>>,
}

fn convert_distortion_result(
    frequencies: &[Value],
    requested_ratio: Option<Value>,
    result: rspice_core::analysis::DistortionAnalysisResult,
    abort: &dyn AbortSignal,
) -> Result<Vec<DistoTrace>, DistoRunError> {
    ensure_disto_not_aborted(abort)?;
    if result.f2_over_f1.map(Value::to_bits) != requested_ratio.map(Value::to_bits)
        || result.points.len() != frequencies.len()
        || result.points.is_empty()
    {
        return Err(DistoRunError::Data(
            "DISTO engine returned an inconsistent sweep basis".to_owned(),
        ));
    }
    let expected_products = DistortionProduct::for_mode(requested_ratio.is_some());

    let first = &result.points[0].fundamental_f1;
    validate_ac_response(first, frequencies[0], None, "DISTO F1 response")?;
    let mut accumulators = Vec::with_capacity(first.voltages.len() + first.currents.len());
    for (index, name) in first.node_names.iter().enumerate() {
        accumulators.push(new_accumulator(
            format!("V({name})"),
            "V",
            true,
            index,
            frequencies.len(),
            requested_ratio.is_some(),
            expected_products,
        ));
    }
    for (index, name) in first.branch_names.iter().enumerate() {
        accumulators.push(new_accumulator(
            format!("I({name})"),
            "A",
            false,
            index,
            frequencies.len(),
            requested_ratio.is_some(),
            expected_products,
        ));
    }
    if accumulators.is_empty() {
        return Err(DistoRunError::Data(
            "DISTO produced no voltage or current quantities".to_owned(),
        ));
    }

    let fixed_f2 = requested_ratio.map(|ratio| ratio * frequencies[0]);
    for (point_index, (point, &f1)) in result.points.iter().zip(frequencies).enumerate() {
        poll_disto_periodically(abort, point_index)?;
        validate_ac_response(&point.fundamental_f1, f1, Some(first), "DISTO F1 response")?;
        match (&point.fundamental_f2, fixed_f2) {
            (Some(response), Some(f2)) => {
                validate_ac_response(response, f2, Some(first), "DISTO F2 response")?;
            }
            (None, None) => {}
            _ => {
                return Err(DistoRunError::Data(format!(
                    "DISTO point {} returned inconsistent F2 evidence",
                    point_index + 1
                )));
            }
        }

        let mut seen = HashSet::with_capacity(point.products.len());
        for product in &point.products {
            if !seen.insert(product.product) || !expected_products.contains(&product.product) {
                return Err(DistoRunError::Data(format!(
                    "DISTO point {} returned an unexpected or duplicate {} product",
                    point_index + 1,
                    product.product.label()
                )));
            }
            let expected_frequency = product_frequency(product.product, f1, fixed_f2)?;
            validate_ac_response(
                &product.response,
                expected_frequency,
                Some(first),
                "DISTO nonlinear response",
            )?;
        }
        if seen.len() != expected_products.len()
            || expected_products
                .iter()
                .any(|product| !seen.contains(product))
        {
            return Err(DistoRunError::Data(format!(
                "DISTO point {} returned an incomplete nonlinear product set",
                point_index + 1
            )));
        }

        for accumulator in &mut accumulators {
            ensure_disto_not_aborted(abort)?;
            let fundamental = response_value(&point.fundamental_f1, accumulator)?;
            accumulator.fundamental_f1.push(fundamental);
            if let Some(f2) = point.fundamental_f2.as_ref() {
                let value = response_value(f2, accumulator)?;
                accumulator
                    .fundamental_f2
                    .as_mut()
                    .ok_or_else(|| {
                        DistoRunError::Data("DISTO F2 accumulator is unavailable".to_owned())
                    })?
                    .push(value);
            }

            let mut harmonic_ratios = [0.0, 0.0];
            for (product_index, expected_product) in expected_products.iter().enumerate() {
                let product = point.product(*expected_product).ok_or_else(|| {
                    DistoRunError::Data(format!(
                        "DISTO point {} is missing {}",
                        point_index + 1,
                        expected_product.label()
                    ))
                })?;
                let numerator = response_value(&product.response, accumulator)?;
                let ratio = product_ratio(numerator, fundamental);
                let trace = &mut accumulator.products[product_index];
                trace.ratios.push(ratio);
                trace.responses.push(numerator);
                if *expected_product == DistortionProduct::SecondHarmonic {
                    harmonic_ratios[0] = ratio.norm();
                } else if *expected_product == DistortionProduct::ThirdHarmonic {
                    harmonic_ratios[1] = ratio.norm();
                }
            }
            if let Some(thd) = accumulator.thd_percent.as_mut() {
                let value = harmonic_ratios[0].hypot(harmonic_ratios[1]) * 100.0;
                thd.push(if value.is_finite() { value } else { f64::NAN });
            }
        }
    }

    ensure_disto_not_aborted(abort)?;
    Ok(accumulators
        .into_iter()
        .map(|accumulator| DistoTrace {
            name: accumulator.name,
            unit: accumulator.unit,
            fundamental_f1: accumulator.fundamental_f1,
            fundamental_f2: accumulator.fundamental_f2,
            products: accumulator.products,
            thd_percent: accumulator.thd_percent,
        })
        .collect())
}

fn new_accumulator(
    name: String,
    unit: &'static str,
    is_voltage: bool,
    value_index: usize,
    point_count: usize,
    two_tone: bool,
    products: &[DistortionProduct],
) -> DistoAccumulator {
    DistoAccumulator {
        name,
        unit,
        is_voltage,
        value_index,
        fundamental_f1: Vec::with_capacity(point_count),
        fundamental_f2: two_tone.then(|| Vec::with_capacity(point_count)),
        products: products
            .iter()
            .copied()
            .map(|product| DistoProductTrace {
                product,
                ratios: Vec::with_capacity(point_count),
                responses: Vec::with_capacity(point_count),
            })
            .collect(),
        thd_percent: (!two_tone).then(|| Vec::with_capacity(point_count)),
    }
}

fn validate_ac_response(
    response: &rspice_core::analysis::AcResult,
    expected_frequency: Value,
    expected_basis: Option<&rspice_core::analysis::AcResult>,
    context: &str,
) -> Result<(), DistoRunError> {
    if response.frequency.to_bits() != expected_frequency.to_bits()
        || !response.frequency.is_finite()
        || response.frequency < 0.0
        || response.node_names.len() != response.voltages.len()
        || response.branch_names.len() != response.currents.len()
        || response
            .voltages
            .iter()
            .chain(&response.currents)
            .any(|value| !value.re.is_finite() || !value.im.is_finite())
    {
        return Err(DistoRunError::Data(format!(
            "{context} returned an invalid frequency, shape, or value"
        )));
    }
    if let Some(expected) = expected_basis {
        if response.node_names != expected.node_names
            || response.branch_names != expected.branch_names
        {
            return Err(DistoRunError::Data(format!(
                "{context} changed the solved quantity basis"
            )));
        }
    } else {
        let mut names =
            HashSet::with_capacity(response.node_names.len() + response.branch_names.len());
        for (kind, name) in response
            .node_names
            .iter()
            .map(|name| ("voltage", name))
            .chain(response.branch_names.iter().map(|name| ("current", name)))
        {
            let identity = format!("{kind}:{}", name.trim().to_ascii_lowercase());
            if name.trim().is_empty() || !names.insert(identity) {
                return Err(DistoRunError::Data(format!(
                    "{context} returned an empty or duplicate quantity identity"
                )));
            }
        }
    }
    Ok(())
}

fn product_frequency(
    product: DistortionProduct,
    f1: Value,
    f2: Option<Value>,
) -> Result<Value, DistoRunError> {
    let frequency = match (product, f2) {
        (DistortionProduct::SecondHarmonic, _) => 2.0 * f1,
        (DistortionProduct::ThirdHarmonic, None) => 3.0 * f1,
        (DistortionProduct::Sum, Some(f2)) => f1 + f2,
        (DistortionProduct::Difference, Some(f2)) => f1 - f2,
        (DistortionProduct::ThirdOrderDifference, Some(f2)) => 2.0 * f1 - f2,
        (DistortionProduct::SecondHarmonicF2, Some(f2)) => 2.0 * f2,
        (DistortionProduct::ThirdOrderDifferenceF2, Some(f2)) => (2.0 * f2 - f1).abs(),
        _ => {
            return Err(DistoRunError::Data(format!(
                "DISTO product {} is inconsistent with the selected tone mode",
                product.label()
            )));
        }
    };
    if !frequency.is_finite() || frequency < 0.0 {
        return Err(DistoRunError::Data(format!(
            "DISTO product {} has invalid frequency {frequency}",
            product.label()
        )));
    }
    Ok(frequency)
}

fn response_value(
    response: &rspice_core::analysis::AcResult,
    accumulator: &DistoAccumulator,
) -> Result<Complex64, DistoRunError> {
    let value = if accumulator.is_voltage {
        response.voltages.get(accumulator.value_index)
    } else {
        response.currents.get(accumulator.value_index)
    }
    .copied()
    .ok_or_else(|| {
        DistoRunError::Data(format!("DISTO response is missing '{}'", accumulator.name))
    })?;
    Ok(value)
}

/// `product` over the F1 response of the same quantity: zero where the
/// quantity has neither, and NaN where it has the product alone or the ratio
/// is beyond what a number holds.
fn product_ratio(product: Complex64, fundamental: Complex64) -> Complex64 {
    let zero = Complex64::new(0.0, 0.0);
    if product == zero {
        return zero;
    }
    let ratio = product / fundamental;
    if fundamental == zero || !ratio.re.is_finite() || !ratio.im.is_finite() {
        Complex64::new(f64::NAN, f64::NAN)
    } else {
        ratio
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::test_entry::ctx;
    use super::*;
    use rspice_core::abort_signal::NoAbort;

    struct AbortOnPoll {
        abort_on: usize,
        polls: AtomicUsize,
    }

    impl AbortSignal for AbortOnPoll {
        fn is_aborted(&self) -> bool {
            self.polls.fetch_add(1, Ordering::Relaxed) + 1 >= self.abort_on
        }
    }

    #[test]
    fn cancellation_precedes_invalid_disto_configuration() {
        let config = DistoRunConfig {
            start_freq: -1.0,
            stop_freq: -2.0,
            points_per_unit: 0,
            sweep: FrequencySweep::Decade,
            f2_over_f1: None,
        };
        let abort = AbortOnPoll {
            abort_on: 2,
            polls: AtomicUsize::new(0),
        };

        let result = run_disto_analysis_with_context("invalid", &config, ctx(&abort));

        assert!(matches!(result, Err(ServiceRunError::Aborted)));
    }

    #[test]
    fn two_tone_ratio_follows_the_spice_f2_below_f1_contract() {
        let valid = DistoRunConfig {
            start_freq: 1.0e3,
            stop_freq: 2.0e3,
            points_per_unit: 3,
            sweep: FrequencySweep::Linear,
            f2_over_f1: Some(0.9),
        };
        assert!(valid.validate().is_ok());

        for ratio in [0.0, 1.0, 1.1, f64::INFINITY, f64::NAN] {
            let mut invalid = valid.clone();
            invalid.f2_over_f1 = Some(ratio);
            assert!(invalid.validate().is_err(), "ratio {ratio} must fail");
        }
    }

    /// A squarer biased at zero answers at twice the tone and not at it: its
    /// ratio has no value, and every other signal keeps its own.
    #[test]
    fn a_signal_without_a_first_order_response_leaves_the_others_their_results() {
        let config = DistoRunConfig {
            start_freq: 1.0e3,
            stop_freq: 2.0e3,
            points_per_unit: 3,
            sweep: FrequencySweep::Linear,
            f2_over_f1: None,
        };
        let data = run_disto_analysis_with_context(
            "squarer\n\
             V1 in 0 DISTOF1 1 0\n\
             B1 sq 0 V=V(in)*V(in)\n\
             R1 sq 0 1k\n\
             B2 out 0 V=V(in)+V(in)*V(in)\n\
             R2 out 0 1k\n\
             .end\n",
            &config,
            ctx(&NoAbort),
        )
        .expect("one undefined ratio does not end the analysis");
        let trace = |name: &str| {
            data.traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("{name} is kept"))
        };
        let squarer = trace("V(sq)");
        let second = &squarer.products[0];
        assert_eq!(second.product, DistortionProduct::SecondHarmonic);
        assert!(second.has_undefined_ratio());
        assert!(second.ratios.iter().all(|ratio| ratio.re.is_nan()));
        assert!(second.responses.iter().all(|value| value.norm() > 0.1));
        assert!(
            squarer
                .thd_percent
                .as_ref()
                .expect("a single tone has a THD")
                .iter()
                .all(|value| value.is_nan())
        );

        let out = trace("V(out)");
        assert!(!out.products[0].has_undefined_ratio());
        assert!(
            out.thd_percent
                .as_ref()
                .expect("a single tone has a THD")
                .iter()
                .all(|value| value.is_finite() && *value > 1.0)
        );
    }

    #[test]
    fn linear_zero_distortion_is_retained_as_exact_zero_ratio() {
        let config = DistoRunConfig {
            start_freq: 1.0e3,
            stop_freq: 2.0e3,
            points_per_unit: 3,
            sweep: FrequencySweep::Linear,
            f2_over_f1: None,
        };
        let data = run_disto_analysis_with_context(
            "linear distortion\n\
             V1 in 0 DISTOF1 1 0\n\
             R1 in out 1k\n\
             R2 out 0 1k\n\
             .end\n",
            &config,
            ctx(&NoAbort),
        )
        .expect("dedicated Volterra path solves");

        assert!(!data.frequencies.is_empty());
        let output = data
            .traces
            .iter()
            .find(|trace| trace.name.eq_ignore_ascii_case("V(out)"))
            .expect("output voltage trace");
        assert_eq!(output.products.len(), 2);
        assert!(output.products.iter().all(|product| {
            product.ratios.len() == data.frequencies.len()
                && product
                    .ratios
                    .iter()
                    .all(|ratio| *ratio == Complex64::new(0.0, 0.0))
        }));
        assert!(
            output
                .thd_percent
                .as_ref()
                .is_some_and(|values| values.iter().all(|value| *value == 0.0))
        );
    }

    #[test]
    fn second_tone_products_preserve_dc_and_conjugated_current_ratios() {
        let config = DistoRunConfig {
            start_freq: 1e3,
            stop_freq: 2.6e3,
            points_per_unit: 5,
            sweep: FrequencySweep::Linear,
            f2_over_f1: Some(0.9),
        };
        let data = run_disto_analysis_with_context(
            "two-tone service\nV1 out 0 DC .5 DISTOF1 1m 30 DISTOF2 2m -20\nD1 out 0 DM\n.model DM D(IS=1e-12 N=1 CJO=0 TT=0)\n.options GMIN=0\n.end\n",
            &config, ctx(&NoAbort),
        ).unwrap();
        let trace = data
            .traces
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case("I(V1)"))
            .unwrap();
        assert!(trace.thd_percent.is_none());
        assert_eq!(trace.products.len(), 6);
        let vt = rspice_core::constants::thermal_voltage(rspice_core::constants::TEMP_REFERENCE);
        let bias = 1e-12 * (0.5 / vt).exp();
        let fundamental = -Complex64::from_polar(bias * 1e-3 / vt, 30.0_f64.to_radians());
        let im3 = -Complex64::from_polar(
            bias * 1e-3 * (2e-3_f64).powi(2) / (8.0 * vt.powi(3)),
            (-70.0_f64).to_radians(),
        );
        let harmonic = -Complex64::from_polar(
            bias * (2e-3_f64).powi(2) / (4.0 * vt.powi(2)),
            (-40.0_f64).to_radians(),
        );
        for (product, phasor) in [
            (DistortionProduct::ThirdOrderDifferenceF2, im3),
            (DistortionProduct::SecondHarmonicF2, harmonic),
        ] {
            let output = trace
                .products
                .iter()
                .find(|p| p.product == product)
                .unwrap();
            for (index, ratio) in output.ratios.iter().enumerate() {
                let expected = if product == DistortionProduct::ThirdOrderDifferenceF2 && index == 2
                {
                    Complex64::new(phasor.re, 0.0)
                } else if product == DistortionProduct::ThirdOrderDifferenceF2 && index > 2 {
                    phasor.conj()
                } else {
                    phasor
                } / fundamental;
                let tolerance = if product.order() == 2 { 2e-5 } else { 2e-3 };
                assert!(
                    (*ratio - expected).norm() < tolerance * expected.norm(),
                    "{product:?} at {index}: {ratio:?} vs {expected:?}"
                );
            }
        }
    }
}
