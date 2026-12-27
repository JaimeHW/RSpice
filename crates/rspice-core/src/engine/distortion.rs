//! Third-order small-signal Volterra distortion analysis.
//!
//! The nonlinear forcing terms are obtained by directionally differentiating
//! the complete small-signal MNA operator around the converged bias point.
//! This keeps static device currents and nonlinear charge/flux terms on the
//! same circuit-wide path and includes mixed derivatives across coupled
//! device terminals.

mod refinement;
use refinement::{DerivativeEstimate, OperatorSample, refine};
use std::sync::Arc;

use super::{Engine, SimulationError};
use crate::abort_signal::AbortSignal;
use crate::analysis::distortion::{checked_second_frequency, validate_frequency};
use crate::analysis::{
    AcResult, DistortionAnalysisResult, DistortionPointResult, DistortionProduct,
    DistortionProductResult,
};
use crate::solver::StaticMatrix;
use crate::{CircuitData, Complex64, Netlist, Value};
use std::f64::consts::PI;

impl Engine {
    /// Distortion analysis with cooperative cancellation between every
    /// nonlinear operator evaluation and sparse solve.
    pub fn run_distortion_with_abort(
        &self,
        netlist: &Netlist,
        frequencies: &[Value],
        f2_over_f1: Option<Value>,
        abort: &dyn AbortSignal,
    ) -> Result<DistortionAnalysisResult, SimulationError> {
        let f2 = validate_distortion_request(frequencies, f2_over_f1, abort)?;
        check_abort(abort)?;

        let engine = self.resolved_for_netlist(netlist);
        let peak = frequencies
            .iter()
            .copied()
            .fold(f2.unwrap_or_default(), Value::max);
        // The Volterra operator is rebuilt at offset biases through the same
        // small-signal matrix, which reads a mixed module's held state without
        // running its discrete half, so the frozen discrete state holds there
        // by construction.
        let super::small_signal_bias::SmallSignalBias {
            mut circuit,
            matrix,
            bias: dc_solution,
        } = engine
            .prepare_small_signal_bias(
                netlist,
                None,
                super::CapabilityAnalysis::Disto,
                1,
                super::small_signal_bias::BiasSource::OperatingPoint,
                abort,
            )?
            .with_ac_capacitor_currents(&engine, &[3. * peak], abort)?;

        let rhs_f1 = build_distortion_rhs(&circuit, DistortionInputTone::F1)?;
        if rhs_f1.iter().all(is_zero_complex) {
            return Err(SimulationError::Circuit(
                "Distortion analysis requires at least one non-zero DISTOF1 source excitation"
                    .to_string(),
            ));
        }

        let two_tone = f2_over_f1.is_some();
        let rhs_f2 = if two_tone {
            let rhs = build_distortion_rhs(&circuit, DistortionInputTone::F2)?;
            if rhs.iter().all(is_zero_complex) {
                return Err(SimulationError::Circuit(
                    "Two-tone distortion analysis requires at least one non-zero DISTOF2 source excitation"
                        .to_string(),
                ));
            }
            Some(rhs)
        } else {
            None
        };

        let num_nodes = circuit.num_nodes();
        let response_count =
            DistortionProduct::for_mode(two_tone).len() + 1 + usize::from(two_tone);
        let response_values = circuit.ac_output_size().saturating_mul(2).saturating_add(1);
        engine.ensure_result_shape(
            frequencies.len(),
            response_count.saturating_mul(response_values),
        )?;
        let node_names: Arc<[String]> = circuit.node_names_sorted().into();
        let branch_names: Arc<[String]> = circuit.ac_branch_names().into();
        let mut points = Vec::with_capacity(frequencies.len());

        let mut context = VolterraContext {
            circuit: &mut circuit,
            matrix: &matrix,
            operating_state: &dc_solution,
            num_nodes,
            abort,
        };
        // F2 is relative to the first F1, then fixed for this bias. Keep
        // the cache local so no source, model or temperature change can
        // reuse it. Mixed Volterra terms still depend on the current F1.
        let fixed = match (f2, rhs_f2) {
            (Some(frequency), Some(rhs)) => Some(context.fixed_tone(frequency, &rhs)?),
            _ => None,
        };
        for (index, &f1) in frequencies.iter().enumerate() {
            check_abort(abort)?;
            let h1 = context.solve(f1, &rhs_f1)?;
            let fundamental_f1 = make_ac_result(
                context.circuit,
                f1,
                &h1,
                2.0,
                DistortionNaming {
                    num_nodes,
                    node_names: &node_names,
                    branch_names: &branch_names,
                },
            );

            let point = if let Some(fixed) = fixed.as_ref() {
                context.two_tone_point(
                    f1,
                    fixed,
                    &h1,
                    fundamental_f1,
                    &node_names,
                    &branch_names,
                )?
            } else {
                context.harmonic_point(f1, &h1, fundamental_f1, &node_names, &branch_names)?
            };
            points.push(point);
            abort.observe_progress((index + 1) as Value / frequencies.len() as Value);
            check_abort(abort)?;
        }

        Ok(DistortionAnalysisResult { f2_over_f1, points })
    }
}

#[derive(Clone, Copy)]
enum DistortionInputTone {
    F1,
    F2,
}

