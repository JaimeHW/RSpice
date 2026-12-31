//! Modules whose equations are linear in the unknowns, and the stamp of one
//! no step changes.
//!
//! The stamp of a linear equation is the same wherever it is evaluated: its
//! derivatives are the coefficients, and its source is the value it has where
//! every unknown is zero. A module that neither integrates nor reads the time
//! keeps that stamp from step to step, so it is evaluated once, at zero, and
//! the circuit adds the entries again for as long as [`FixedStampInputs`]
//! stand.

use super::VerilogADevice;
use super::model_facts::ModelFacts;
use crate::canonical_ir::state::CanonicalStateOperator as State;
use crate::codegen::math::{
    binary_math_op, constant_binary_math, constant_unary_math, unary_math_op,
};
use crate::codegen::{AssignmentStep, BytecodeProgram, CompiledModel, Instruction};
use crate::small_signal::{Cut, DirectCascade, DirectInput, DirectProducts, DirectSite};
use crate::vm::{Shared, VmContext, VmError};
use rspice_veriloga_runtime::arithmetic::ScaledValue;
use rspice_veriloga_runtime::{AnalogAnalysisPhase, GeneratedSimulationParameters};
use std::sync::Arc;

impl VerilogADevice {
    /// A shared JIT prelude can visit actions in a different order from
    /// the scalar Jacobians. Identify each input by site and destination.
    pub(super) fn direct_products(
        &self,
        low: Option<usize>,
        mut entry: usize,
        cuts: &[(Cut, f64)],
        count: usize,
    ) -> DirectProducts {
        let mut gains = Vec::new();
        let mut trace = ProductTrace::default();
        let mut terminals = Vec::new();
        let direction = low.map_or(Direction::Unscaled, Direction::Physical);
        let assigned = trace.assignments(&self.model.assignment_steps, direction, &self.context);
        let mut complete = assigned.is_some();
        let slots = assigned.unwrap_or_default();
        for (index, mapped) in self.matrix_indices.jacobian.iter().enumerate() {
            if !self.program_active.get(index).copied().unwrap_or(true) {
                continue;
            }
            let jacobians = &self.model.stamp_programs[index].jacobian_programs;
            for m in mapped {
                if m.row.is_none() || m.col.is_none() {
                    continue;
                }
                let factor = direct_product(
                    &jacobians[m.jacobian_idx].program.instructions,
                    direction,
                    &self.context,
                    &slots,
                    &mut trace,
                    &mut |site, gain| gains.push(DirectInput { entry, site, gain }),
                );
                if let Some(result) = factor {
                    let sign = if self.model.stamp_programs[index].branch_ordinal.is_none() {
                        m.sign * self.context.multiplicity
                    } else {
                        m.sign
                    };
                    terminals.push((entry, result, sign));
                } else {
                    complete = false;
                }
                entry += 1;
            }
        }
        if complete
            && entry == count
            && let Some(products) = trace.resolve(cuts, terminals, count, None)
        {
            return products;
        }
        DirectProducts::Inputs(gains)
    }

    /// AC stimuli and noise have a separate direction per source. Each
    /// injection is already signed and scaled for its destination.
    pub(super) fn source_products(
        &self,
        probe: usize,
        gains: &[(usize, usize, f64)],
        run: &mut crate::small_signal::Run,
    ) -> Option<DirectProducts> {
        let mut trace = ProductTrace::default();
        let direction = Direction::Source(probe);
        let slots = trace.assignments(
            self.model.noise_assignment_replay(),
            direction,
            &self.context,
        )?;
        let mut terminals = Vec::with_capacity(gains.len());
        for (entry, &(source, injection, scale)) in gains.iter().enumerate() {
            let gain = &self
                .model
                .noise_sources
                .get(source)?
                .injections
                .get(injection)?
                .gain_program;
            let result = direct_product(
                &gain.instructions,
                direction,
                &self.context,
                &slots,
                &mut trace,
                &mut |_, _| {},
            );
            if let Some(result) = result {
                terminals.push((entry, result, scale));
            }
        }
        if !trace.lost || terminals.len() != gains.len() {
            return None;
        }
        trace.resolve(
            &run.tape.cuts,
            terminals,
            run.entries.len(),
            Some(&mut run.entries),
        )
    }
}

#[derive(Clone, Copy)]
enum Direction {
    /// A simple weighted charge can have one gain on either side
    /// without the extra probe slots used for stacked gains.
    Unscaled,
    Physical(usize),
    Source(usize),
}

impl Direction {
    fn probe(self) -> Option<usize> {
        match self {
            Self::Unscaled => None,
            Self::Physical(low) => Some(low + 1),
            Self::Source(probe) => Some(probe),
        }
    }
}

#[derive(Default)]
struct ProductTrace {
    stack: Vec<Factor>,
    locals: Vec<Option<Factor>>,
    stages: Vec<Stage>,
    sums: Vec<(Factor, Factor, f64)>,
    lost: bool,
}

impl ProductTrace {
    fn assignments(
        &mut self,
        steps: &[AssignmentStep],
        direction: Direction,
        context: &VmContext,
    ) -> Option<Vec<Option<Factor>>> {
        let mut slots = Vec::new();
        for step in steps {
            let AssignmentStep::Assign(assignment) = step else {
                // An indexed store or a loop can replace an earlier slope.
                return None;
            };
            let value = direct_product(
                &assignment.program.instructions,
                direction,
                context,
                &slots,
                self,
                &mut |_, _| {},
            );
            if value.is_some() && slots.len() <= assignment.var_index {
                slots.resize(assignment.var_index + 1, None);
            }
            if let Some(slot) = slots.get_mut(assignment.var_index) {
                *slot = value;
            }
        }
        Some(slots)
    }

    /// Resolve only sums of independent linear paths ending at the matrix.
    /// A source has no DC counterpart. Its direct gain can be recovered
    /// here, but a physical conductance must retain the same rounding as
    /// the DC Jacobian, even beside a transfer that needs wider products.
    fn resolve(
        &self,
        cuts: &[(Cut, f64)],
        terminals: Vec<(usize, Factor, f64)>,
        count: usize,
        mut sources: Option<&mut [f64]>,
    ) -> Option<DirectProducts> {
        // Independent terms with the same transfer need only one dot
        // product per entry. A nested path still requires the full tape.
        if !self.lost && !cuts.iter().all(|(cut, _)| cut.same_transfer(cuts[0].0)) {
            return None;
        }
        let mut flat = (!self.lost).then(|| vec![0.; count]);
        let mut direct = Vec::new();
        let mut pairs = Vec::new();
        let mut paths = Vec::new();
        let mut pending = Vec::new();
        let mut sites = Vec::new();
        // Reused assignments can describe exponentially many paths. Stay
        // linear in the tape and destinations or retain ordinary probing.
        let mut budget = 4 * (cuts.len() + terminals.len() + self.sums.len());
        let sites_by_slot = cuts
            .iter()
            .enumerate()
            .map(|(i, (cut, _))| Some((cut.site()?, i)))
            .collect::<Option<rustc_hash::FxHashMap<_, _>>>()?;
        for (entry, result, sign) in terminals {
            let mut restore = false;
            // Descend from the destination. A sum forks the path but
            // shares the operators and gains between it and the entry.
            pending.push((result, sign, ScaledValue::new(1.), 0));
            while let Some((term, sign, scale, depth)) = pending.pop() {
                budget = budget.checked_sub(1)?;
                sites.truncate(depth);
                match term {
                    Factor::Slope(value, _) if depth != 0 => {
                        let gain = value.multiply(scale);
                        if !gain.is_finite() {
                            return None;
                        }
                        if !gain.is_zero() {
                            budget = budget.checked_sub(depth)?;
                            paths.push(DirectCascade {
                                entry,
                                sites: sites.iter().rev().copied().collect(),
                                gain,
                                sign,
                            });
                        }
                    }
                    Factor::Slope(value, wide) if sources.is_some() => {
                        direct.push([value.multiply(scale), ScaledValue::new(sign)]);
                        restore |= wide;
                    }
                    Factor::Slope(..) | Factor::Scalar(0.) => {}
                    Factor::Sum(index, weight, wide) => {
                        let (left, right, polarity) = self.sums[index];
                        let scale = scale.multiply(weight);
                        restore |= depth == 0 && wide;
                        pending.push((right, sign * polarity, scale, depth));
                        pending.push((left, sign, scale, depth));
                    }
                    Factor::Action {
                        stage,
                        gain,
                        segment,
                    } if gain.is_finite() => {
                        if gain.is_zero() {
                            continue;
                        }
                        let source = self.stages[stage];
                        let weight = segment.multiply(scale);
                        if flat.is_some() {
                            let Factor::Slope(input, false) = source.input else {
                                return None;
                            };
                            let weight = weight.multiply_binary64(sign);
                            if !weight.is_normal() || !sites_by_slot.contains_key(&source.site) {
                                return None;
                            }
                            pairs.push((input.binary64(), weight));
                        } else {
                            sites.push(*sites_by_slot.get(&source.site)?);
                            pending.push((source.input, sign, weight, sites.len()));
                        }
                    }
                    _ => return None,
                }
            }
            if restore && let Some(entries) = sources.as_deref_mut() {
                entries[entry] =
                    ScaledValue::sum_products_div(direct.iter().copied(), ScaledValue::new(1.))
                        .ok()?
                        .binary64();
            }
            direct.clear();
            if let Some(weights) = &mut flat
                && !pairs.is_empty()
            {
                let value =
                    rspice_veriloga_runtime::arithmetic::sum_products(pairs.iter().copied())
                        .ok()?;
                if !value.is_normal() {
                    // A sweep may still resolve the coefficient at frequency.
                    return None;
                }
                weights[entry] = value;
                pairs.clear();
            }
        }
        if let Some(weights) = flat {
            return Some(DirectProducts::Flat(weights));
        }
        (!paths.is_empty()).then_some(DirectProducts::Cascades(paths))
    }
}

