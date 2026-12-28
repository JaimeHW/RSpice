//! What a compiled model alone determines about each of its instances.

use super::event_landing::InPlaceSteps;
use crate::codegen::assignment_liveness::{
    AssignmentEffects, assignment_range_live, assignment_step_is_live, mark_program_variable_reads,
    propagate_live_assignment_slots,
};
use crate::codegen::{AssignmentStep, BytecodeProgram, CompiledModel, Instruction};
use smol_str::SmolStr;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// Answers read out of a compiled model once and shared by its instances and
/// their clones, for the walks that ask at every step or every point.
///
/// Built from the model an instance is constructed with. An instance keeps
/// that model for its whole life behind an `Arc` nothing writes through, so an
/// answer cannot go stale. The ones only some runs need are found on first
/// use.
#[derive(Debug)]
pub(super) struct ModelFacts {
    /// Whether the module has a cold pre-simulation phase at all.
    pub(super) has_initialization: bool,
    /// The variable `$bound_step` writes.
    pub(super) bound_step_slot: Option<usize>,
    /// The variable `$discontinuity` writes.
    pub(super) discontinuity_slot: Option<usize>,
    runtime_layout: OnceLock<super::RuntimeStateLayout>,
    #[cfg(feature = "native")]
    native_layout: OnceLock<super::CompiledModelLayoutIdentity>,
    /// The first variable of each name.
    variable_slots: OnceLock<HashMap<SmolStr, usize>>,
    equation_live_variables: OnceLock<Box<[bool]>>,
    named_limiter_slots: OnceLock<Box<[usize]>>,
    limits_output_rate: OnceLock<bool>,
    final_step_feeds_equations: OnceLock<bool>,
    in_place_steps: OnceLock<(InPlaceSteps, Box<[usize]>)>,
    pub(super) point_tasks: OnceLock<bool>,
    plain_evaluation: OnceLock<bool>,
    parallel_charges: OnceLock<bool>,
    linear_equations: OnceLock<Option<super::LinearEquations>>,
    #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
    pub(super) jacobian_dependencies: OnceLock<super::linear::JacobianDependencies>,
    /// Required noise-gain variables.
    #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
    pub(super) noise_gain_live_variables: OnceLock<Arc<[bool]>>,
}