fn build_distortion_rhs(
    circuit: &CircuitData,
    tone: DistortionInputTone,
) -> Result<Vec<Complex64>, SimulationError> {
    let mut rhs = vec![Complex64::new(0.0, 0.0); circuit.matrix_size()];

    for index in 0..circuit.voltage_sources.len() {
        let Some(spec) = circuit.voltage_sources.source_specs[index].as_ref() else {
            continue;
        };
        let excitation = match tone {
            DistortionInputTone::F1 => spec.distortion_f1(),
            DistortionInputTone::F2 => spec.distortion_f2(),
        };
        let Some(excitation) = excitation else {
            continue;
        };
        validate_source_tone(&circuit.voltage_sources.names[index], excitation)?;
        let branch = circuit.get_branch_matrix_index(circuit.voltage_sources.branch_indices[index]);
        rhs[branch - 1] += Complex64::from_polar(0.5 * excitation.magnitude, excitation.phase);
    }

    for index in 0..circuit.current_sources.len() {
        let Some(spec) = circuit.current_sources.source_specs[index].as_ref() else {
            continue;
        };
        let excitation = match tone {
            DistortionInputTone::F1 => spec.distortion_f1(),
            DistortionInputTone::F2 => spec.distortion_f2(),
        };
        let Some(excitation) = excitation else {
            continue;
        };
        validate_source_tone(&circuit.current_sources.names[index], excitation)?;
        let current = Complex64::from_polar(0.5 * excitation.magnitude, excitation.phase);
        let positive = circuit.current_sources.node_pos[index];
        let negative = circuit.current_sources.node_neg[index];
        if positive == negative {
            continue;
        }
        if positive > 0 {
            rhs[positive - 1] -= current;
        }
        if negative > 0 {
            rhs[negative - 1] += current;
        }
    }

    Ok(rhs)
}

fn validate_source_tone(
    source_name: &str,
    tone: crate::netlist::SourceDistortionTone,
) -> Result<(), SimulationError> {
    if !tone.magnitude.is_finite() || !tone.phase.is_finite() {
        return Err(SimulationError::Circuit(format!(
            "Distortion excitation on source '{source_name}' must have finite magnitude and phase"
        )));
    }
    Ok(())
}

struct FixedTone {
    frequency: Value,
    h2: Vec<Complex64>,
    h2_conjugate: Vec<Complex64>,
    h22: Vec<Complex64>,
}

#[cfg(test)]
std::thread_local! {
    static SOLVES: std::cell::RefCell<Vec<Value>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct VolterraContext<'a> {
    circuit: &'a mut CircuitData,
    matrix: &'a StaticMatrix,
    operating_state: &'a [Value],
    num_nodes: usize,
    abort: &'a dyn AbortSignal,
}

