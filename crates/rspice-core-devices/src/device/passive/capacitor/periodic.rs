//! Shooting admission and accepted expression coordinates for capacitance laws.
use super::*;
use crate::device::behavioral::integrals::{
    BehavioralFqPoint, IntegralBindings, PeriodicExpressionSample, PrescribedIntegralRate,
};
use crate::device::behavioral::periodicity;
use crate::expr::{AcceptedSdtState, Function};

impl SolutionDependentCapacitor {
    #[doc(hidden)]
    pub fn lift_quasi_periodic(
        &mut self,
        grid: &impl crate::device::behavioral::QuasiPeriodicClockBasis,
    ) -> Result<(), String> {
        if !self.has_periodic_carrier_frequency_context() {
            return Err("live-frequency capacitance needs a quasiperiodic frequency model".into());
        }
        self.validate_periodic_integral_rates()?;
        let equations = self.integral_equations.clone().unwrap_or_else(|| {
            crate::device::behavioral::integrals::IntegralEquations::from_expression(
                &self.ast,
                &self.program,
            )
        });
        // Keep the original AST, occurrence order and physical bindings. Only
        // detached F/Q programs consume the appended independent phases.
        self.integral_equations =
            Some(equations.lift_quasi_periodic(grid, self.periodicity_context(), &self.program)?);
        Ok(())
    }

    #[doc(hidden)]
    pub fn has_quasi_periodic_equation(&self, dimensions: usize) -> bool {
        self.has_periodic_carrier_frequency_context()
            && self
                .integral_equations
                .as_ref()
                .is_some_and(|equations| equations.has_phase_basis(dimensions))
    }

    #[doc(hidden)]
    pub fn uses_quasi_periodic_phase(&self, phase: usize) -> bool {
        self.integral_equations
            .as_ref()
            .is_some_and(|equations| equations.uses_phase(phase))
    }