#[derive(Clone, Copy)]
struct Stage {
    site: DirectSite,
    input: Factor,
}

#[derive(Clone, Copy)]
enum Factor {
    Scalar(f64),
    Slope(ScaledValue, bool),
    Action {
        stage: usize,
        gain: ScaledValue,
        segment: ScaledValue,
    },
    Sum(usize, ScaledValue, bool),
    Primal,
    // Keep the stack position of an opaque variable until its consumer
    // can prove it is only a primal argument of a differentiated site.
    Unknown,
}

impl Factor {
    fn sum(left: Self, right: Self, subtract: bool, sums: &mut Vec<(Self, Self, f64)>) -> Self {
        use Factor::*;
        match (left, right) {
            (Scalar(a), Scalar(b)) => Scalar(if subtract { a - b } else { a + b }),
            // Only sums proven to carry a tangent can use its balancing
            // rule. An opaque scalar may have the same authored shape.
            (Unknown | Primal, _) | (_, Unknown | Primal) => Unknown,
            // AD can retain the derivative of a constant in e.g. (1+x)^3.
            // A zero term must leave the tangent visible to range guards.
            (Slope(a, wide), Scalar(0.0)) => Slope(a, wide),
            (Scalar(0.0), Slope(b, wide)) => Slope(if subtract { b.negated() } else { b }, wide),
            (Slope(a, aw), Slope(b, bw)) => {
                let gain = a.plus(if subtract { b.negated() } else { b });
                Slope(gain, aw || bw || !gain.is_regular())
            }
            _ => {
                let index = sums.len();
                sums.push((left, right, if subtract { -1. } else { 1. }));
                Sum(index, ScaledValue::new(1.), false)
            }
        }
    }

    fn scaled(self, x: f64, divide: bool, lost: &mut bool) -> Option<Self> {
        let factor = ScaledValue::new(x);
        let scale = |gain: ScaledValue| {
            if divide {
                gain.divide(factor)
            } else {
                gain.multiply(factor)
            }
        };
        match self {
            Self::Slope(gain, wide) => {
                let gain = scale(gain);
                Some(Self::Slope(gain, wide || !gain.is_regular()))
            }
            Self::Action {
                stage,
                gain,
                segment,
            } => {
                let gain = scale(gain);
                let segment = scale(segment);
                *lost |= !segment.is_regular() || !gain.is_regular();
                Some(Self::Action {
                    stage,
                    gain,
                    segment,
                })
            }
            Self::Primal | Self::Unknown => Some(self),
            Self::Scalar(v) => Some(Self::Scalar(if divide { v / x } else { v * x })),
            Self::Sum(index, gain, wide) => {
                let gain = scale(gain);
                let wide = wide || !gain.is_regular();
                *lost |= wide;
                Some(Self::Sum(index, gain, wide))
            }
        }
    }

    fn slope_product(self, other: Self) -> Option<([ScaledValue; 2], bool)> {
        match (self, other) {
            (Self::Slope(value, wide), Self::Scalar(gain))
            | (Self::Scalar(gain), Self::Slope(value, wide)) => {
                Some(([value, ScaledValue::new(gain)], wide))
            }
            _ => None,
        }
    }

    fn product(left: Self, right: Self, lost: &mut bool) -> Option<Self> {
        match (left, right) {
            (Self::Scalar(x), value) | (value, Self::Scalar(x)) => value.scaled(x, false, lost),
            _ => None,
        }
    }
}

/// Evaluate the scalar factors of a nonlinear slope at the operating
/// point. Recovering a filter output must leave its history intact.
fn transfer_bias(op: &Instruction, args: &[Factor], context: &VmContext) -> Option<f64> {
    use Factor::Scalar;
    use Instruction::*;

    if !matches!(context.analysis_type, 1 | 3)
        || context.analysis_phase.is_equilibrium()
        || !context.evaluation_mode.dynamic_operators_enabled()
        || context.samples_landing()
    {
        return None;
    }
    let value = match (op, args) {
        (DdtState(_), _) => 0.,
        (IdtState(_), [_, Scalar(ic)]) => *ic,
        (AbsDelayState(_), [Scalar(input), _]) | (AbsDelayStateMax(_), [Scalar(input), _, _]) => {
            *input
        }
        (LaplaceState(site), [Scalar(input)]) => {
            context.laplace_filters.get(*site)?.dc_output(*input).ok()?
        }
        (ZiState(layout), [.., Scalar(input), _]) => {
            let filter = context.zi_filters.get(layout.filter_id)?;
            if !filter.definition_is_frozen() {
                return None;
            }
            // The DC Jacobian and output use the same coefficient ratio.
            // Rounding H(1) before the multiplication could lose range.
            filter
                .eval_derivative(*input, context.time, false, 0.)
                .ok()?
        }
        _ => return None,
    };
    value.is_finite().then_some(value)
}