impl VolterraContext<'_> {
    fn solve(
        &mut self,
        frequency: Value,
        rhs: &[Complex64],
    ) -> Result<Vec<Complex64>, SimulationError> {
        check_abort(self.abort)?;
        self.circuit
            .refuse_translated_transfers_at(2.0 * PI * frequency)?;
        self.circuit
            .prepare_behavioral_small_signal_at_frequency(self.operating_state, frequency)
            .map_err(SimulationError::Circuit)?;
        let mut operator = Engine::try_build_small_signal_ac_matrix(
            self.circuit,
            self.matrix,
            self.operating_state,
            2.0 * PI * frequency,
        )?;
        #[cfg(test)]
        SOLVES.with_borrow_mut(|solves| solves.push(frequency));
        let solution = operator.solve(rhs)?;
        ensure_finite_vector(&solution, "distortion solve")?;
        check_abort(self.abort)?;
        Ok(solution)
    }

    fn solve_forcing(
        &mut self,
        frequency: Value,
        forcing: &[Complex64],
    ) -> Result<Vec<Complex64>, SimulationError> {
        let rhs: Vec<_> = forcing.iter().map(|value| -*value).collect();
        self.solve(frequency, &rhs)
    }

    fn harmonic_point(
        &mut self,
        f1: Value,
        h1: &[Complex64],
        fundamental_f1: AcResult,
        node_names: &Arc<[String]>,
        branch_names: &Arc<[String]>,
    ) -> Result<DistortionPointResult, SimulationError> {
        let forcing_2f1 = self.second_order_forcing(2.0 * f1, h1, h1)?;
        let h11 = self.solve_forcing(2.0 * f1, &forcing_2f1)?;

        let mut forcing_3f1 = self.second_order_forcing(3.0 * f1, h1, &h11)?;
        scale_vector_in_place(&mut forcing_3f1, 2.0);
        let third = self.third_order_forcing(3.0 * f1, h1, h1, h1)?;
        add_scaled_vector(&mut forcing_3f1, &third, 1.0);
        let h111 = self.solve_forcing(3.0 * f1, &forcing_3f1)?;

        Ok(DistortionPointResult {
            fundamental_f1,
            fundamental_f2: None,
            products: vec![
                make_product_result(
                    self.circuit,
                    DistortionProduct::SecondHarmonic,
                    2.0 * f1,
                    &h11,
                    2.0,
                    DistortionNaming {
                        num_nodes: self.num_nodes,
                        node_names,
                        branch_names,
                    },
                ),
                make_product_result(
                    self.circuit,
                    DistortionProduct::ThirdHarmonic,
                    3.0 * f1,
                    &h111,
                    2.0,
                    DistortionNaming {
                        num_nodes: self.num_nodes,
                        node_names,
                        branch_names,
                    },
                ),
            ],
        })
    }

    fn fixed_tone(
        &mut self,
        frequency: Value,
        rhs: &[Complex64],
    ) -> Result<FixedTone, SimulationError> {
        let h2 = self.solve(frequency, rhs)?;
        let forcing = self.second_order_forcing(2.0 * frequency, &h2, &h2)?;
        let h22 = self.solve_forcing(2.0 * frequency, &forcing)?;
        Ok(FixedTone {
            frequency,
            h2_conjugate: conjugate_vector(&h2),
            h2,
            h22,
        })
    }

    fn two_tone_point(
        &mut self,
        f1: Value,
        fixed: &FixedTone,
        h1: &[Complex64],
        fundamental_f1: AcResult,
        node_names: &Arc<[String]>,
        branch_names: &Arc<[String]>,
    ) -> Result<DistortionPointResult, SimulationError> {
        let f2 = fixed.frequency;
        let (h2, h2_conjugate, h22) = (&fixed.h2, &fixed.h2_conjugate, &fixed.h22);

        let forcing_sum = self.second_order_forcing(f1 + f2, h1, h2)?;
        let h12 = self.solve_forcing(f1 + f2, &forcing_sum)?;

        let forcing_difference = self.second_order_forcing(f1 - f2, h1, h2_conjugate)?;
        let h1m2 = self.solve_forcing(f1 - f2, &forcing_difference)?;

        // The third-order 2F1-F2 recurrence also needs H2(F1,F1).
        let forcing_2f1 = self.second_order_forcing(2.0 * f1, h1, h1)?;
        let h11 = self.solve_forcing(2.0 * f1, &forcing_2f1)?;
        let output_frequency = 2.0 * f1 - f2;

        let h11m2 = self.third_order_difference(output_frequency, h1, h2_conjugate, &h11, &h1m2)?;
        let other_frequency = 2.0 * f2 - f1;
        let h22m1 = self.third_order_difference(
            other_frequency,
            h2,
            &conjugate_vector(h1),
            h22,
            &conjugate_vector(&h1m2),
        )?;

        Ok(DistortionPointResult {
            fundamental_f1,
            fundamental_f2: Some(make_ac_result(
                self.circuit,
                f2,
                h2,
                2.0,
                DistortionNaming {
                    num_nodes: self.num_nodes,
                    node_names,
                    branch_names,
                },
            )),
            products: vec![
                make_product_result(
                    self.circuit,
                    DistortionProduct::Sum,
                    f1 + f2,
                    &h12,
                    4.0,
                    DistortionNaming {
                        num_nodes: self.num_nodes,
                        node_names,
                        branch_names,
                    },
                ),
                make_product_result(
                    self.circuit,
                    DistortionProduct::Difference,
                    f1 - f2,
                    &h1m2,
                    4.0,
                    DistortionNaming {
                        num_nodes: self.num_nodes,
                        node_names,
                        branch_names,
                    },
                ),
                make_product_result(
                    self.circuit,
                    DistortionProduct::ThirdOrderDifference,
                    output_frequency,
                    &h11m2,
                    6.0,
                    DistortionNaming {
                        num_nodes: self.num_nodes,
                        node_names,
                        branch_names,
                    },
                ),
                make_product_result(
                    self.circuit,
                    DistortionProduct::SecondHarmonic,
                    2.0 * f1,
                    &h11,
                    2.0,
                    DistortionNaming {
                        num_nodes: self.num_nodes,
                        node_names,
                        branch_names,
                    },
                ),
                make_product_result(
                    self.circuit,
                    DistortionProduct::SecondHarmonicF2,
                    2.0 * f2,
                    h22,
                    2.0,
                    DistortionNaming {
                        num_nodes: self.num_nodes,
                        node_names,
                        branch_names,
                    },
                ),
                make_product_result(
                    self.circuit,
                    DistortionProduct::ThirdOrderDifferenceF2,
                    other_frequency.abs(),
                    &h22m1,
                    6.0,
                    DistortionNaming {
                        num_nodes: self.num_nodes,
                        node_names,
                        branch_names,
                    },
                ),
            ],
        })
    }

    /// Symmetric Volterra recurrence for either third-order difference.
    /// Conjugate the entire frequency tuple when its signed output is
    /// negative. Every device then sees its ordinary positive-frequency
    /// operator, including models with explicit frequency dependence.
    fn third_order_difference(
        &mut self,
        output_frequency: Value,
        repeated: &[Complex64],
        other_conjugate: &[Complex64],
        repeated_second: &[Complex64],
        difference: &[Complex64],
    ) -> Result<Vec<Complex64>, SimulationError> {
        if output_frequency < 0.0 {
            return self.third_order_difference(
                -output_frequency,
                &conjugate_vector(repeated),
                &conjugate_vector(other_conjugate),
                &conjugate_vector(repeated_second),
                &conjugate_vector(difference),
            );
        }
        let mut forcing = self.second_order_forcing(output_frequency, repeated, difference)?;
        scale_vector_in_place(&mut forcing, 4.0 / 3.0);
        let second_partition =
            self.second_order_forcing(output_frequency, other_conjugate, repeated_second)?;
        add_scaled_vector(&mut forcing, &second_partition, 2.0 / 3.0);
        let cubic =
            self.third_order_forcing(output_frequency, repeated, repeated, other_conjugate)?;
        add_scaled_vector(&mut forcing, &cubic, 1.0);
        self.solve_forcing(output_frequency, &forcing)
    }

    /// Taylor coefficient `(F'' + jw*Q'')/2` contracted with two complex
    /// Volterra state vectors.
    fn second_order_forcing(
        &mut self,
        output_frequency: Value,
        left: &[Complex64],
        right: &[Complex64],
    ) -> Result<Vec<Complex64>, SimulationError> {
        let (left_real, left_imag) = split_complex_vector(left);
        let mut result =
            self.real_first_operator_derivative(output_frequency, &left_real, right)?;
        let imaginary_direction =
            self.real_first_operator_derivative(output_frequency, &left_imag, right)?;
        add_i_scaled_vector(&mut result, &imaginary_direction, 1.0);
        scale_vector_in_place(&mut result, 0.5);
        ensure_finite_vector(&result, "second-order Volterra forcing")?;
        Ok(result)
    }

    /// Taylor coefficient `(F''' + jw*Q''')/6` contracted with three complex
    /// Volterra state vectors.
    fn third_order_forcing(
        &mut self,
        output_frequency: Value,
        first: &[Complex64],
        second: &[Complex64],
        third: &[Complex64],
    ) -> Result<Vec<Complex64>, SimulationError> {
        let (first_real, first_imag) = split_complex_vector(first);
        let (second_real, second_imag) = split_complex_vector(second);

        let mut result = self.real_second_operator_derivative(
            output_frequency,
            &first_real,
            &second_real,
            third,
        )?;
        let imag_imag = self.real_second_operator_derivative(
            output_frequency,
            &first_imag,
            &second_imag,
            third,
        )?;
        add_scaled_vector(&mut result, &imag_imag, -1.0);

        let real_imag = self.real_second_operator_derivative(
            output_frequency,
            &first_real,
            &second_imag,
            third,
        )?;
        let imag_real = self.real_second_operator_derivative(
            output_frequency,
            &first_imag,
            &second_real,
            third,
        )?;
        add_i_scaled_vector(&mut result, &real_imag, 1.0);
        add_i_scaled_vector(&mut result, &imag_real, 1.0);
        scale_vector_in_place(&mut result, 1.0 / 6.0);
        ensure_finite_vector(&result, "third-order Volterra forcing")?;
        Ok(result)
    }

    fn real_first_operator_derivative(
        &mut self,
        output_frequency: Value,
        direction: &[Value],
        vector: &[Complex64],
    ) -> Result<Vec<Complex64>, SimulationError> {
        let Some((normalized, direction_scale)) =
            normalize_real_direction(self.operating_state, direction, self.num_nodes)?
        else {
            return Ok(zero_vector(vector.len()));
        };
        refine(Value::EPSILON.cbrt(), self.abort, |h| {
            let plus =
                self.operator_product_at_offset(output_frequency, &[(&normalized, h)], vector)?;
            let minus =
                self.operator_product_at_offset(output_frequency, &[(&normalized, -h)], vector)?;
            Ok(DerivativeEstimate::from_stencil(
                &[(&plus, 1.0), (&minus, -1.0)],
                direction_scale / (2.0 * h),
            ))
        })
    }

    fn real_second_operator_derivative(
        &mut self,
        output_frequency: Value,
        first: &[Value],
        second: &[Value],
        vector: &[Complex64],
    ) -> Result<Vec<Complex64>, SimulationError> {
        let Some((first, first_scale)) =
            normalize_real_direction(self.operating_state, first, self.num_nodes)?
        else {
            return Ok(zero_vector(vector.len()));
        };
        let Some((second, second_scale)) =
            normalize_real_direction(self.operating_state, second, self.num_nodes)?
        else {
            return Ok(zero_vector(vector.len()));
        };
        refine(Value::EPSILON.sqrt().sqrt(), self.abort, |h| {
            let pp = self.operator_product_at_offset(
                output_frequency,
                &[(&first, h), (&second, h)],
                vector,
            )?;
            let pm = self.operator_product_at_offset(
                output_frequency,
                &[(&first, h), (&second, -h)],
                vector,
            )?;
            let mp = self.operator_product_at_offset(
                output_frequency,
                &[(&first, -h), (&second, h)],
                vector,
            )?;
            let mm = self.operator_product_at_offset(
                output_frequency,
                &[(&first, -h), (&second, -h)],
                vector,
            )?;
            Ok(DerivativeEstimate::from_stencil(
                &[(&pp, 1.0), (&pm, -1.0), (&mp, -1.0), (&mm, 1.0)],
                first_scale * second_scale / (4.0 * h * h),
            ))
        })
    }

    fn operator_product_at_offset(
        &mut self,
        output_frequency: Value,
        offsets: &[(&[Value], Value)],
        vector: &[Complex64],
    ) -> Result<OperatorSample, SimulationError> {
        check_abort(self.abort)?;
        let mut state = self.operating_state.to_vec();
        for &(direction, coefficient) in offsets {
            if direction.len() != state.len() {
                return Err(SimulationError::Circuit(format!(
                    "Volterra direction length {} does not match MNA state length {}",
                    direction.len(),
                    state.len()
                )));
            }
            for (value, delta) in state.iter_mut().zip(direction.iter()) {
                *value += coefficient * *delta;
            }
        }
        if state.iter().any(|value| !value.is_finite()) {
            return Err(SimulationError::Circuit(
                "Volterra perturbation produced a non-finite operating state".to_string(),
            ));
        }
        let operator = Engine::try_build_small_signal_ac_matrix_at_state(
            self.circuit,
            self.matrix,
            &state,
            2.0 * PI * output_frequency,
        )?;
        let product = operator.multiply_vector(vector)?;
        ensure_finite_vector(&product, "perturbed small-signal operator product")?;
        check_abort(self.abort)?;
        let mut roundoff = Vec::with_capacity(product.len());
        for row in 0..product.len() {
            check_abort(self.abort)?;
            let entries = operator.row_entries(row)?;
            let operations = 8.0 * entries.len() as Value + 16.0;
            let scale: Value = entries
                .map(|(column, coefficient)| coefficient.norm() * vector[column].norm())
                .sum();
            roundoff.push(operations * Value::EPSILON * scale);
        }
        Ok(OperatorSample {
            values: product,
            roundoff,
        })
    }
}

