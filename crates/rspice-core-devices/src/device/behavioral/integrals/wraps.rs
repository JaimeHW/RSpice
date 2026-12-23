//! `idtmod` phases as a periodic analysis carries them.
//!
//! Over an orbit a phase turns a whole number of times, so its integral is a
//! ramp of those turns plus a periodic part. The solver owns both; a source
//! gives the phase's modulus, its input, and what the source makes of the
//! phase on either side of a wrap.

use super::*;

/// The context a phase's initial value and modulus are read in: the parser
/// admits only what nothing within a run moves.
pub(super) fn fixed_context(
    temperature: Value,
    gmin: Value,
    dialect: ExpressionDialect,
) -> Context<'static> {
    Context::transient(&[], &[], 0.0)
        .with_temperature(temperature)
        .with_gmin(gmin)
        .with_expression_dialect(dialect)
        .with_ieee_logarithm()
}

/// An integral that wraps, among the sources' integral coordinates.
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct BehavioralPhase {
    /// Its place among the sources' integral coordinates.
    pub coordinate: usize,
    /// The first coordinate of its source's integrals.
    source_start: usize,
    /// The source it belongs to.
    pub source: String,
    /// Whether that source is a voltage source.
    voltage: bool,
    /// The source's place among its kind.
    index: usize,
    /// The value the phase starts at, which its coordinate leaves out.
    pub initial: Value,
    pub modulus: Value,
}

impl BehavioralPhase {
    /// What the periodic analyses call the unknown that holds its input.
    #[doc(hidden)]
    pub fn input_name(&self) -> String {
        format!(
            "B:{}:idtmod:{}:input",
            self.source,
            self.coordinate - self.source_start
        )
    }

    /// The phase's integral just past a wrap and just short of the next one,
    /// far enough from both that no rounding moves it across.
    fn sides(&self) -> [Value; 2] {
        let margin = 8.0 * Value::EPSILON * (self.modulus + self.initial.abs());
        [margin, self.modulus - margin].map(|phase| phase - self.initial)
    }
}

/// One quantity of a source on either side of a phase's wrap.
#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct PhaseSides {
    /// Whether it is the voltage a voltage source holds; otherwise it is a
    /// current or an integral's input.
    pub voltage: bool,
    pub sides: [Value; 2],
}

macro_rules! phase_source {
    ($kind:ty, $voltage:literal) => {
        impl $kind {
            fn append_phases(
                &self,
                index: usize,
                source_start: usize,
                phases: &mut Vec<BehavioralPhase>,
            ) {
                let context = fixed_context(self.temperature, self.gmin, self.expression_dialect);
                phases.extend(self.program.phases.iter().filter_map(|phase| {
                    let modulus = self.vm.modulus(phase.integral);
                    (modulus > 0.0).then(|| BehavioralPhase {
                        coordinate: source_start + phase.integral,
                        source_start,
                        source: self.name.clone(),
                        voltage: $voltage,
                        index,
                        initial: crate::expr::constant_value(&phase.initial, &context)
                            .unwrap_or(Value::NAN),
                        modulus,
                    })
                }));
            }

            /// Refuse an `idtmod` whose modulus or initial value has no
            /// finite value at this source's temperature.
            #[doc(hidden)]
            pub fn validate_phases(&self) -> Result<(), String> {
                let context = fixed_context(self.temperature, self.gmin, self.expression_dialect);
                for phase in &self.program.phases {
                    for (value, role) in [
                        (&phase.initial, "initial value"),
                        (&phase.modulus, "modulus"),
                    ] {
                        if crate::expr::constant_value(value, &context).is_none() {
                            return Err(format!(
                                "the {role} of idtmod() in behavioral source '{}' is not a \
                                 finite number",
                                self.name
                            ));
                        }
                    }
                }
                Ok(())
            }

            /// What this source makes of `phase` on either side of its wrap:
            /// its value, and the input of each of its integrals.
            fn phase_sides(
                &self,
                phase: &BehavioralPhase,
                point: BehavioralFqPoint<'_>,
            ) -> Result<Vec<PhaseSides>, String> {
                let Some(equations) = &self.integral_equations else {
                    return Ok(Vec::new());
                };
                let environment = BehavioralEnvironment {
                    time: point.time,
                    frequency: self.frequency,
                    temperature: self.temperature,
                    gmin: self.gmin,
                    expression_dialect: self.expression_dialect,
                    logarithm_domain: LogarithmDomain::Ieee,
                };
                let state_start = point.integral_start + phase.source_start;
                let mut inputs = point.inputs.to_vec();
                let mut rows = std::iter::once(($voltage, true, &equations.output))
                    .chain(equations.rates.iter().map(|rate| (false, false, rate)))
                    .map(|(voltage, boundary, equation)| (voltage, boundary, equation, [0.0; 2]))
                    .collect::<Vec<_>>();
                for (side, integral) in phase.sides().into_iter().enumerate() {
                    inputs[point.integral_start + phase.coordinate] = integral;
                    let point = BehavioralFqPoint {
                        inputs: &inputs,
                        ..point
                    };
                    for (_, boundary, equation, sides) in &mut rows {
                        sides[side] = equation
                            .periodic_sample(
                                point,
                                environment,
                                |input| match input {
                                    Input::Node(index) => self.node_bindings[index],
                                    Input::Branch(index) => self.branch_bindings[index],
                                    Input::Integral(index) => Some(state_start + index),
                                    Input::Phase(index) => {
                                        Some(point.unknowns.saturating_add(index))
                                    }
                                },
                                *boundary,
                            )
                            .map_err(|error| format!("behavioral source '{}': {error}", self.name))?
                            .value;
                    }
                }
                Ok(rows
                    .into_iter()
                    .map(|(voltage, _, _, sides)| PhaseSides { voltage, sides })
                    .collect())
            }
        }
    };
}
phase_source!(BehavioralVoltageSource, true);
phase_source!(BehavioralCurrentSource, false);

impl BehavioralSources {
    /// Every `idtmod` phase of the sources, in coordinate order.
    #[doc(hidden)]
    pub fn phases(&self) -> Vec<BehavioralPhase> {
        let mut phases = Vec::new();
        let mut start = 0;
        for (index, source) in self.voltage_sources.iter().enumerate() {
            source.append_phases(index, start, &mut phases);
            start += source.program.sdt_count;
        }
        for (index, source) in self.current_sources.iter().enumerate() {
            source.append_phases(index, start, &mut phases);
            start += source.program.sdt_count;
        }
        phases
    }

    /// What the source of `phase` makes of it on either side of its wrap,
    /// at `point`.
    #[doc(hidden)]
    pub fn phase_sides(
        &self,
        phase: &BehavioralPhase,
        point: BehavioralFqPoint<'_>,
    ) -> Result<Vec<PhaseSides>, String> {
        if phase.voltage {
            self.voltage_sources[phase.index].phase_sides(phase, point)
        } else {
            self.current_sources[phase.index].phase_sides(phase, point)
        }
    }
}