/// Follow products of a single solver direction and scalar factors up to
/// their final sums. Keep the authored rounding of a scalar subexpression
/// such as (a*b)*V. An unknown operation discards the known stack suffix.
fn direct_product(
    mut ops: &[Instruction],
    direction: Direction,
    context: &VmContext,
    slots: &[Option<Factor>],
    trace: &mut ProductTrace,
    emit: &mut dyn FnMut(DirectSite, ScaledValue),
) -> Option<Factor> {
    use Factor::*;
    use Instruction::*;
    let ProductTrace {
        stack,
        locals,
        stages,
        sums,
        lost,
    } = trace;
    stack.clear();
    locals.clear();
    let length = ops.len();
    while let [op, rest @ ..] = ops {
        // (1 - probe) + low or its exact half when a gain has been
        // split around the sum.
        if let [PushConst(1.), PushVariable(probe), Sub, tail @ ..] = ops
            && Some(*probe) == direction.probe()
        {
            let Direction::Physical(low) = direction else {
                stack.push(Slope(ScaledValue::new(1.), false));
                ops = tail;
                continue;
            };
            let (unit, remaining) = match tail {
                [PushVariable(l), Add, r @ ..] if *l == low => (1., r),
                [
                    PushConst(1.),
                    PushVariable(l),
                    PushConst(1.),
                    PushConst(2.),
                    SumProductsDiv(2),
                    r @ ..,
                ] if *l == low => (0.5, r),
                _ => return None,
            };
            stack.push(Slope(ScaledValue::new(unit), false));
            ops = remaining;
            continue;
        }
        ops = rest;
        let result = match *op {
            // Differentiation inserts lazy range guards. Follow only
            // decisions fixed at bias. A loop or a transfer-dependent
            // test needs the original program and its ordinary probes.
            JumpBack(_) => return None,
            // A local is a copy of the symbolic factor, including its
            // unrounded exponent and path through any transfer. Never
            // substitute the scalar value from a particular probe.
            StoreLocal(slot) => {
                if slot >= length {
                    return None;
                }
                if locals.len() <= slot {
                    locals.resize(slot + 1, None);
                }
                locals[slot] = stack.pop();
                continue;
            }
            LoadLocal(slot) => locals.get(slot).copied().flatten(),
            Jump(skip) => {
                ops = rest.get(skip..)?;
                continue;
            }
            JumpIfFalse(skip) => {
                let Scalar(condition) = stack.pop()? else {
                    return None;
                };
                if condition == 0. {
                    ops = rest.get(skip..)?;
                }
                continue;
            }
            IfElse => {
                let no = stack.pop()?;
                let yes = stack.pop()?;
                let Scalar(condition) = stack.pop()? else {
                    return None;
                };
                Some(if condition == 0. { no } else { yes })
            }
            PushConst(v) => Some(Scalar(v)),
            // A change of bias starts a fresh trace. These loads are
            // fixed for this measurement, including all probe replays.
            PushTemperature => Some(Scalar(context.temperature)),
            PushTime => Some(Scalar(context.time)),
            PushVt => Some(Scalar(context.vt())),
            PushVtPerKelvin => Some(Scalar(context.thermal_voltage_per_kelvin)),
            PushMfactor => Some(Scalar(context.multiplicity)),
            PushPortConnected(port) => Some(Scalar(f64::from(context.port_connected(port)))),
            PushSimParamValue(key) => context.simparam(key).ok().map(Scalar),
            PushSimParamPresent(key) => Some(Scalar(f64::from(
                context.simulation_parameters.get_parameter(key).is_some(),
            ))),
            Analysis(query) => {
                let bit = 1_u32.checked_shl(u32::from(query)).unwrap_or(0);
                Some(Scalar(f64::from(context.analysis_query_mask() & bit != 0)))
            }
            PushParam(i) => context.parameters.get(i).copied().map(Scalar),
            PushParamGiven(i) => context
                .param_given
                .get(i)
                .map(|&given| Scalar(f64::from(given != 0))),
            ArrayIndex { lower, len } => {
                let Scalar(raw) = stack.pop()? else {
                    return None;
                };
                let offset =
                    crate::array_index::checked_array_slot(raw, 0, len as usize, lower).ok()?;
                Some(Scalar(offset as f64))
            }
            PushVariable(_) | PushVariableDyn(_) => {
                // A bias-fixed index selects the same symbolic variable
                // on each probe. A tangent or a transfer cannot select it.
                let i = match op {
                    PushVariable(i) => *i,
                    PushVariableDyn(read) => {
                        let Scalar(raw) = stack.pop()? else {
                            return None;
                        };
                        crate::array_index::checked_array_slot(raw, read.base, read.len, read.lower)
                            .ok()?
                    }
                    _ => unreachable!(),
                };
                let value = slots.get(i).copied().flatten();
                if let Some(Action { stage, .. }) = value
                    && let Slope(input, true) = stages[stage].input
                    && !input.is_zero()
                {
                    emit(stages[stage].site, input);
                }
                Some(value.unwrap_or(Unknown))
            }
            // A bias read is a scalar in a differentiated program. The
            // solver direction is the separate probe expression above.
            PushVoltage(p, n) => context.try_voltage(p, n).ok().map(Scalar),
            PushCurrent(p, n) => context.try_current(p, n).ok().map(Scalar),
            PushBranchCurrent(i) => context.branch_current_values.get(i).copied().map(Scalar),
            PushInternalVoltage(i) => context.internal_voltages.get(i).copied().map(Scalar),
            DdtState(_) | IdtState(_) | LaplaceState(_) | ZiState(_) | AbsDelayState(_)
            | AbsDelayStateMax(_) => {
                let count = match *op {
                    ZiState(ref layout) => layout.checked_operand_count()?,
                    IdtState(_) | AbsDelayState(_) => 2,
                    AbsDelayStateMax(_) => 3,
                    _ => 1,
                };
                let start = stack.len().saturating_sub(count);
                let bias = transfer_bias(op, &stack[start..], context);
                stack.truncate(start);
                Some(bias.map_or(Primal, Scalar))
            }
            Add | Sub if stack.len() >= 2 => {
                let right = stack.pop()?;
                let left = stack.pop()?;
                Some(Factor::sum(left, right, matches!(op, Sub), sums))
            }
            Neg => match stack.pop() {
                Some(Scalar(x)) => Some(Scalar(-x)),
                Some(a) => a.scaled(-1., false, lost),
                _ => None,
            },
            Mul | Div => match (stack.pop(), stack.pop()) {
                (Some(Scalar(x)), Some(left)) if matches!(op, Div) => left.scaled(x, true, lost),
                (Some(right), Some(left)) if matches!(op, Mul) => {
                    Factor::product(left, right, lost)
                }
                _ => None,
            },
            // A product-rule tangent can sit beside, or feed, a
            // transfer. Do not discard the other stack entries when
            // the two terms have known bias multipliers.
            SumProductsDiv(1) if stack.len() >= 3 => {
                let divisor = stack.pop()?;
                let right = stack.pop()?;
                let left = stack.pop()?;
                match (left, right, divisor) {
                    (Scalar(a), Scalar(b), Scalar(d)) => Some(Scalar(
                        rspice_veriloga_runtime::arithmetic::sum_products_div(&[[a, b]], d),
                    )),
                    (a, b, Scalar(d)) if d.is_finite() && d != 0. => {
                        Factor::product(a, b, lost)?.scaled(d, true, lost)
                    }
                    _ => None,
                }
            }
            SumProductsDiv(2) if stack.len() >= 5 => {
                let i = stack.len() - 5;
                let live = match stack[i..] {
                    [Scalar(a), Scalar(b), Scalar(c), Scalar(d), Scalar(div)] => Some(Scalar(
                        rspice_veriloga_runtime::arithmetic::sum_products_div(
                            &[[a, b], [c, d]],
                            div,
                        ),
                    )),
                    [Scalar(0.), Primal | Scalar(_), a, b, Scalar(1.)]
                    | [a, b, Scalar(0.), Primal | Scalar(_), Scalar(1.)] => {
                        Factor::product(a, b, lost)
                    }
                    [a, b, c, d, Scalar(div)] if div.is_finite() && div != 0. => {
                        if let Some((left, lw)) = a.slope_product(b)
                            && let Some((right, rw)) = c.slope_product(d)
                        {
                            let value = ScaledValue::sum_products_div(
                                [left, right].into_iter(),
                                ScaledValue::new(div),
                            )
                            .ok()?;
                            Some(Slope(value, lw || rw || !value.is_regular()))
                        } else {
                            let left = Factor::product(a, b, lost);
                            let right = Factor::product(c, d, lost);
                            left.zip(right).and_then(|(l, r)| {
                                Factor::sum(l, r, false, sums).scaled(div, true, lost)
                            })
                        }
                    }
                    _ => None,
                };
                stack.truncate(i);
                live
            }
            DdtDerivativeState(_)
            | IdtDerivativeState(_)
            | LaplaceStateDerivative(_)
            | ZiStateDerivative(_)
            | AbsDelayStateDerivative(_)
            | AbsDelayStateDerivativeMax(_) => {
                // The derivative input in postfix order can be preceded
                // and followed by different numbers of primal operands.
                let (site, preceding, following) = match *op {
                    DdtDerivativeState(k) => ((State::Ddt, k), 1, 0),
                    IdtDerivativeState(k) => ((State::Idt, k), 1, 1),
                    LaplaceStateDerivative(k) => ((State::Laplace, k), 0, 0),
                    ZiStateDerivative(ref layout) => (
                        (State::Zi, layout.filter_id),
                        layout.checked_operand_count()?.checked_sub(2)?,
                        1,
                    ),
                    AbsDelayStateDerivative(k) => ((State::Absdelay, k), 1, 2),
                    AbsDelayStateDerivativeMax(k) => ((State::Absdelay, k), 1, 3),
                    _ => unreachable!(),
                };
                stack.truncate(stack.len().saturating_sub(following));
                let value = match stack.pop() {
                    // With no injected probe the ordinary derivative itself
                    // is the input. Only a proven scalar may replace it.
                    Some(Scalar(x))
                        if matches!(direction, Direction::Unscaled) && x.is_finite() =>
                    {
                        Some(Slope(ScaledValue::new(x), false))
                    }
                    other => other,
                };
                stack.truncate(stack.len().saturating_sub(preceding));
                let gain = match value {
                    Some(Scalar(0.)) => {
                        stack.push(Slope(ScaledValue::new(0.), false));
                        continue;
                    }
                    Some(Slope(gain, wide)) if gain.is_finite() => {
                        let wide = wide && !gain.is_zero();
                        if wide {
                            emit(site, gain);
                        }
                        *lost |= wide;
                        gain
                    }
                    Some(Action { gain, .. } | Sum(_, gain, _)) => gain,
                    _ => {
                        stack.clear();
                        continue;
                    }
                };
                let stage = stages.len();
                stages.push(Stage {
                    site,
                    input: value?,
                });
                Some(Action {
                    stage,
                    gain,
                    segment: ScaledValue::new(1.),
                })
            }
            // The tanh derivative divides and multiplies by the same
            // frozen sqrt(max(abs(tangent), 1)). With scaled products
            // the balancing factor can be one even across a transfer.
            Abs if matches!(ops, [PushConst(1.), Max, Sqrt, ..])
                && matches!(stack.last(), Some(Action { .. } | Sum(..) | Slope(_, true))) =>
            {
                stack.pop();
                ops = &ops[3..];
                Some(Scalar(1.))
            }
            // Fold only proven scalar operands, with the same operations
            // as JIT constant folding. Never use a dynamic sample as a gain.
            Abs | Sqrt | Not => match stack.pop() {
                Some(Scalar(v)) => Some(Scalar(match op {
                    Abs => v.abs(),
                    Sqrt => v.sqrt(),
                    _ => f64::from(v == 0.),
                })),
                // The normalization of a product or hyperbolic
                // derivative uses the magnitude of the input tangent.
                Some(Slope(v, false)) if matches!(op, Abs) => Some(Scalar(v.binary64().abs())),
                _ => None,
            },
            IntegerArithmetic(_) | Shl | Shr | BitAnd | BitOr | BitXor => {
                use crate::integer_runtime::{IntegerBinaryOperation as Op, integer_binary};
                let (Scalar(b), Scalar(a)) = (stack.pop()?, stack.pop()?) else {
                    return None;
                };
                let operation = match *op {
                    IntegerArithmetic(operation) => Op::Arithmetic(operation),
                    Shl => Op::Shl,
                    Shr => Op::Shr,
                    BitAnd => Op::BitAnd,
                    BitOr => Op::BitOr,
                    BitXor => Op::BitXor,
                    _ => unreachable!(),
                };
                integer_binary(operation, a, b).ok().map(Scalar)
            }
            Min | Max | Gt | Lt | Ge | Le | Eq | Ne | And | Or => {
                let (Scalar(b), Scalar(a)) = (stack.pop()?, stack.pop()?) else {
                    return None;
                };
                Some(Scalar(match op {
                    Min => rspice_veriloga_runtime::rspice_min(a, b),
                    Max => rspice_veriloga_runtime::rspice_max(a, b),
                    Gt => f64::from(a > b),
                    Lt => f64::from(a < b),
                    Ge => f64::from(a >= b),
                    Le => f64::from(a <= b),
                    Eq => f64::from(a == b),
                    Ne => f64::from(a != b),
                    And => f64::from(a != 0. && b != 0.),
                    Or => f64::from(a != 0. || b != 0.),
                    _ => unreachable!(),
                }))
            }
            _ => {
                if let Some(op) = unary_math_op(op)
                    && let Some(Scalar(v)) = stack.pop()
                {
                    Some(Scalar(constant_unary_math(op, v)))
                } else if let Some(op) = binary_math_op(op)
                    && let (Some(Scalar(b)), Some(Scalar(a))) = (stack.pop(), stack.pop())
                {
                    Some(Scalar(constant_binary_math(op, a, b)))
                } else {
                    None
                }
            }
        };
        if let Some(factor) = result {
            // Unlike physical directions, a source has no low part for
            // replay. Recover even a loss before the first operator.
            *lost |= matches!(direction, Direction::Source(_)) && matches!(factor, Slope(_, true));
            stack.push(factor);
        } else {
            stack.clear();
        }
    }
    // Keep exact scalar assignments, including the zero primal of a
    // noise source. Negated gains can leave that primal in a product
    // with a zero tangent. The resolver rejects nonzero scalar outputs.
    stack.pop()
}

