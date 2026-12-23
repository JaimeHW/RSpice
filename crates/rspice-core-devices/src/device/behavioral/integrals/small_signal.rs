//! The small signal through a source's integrals.
//!
//! About an operating point an integral `z = sdt(u)` answers a small signal
//! at angular frequency w by `dz = du / (jw)`, and `u` may itself read
//! earlier integrals of the same source. Eliminating them leaves one complex
//! partial of the source's value for each circuit unknown, so the analysis
//! needs no unknown of its own for an integral.

use super::*;
use crate::Complex64;

/// The partials of one expression with every integral it reads held.
#[derive(Debug, Clone)]
struct HeldPartials {
    /// `(solution index, partial)`.
    solution: Vec<(usize, Value)>,
    /// `(integral, partial)`; an expression reads only integrals before it.
    integrals: Vec<(usize, Value)>,
}

impl HeldPartials {
    /// The expression's gain from every circuit unknown when integral `i`
    /// answers by `integrals[i]`.
    fn gains(&self, integrals: &[Vec<(usize, Complex64)>]) -> Vec<(usize, Complex64)> {
        let mut gains: Vec<(usize, Complex64)> = Vec::with_capacity(self.solution.len());
        let mut add = |column: usize, gain: Complex64| match gains
            .iter_mut()
            .find(|(existing, _)| *existing == column)
        {
            Some((_, total)) => *total += gain,
            None => gains.push((column, gain)),
        };
        for &(column, partial) in &self.solution {
            add(column, partial.into());
        }
        for &(integral, partial) in &self.integrals {
            for &(column, gain) in &integrals[integral] {
                add(column, gain * partial);
            }
        }
        gains
    }
}

/// A source's partials at an operating point, for its value and for the
/// input of each of its integrals.
#[derive(Debug, Clone)]
pub(crate) struct IntegralSmallSignal {
    rates: Vec<HeldPartials>,
    output: HeldPartials,
}

impl IntegralSmallSignal {
    /// The source's gain from every circuit unknown at `omega`, which must
    /// not be zero.
    fn gains(&self, omega: Value) -> Vec<(usize, Complex64)> {
        let integration = Complex64::new(0.0, -omega.recip());
        let mut integrals = Vec::with_capacity(self.rates.len());
        for rate in &self.rates {
            let mut gains = rate.gains(&integrals);
            for (_, gain) in &mut gains {
                *gain *= integration;
            }
            integrals.push(gains);
        }
        self.output.gains(&integrals)
    }

    /// Whether the source answers any circuit unknown through an integral:
    /// its gain from that unknown then has no value at zero frequency.
    fn integrates(&self) -> bool {
        let mut answers = Vec::with_capacity(self.rates.len());
        let reads = |partials: &HeldPartials, answers: &[bool]| {
            partials
                .integrals
                .iter()
                .any(|&(integral, partial)| partial != 0.0 && answers[integral])
        };
        for rate in &self.rates {
            let answer =
                rate.solution.iter().any(|&(_, partial)| partial != 0.0) || reads(rate, &answers);
            answers.push(answer);
        }
        reads(&self.output, &answers)
    }
}

impl Equation {
    /// This equation's partials at `value`, its inputs' operating values.
    /// An input whose partial has no analytic form is differenced, as the
    /// source's own linearization does.
    fn held_partials(
        &self,
        value: impl Fn(Input) -> Value,
        column: impl Fn(Input) -> Option<usize>,
        environment: BehavioralEnvironment,
        finish: impl Fn(Value) -> Value,
    ) -> Option<HeldPartials> {
        let mut values = self.inputs.iter().copied().map(value).collect::<Vec<_>>();
        let mut directions = vec![Derivative::from(0.0); values.len()];
        let mut partials = HeldPartials {
            solution: Vec::new(),
            integrals: Vec::new(),
        };
        for (index, &input) in self.inputs.iter().enumerate() {
            let target = match input {
                Input::Integral(integral) => (&mut partials.integrals, integral),
                _ => match column(input) {
                    Some(column) => (&mut partials.solution, column),
                    None => continue,
                },
            };
            directions[index] = 1.0.into();
            let analytic = compiled_expression_node_direction(
                &self.ast,
                &self.program,
                &values,
                &directions,
                environment,
            )
            .map(|(_, derivative)| finish(derivative.binary64()))
            .filter(|partial| partial.is_finite());
            directions[index] = 0.0.into();
            let partial = match analytic {
                Some(partial) => partial,
                None => self.differenced_partial(&mut values, index, environment, &finish)?,
            };
            target.0.push((target.1, partial));
        }
        Some(partials)
    }