fn validate_distortion_request(
    frequencies: &[Value],
    f2_over_f1: Option<Value>,
    abort: &dyn AbortSignal,
) -> Result<Option<Value>, SimulationError> {
    check_abort(abort)?;
    let first = *frequencies.first().ok_or_else(|| {
        SimulationError::Circuit(
            "Distortion analysis requires at least one F1 frequency".to_owned(),
        )
    })?;
    let f2 = f2_over_f1
        .map(|ratio| checked_second_frequency(first, ratio))
        .transpose()
        .map_err(SimulationError::Circuit)?;
    for (index, &f1) in frequencies.iter().enumerate() {
        if index % 256 == 0 {
            check_abort(abort)?;
        }
        validate_frequency(f1, f2).map_err(|detail| {
            SimulationError::Circuit(format!("{detail} at F1 index {index} ({f1})"))
        })?;
    }
    Ok(f2)
}

fn normalize_real_direction(
    operating_state: &[Value],
    direction: &[Value],
    num_nodes: usize,
) -> Result<Option<(Vec<Value>, Value)>, SimulationError> {
    if operating_state.len() != direction.len() {
        return Err(SimulationError::Circuit(format!(
            "Volterra direction length {} does not match MNA state length {}",
            direction.len(),
            operating_state.len()
        )));
    }
    if direction.iter().any(|value| !value.is_finite()) {
        return Err(SimulationError::Circuit(
            "Volterra direction contains a non-finite value".to_string(),
        ));
    }

    let direction_scale = direction
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let floor = if index < num_nodes { 1.0 } else { 1.0e-3 };
            let state_scale = operating_state[index].abs().max(floor);
            value.abs() / state_scale
        })
        .fold(0.0, Value::max);
    if direction_scale == 0.0 {
        return Ok(None);
    }
    Ok(Some((
        direction
            .iter()
            .map(|value| *value / direction_scale)
            .collect(),
        direction_scale,
    )))
}