/// What the proof that a module's equations are linear in its unknowns found
/// their coefficients and sources to depend on besides what the instance is
/// set to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinearEquations {
    /// A `ddt` or `idt`: they are those of one step, its rule and its history.
    pub integrates: bool,
    /// `$abstime`: they are those of one time point.
    pub reads_time: bool,
    /// Some variable of the module follows an unknown, so an instance holds
    /// its value only where it was evaluated.
    pub variable_follows_unknown: bool,
}

/// How a value depends on the unknowns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Order {
    /// Not at all.
    Fixed,
    /// As a sum of unknowns times fixed values, and a fixed value.
    Linear,
}

/// The proof, by the instructions known to keep a value linear. Any other
/// instruction on a value that follows an unknown ends it, as does a choice
/// or a loop that depends on one.
struct Proof {
    variables: Vec<Order>,
    integrates: bool,
    reads_time: bool,
}

impl LinearEquations {
    pub(super) fn prove(model: &CompiledModel, facts: &ModelFacts) -> Option<Self> {
        if !facts.plain_evaluation(model) || model.row_charges.is_some() {
            return None;
        }
        let mut proof = Proof {
            variables: vec![Order::Fixed; model.num_variables.max(model.variable_names.len())],
            integrates: false,
            reads_time: false,
        };
        proof.steps(&model.assignment_steps)?;
        for stamp in &model.stamp_programs {
            if let Some(condition) = &stamp.static_condition {
                proof.fixed(condition)?;
            }
            proof.order(&stamp.value_program)?;
            for derivative in &stamp.jacobian_programs {
                proof.fixed(&derivative.program)?;
            }
        }
        Some(Self {
            integrates: proof.integrates,
            reads_time: proof.reads_time,
            variable_follows_unknown: proof.variables.contains(&Order::Linear),
        })
    }
}

/// The stack of a point two ways may reach; `None` for a way that does not.
fn meet(one: Option<Vec<Order>>, other: Option<Vec<Order>>) -> Option<Vec<Order>> {
    match (one, other) {
        (Some(one), Some(other)) => (one.len() == other.len()).then(|| {
            std::iter::zip(one, other)
                .map(|(one, other)| one.max(other))
                .collect()
        }),
        (one, other) => one.or(other),
    }
}

impl Proof {
    fn steps(&mut self, steps: &[AssignmentStep]) -> Option<()> {
        for step in steps {
            match step {
                // Runs before the analysis, on no unknown.
                AssignmentStep::Initialization { .. } => {}
                AssignmentStep::Task(_) => return None,
                AssignmentStep::Assign(assignment) => {
                    if assignment.occurrence_source.is_some() {
                        return None;
                    }
                    let order = self.order(&assignment.program)?;
                    *self.variables.get_mut(assignment.var_index)? = order;
                }
                // What such an assignment may leave as it was keeps its order.
                AssignmentStep::AssignIndexed { index, value, .. } => {
                    self.fixed(index)?;
                    self.fixed(value)?;
                }
                AssignmentStep::Loop { condition, body } => {
                    self.fixed(condition)?;
                    self.fixed_steps(body)?;
                }
            }
        }
        Some(())
    }