    fn differenced_partial(
        &self,
        values: &mut [Value],
        index: usize,
        environment: BehavioralEnvironment,
        finish: &impl Fn(Value) -> Value,
    ) -> Option<Value> {
        let base = values[index];
        let step = BehavioralVoltageSource::derivative_step(base);
        let mut at = |value: Value| {
            values[index] = value;
            let context = Context::transient(values, &[], environment.time)
                .with_frequency(environment.frequency)
                .with_temperature(environment.temperature)
                .with_gmin(environment.gmin)
                .with_expression_dialect(environment.expression_dialect)
                .with_ieee_logarithm();
            finish(Vm::new().execute_raw(&self.program, &context))
        };
        let [above, below, center] = [at(base + step), at(base - step), at(base)];
        finite_difference_with_one_sided_fallback(center, above, below, step)
    }
}

macro_rules! small_signal_source {
    ($kind:ty) => {
        impl $kind {
            /// Let the integrals answer in [`Self::visit_small_signal_partials`],
            /// at the point the source was last linearized at. An analysis
            /// that reads no such partial, or that solves each integral as an
            /// unknown of its own, has no need of this.
            #[doc(hidden)]
            pub fn prepare_integral_small_signal(
                &mut self,
                time: Value,
            ) -> Result<(), BehavioralEvaluationError> {
                if !self.jacobian || self.integral_small_signal.is_some() {
                    return Ok(());
                }
                let Some(equations) = &self.integral_equations else {
                    return Ok(());
                };
                let environment = BehavioralEnvironment {
                    time,
                    frequency: self.frequency,
                    temperature: self.temperature,
                    gmin: self.gmin,
                    expression_dialect: self.expression_dialect,
                    logarithm_domain: LogarithmDomain::Ieee,
                };
                let integrals = self
                    .vm
                    .accepted_integrals(self.program.sdt_count)
                    .collect::<Vec<_>>();
                let value = |input| match input {
                    Input::Node(index) => self.node_values[index],
                    Input::Branch(index) => self.branch_values[index],
                    Input::Integral(index) => integrals[index],
                    Input::Phase(_) => Value::NAN,
                };
                let column = |input| match input {
                    Input::Node(index) => self.node_bindings[index],
                    Input::Branch(index) => self.branch_bindings[index],
                    Input::Integral(_) | Input::Phase(_) => None,
                };
                let partials = |equation: &Equation, boundary: bool| {
                    equation.held_partials(value, column, environment, |partial| {
                        if boundary {
                            normalize_expression_boundary(partial, environment.expression_dialect)
                        } else {
                            partial
                        }
                    })
                };
                let small_signal = equations
                    .rates
                    .iter()
                    .map(|rate| partials(rate, false))
                    .collect::<Option<Vec<_>>>()
                    .zip(partials(&equations.output, true))
                    .map(|(rates, output)| IntegralSmallSignal { rates, output });
                if small_signal.is_none() {
                    return Err(self.nonfinite_error(
                        "small-signal derivative (no finite difference exists)",
                        time,
                        Value::NAN,
                    ));
                }
                self.integral_small_signal = small_signal;
                Ok(())
            }

            /// Visit this source's partials at angular frequency `omega` as
            /// `(solution index, d(value)/dx)`, every integral answering by
            /// `1/(j omega)` of its input once
            /// [`Self::prepare_integral_small_signal`] has run. Before that,
            /// and at zero frequency, the integrals hold their values.
            #[doc(hidden)]
            pub fn visit_small_signal_partials<E>(
                &self,
                omega: Value,
                mut visit: impl FnMut(usize, Complex64) -> Result<(), E>,
            ) -> Result<(), E> {
                match &self.integral_small_signal {
                    Some(small_signal) if omega != 0.0 => small_signal
                        .gains(omega)
                        .into_iter()
                        .try_for_each(|(column, gain)| visit(column, gain)),
                    _ => self
                        .linearized_partials()
                        .try_for_each(|(column, partial)| visit(column, partial.into())),
                }
            }

            /// Whether this source answers a small signal through an
            /// integral, whose gain is infinite at zero frequency.
            #[doc(hidden)]
            pub fn integrates_small_signal(&self) -> bool {
                self.integral_small_signal
                    .as_ref()
                    .is_some_and(IntegralSmallSignal::integrates)
            }
        }
    };
}
small_signal_source!(BehavioralVoltageSource);
small_signal_source!(BehavioralCurrentSource);