impl ModelFacts {
    pub(super) fn of(model: &CompiledModel) -> Arc<Self> {
        let slot = |wanted: &str| model.variable_names.iter().position(|name| name == wanted);
        Arc::new(Self {
            has_initialization: model.has_initialization(),
            bound_step_slot: slot(crate::analog_tasks::BOUND_STEP_SLOT),
            discontinuity_slot: slot(crate::analog_tasks::DISCONTINUITY_SLOT),
            runtime_layout: OnceLock::new(),
            #[cfg(feature = "native")]
            native_layout: OnceLock::new(),
            variable_slots: OnceLock::new(),
            equation_live_variables: OnceLock::new(),
            named_limiter_slots: OnceLock::new(),
            limits_output_rate: OnceLock::new(),
            final_step_feeds_equations: OnceLock::new(),
            in_place_steps: OnceLock::new(),
            point_tasks: OnceLock::new(),
            plain_evaluation: OnceLock::new(),
            parallel_charges: OnceLock::new(),
            linear_equations: OnceLock::new(),
            #[cfg(not(any(
                feature = "native",
                all(feature = "wasm-jit", target_arch = "wasm32")
            )))]
            jacobian_dependencies: OnceLock::new(),
            #[cfg(not(any(
                feature = "native",
                all(feature = "wasm-jit", target_arch = "wasm32")
            )))]
            noise_gain_live_variables: OnceLock::new(),
        })
    }

    /// Only the same live model and verified artifact share these facts.
    /// Leave the scans behind the constructor's validation checks.
    pub(super) fn runtime_layout(&self, model: &CompiledModel) -> &super::RuntimeStateLayout {
        self.runtime_layout
            .get_or_init(|| super::RuntimeStateLayout::of(model))
    }

    #[cfg(feature = "native")]
    pub(super) fn native_layout(
        &self,
        model: &CompiledModel,
    ) -> super::CompiledModelLayoutIdentity {
        *self
            .native_layout
            .get_or_init(|| super::compiled_model_layout_identity(model))
    }

    /// Whether every AC entry consists only of additions of independent
    /// charge slopes. A model may instead have its own nonlinear path.
    pub(super) fn parallel_charges(&self, model: &CompiledModel) -> bool {
        use Instruction::*;
        *self.parallel_charges.get_or_init(|| {
            // The two private solver seed slots are read-only during a
            // measurement. They never link one charge to another.
            let probe = crate::ir::cut_probe_slot(&model.variable_names);
            let scale = crate::ir::cut_scale_slot(&model.variable_names);
            // Only direct charge aliases may reach a Jacobian through a load.
            let assignments = model.assignment_steps.iter().all(|step| {
                let AssignmentStep::Assign(a) = step else {
                    return false;
                };
                let ops = &a.program.instructions;
                match ops.last() {
                    Some(DdtState(_)) => true,
                    Some(DdtDerivativeState(_)) => Self::plain_charge_sum(ops, probe, scale),
                    _ => false,
                }
            });
            assignments
                && model.stamp_programs.iter().all(|stamp| {
                    stamp
                        .jacobian_programs
                        .iter()
                        .all(|j| Self::plain_charge_sum(&j.program.instructions, probe, scale))
                })
        })
    }

    /// Only addition may combine slopes. Walk back over each charge's
    /// candidate and tangent by arity, rejecting nested actions and jumps.
    fn plain_charge_sum(
        program: &[crate::codegen::Instruction],
        probe: Option<usize>,
        scale: Option<usize>,
    ) -> bool {
        use crate::codegen::Instruction::*;
        let mut operands = 0;
        for op in program.iter().rev() {
            if operands == 0 {
                match op {
                    Add | PushVariable(_) | PushConst(0.) => continue,
                    DdtDerivativeState(_) => operands = 2,
                    _ => return false,
                }
            } else {
                let arity = match op {
                    PushVoltage(..)
                    | PushCurrent(..)
                    | PushBranchCurrent(_)
                    | PushInternalVoltage(_)
                    | PushTemperature
                    | PushVt
                    | PushTime => 0,
                    PushVariable(i) if Some(*i) == probe || Some(*i) == scale => 0,
                    DdtState(_) => 1,
                    TangentProduct(op) => op.operands(),
                    SumProductsDiv(n) if *n <= program.len() / 2 => 2 * n + 1,
                    _ => match super::pure_parameter_arity(op) {
                        Some(n) => n,
                        None => return false,
                    },
                };
                operands = operands - 1 + arity;
            }
        }
        operands == 0
    }

    /// The slot of the variable called `name`.
    pub(super) fn variable_slot(&self, model: &CompiledModel, name: &str) -> Option<usize> {
        self.variable_slots
            .get_or_init(|| {
                let mut slots = HashMap::with_capacity(model.variable_names.len());
                for (slot, name) in model.variable_names.iter().enumerate() {
                    slots.entry(name.clone()).or_insert(slot);
                }
                slots
            })
            .get(name)
            .copied()
    }

    /// Variables the module's equations read, closed over the analog
    /// assignments that compute them: every contribution's value, limiter
    /// correction, activation condition and Jacobians, and the retained kind
    /// of every switch branch. A task is not an equation, so a variable that
    /// only `$strobe` or `$fdisplay` reads is not live.
    pub(super) fn equation_live_variables(&self, model: &CompiledModel) -> &[bool] {
        self.equation_live_variables.get_or_init(|| {
            let mut live = vec![false; model.num_variables.max(model.variable_names.len())];
            for stamp in &model.stamp_programs {
                let programs = std::iter::once(&stamp.value_program)
                    .chain(&stamp.limiter_correction)
                    .chain(&stamp.static_condition)
                    .chain(stamp.jacobian_programs.iter().map(|entry| &entry.program))
                    .chain(stamp.reactive_jacobians.iter().map(|entry| &entry.program));
                for program in programs {
                    mark_program_variable_reads(program, &mut live);
                }
            }
            for &slot in &model.switch_branch_variables {
                if let Some(slot) = live.get_mut(slot) {
                    *slot = true;
                }
            }
            propagate_live_assignment_slots(
                &model.assignment_steps,
                &mut live,
                AssignmentEffects::SkipTasks,
            );
            live.into()
        })
    }

    /// The state slot of every `NamedLimiterPrevious` read in the model's
    /// assignment pass, value programs and limiter corrections.
    pub(super) fn named_limiter_slots(&self, model: &CompiledModel) -> &[usize] {
        self.named_limiter_slots.get_or_init(|| {
            let mut slots = Vec::new();
            let mut scan = |program: &BytecodeProgram| {
                slots.extend(program.instructions.iter().filter_map(
                    |instruction| match instruction {
                        Instruction::NamedLimiterPrevious(slot) => Some(*slot),
                        _ => None,
                    },
                ));
            };
            scan_steps(&model.assignment_steps, &mut scan);
            for stamp in &model.stamp_programs {
                scan(&stamp.value_program);
                if let Some(program) = &stamp.limiter_correction {
                    scan(program);
                }
            }
            slots.into()
        })
    }

    /// Whether a `slew` operator is evaluated anywhere in the module's
    /// assignment pass or its equations.
    pub(super) fn limits_output_rate(&self, model: &CompiledModel) -> bool {
        *self.limits_output_rate.get_or_init(|| {
            let mut found = false;
            let mut scan = |program: &BytecodeProgram| {
                found |= program
                    .instructions
                    .iter()
                    .any(|instruction| matches!(instruction, Instruction::SlewState(_)));
            };
            scan_steps(&model.assignment_steps, &mut scan);
            for stamp in &model.stamp_programs {
                std::iter::once(&stamp.value_program)
                    .chain(&stamp.limiter_correction)
                    .chain(&stamp.static_condition)
                    .for_each(&mut scan);
            }
            found
        })
    }

    /// What the module can step in the solve that lands on one of its events.
    pub(super) fn in_place_steps(&self, model: &CompiledModel) -> &InPlaceSteps {
        &self
            .in_place_steps
            .get_or_init(|| InPlaceSteps::of(model))
            .0
    }

    /// Event variables that hold their values until the settled pass.
    pub(super) fn held_event_variables(&self, model: &CompiledModel) -> &[usize] {
        &self
            .in_place_steps
            .get_or_init(|| InPlaceSteps::of(model))
            .1
    }

    /// Whether an evaluation is a function of the unknowns, of what the host
    /// sets and of the accepted `ddt` and `idt` lanes alone, and asks nothing
    /// of the step: the module limits nothing, waits for no event, filters and
    /// delays nothing, calls no system function, retains no variable, and
    /// writes neither `$bound_step` nor `$discontinuity`.
    pub(super) fn plain_evaluation(&self, model: &CompiledModel) -> bool {
        *self.plain_evaluation.get_or_init(|| {
            let mut plain = self.bound_step_slot.is_none()
                && self.discontinuity_slot.is_none()
                && model.event_state_variables.is_empty()
                && model.evaluation_input_variables.is_empty()
                && model.evaluation_input_derivatives.is_empty()
                && model.event_state_derivatives.is_empty()
                && model.switch_branch_variables.is_empty()
                && model.analog_task_origins.is_empty();
            super::VerilogADevice::for_each_bytecode_program(model, true, &mut |program, _| {
                plain &= !program.instructions.iter().any(keeps_more_than_an_integral);
            });
            plain
                && model
                    .stamp_programs
                    .iter()
                    .all(|stamp| stamp.limiter_correction.is_none())
        })
    }

    /// See [`super::LinearEquations::prove`].
    pub(super) fn linear_equations(&self, model: &CompiledModel) -> Option<super::LinearEquations> {
        *self
            .linear_equations
            .get_or_init(|| super::LinearEquations::prove(model, self))
    }

    /// Whether a `@(final_step)` body can change the module's equations
    /// ([`super::VerilogADevice::final_step_feeds_equations`]).
    pub(super) fn final_step_feeds_equations(&self, model: &CompiledModel) -> bool {
        *self.final_step_feeds_equations.get_or_init(|| {
            let Some(final_step) =
                rspice_veriloga_runtime::analysis_query_id("__rspice_final_step")
            else {
                return false;
            };
            let queries = |program: &BytecodeProgram| {
                program.instructions.iter().any(|instruction| {
                    matches!(instruction, Instruction::Analysis(id) if *id == final_step)
                })
            };
            let stamps_query = model.stamp_programs.iter().any(|stamp| {
                queries(&stamp.value_program)
                    || stamp.limiter_correction.as_ref().is_some_and(queries)
                    || stamp.static_condition.as_ref().is_some_and(queries)
            });
            stamps_query
                || live_step_queries(
                    &model.assignment_steps,
                    self.equation_live_variables(model),
                    &queries,
                )
        })
    }
}