    /// The body of a loop, which may run any number of times: every value in
    /// it is fixed, and a variable it assigns keeps the order it had.
    fn fixed_steps(&mut self, steps: &[AssignmentStep]) -> Option<()> {
        for step in steps {
            match step {
                AssignmentStep::Initialization { .. } => {}
                AssignmentStep::Task(_) => return None,
                AssignmentStep::Assign(assignment) => {
                    if assignment.occurrence_source.is_some() {
                        return None;
                    }
                    self.fixed(&assignment.program)?;
                }
                AssignmentStep::AssignIndexed { index, value, .. } => {
                    self.fixed(index)?;
                    self.fixed(value)?;
                }
                AssignmentStep::Loop { condition, body } => {
                    self.fixed(condition)?;
                    self.fixed_steps(body)?;
                }
            }
        }
        Some(())
    }

    fn fixed(&mut self, program: &BytecodeProgram) -> Option<()> {
        (self.order(program)? == Order::Fixed).then_some(())
    }

    fn order(&mut self, program: &BytecodeProgram) -> Option<Order> {
        for instruction in &program.instructions {
            self.integrates |= matches!(
                instruction,
                Instruction::DdtState(_)
                    | Instruction::DdtDerivativeState(_)
                    | Instruction::RowIntegratedDdt
                    | Instruction::RowIntegratedDdtDerivative
                    | Instruction::IdtState(_)
                    | Instruction::IdtDerivativeState(_)
                    | Instruction::IdtJacobian
            );
            self.reads_time |= matches!(instruction, Instruction::PushTime);
        }
        // The same fixed values give the same fixed value on every path.
        if !program
            .instructions
            .iter()
            .any(|instruction| self.follows_an_unknown(instruction))
        {
            return Some(Order::Fixed);
        }
        // What reaches each instruction by the jumps to it, all forward, and
        // by the one before it, unless that is a jump.
        let mut arriving: Vec<Option<Vec<Order>>> = vec![None; program.instructions.len() + 1];
        let mut falling: Option<Vec<Order>> = Some(Vec::new());
        for (at, instruction) in program.instructions.iter().enumerate() {
            let mut stack = meet(falling.take(), arriving[at].take())?;
            let order = match instruction {
                Instruction::JumpIfFalse(skip) => {
                    if stack.pop()? == Order::Linear {
                        return None;
                    }
                    let target = arriving.get_mut(at + 1 + skip)?;
                    *target = Some(meet(target.take(), Some(stack.clone()))?);
                    falling = Some(stack);
                    continue;
                }
                Instruction::Jump(skip) => {
                    let target = arriving.get_mut(at + 1 + skip)?;
                    *target = Some(meet(target.take(), Some(stack))?);
                    continue;
                }
                Instruction::PushConst(_)
                | Instruction::PushParam(_)
                | Instruction::PushParamGiven(_)
                | Instruction::PushTemperature
                | Instruction::PushVt
                | Instruction::PushVtPerKelvin
                | Instruction::PushTime
                | Instruction::PushMfactor
                | Instruction::PushSimParamValue(_)
                | Instruction::PushSimParamPresent(_)
                | Instruction::PushPortConnected(_)
                | Instruction::Analysis(_) => Order::Fixed,
                Instruction::PushVoltage(..)
                | Instruction::PushInternalVoltage(_)
                | Instruction::PushBranchCurrent(_) => Order::Linear,
                Instruction::PushVariable(variable) => *self.variables.get(*variable)?,
                Instruction::Add | Instruction::Sub => stack.pop()?.max(stack.pop()?),
                Instruction::Neg | Instruction::DdtState(_) => stack.pop()?,
                Instruction::Mul => match (stack.pop()?, stack.pop()?) {
                    (Order::Linear, Order::Linear) => return None,
                    (right, left) => right.max(left),
                },
                Instruction::Div => match (stack.pop()?, stack.pop()?) {
                    (Order::Linear, _) => return None,
                    (Order::Fixed, dividend) => dividend,
                },
                Instruction::IfElse => {
                    let (otherwise, then) = (stack.pop()?, stack.pop()?);
                    if stack.pop()? == Order::Linear {
                        return None;
                    }
                    then.max(otherwise)
                }
                // A noise source is zero in every equation a stamp is made of.
                Instruction::WhiteNoise => {
                    stack.pop()?;
                    Order::Fixed
                }
                Instruction::FlickerNoise => {
                    stack.pop()?;
                    stack.pop()?;
                    Order::Fixed
                }
                Instruction::Gt
                | Instruction::Lt
                | Instruction::Ge
                | Instruction::Le
                | Instruction::Eq
                | Instruction::Ne
                | Instruction::And
                | Instruction::Or
                | Instruction::Pow
                | Instruction::FnPow
                | Instruction::Min
                | Instruction::Max => match (stack.pop()?, stack.pop()?) {
                    (Order::Fixed, Order::Fixed) => Order::Fixed,
                    _ => return None,
                },
                Instruction::Not
                | Instruction::Abs
                | Instruction::Sqrt
                | Instruction::Exp
                | Instruction::Log => match stack.pop()? {
                    Order::Fixed => Order::Fixed,
                    Order::Linear => return None,
                },
                _ => return None,
            };
            stack.push(order);
            falling = Some(stack);
        }
        match meet(falling, arriving.pop()?)?.as_slice() {
            [order] => Some(*order),
            _ => None,
        }
    }

    fn follows_an_unknown(&self, instruction: &Instruction) -> bool {
        let any = |base: usize, len: usize| {
            self.variables
                .get(base..base + len)
                .is_none_or(|run| run.contains(&Order::Linear))
        };
        match *instruction {
            Instruction::PushVoltage(..)
            | Instruction::PushInternalVoltage(_)
            | Instruction::PushBranchCurrent(_)
            | Instruction::PushCurrent(..) => true,
            Instruction::PushVariable(variable) => any(variable, 1),
            _ => instruction
                .dynamic_read()
                .is_some_and(|(base, len, _)| any(base, len)),
        }
    }
}

/// Everything the stamp of a linear module that integrates nothing is made
/// from. The stamp stands exactly as long as this does.
///
/// The proof admits no instruction that reads anything else, so a new source
/// of a fixed value has to be admitted there and held here together:
///
/// - `parameters`, `param_given`: a `.step`, a sweep over a parameter, a Monte
///   Carlo draw, `.alter` and an instance's own bindings all write them. The
///   hold on each allocation makes the writer take one of its own, so the same
///   address is the same content.
/// - `temperature` and `thermal_voltage_per_kelvin`: `.temp`, a temperature
///   sweep, an instance's `dtemp`, and the dialect's constants.
/// - `simulation_parameters`: every `$simparam`, among them `gmin`, the scale
///   of the sources under source stepping, and the step's own.
/// - `analysis`, `phase`, `initial_step`, `final_step`: what `analysis()`
///   answers. Only a transient step's stamp is kept, so the operating point
///   and the small-signal, noise, harmonic-balance and other static
///   evaluations are never answered from here.
/// - `multiplicity`: `$mfactor`, and the scale of every current entry.
/// - `port_connected`, `tables`: `$port_connected` and `$table_model`.
/// - `program_active`, `branch_active`, `places`: which contributions stand
///   and where their entries go, for an instance rebuilt or connected anew.
///
/// The time is not here because a module that reads `$abstime` is never kept.
/// Nor are the step's length, its rule, its order and the accepted history: a
/// module with a `ddt` or an `idt`, which alone reads them, is never kept, so
/// an order trial, a rejected step, the step after a breakpoint and a resumed
/// run evaluate it as they always have. And nothing here is for a checkpoint
/// to carry: a resumed run evaluates every kept stamp once more, from the same
/// inputs to the same bits.
#[derive(Debug, Clone)]
pub struct FixedStampInputs {
    parameters: Shared<Vec<f64>>,
    param_given: Shared<Vec<u8>>,
    temperature: u64,
    thermal_voltage_per_kelvin: u64,
    simulation_parameters: GeneratedSimulationParameters,
    analysis: u8,
    phase: AnalogAnalysisPhase,
    initial_step: bool,
    final_step: bool,
    multiplicity: u64,
    port_connected: Shared<Vec<u8>>,
    tables: Shared<Vec<crate::codegen::LookupTable>>,
    program_active: Shared<Vec<bool>>,
    branch_active: Shared<Vec<bool>>,
    places: Arc<super::MatrixIndices>,
}