/// The names a distortion product result is labelled with.
#[derive(Clone, Copy)]
struct DistortionNaming<'a> {
    num_nodes: usize,
    node_names: &'a Arc<[String]>,
    branch_names: &'a Arc<[String]>,
}

fn make_product_result(
    circuit: &CircuitData,
    product: DistortionProduct,
    frequency: Value,
    kernel: &[Complex64],
    sinusoid_scale: Value,
    naming: DistortionNaming<'_>,
) -> DistortionProductResult {
    let DistortionNaming {
        num_nodes,
        node_names,
        branch_names,
    } = naming;
    DistortionProductResult {
        product,
        response: make_ac_result(
            circuit,
            frequency,
            kernel,
            sinusoid_scale,
            DistortionNaming {
                num_nodes,
                node_names,
                branch_names,
            },
        ),
    }
}

fn make_ac_result(
    circuit: &CircuitData,
    frequency: Value,
    kernel: &[Complex64],
    sinusoid_scale: Value,
    naming: DistortionNaming<'_>,
) -> AcResult {
    let DistortionNaming {
        num_nodes,
        node_names,
        branch_names,
    } = naming;
    // The +/- tuple contributions coincide at DC: the supplied sinusoid
    // scale already includes both, leaving its real part as the DC value.
    let physical = |value: &Complex64| {
        let value = sinusoid_scale * *value;
        if frequency == 0.0 {
            Complex64::new(value.re, 0.0)
        } else {
            value
        }
    };
    let scaled_solution = kernel.iter().map(physical).collect::<Vec<_>>();
    let currents = circuit.ac_branch_currents(&scaled_solution, 2.0 * PI * frequency);
    let voltages = scaled_solution[..num_nodes].to_vec();
    AcResult {
        unlisted_labels: Default::default(),
        frequency,
        node_names: node_names.clone(),
        branch_names: branch_names.clone(),
        voltages,
        currents,
    }
}

fn ensure_finite_vector(values: &[Complex64], context: &str) -> Result<(), SimulationError> {
    if let Some((index, value)) = values
        .iter()
        .enumerate()
        .find(|(_, value)| !value.re.is_finite() || !value.im.is_finite())
    {
        return Err(SimulationError::Circuit(format!(
            "{context} produced non-finite value {value} at MNA index {index}"
        )));
    }
    Ok(())
}

fn split_complex_vector(values: &[Complex64]) -> (Vec<Value>, Vec<Value>) {
    (
        values.iter().map(|value| value.re).collect(),
        values.iter().map(|value| value.im).collect(),
    )
}

fn conjugate_vector(values: &[Complex64]) -> Vec<Complex64> {
    values.iter().map(|value| value.conj()).collect()
}

fn add_scaled_vector(target: &mut [Complex64], addend: &[Complex64], scale: Value) {
    debug_assert_eq!(target.len(), addend.len());
    for (target, addend) in target.iter_mut().zip(addend.iter()) {
        *target += scale * *addend;
    }
}

fn add_i_scaled_vector(target: &mut [Complex64], addend: &[Complex64], scale: Value) {
    debug_assert_eq!(target.len(), addend.len());
    let multiplier = Complex64::new(0.0, scale);
    for (target, addend) in target.iter_mut().zip(addend.iter()) {
        *target += multiplier * *addend;
    }
}

fn scale_vector_in_place(values: &mut [Complex64], scale: Value) {
    for value in values {
        *value *= scale;
    }
}

fn zero_vector(length: usize) -> Vec<Complex64> {
    vec![Complex64::new(0.0, 0.0); length]
}