    fn integral_bindings(&self, time: Value, state_start: usize) -> IntegralBindings<'_> {
        IntegralBindings {
            name: &self.name,
            nodes: &self.node_bindings,
            branches: &self.branch_bindings,
            state_start,
            environment: BehavioralEnvironment {
                time,
                frequency: self.frequency,
                temperature: self.temperature,
                gmin: self.gmin,
                expression_dialect: self.expression_dialect,
                logarithm_domain: LogarithmDomain::Guarded,
            },
        }
    }

    #[doc(hidden)]
    pub fn integral_names(&self) -> impl Iterator<Item = String> + '_ {
        (0..self.program.sdt_count).map(|index| format!("C:{}:sdt:{index}", self.name))
    }

    #[doc(hidden)]
    pub fn append_integral_rate_directions(
        &self,
        solution: &[Value],
        direction: &[Value],
        integrals: &[Value],
        time: Value,
        output: &mut Vec<Value>,
    ) -> Result<(), String> {
        if let Some(equations) = &self.integral_equations {
            equations.append_rate_directions(
                solution,
                direction,
                integrals,
                self.integral_bindings(time, 0),
                output,
            )?;
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn append_prescribed_integral_rates<'a>(
        &'a self,
        plans: &mut Vec<PrescribedIntegralRate<'a>>,
    ) -> Result<(), String> {
        if let Some(equations) = &self.integral_equations {
            equations.append_prescribed_rates("C", self.integral_bindings(0.0, 0), plans)?;
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn sample_periodic_capacitance(
        &mut self,
        point: BehavioralFqPoint<'_>,
        state_start: usize,
    ) -> Result<PeriodicExpressionSample, String> {
        if let Some(equations) = &self.integral_equations {
            equations.periodic_output(point, self.integral_bindings(point.time, state_start))
        } else {
            let sample = self.linearize(point.inputs, point.time);
            Ok(PeriodicExpressionSample {
                value: sample.value,
                partials: sample.partials,
            })
        }
    }

    #[doc(hidden)]
    pub fn stamp_periodic_integrals(
        &self,
        point: BehavioralFqPoint<'_>,
        state_start: usize,
        f: &mut impl MatrixStamper,
        q: &mut impl MatrixStamper,
    ) -> Result<(), String> {
        if let Some(equations) = &self.integral_equations {
            equations.stamp_periodic_integrals(
                point,
                self.integral_bindings(point.time, state_start),
                f,
                q,
            )?;
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn periodicity_context(&self) -> Context<'_> {
        Context::transient(&[], &[], 0.0)
            .with_temperature(self.temperature)
            .with_frequency(self.frequency)
            .with_gmin(self.gmin)
            .with_expression_dialect(self.expression_dialect)
    }

    #[doc(hidden)]
    pub fn periodic_expression(&self) -> &Expr {
        &self.ast
    }

    fn has_periodic_carrier_frequency_context(&self) -> bool {
        periodicity::carrier_frequency_context(
            crate::device::behavioral::expression_depends_on_frequency(&self.ast),
            self.frequency,
            self.expression_dialect,
        )
    }

    #[doc(hidden)]
    pub fn has_periodic_shooting_equation(&self, period: Value, autonomous: bool) -> bool {
        self.has_periodic_carrier_frequency_context()
            && periodicity::time_increment_with_state(
                &self.ast,
                period,
                &self.periodicity_context(),
                autonomous,
                true,
            ) == Some(0.0)
    }

    #[doc(hidden)]
    pub fn max_authored_tone_cycles(&self, period: Value) -> Value {
        let context = self.periodicity_context();
        periodicity::max_authored_tone_cycles(&self.ast, period, &context)
            .max(periodicity::finite_fourier_degree(&self.ast, period, &context).unwrap_or(0.0))
    }

    #[doc(hidden)]
    pub fn minimum_pss_interval(&self) -> Option<Value> {
        periodicity::minimum_pss_interval(&self.ast, &self.periodicity_context(), true)
    }

    #[doc(hidden)]
    pub fn minimum_periodic_collocation_interval(&self) -> Option<Value> {
        periodicity::minimum_pss_interval(&self.ast, &self.periodicity_context(), false)
    }

    #[doc(hidden)]
    pub fn has_periodic_response_context(&self) -> bool {
        !crate::device::behavioral::expression_depends_on_frequency(&self.ast)
    }

    #[doc(hidden)]
    pub fn needs_time_resolution(&self, period: Value) -> bool {
        periodicity::needs_time_features(&self.ast, period, &self.periodicity_context())
    }

    #[doc(hidden)]
    pub fn validate_periodic_integral_rates(&self) -> Result<(), String> {
        fn check(expr: &Expr, context: &Context<'_>) -> Option<Value> {
            match expr {
                Expr::Function { func, args } => {
                    if *func == Function::Sdt
                        && let [input] = args.as_slice()
                        && let Some(value) = crate::expr::constant_value(input, context)
                        && value != 0.0
                    {
                        return Some(value);
                    }
                    args.iter().find_map(|arg| check(arg, context))
                }
                Expr::Unary { operand, .. } => check(operand, context),
                Expr::Binary { left, right, .. } => {
                    check(left, context).or_else(|| check(right, context))
                }
                Expr::LookupTable { input, .. } => check(input, context),
                _ => None,
            }
        }
        if let Some(value) = check(&self.ast, &self.periodicity_context()) {
            return Err(format!(
                "capacitor '{}' SDT has constant nonzero input {value:e}; its integral cannot be periodic",
                self.name
            ));
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn accepted_integrals(&self) -> impl Iterator<Item = Value> + '_ {
        self.vm.accepted_integrals(self.program.sdt_count)
    }

    #[doc(hidden)]
    pub fn reset_integrals(&mut self, values: &[Value]) -> Result<(), String> {
        if values.len() != self.program.sdt_count || values.iter().any(|v| !v.is_finite()) {
            return Err(format!(
                "capacitor '{}' has invalid SDT shooting coordinates",
                self.name
            ));
        }
        self.vm.restore_sdt_history(
            &values
                .iter()
                .map(|&integral| AcceptedSdtState {
                    integral,
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        );
        Ok(())
    }

    #[doc(hidden)]
    pub fn rebase_accepted_history(&mut self, time: Value) {
        let mut history = self.accepted_sdt_history();
        for state in &mut history {
            state.time = time;
        }
        self.restore_sdt_history(&history);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacitor_noise_integral_rates_hold_nested_states_fixed() {
        let mut capacitor = SolutionDependentCapacitor::new(
            "c1".into(),
            "1+sdt(v(in)*v(in))+3*sdt(sdt(i(vsense)))+5*sdt(i(vsense))",
        )
        .unwrap();
        capacitor.bind_references(|_| Some(1), |_| Some(1)).unwrap();
        // The inner integral and the one read beside it are the same.
        capacitor.reset_integrals(&[1e10; 3]).unwrap();
        let mut rates = Vec::new();
        capacitor
            .append_integral_rate_directions(&[2.0, 3.0], &[0.5, 0.25], &[1e10; 3], 1.0, &mut rates)
            .unwrap();
        assert_eq!(rates, [2.0, 0.25, 0.0]);
        assert_eq!(
            capacitor.accepted_integrals().collect::<Vec<_>>(),
            [1e10; 3]
        );
        // Finite differences of the complete capacitance lose tiny trial
        // integral increments against this large history. Differentiate the
        // actual nested VM update while its accepted coordinates remain fixed.
        let history = vec![
            AcceptedSdtState {
                time: 1.0,
                input: 1.0,
                integral: 1e10,
                ..Default::default()
            };
            3
        ];
        capacitor.restore_sdt_history(&history);
        let time = 1.0 + 1e-12;
        let dt = time - 1.0;
        let sample = capacitor.linearize(&[2.0, 3.0], time);
        let partial = |column| {
            sample
                .partials
                .iter()
                .filter(|(i, _)| *i == column)
                .map(|(_, value)| value)
                .sum::<Value>()
        };
        assert!((partial(0) / (2.0 * dt) - 1.0).abs() < 1e-14);
        assert!((partial(1) / (3.0 * (0.5 * dt).powi(2) + 5.0 * 0.5 * dt) - 1.0).abs() < 1e-14);
        assert_eq!(capacitor.accepted_sdt_history(), history);
    }
}