impl VerilogADevice {
    /// What the module's equations depend on besides the unknowns, where they
    /// are proven linear in those.
    pub fn linear_equations(&self) -> Option<LinearEquations> {
        self.facts.linear_equations(&self.model)
    }

    /// Whether a time step stamps this instance with what
    /// [`Self::try_fixed_stamp`] finds, wherever it is stamped, while
    /// [`FixedStampInputs`] stand.
    ///
    /// A module one of whose variables follows an unknown is evaluated
    /// instead: a reader of the variable expects it as it is at the solution.
    pub fn stamp_is_fixed(&self) -> bool {
        self.takes_time_step()
            && self.linear_equations().is_some_and(|found| {
                !found.integrates && !found.reads_time && !found.variable_follows_unknown
            })
            && !self.facts.has_initialization
            && !self.context.records_tasks()
            && self.context.periodic_frame.is_none()
            && self.context.small_signal_tape.is_none()
    }

    /// The matrix entries and sources of this instance, whose
    /// [`Self::stamp_is_fixed`], from one evaluation where every unknown is
    /// zero. `zero` is a solution of zeros.
    ///
    /// The instance itself is evaluated, so its variables hold what they do at
    /// every point of the step.
    pub fn try_fixed_stamp(
        &mut self,
        zero: &[f64],
        matrix_add: impl FnMut(usize, usize, f64),
        rhs_add: impl FnMut(usize, f64),
    ) -> Result<(), VmError> {
        self.try_stamp_with_mode(
            zero,
            matrix_add,
            rhs_add,
            crate::vm::VerilogAEvaluationMode::NewtonLimited,
        )
    }

    /// Recover a fixed, single physical flow from its cached affine row.
    /// The published coefficients already include multiplicity. Multiple
    /// contributions can cancel, so only replay a known single source here.
    #[doc(hidden)]
    pub fn observe_fixed_flow(
        &self,
        point: &[f64],
        matrix: &[(usize, usize, f64)],
        sources: &[(usize, f64)],
        visit: &mut dyn FnMut(usize, f64),
    ) -> bool {
        if self.model.stamp_programs.len() != 1
            || !self.model.branch_sources.is_empty()
            || !self.model.internal_state_nodes.is_empty()
        {
            return false;
        }
        let Some(&(row, source)) = sources.first() else {
            return true;
        };
        if matches!(sources, [left,right] if left.0 == right.0) {
            return true;
        }
        let mut value = -source;
        for &(r, column, derivative) in matrix {
            if r == row {
                let Some(&x) = point.get(column) else {
                    return false;
                };
                value = derivative.mul_add(x, value);
            }
        }
        if !value.is_finite() {
            return false;
        }
        for &(endpoint, _) in sources {
            visit(endpoint + 1, value.abs());
        }
        true
    }

    pub fn fixed_stamp_inputs(&self) -> FixedStampInputs {
        let context = &self.context;
        FixedStampInputs {
            parameters: context.parameters.clone(),
            param_given: context.param_given.clone(),
            temperature: context.temperature.to_bits(),
            thermal_voltage_per_kelvin: context.thermal_voltage_per_kelvin.to_bits(),
            simulation_parameters: context.simulation_parameters,
            analysis: context.analysis_type,
            phase: context.analysis_phase,
            initial_step: context.analysis_initial_step,
            final_step: context.analysis_final_step,
            multiplicity: context.multiplicity.to_bits(),
            port_connected: context.port_connected.clone(),
            tables: context.lookup_tables.clone(),
            program_active: self.program_active.clone(),
            branch_active: self.branch_active.clone(),
            places: self.matrix_indices.clone(),
        }
    }

    /// Whether this instance's stamp is still the one made from `inputs`.
    pub fn stands_on(&self, inputs: &FixedStampInputs) -> bool {
        let context = &self.context;
        let FixedStampInputs {
            parameters,
            param_given,
            temperature,
            thermal_voltage_per_kelvin,
            simulation_parameters,
            analysis,
            phase,
            initial_step,
            final_step,
            multiplicity,
            port_connected,
            tables,
            program_active,
            branch_active,
            places,
        } = inputs;
        context.parameters.is_held_by(parameters)
            && context.param_given.is_held_by(param_given)
            && context.temperature.to_bits() == *temperature
            && context.thermal_voltage_per_kelvin.to_bits() == *thermal_voltage_per_kelvin
            && context.analysis_type == *analysis
            && context.analysis_phase == *phase
            && context.analysis_initial_step == *initial_step
            && context.analysis_final_step == *final_step
            && context.multiplicity.to_bits() == *multiplicity
            && context.port_connected.is_held_by(port_connected)
            && context.lookup_tables.is_held_by(tables)
            && self.program_active.is_held_by(program_active)
            && self.branch_active.is_held_by(branch_active)
            && Arc::ptr_eq(&self.matrix_indices, places)
            && context.simulation_parameters == *simulation_parameters
    }

    /// What an evaluation at `solution` stamps otherwise than the entries
    /// `matrix` and `sources` kept from [`Self::try_fixed_stamp`]: any other
    /// coefficient, a source further off than the rounding of the currents it
    /// is the difference of, or another value of a variable. `None` as well
    /// where the instance has no value there.
    #[cfg(debug_assertions)]
    pub fn fixed_stamp_disagreement(
        &self,
        solution: &[f64],
        matrix: &[(usize, usize, f64)],
        sources: &[(usize, f64)],
    ) -> Option<String> {
        let (mut entries, mut values) = (Vec::new(), Vec::new());
        let mut evaluated = self.clone();
        evaluated
            .try_stamp_with_mode(
                solution,
                |row, column, value| entries.push((row, column, value)),
                |row, value| values.push((row, value)),
                crate::vm::VerilogAEvaluationMode::NewtonLimited,
            )
            .ok()?;
        let same_variables =
            std::iter::zip(&*evaluated.context.variables, &*self.context.variables)
                .all(|(evaluated, kept)| evaluated.to_bits() == kept.to_bits());
        let coefficients = |entries: &[(usize, usize, f64)]| {
            entries
                .iter()
                .map(|&(row, column, value)| (row, column, value.to_bits()))
                .collect::<Vec<_>>()
        };
        let same_sources = values.len() == sources.len()
            && values
                .iter()
                .zip(sources)
                .all(|(&(row, evaluated), &(kept_row, kept))| {
                    let terms = entries
                        .iter()
                        .filter(|entry| entry.0 == row)
                        .map(|&(_, column, value)| (value * solution[column]).abs())
                        .sum::<f64>();
                    let rounding = 16.0 * f64::EPSILON * (terms + kept.abs());
                    row == kept_row && (evaluated - kept).abs() <= rounding
                });
        let stands =
            coefficients(&entries) == coefficients(matrix) && same_sources && same_variables;
        (!stands).then(|| {
            format!(
                "evaluated {entries:?} and {values:?}, kept {matrix:?} and {sources:?}, at {solution:?}"
            )
        })
    }
}

/// Per-entry proof for mixed nonlinear models. An entry may be reused only
/// when *every* instruction in its own backend is a pure function of the
/// inputs held by `JacobianCache`. In particular no state operator, time,
/// variable, prelude slot or unknown is an admissible input, even in a branch
/// or a product that appears to cancel. Nothing runs ahead of its guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Coefficient {
    Dynamic,
    Zero,
    Fixed(usize),
}

/// The model owns these two maps, including the allocation of cache slots.
/// Empty maps leave all entries dynamic. Only nonzero fixed entries need
/// per-instance storage.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct JacobianDependencies {
    resistive: Vec<Vec<Coefficient>>,
    reactive: Vec<Vec<Coefficient>>,
    slots: usize,
}