fn is_zero_complex(value: &Complex64) -> bool {
    *value == Complex64::new(0.0, 0.0)
}

fn check_abort(abort: &dyn AbortSignal) -> Result<(), SimulationError> {
    if abort.is_aborted() {
        Err(SimulationError::Aborted)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort_signal::ImmediateAbort;
    use crate::abort_signal::NoAbort;

    #[test]
    fn distortion_refreshes_frequency_dependent_behavioral_conductance() {
        let netlist = Netlist::parse_with_options(
            "live FREQ distortion operator\n\
             .PARAM RUNTIME_R={FREQ}\n\
             I1 out 0 DISTOF1 1 0\n\
             R1 out 0 {RUNTIME_R}\n\
             .END\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..crate::netlist::NetlistParseOptions::default()
            },
        )
        .expect("frequency-dependent distortion deck parses");
        let engine = Engine::new(
            crate::engine::SimulationConfig::default()
                .with_spice_dialect(crate::engine::SpiceDialect::Xyce),
        );
        let results = engine
            .run_distortion_with_abort(&netlist, &[10.0, 100.0], None, &NoAbort)
            .expect("frequency-dependent distortion operators solve");
        for (point, expected) in results.points.iter().zip([10.0, 100.0]) {
            let actual = point.fundamental_f1.voltages[0].norm();
            assert!(
                (actual - expected).abs() <= 1.0e-10 * expected,
                "distortion operator retained stale FREQ conductance: actual={actual:e}, expected={expected:e}"
            );
        }
    }

    #[test]
    fn fixed_tone_is_solved_once_per_bias_and_matches_independent_points() {
        let engine = Engine::new(crate::engine::SimulationConfig::default());
        // Distinct output frequencies make the two invariant solves countable.
        // All the single-point ratios are exactly representable.
        let frequencies = [1024., 2048., 4096.];
        let fixed = 640.;
        let compare = |a: &AcResult, b: &AcResult| {
            assert_eq!(a.frequency, b.frequency);
            assert_eq!(a.voltages, b.voltages);
            assert_eq!(a.currents, b.currents);
        };
        for (bias, amplitude, resistance, temperature) in [
            (0.0, 0.003, 1.0, 27.0),
            (0.1, 0.003, 1.0, 27.0),
            (0.1, 0.006, 1.0, 27.0),
            (0.1, 0.006, 2.0, 27.0),
            (0.1, 0.006, 2.0, 75.0),
        ] {
            let netlist = Netlist::parse(&format!(
                "fixed tone\nV1 in 0 DC {bias} DISTOF1 0.01 37 DISTOF2 {amplitude} -61\nR1 in out {resistance} TC=0.002\nB1 out 0 I={{.0001*freq*v(out)+.3*v(out)^2+.4*v(out)^3}}\nC1 out 0 100u\n.temp {temperature}\n.end\n"
            )).unwrap();
            SOLVES.with_borrow_mut(Vec::clear);
            let sweep = engine
                .run_distortion_with_abort(
                    &netlist,
                    &frequencies,
                    Some(fixed / frequencies[0]),
                    &NoAbort,
                )
                .unwrap();
            SOLVES.with_borrow(|solves| {
                assert_eq!(solves.len(), 6 * frequencies.len() + 2);
                for frequency in [fixed, 2. * fixed] {
                    assert_eq!(solves.iter().filter(|&&f| f == frequency).count(), 1);
                }
            });
            for (point, f1) in sweep.points.iter().zip(frequencies) {
                let independent = engine
                    .run_distortion_with_abort(&netlist, &[f1], Some(fixed / f1), &NoAbort)
                    .unwrap();
                let other = &independent.points[0];
                compare(&point.fundamental_f1, &other.fundamental_f1);
                compare(
                    point.fundamental_f2.as_ref().unwrap(),
                    other.fundamental_f2.as_ref().unwrap(),
                );
                assert_eq!(point.products.len(), 6);
                for product in &point.products {
                    compare(
                        &product.response,
                        &other.product(product.product).unwrap().response,
                    );
                }
            }
        }
    }

    #[test]
    fn request_validation_rejects_invalid_frequencies_and_ratio() {
        assert!(validate_distortion_request(&[], None, &NoAbort).is_err());
        assert!(validate_distortion_request(&[0.0], None, &NoAbort).is_err());
        assert!(validate_distortion_request(&[1.0], Some(0.0), &NoAbort).is_err());
        assert!(validate_distortion_request(&[1.0], Some(1.0), &NoAbort).is_err());
        assert!(validate_distortion_request(&[1.0], Some(0.9), &NoAbort).is_ok());
        assert!(validate_distortion_request(&[1.0, 0.5], Some(0.9), &NoAbort).is_err());
        assert!(validate_distortion_request(&[Value::MAX], None, &NoAbort).is_err());
        assert!(validate_distortion_request(&[Value::MAX], Some(0.9), &NoAbort).is_err());
        assert!(validate_distortion_request(&[Value::from_bits(1)], Some(0.5), &NoAbort).is_err());
    }

    #[test]
    fn request_validation_cancels_during_frequency_scan() {
        let abort = crate::abort_signal::CountingAbort::new(2);
        let frequencies = vec![1000.0; 1024];
        assert!(matches!(
            validate_distortion_request(&frequencies, Some(0.9), &abort),
            Err(SimulationError::Aborted)
        ));
        assert_eq!(abort.observed_at(), Some(3));
        assert_eq!(abort.polls_after_abort(), 0);
    }

    #[test]
    fn distortion_honors_an_immediate_abort() {
        let netlist = Netlist::parse(
            "aborted distortion\n\
             V1 out 0 DISTOF1 1 0\n\
             R1 out 0 1k\n\
             .end\n",
        )
        .expect("abort deck parses");
        let error = Engine::default()
            .run_distortion_with_abort(&netlist, &[1.0e3], None, &ImmediateAbort)
            .expect_err("an immediate abort must stop distortion analysis");
        assert!(matches!(error, SimulationError::Aborted));
    }

    #[test]
    fn linear_circuit_has_zero_harmonic_products() {
        let netlist = Netlist::parse(
            "linear distortion\n\
             V1 in 0 DISTOF1 1 0\n\
             R1 in out 1k\n\
             R2 out 0 1k\n\
             .end\n",
        )
        .expect("linear deck parses");
        let result = Engine::default()
            .run_distortion_with_abort(&netlist, &[1.0e3], None, &NoAbort)
            .expect("linear distortion solve succeeds");
        let point = &result.points[0];
        assert_eq!(point.fundamental_f1.voltages[0], Complex64::new(1.0, 0.0));
        for product in &point.products {
            assert!(product.response.voltages.iter().all(is_zero_complex));
            assert!(product.response.currents.iter().all(is_zero_complex));
        }
    }

    #[test]
    fn diode_harmonics_match_closed_form_taylor_series() {
        const BIAS: Value = 0.5;
        const AMPLITUDE: Value = 1.0e-3;
        const IS: Value = 1.0e-12;
        let netlist = Netlist::parse(
            "diode distortion oracle\n\
             V1 out 0 DC 0.5 DISTOF1 1m 0\n\
             D1 out 0 DM\n\
             .model DM D(IS=1e-12 N=1 CJO=0 TT=0)\n\
             .end\n",
        )
        .expect("diode deck parses");
        let result = Engine::default()
            .run_distortion_with_abort(&netlist, &[1.0e3], None, &NoAbort)
            .expect("diode distortion solve succeeds");
        let point = &result.points[0];
        let second = point
            .product(DistortionProduct::SecondHarmonic)
            .expect("second harmonic")
            .response
            .currents[0]
            .norm();
        let third = point
            .product(DistortionProduct::ThirdHarmonic)
            .expect("third harmonic")
            .response
            .currents[0]
            .norm();

        let vt = crate::constants::thermal_voltage(crate::constants::TEMP_REFERENCE);
        let exponential_current = IS * (BIAS / vt).exp();
        let expected_second = exponential_current * AMPLITUDE.powi(2) / (4.0 * vt.powi(2));
        let expected_third = exponential_current * AMPLITUDE.powi(3) / (24.0 * vt.powi(3));
        let second_relative_error = (second - expected_second).abs() / expected_second;
        let third_relative_error = (third - expected_third).abs() / expected_third;
        assert!(
            second_relative_error < 2.0e-5,
            "HD2 current {second:.12e}, expected {expected_second:.12e}, relerr={second_relative_error:.3e}"
        );
        assert!(
            third_relative_error < 2.0e-3,
            "HD3 current {third:.12e}, expected {expected_third:.12e}, relerr={third_relative_error:.3e}"
        );
    }

    #[test]
    fn diode_two_tone_products_match_closed_form_and_fixed_f2_contract() {
        const BIAS: Value = 0.5;
        const A1: Value = 1.0e-3;
        const A2: Value = 2.0e-3;
        const IS: Value = 1.0e-12;
        let netlist = Netlist::parse(
            "diode intermodulation oracle\n\
             V1 out 0 DC 0.5 DISTOF1 1m 0 DISTOF2 2m 0\n\
             D1 out 0 DM\n\
             .model DM D(IS=1e-12 N=1 CJO=0 TT=0)\n\
             .end\n",
        )
        .expect("two-tone diode deck parses");
        let result = Engine::default()
            .run_distortion_with_abort(&netlist, &[1.0e3, 2.0e3], Some(0.9), &NoAbort)
            .expect("two-tone diode distortion solve succeeds");
        assert!(result.is_two_tone());
        for (point, f1) in result.points.iter().zip([1.0e3, 2.0e3]) {
            let fundamental_f2 = point.fundamental_f2.as_ref().expect("F2 response");
            assert_eq!(fundamental_f2.frequency, 900.0);
            let sum = point.product(DistortionProduct::Sum).expect("sum product");
            let difference = point
                .product(DistortionProduct::Difference)
                .expect("difference product");
            let im3 = point
                .product(DistortionProduct::ThirdOrderDifference)
                .expect("third-order difference product");
            assert_eq!(sum.response.frequency, f1 + 900.0);
            assert_eq!(difference.response.frequency, f1 - 900.0);
            assert_eq!(im3.response.frequency, 2.0 * f1 - 900.0);

            let vt = crate::constants::thermal_voltage(crate::constants::TEMP_REFERENCE);
            let exponential_current = IS * (BIAS / vt).exp();
            let expected_second = exponential_current * A1 * A2 / (2.0 * vt.powi(2));
            let expected_third = exponential_current * A1.powi(2) * A2 / (8.0 * vt.powi(3));
            for actual in [
                sum.response.currents[0].norm(),
                difference.response.currents[0].norm(),
            ] {
                let relative_error = (actual - expected_second).abs() / expected_second;
                assert!(
                    relative_error < 2.0e-5,
                    "IM2 current {actual:.12e}, expected {expected_second:.12e}, relerr={relative_error:.3e}"
                );
            }
            let actual_third = im3.response.currents[0].norm();
            let third_relative_error = (actual_third - expected_third).abs() / expected_third;
            assert!(
                third_relative_error < 2.0e-3,
                "IM3 current {actual_third:.12e}, expected {expected_third:.12e}, relerr={third_relative_error:.3e}"
            );
        }
    }

    #[test]
    fn diode_nonlinear_depletion_charge_is_included_in_volterra_products() {
        const BIAS: Value = 0.2;
        const AMPLITUDE: Value = 1.0e-3;
        const IS: Value = 1.0e-12;
        const CJO: Value = 1.0e-12;
        const VJ: Value = 1.0;
        const M: Value = 0.5;
        const F1: Value = 1.0e6;
        let netlist = Netlist::parse(
            "diode charge distortion oracle\n\
             V1 out 0 DC 0.2 DISTOF1 1m 0\n\
             D1 out 0 DM\n\
             .model DM D(IS=1e-12 N=1 CJO=1p VJ=1 M=0.5 FC=0.5 TT=0)\n\
             .end\n",
        )
        .expect("capacitive diode deck parses");
        let result = Engine::default()
            .run_distortion_with_abort(&netlist, &[F1], None, &NoAbort)
            .expect("capacitive diode distortion solve succeeds");
        let point = &result.points[0];
        let second = point
            .product(DistortionProduct::SecondHarmonic)
            .expect("second harmonic")
            .response
            .currents[0]
            .norm();
        let third = point
            .product(DistortionProduct::ThirdHarmonic)
            .expect("third harmonic")
            .response
            .currents[0]
            .norm();

        let vt = crate::constants::thermal_voltage(crate::constants::TEMP_REFERENCE);
        let exponential_current = IS * (BIAS / vt).exp();
        let current_second = exponential_current * AMPLITUDE.powi(2) / (4.0 * vt.powi(2));
        let current_third = exponential_current * AMPLITUDE.powi(3) / (24.0 * vt.powi(3));
        let charge_second_derivative = CJO * M / VJ * (1.0 - BIAS / VJ).powf(-M - 1.0);
        let charge_third_derivative =
            CJO * M * (M + 1.0) / VJ.powi(2) * (1.0 - BIAS / VJ).powf(-M - 2.0);
        let displacement_second =
            2.0 * PI * (2.0 * F1) * charge_second_derivative * AMPLITUDE.powi(2) / 4.0;
        let displacement_third =
            2.0 * PI * (3.0 * F1) * charge_third_derivative * AMPLITUDE.powi(3) / 24.0;
        let expected_second = current_second.hypot(displacement_second);
        let expected_third = current_third.hypot(displacement_third);
        let second_relative_error = (second - expected_second).abs() / expected_second;
        let third_relative_error = (third - expected_third).abs() / expected_third;
        assert!(
            second_relative_error < 3.0e-5,
            "charged-diode HD2 {second:.12e}, expected {expected_second:.12e}, relerr={second_relative_error:.3e}"
        );
        assert!(
            third_relative_error < 3.0e-3,
            "charged-diode HD3 {third:.12e}, expected {expected_third:.12e}, relerr={third_relative_error:.3e}"
        );
    }

    #[test]
    fn nonlinear_feedback_harmonics_match_implicit_closed_form() {
        const BIAS: Value = 0.4;
        const INPUT_AMPLITUDE: Value = 1.0e-3;
        const IS: Value = 1.0e-12;
        const RESISTANCE: Value = 1.0e3;
        let vt = crate::constants::thermal_voltage(crate::constants::TEMP_REFERENCE);
        let exponential_current = IS * (BIAS / vt).exp();
        let input_bias = BIAS + RESISTANCE * (exponential_current - IS);
        let deck = format!(
            "nonlinear feedback distortion oracle\n\
             V1 in 0 DC {input_bias:.17e} DISTOF1 1m 0\n\
             R1 in out 1k\n\
             D1 out 0 DM\n\
             .model DM D(IS=1e-12 N=1 CJO=0 TT=0)\n\
             .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("feedback diode deck parses");
        let result = Engine::default()
            .run_distortion_with_abort(&netlist, &[1.0e3], None, &NoAbort)
            .expect("feedback diode distortion solve succeeds");
        let point = &result.points[0];
        let output_index = point
            .fundamental_f1
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .expect("output node exists");
        let actual_fundamental = point.fundamental_f1.voltages[output_index].re;
        let actual_second = point
            .product(DistortionProduct::SecondHarmonic)
            .expect("second harmonic")
            .response
            .voltages[output_index]
            .re;
        let actual_third = point
            .product(DistortionProduct::ThirdHarmonic)
            .expect("third harmonic")
            .response
            .voltages[output_index]
            .re;

        let linear = 1.0 / RESISTANCE + exponential_current / vt;
        let expected_fundamental = (INPUT_AMPLITUDE / RESISTANCE) / linear;
        let quadratic = exponential_current / (2.0 * vt.powi(2));
        let cubic = exponential_current / (6.0 * vt.powi(3));
        let expected_second = -quadratic * expected_fundamental.powi(2) / (2.0 * linear);
        let expected_third = -(quadratic * expected_fundamental * expected_second
            + cubic * expected_fundamental.powi(3) / 4.0)
            / linear;

        for (label, actual, expected, tolerance) in [
            ("F1", actual_fundamental, expected_fundamental, 2.0e-6),
            ("2F1", actual_second, expected_second, 3.0e-5),
            ("3F1", actual_third, expected_third, 3.0e-3),
        ] {
            let relative_error = (actual - expected).abs() / expected.abs();
            assert!(
                relative_error < tolerance,
                "{label} voltage {actual:.12e}, expected {expected:.12e}, relerr={relative_error:.3e}"
            );
        }
    }
}