/// Whether an instruction reads or leaves state of the module other than the
/// lanes of a `ddt` or an `idt`.
fn keeps_more_than_an_integral(instruction: &Instruction) -> bool {
    matches!(
        instruction,
        Instruction::ZiState(_)
            | Instruction::ZiStateDerivative(_)
            | Instruction::IdtModState(_)
            | Instruction::IdtModDerivativeState(_)
            | Instruction::LimitState(_)
            | Instruction::NamedLimiterPrevious(_)
            | Instruction::NamedLimiterStore(_)
            | Instruction::AbsDelayState(_)
            | Instruction::AbsDelayStateMax(_)
            | Instruction::AbsDelayStateDerivative(_)
            | Instruction::AbsDelayStateDerivativeMax(_)
            | Instruction::AbsDelayStateMixedDerivative(_)
            | Instruction::AbsDelayStateMixedDerivativeMax(_)
            | Instruction::TransitionState(_)
            | Instruction::TransitionStateDerivative(_)
            | Instruction::SlewState(_)
            | Instruction::SlewStateDerivative(_)
            | Instruction::LaplaceState(_)
            | Instruction::LaplaceStateDerivative(_)
            | Instruction::CrossState(_)
            | Instruction::LastCrossingState(_)
            | Instruction::AboveState(_)
            | Instruction::TimerState(_)
            | Instruction::SystemCall { .. }
            | Instruction::SystemOutput { .. }
    )
}