impl JacobianDependencies {
    fn classify<T>(
        rows: impl Iterator<Item = impl Iterator<Item = T>>,
        slots: &mut usize,
        classify: impl Fn(T) -> Coefficient,
    ) -> Vec<Vec<Coefficient>> {
        let mut any = false;
        let rows: Vec<_> = rows
            .map(|entries| {
                entries
                    .map(|entry| {
                        let coefficient = classify(entry);
                        any |= coefficient != Coefficient::Dynamic;
                        if matches!(coefficient, Coefficient::Fixed(_)) {
                            let slot = *slots;
                            *slots += 1;
                            Coefficient::Fixed(slot)
                        } else {
                            coefficient
                        }
                    })
                    .collect()
            })
            .collect();
        if any { rows } else { Vec::new() }
    }

    #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
    pub(super) fn for_vm(model: &CompiledModel) -> Self {
        fn classify(entry: &crate::codegen::JacobianEntry) -> Coefficient {
            let code = &entry.program.instructions;
            if matches!(code.as_slice(), [Instruction::PushConst(v)] if v.to_bits()==0) {
                return Coefficient::Zero;
            }
            if code.iter().all(|op| {
                super::pure_parameter_arity(op).is_some()
                    || matches!(
                        op,
                        Instruction::PushVt
                            | Instruction::PushVtPerKelvin
                            | Instruction::PushTemperature
                            | Instruction::Analysis(_)
                            | Instruction::Jump(_)
                            | Instruction::JumpIfFalse(_)
                    )
            }) {
                Coefficient::Fixed(0)
            } else {
                Coefficient::Dynamic
            }
        }
        let mut slots = 0;
        let resistive = Self::classify(
            model
                .stamp_programs
                .iter()
                .map(|s| s.jacobian_programs.iter()),
            &mut slots,
            classify,
        );
        let reactive = Self::classify(
            model
                .stamp_programs
                .iter()
                .map(|s| s.reactive_jacobians.iter()),
            &mut slots,
            classify,
        );
        Self {
            resistive,
            reactive,
            slots,
        }
    }

    #[cfg(any(feature = "native", feature = "wasm-jit"))]
    pub(crate) fn for_jit(plan: &crate::jit::model_plan::NativeModelPlan) -> Self {
        use crate::jit::expr::NativeOp::*;
        use crate::jit::plan_program::PlanProgram;
        fn pure(op: &crate::jit::expr::NativeOp) -> bool {
            matches!(
                op,
                Const(_)
                    | LoadParam(_)
                    | LoadParamGiven(_)
                    | LoadTemperature
                    | LoadThermalVoltage
                    | LoadThermalVoltagePerKelvin
                    | Analysis(_)
                    | Add
                    | Sub
                    | Mul
                    | Div
                    | AddConst(_)
                    | SubConst(_)
                    | MulConst(_)
                    | DivConst(_)
                    | SubFromConst(_)
                    | DivFromConst(_)
                    | Neg
                    | Abs
                    | Square
                    | Sqrt
                    | Compare(_)
                    | CompareConst(..)
                    | Logical(_)
                    | LogicalConst(..)
                    | IfElse
                    | Extremum(_)
                    | ExtremumConst(..)
                    | ExtremumConstLhs(..)
                    | UnaryMath(_)
                    | BinaryMath(_)
                    | ProductRatio
                    | SumProductsDiv(_)
            )
        }
        fn classify(program: &PlanProgram) -> Coefficient {
            if program.is_zero() {
                return Coefficient::Zero;
            }
            // Inspect the emitted plan itself. A CFG derivative need not
            // have the same dependencies as its bytecode counterpart.
            let fixed = match program {
                PlanProgram::Postfix(program) => program.ops().iter().all(pure),
                PlanProgram::Blocks(program) => {
                    program.ssa().instructions().iter().all(|i| pure(&i.op()))
                }
            };
            if fixed {
                Coefficient::Fixed(0)
            } else {
                Coefficient::Dynamic
            }
        }
        let mut slots = 0;
        let resistive = Self::classify(
            plan.jacobians.iter().map(|row| row.iter()),
            &mut slots,
            classify,
        );
        let reactive = Self::classify(
            plan.reactive_jacobians.iter().map(|row| row.iter()),
            &mut slots,
            classify,
        );
        Self {
            resistive,
            reactive,
            slots,
        }
    }

    #[cfg(feature = "native")]
    pub(crate) fn validate(&self, model: &CompiledModel) -> crate::native::JitResult<()> {
        let mut next = 0;
        for (rows, reactive) in [(&self.resistive, false), (&self.reactive, true)] {
            if rows.is_empty() {
                continue;
            }
            if rows.len() != model.stamp_programs.len()
                || !rows.iter().zip(&model.stamp_programs).all(|(row, stamp)| {
                    let entries = if reactive {
                        &stamp.reactive_jacobians
                    } else {
                        &stamp.jacobian_programs
                    };
                    row.len() == entries.len()
                        && row.iter().all(|entry| match *entry {
                            Coefficient::Fixed(slot) => {
                                next += 1;
                                slot == next - 1
                            }
                            _ => true,
                        })
                })
            {
                return Err(crate::native::JitError::Verifier {
                    model: model.name.clone(),
                    detail: "inconsistent Jacobian dependency layout".into(),
                });
            }
        }
        if next != self.slots {
            return Err(crate::native::JitError::Verifier {
                model: model.name.clone(),
                detail: "inconsistent fixed Jacobian entry count".into(),
            });
        }
        Ok(())
    }

    pub(super) fn prepare<'a>(
        &'a self,
        reactive: bool,
        cache: &'a mut Option<Arc<JacobianCache>>,
        context: &crate::vm::VmContext,
    ) -> JacobianValues<'a> {
        let rows = if reactive {
            &self.reactive
        } else {
            &self.resistive
        };
        // A frame can supply column-dependent derivatives or run the
        // interpreter in place of the compiled entry under the frame oracle.
        if context.periodic_frame.is_some() {
            return JacobianValues {
                rows: &[],
                values: &[],
            };
        }
        let values = if self.slots == 0 || rows.is_empty() {
            &[][..]
        } else {
            let analysis = context.analysis_query_mask();
            if !cache.as_ref().is_some_and(|held| {
                context.parameters.is_held_by(&held.parameters)
                    && context.param_given.is_held_by(&held.given)
                    && context.temperature.to_bits() == held.temperature
                    && context.thermal_voltage_per_kelvin.to_bits() == held.vt_per_kelvin
                    && analysis == held.analysis
            }) {
                *cache = Some(Arc::new(JacobianCache {
                    parameters: context.parameters.clone(),
                    given: context.param_given.clone(),
                    temperature: context.temperature.to_bits(),
                    vt_per_kelvin: context.thermal_voltage_per_kelvin.to_bits(),
                    analysis,
                    values: (0..self.slots)
                        .map(|_| std::sync::OnceLock::new())
                        .collect(),
                }));
            }
            &cache.as_ref().unwrap().values[..]
        };
        JacobianValues { rows, values }
    }
}

/// Hold the two copy-on-write allocations so a parameter setter cannot
/// mutate either in place under an existing proof, including on a clone.
/// The analysis mask includes initial/final-step eligibility in this mode.
/// Values are unscaled. Row signs and multiplicity are applied on each use.
#[derive(Debug)]
pub(super) struct JacobianCache {
    parameters: Shared<Vec<f64>>,
    given: Shared<Vec<u8>>,
    temperature: u64,
    vt_per_kelvin: u64,
    analysis: u32,
    values: Box<[std::sync::OnceLock<f64>]>,
}

pub(super) struct JacobianValues<'a> {
    rows: &'a [Vec<Coefficient>],
    values: &'a [std::sync::OnceLock<f64>],
}