fn scan_steps(steps: &[AssignmentStep], scan: &mut impl FnMut(&BytecodeProgram)) {
    for step in steps {
        match step {
            AssignmentStep::Initialization { body, .. } => scan_steps(body, scan),
            AssignmentStep::Task(task) => task.expressions().for_each(&mut *scan),
            AssignmentStep::Assign(assignment) => scan(&assignment.program),
            AssignmentStep::AssignIndexed { index, value, .. } => {
                scan(index);
                scan(value);
            }
            AssignmentStep::Loop { condition, body } => {
                scan(condition);
                scan_steps(body, scan);
            }
        }
    }
}

/// Whether an assignment the live variables depend on holds a program that
/// `queries` picks.
fn live_step_queries(
    steps: &[AssignmentStep],
    live: &[bool],
    queries: &dyn Fn(&BytecodeProgram) -> bool,
) -> bool {
    steps.iter().any(|step| match step {
        AssignmentStep::Assign(assignment) => {
            live.get(assignment.var_index) == Some(&true) && queries(&assignment.program)
        }
        AssignmentStep::AssignIndexed {
            base,
            len,
            index,
            value,
            ..
        } => assignment_range_live(*base, *len, live) && (queries(index) || queries(value)),
        AssignmentStep::Loop { condition, body } => {
            body.iter()
                .any(|step| assignment_step_is_live(step, live, AssignmentEffects::SkipTasks))
                && (queries(condition) || live_step_queries(body, live, queries))
        }
        // Initialization runs before the analysis; a task is not an
        // equation.
        AssignmentStep::Initialization { .. } | AssignmentStep::Task(_) => false,
    })
}