impl JacobianValues<'_> {
    #[inline]
    pub(super) fn derivative(
        &self,
        row: usize,
        col: usize,
        run: impl FnOnce() -> Result<f64, VmError>,
    ) -> Result<f64, VmError> {
        match self.rows.get(row).map(|entries| entries[col]) {
            None | Some(Coefficient::Dynamic) => run(),
            Some(Coefficient::Zero) => Ok(0.0),
            Some(Coefficient::Fixed(slot)) => {
                let cell = &self.values[slot];
                if let Some(value) = cell.get() {
                    return Ok(*value);
                }
                let value = run()?;
                if value.is_finite() {
                    let _ = cell.set(value);
                }
                Ok(value)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VerilogACompiler;

    fn instance(source: &str) -> VerilogADevice {
        let report = VerilogACompiler::default()
            .compile_runtime(source, None)
            .unwrap();
        VerilogADevice::try_new_with_canonical_ir("X", report.model, &report.canonical_ir, &[1, 2])
            .unwrap()
    }

    #[test]
    fn fixed_jacobian_entries_survive_only_their_inputs() {
        // A limiter on a different branch exercises the scalar JIT path.
        let mut dev = instance(
            r#"
            module mixed(p,q); inout p,q; electrical p,q;
            parameter real k=2;
            analog begin
                I(p) <+ (k + $temperature + analysis("ac")) * V(p) + V(q)*V(q);
                I(q) <+ $limit(V(q), 0.25);
            end endmodule"#,
        );
        assert!(!dev.fused_stamp_driver_is_active());
        let stamp = |dev: &mut VerilogADevice, q: f64| {
            let mut row = [0.0; 2];
            dev.try_stamp(
                &[1., q],
                |r, c, v| {
                    if r == 0 {
                        row[c] += v
                    }
                },
                |_, _| {},
            )
            .unwrap();
            row
        };
        dev.try_set_temperature(300.0).unwrap();
        assert_eq!(stamp(&mut dev, 1.), [302., 2.]);
        let initial = dev.jacobian_cache.clone().expect("the p slope is fixed");
        assert!(initial.values.iter().any(|cell| cell.get() == Some(&302.)));
        assert_eq!(stamp(&mut dev, 2.), [302., 4.]);
        assert!(Arc::ptr_eq(dev.jacobian_cache.as_ref().unwrap(), &initial));
        let mut sibling = dev.clone();
        dev.try_set_parameter("k", 7.).unwrap();
        assert_eq!(stamp(&mut dev, 3.), [307., 6.]);
        dev.try_resolve_parameter_defaults().unwrap();
        assert_eq!(stamp(&mut dev, 4.), [307., 8.]);
        dev.try_set_temperature(310.).unwrap();
        assert_eq!(stamp(&mut dev, 5.), [317., 10.]);
        dev.try_set_analysis_type(1).unwrap();
        assert_eq!(stamp(&mut dev, 6.), [318., 12.]);
        assert_eq!(stamp(&mut sibling, 1.), [302., 2.]);
        assert!(Arc::ptr_eq(
            sibling.jacobian_cache.as_ref().unwrap(),
            &initial
        ));
    }

    #[test]
    fn reactive_jacobian_entries_have_their_own_dependencies() {
        let mut device = instance(
            "module mixed(p,q); inout p,q; electrical p,q;
            parameter real k=3;
            analog begin
              I(p) <+ k*V(p) + ddt(2*k*V(p) + V(q)*V(q));
            end endmodule",
        );
        let reactive = |device: &mut VerilogADevice, q| {
            let mut row = [0.; 2];
            device
                .try_stamp_reactive(&[1., q], |r, c, v| {
                    if r == 0 {
                        row[c] += v
                    }
                })
                .unwrap();
            row
        };
        assert_eq!(reactive(&mut device, 1.), [6., 2.]);
        assert_eq!(reactive(&mut device, 3.), [6., 6.]);
        device.try_set_parameter("k", 5.).unwrap();
        assert_eq!(reactive(&mut device, -2.), [10., -4.]);
    }

    #[test]
    fn a_stateful_jacobian_never_reuses_the_last_timestep() {
        let mut device = instance(
            "module mixed(p,q); inout p,q; electrical p,q;
            parameter real k=3;
            analog begin
              I(p) <+ k*V(p) + ddt(2*k*V(q));
              I(q) <+ $limit(V(q), 0.25);
            end endmodule",
        );
        device
            .try_stamp(&[1., 0.], |_, _, _| {}, |_, _| {})
            .unwrap();
        device.advance_state();
        device.set_analysis_type(2);
        for dt in [0.5, 0.25, 0.125] {
            device.set_timestep(dt);
            let mut row = [0.; 2];
            device
                .try_stamp(
                    &[1., 0.],
                    |r, c, v| {
                        if r == 0 {
                            row[c] += v
                        }
                    },
                    |_, _| {},
                )
                .unwrap();
            assert_eq!(row, [3., 6. / dt]);
        }
    }

    #[cfg(feature = "native")]
    #[test]
    #[ignore = "timing comparison of the scalar native stamp with and without per-entry reuse"]
    fn bipolar_stage_jacobian_timing() {
        use std::time::Instant;
        let source = r#"
        module bipolar(c,b,e,ci,bi,ei);
          inout c,b,e,ci,bi,ei; electrical c,b,e,ci,bi,ei;
          parameter real rc=4, rb=25, re=1, isat=1e-16, bf=120, br=1;
          real vbe, vbc, fwd, rev;
          analog begin
            I(c,ci) <+ V(c,ci)/rc;
            I(b,bi) <+ V(b,bi)/rb;
            I(e,ei) <+ V(e,ei)/re;
            vbe=$limit(V(bi,ei), "pnjlim", $vt, 0.7);
            vbc=$limit(V(bi,ci), "pnjlim", $vt, 0.7);
            fwd=isat*(exp(vbe/$vt)-1);
            rev=isat*(exp(vbc/$vt)-1);
            I(ci,ei) <+ fwd-rev;
            I(bi,ei) <+ fwd/bf;
            I(bi,ci) <+ rev/br;
          end
        endmodule"#;
        let report = VerilogACompiler::default()
            .compile_runtime(source, None)
            .unwrap();
        let mut unoptimized =
            crate::native::compile_native_with_canonical_ir(&report.model, &report.canonical_ir)
                .unwrap();
        unoptimized.jacobian_dependencies = JacobianDependencies::default();
        let device = VerilogADevice::try_new_with_canonical_ir(
            "Q",
            report.model,
            &report.canonical_ir,
            &[1, 2, 3, 4, 5, 6],
        )
        .unwrap();
        assert!(!device.fused_stamp_driver_is_active());
        assert!(device.native_model.jacobian_dependencies.slots > 0);
        let mut reference = device.clone();
        reference.native_model = Arc::new(unoptimized);
        let mut checksum = None;
        for cached in [true, false, false, true, true, false] {
            let mut trial = if cached {
                device.clone()
            } else {
                reference.clone()
            };
            let mut sum = (0., 0.);
            let start = Instant::now();
            for i in 0..2000 {
                let base = 0.6 + 0.001 * (i % 100) as f64;
                trial
                    .try_stamp(
                        &[2., base, 0., 1.99, base - 0.005, 0.001],
                        |r, c, v| sum.0 += v * ((r + 1) * (c + 1)) as f64,
                        |r, v| sum.1 += v * (r + 1) as f64,
                    )
                    .unwrap();
            }
            let bits = (sum.0.to_bits(), sum.1.to_bits());
            assert_eq!(*checksum.get_or_insert(bits), bits);
            println!("bipolar cached={cached} elapsed={:?}", start.elapsed());
        }
    }

    #[cfg(feature = "native")]
    #[test]
    fn stored_jacobian_dependencies_check_shape_and_dense_slot_order() {
        let dev =
            instance("module r(p,q); inout p,q; electrical p,q; analog I(p)<+V(q); endmodule");
        let mut dependencies = JacobianDependencies {
            resistive: dev
                .model
                .stamp_programs
                .iter()
                .map(|s| vec![Coefficient::Dynamic; s.jacobian_programs.len()])
                .collect(),
            reactive: Vec::new(),
            slots: 1,
        };
        dependencies.resistive[0][0] = Coefficient::Fixed(0);
        dependencies.validate(&dev.model).unwrap();
        dependencies.resistive[0][0] = Coefficient::Fixed(1);
        assert!(dependencies.validate(&dev.model).is_err());
        dependencies.resistive[0].clear();
        assert!(dependencies.validate(&dev.model).is_err());
    }
}
