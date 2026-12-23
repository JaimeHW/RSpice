//! Architecture-neutral native model plan.
//!
//! Canonical lowering produces this complete set of typed programs and
//! dependency metadata exactly once. Machine backends only decide how those
//! entries are encoded, laid out, verified, and published.

#![cfg_attr(not(feature = "native"), allow(dead_code))]

use super::assignment::NativeAssignment;
use super::current_dependencies::JitCurrentDependencies;
use super::expr::{FramedOperator, NativeOp, NativeProgram};
use super::plan_program::PlanProgram;
use super::{JitError, JitResult};
use crate::codegen::CompiledModel;
use std::collections::BTreeSet;

/// An operator derivative a plan evaluates without the column a periodic
/// frame needs ([`NativeModelPlan::untagged_carried_derivative`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PeriodicFrameDefect {
    pub(crate) operator: FramedOperator,
    pub(crate) slot: u32,
}

/// The complete set of typed programs and dependency metadata one model
/// compiles to.
///
/// Every value entry is a [`PlanProgram`]: canonical lowering has two routes to
/// an expression and the plan carries whichever form the route produced, so a
/// backend dispatches on the form rather than the plan pretending there is only
/// one. Since W-F3c the default plan's `stamp_values`, `jacobians` and
/// `reactive_jacobians` are the CFG route's block form on every module that
/// route builds; the rest stay postfix.
///
/// The assignment passes are deliberately not part of that: they carry
/// `NativeProgram` directly, and the CFG route recomputes what they write
/// inline rather than reading their variable slots, so leaving them postfix is
/// what keeps both routes filling `variables` by the same code.
#[derive(Debug)]
pub(crate) struct NativeModelPlan {
    /// Full-source equation proof, computed once per compiled model.
    pub(crate) one_step_dae_split_safe: bool,
    /// The operator derivative, if any, this plan evaluates without the
    /// column a periodic frame needs ([`Self::untagged_carried_derivative`]).
    /// Only an analysis that installs a frame refuses the module over it.
    pub(crate) periodic_frame_defect: Option<PeriodicFrameDefect>,
    /// The CFG route's assignment pass, when this plan has one.
    ///
    /// `None` for every postfix plan, which is what production compiles, so
    /// nothing about the shipped image changes by this field existing. A plan
    /// that has one runs it once per evaluation, after the assignment pass and
    /// before the first value entry: every value entry it publishes for is a
    /// single `LoadPreludeSlot`, and reading a slot the prelude did not write
    /// is the one thing the backends must not let happen.
    pub(crate) prelude: Option<NativePrelude>,
    pub(crate) assignments: Vec<NativeAssignment>,
    pub(crate) post_assignments: Vec<NativeAssignment>,
    pub(crate) parameter_defaults: Vec<Option<PlanProgram>>,
    pub(crate) static_conditions: Vec<Option<PlanProgram>>,
    pub(crate) stamp_values: Vec<PlanProgram>,
    pub(crate) limiter_corrections: Vec<Option<PlanProgram>>,
    pub(crate) jacobians: Vec<Vec<PlanProgram>>,
    pub(crate) reactive_jacobians: Vec<Vec<PlanProgram>>,
    pub(crate) noise_psd: Vec<PlanProgram>,
    pub(crate) noise_exponents: Vec<Option<PlanProgram>>,
    pub(crate) published_current_pairs: Vec<Option<(usize, usize)>>,
    pub(crate) current_dependencies: JitCurrentDependencies,
    /// What [`Self::assignments`] was rooted on. The CFG route replaces this
    /// plan's entries and not its assignment pass, so this is the postfix
    /// builder's answer and travels with the pass it describes.
    pub(crate) assignment_coverage: NativeAssignmentCoverage,
    /// What measuring the module's noise processes runs.
    pub(crate) noise: NativeNoisePlan,
    /// What configuring an instance runs, before any evaluation.
    pub(crate) setup: NativeSetupPlan,
}

/// What configuring an instance of the module compiles to, beside its
/// evaluation: each runs on a set of parameters or an analysis, never inside
/// a solve.
#[derive(Debug, Default)]
pub(crate) struct NativeSetupPlan {
    /// Each parameter's constraint programs, in
    /// `CompiledParameter::constraint_programs` order.
    pub(crate) constraints: Vec<Vec<PlanProgram>>,
    /// Each branch source's absolute tolerance, where its equation has one.
    pub(crate) equation_abstols: Vec<Option<PlanProgram>>,
    /// The operands of analog operators that read only constants and
    /// parameters, in [`crate::device::parameter_operands`] order.
    pub(crate) operands: Vec<PlanProgram>,
    /// The declaration initializers, and `analog initial`.
    pub(crate) declarations: Vec<NativeAssignment>,
    pub(crate) initialization: Vec<NativeAssignment>,
}

impl NativeSetupPlan {
    /// Every program a parameter or an operand is computed by.
    #[cfg(feature = "wasm-jit")]
    pub(crate) fn values(&self) -> impl Iterator<Item = &PlanProgram> {
        self.constraints
            .iter()
            .flatten()
            .chain(self.equation_abstols.iter().flatten())
            .chain(&self.operands)
    }
}

/// What measuring a module's noise processes compiles to, beside its
/// evaluation.
///
/// Three things, each run once per operating point and never inside a solve:
/// the noise replay (the assignments an injection gain reads, carrying the
/// noise shadows the module's noise pass adds), each injection's gain, and the
/// grouped-noise metadata (each process's activation, power and exponent).
/// The replay and the gains run under the small-signal tape, as the bytecode
/// they replace ran under it.
#[derive(Debug, Default)]
pub(crate) struct NativeNoisePlan {
    /// Why the replay or an injection gain could not be compiled, which is
    /// what a noise analysis of the module reports. `replay` and `gains` are
    /// then empty; every other analysis is unaffected.
    pub(crate) refused: Option<String>,
    /// The live noise replay, in source order; empty when no gain reads a
    /// variable.
    pub(crate) replay: Vec<NativeAssignment>,
    /// Each source's injection gains, in injection order.
    pub(crate) gains: Vec<Vec<PlanProgram>>,
    pub(crate) metadata: NativeNoiseMetadataPlan,
    pub(crate) reads: NativeNoiseReads,
}

/// The grouped-noise metadata of a module, as the plan carries it.
#[derive(Debug, Default)]
pub(crate) enum NativeNoiseMetadataPlan {
    /// The module has no grouped noise process.
    #[default]
    Absent,
    /// One program publishing metadata output `i` into variable
    /// `num_variables + i`, from the variables of the evaluation it follows.
    Compiled {
        program: PlanProgram,
        outputs: usize,
    },
    /// Why the metadata could not be compiled, which is what a noise analysis
    /// of the module reports. Every other analysis is unaffected.
    Refused(crate::device::NoiseRefusal),
}

/// What one noise entry reads besides parameters, voltages and variables.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct NoiseEntryReads {
    pub(crate) current_pairs: Vec<usize>,
    pub(crate) prior_currents: Vec<usize>,
    pub(crate) branch_unknowns: Vec<usize>,
}

impl NoiseEntryReads {
    pub(crate) fn of_program(program: &PlanProgram) -> Self {
        Self {
            current_pairs: program.current_pair_dependencies().to_vec(),
            prior_currents: program.prior_current_dependencies().to_vec(),
            branch_unknowns: program.branch_unknown_dependencies().to_vec(),
        }
    }
}

/// What each noise entry of a plan reads, so the runtime can refuse a read of
/// a current the operating point did not publish before the entry runs.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct NativeNoiseReads {
    pub(crate) replay: NoiseEntryReads,
    pub(crate) metadata: NoiseEntryReads,
    pub(crate) gains: Vec<Vec<NoiseEntryReads>>,
}

/// What an image's assignment pass was rooted on, and therefore whether a
/// named-variable readback has to run a pass of its own.
///
/// The two routes answer differently and must: a module the CFG route refuses
/// keeps the postfix plan, whose pass is rooted on the observable set as well as
/// on its entries' reads, so its evaluation leaves every declared name
/// published. Running an observation for one of those would not add a value —
/// it would re-execute operators the evaluation owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum NativeAssignmentCoverage {
    /// Rooted on the observable set. An evaluation publishes every named
    /// variable and a readback needs nothing further.
    ObservableVariables,
    /// Rooted on what the CFG plan reads. A readback goes through the
    /// observation pass.
    CfgPlanReads,
}

/// A canonical function publishing final named variables after evaluation.
/// It owns no equation entries or additional per-evaluation scratch storage.
#[derive(Debug)]
pub(crate) struct NativeObservationPlan {
    pub(crate) program: PlanProgram,
    pub(crate) current_dependencies: JitCurrentDependencies,
}

/// One plan's assignment pass for the CFG route, and how much storage it needs.
///
/// The program and the slot count travel together because a backend that had
/// one without the other could size an array for a program it is not going to
/// run, and the failure mode of that is a value entry reading an uninitialized
/// slot rather than a compile error.
#[derive(Debug)]
pub(crate) struct NativePrelude {
    pub(crate) program: PlanProgram,
    pub(crate) slot_count: usize,
}

impl NativeModelPlan {
    /// The first operator derivative, in a program an evaluation under a
    /// periodic frame runs, that does not pass the frame its column as
    /// [`NativeOp::FramedDerivative`] does, at a site the frame may list.
    ///
    /// Both routes tag every such derivative as they lower it, so this finds
    /// nothing unless a lowering path lost a column: a compiler defect. Such
    /// a derivative would leave its term out of the frame's record, and so
    /// out of the periodic solver's Jacobian; in a noise gain, the small-signal
    /// tape would answer it instead, and the noise would miss the operator's
    /// own equation.
    pub(crate) fn untagged_carried_derivative(
        &self,
        model: &CompiledModel,
    ) -> Option<PeriodicFrameDefect> {
        let carried = model.periodic_derivative_slots().unwrap_or_default();
        let defect = |op: NativeOp| {
            let (operator, slot) = match op {
                NativeOp::DdtDerivativeState(slot)
                    if u32::try_from(slot).is_ok_and(|slot| carried.contains(&slot)) =>
                {
                    (FramedOperator::Ddt, slot)
                }
                NativeOp::IdtDerivativeState(slot) => (FramedOperator::Idt, slot),
                NativeOp::IdtModDerivativeState(slot) => (FramedOperator::IdtMod, slot),
                NativeOp::LaplaceStateDerivative(slot) => (FramedOperator::Laplace, slot),
                NativeOp::AbsDelayStateDerivative(slot) => (FramedOperator::AbsDelay, slot),
                NativeOp::AbsDelayStateDerivativeMax(slot) => (FramedOperator::AbsDelayMax, slot),
                NativeOp::AbsDelayStateMixedDerivative(slot) => {
                    (FramedOperator::AbsDelayMixed, slot)
                }
                NativeOp::AbsDelayStateMixedDerivativeMax(slot) => {
                    (FramedOperator::AbsDelayMixedMax, slot)
                }
                _ => return None,
            };
            Some(PeriodicFrameDefect {
                operator,
                slot: u32::try_from(slot).unwrap_or(u32::MAX),
            })
        };
        let postfix = |program: &NativeProgram| program.ops().iter().find_map(|op| defect(*op));
        let program = |program: &PlanProgram| match program {
            PlanProgram::Postfix(program) => postfix(program),
            PlanProgram::Blocks(program) => program
                .ssa()
                .instructions()
                .iter()
                .find_map(|instruction| defect(instruction.op())),
        };
        fn assignment_defect(
            assignment: &NativeAssignment,
            postfix: &dyn Fn(&NativeProgram) -> Option<PeriodicFrameDefect>,
        ) -> Option<PeriodicFrameDefect> {
            match assignment {
                NativeAssignment::Direct { program, .. } => postfix(program),
                NativeAssignment::Indexed { index, value, .. } => {
                    postfix(index).or_else(|| postfix(value))
                }
                NativeAssignment::Loop { condition, body } => postfix(condition).or_else(|| {
                    body.iter()
                        .find_map(|inner| assignment_defect(inner, postfix))
                }),
                NativeAssignment::Task(task) => task.expressions().find_map(postfix),
            }
        }
        // Named field by field, so a program added to the plan is a compile
        // error here until it is walked or set aside.
        let Self {
            one_step_dae_split_safe: _,
            periodic_frame_defect: _,
            prelude,
            assignments,
            post_assignments,
            parameter_defaults,
            static_conditions,
            stamp_values,
            limiter_corrections,
            jacobians,
            reactive_jacobians,
            noise_psd: _,
            noise_exponents: _,
            published_current_pairs: _,
            current_dependencies: _,
            assignment_coverage: _,
            noise,
            // Nothing of it runs under a periodic frame.
            setup: _,
        } = self;
        prelude
            .as_ref()
            .and_then(|prelude| program(&prelude.program))
            .or_else(|| {
                assignments
                    .iter()
                    .chain(post_assignments)
                    .find_map(|inner| assignment_defect(inner, &postfix))
            })
            .or_else(|| {
                parameter_defaults
                    .iter()
                    .chain(static_conditions)
                    .chain(limiter_corrections)
                    .flatten()
                    .chain(stamp_values)
                    .chain(jacobians.iter().flatten())
                    .chain(reactive_jacobians.iter().flatten())
                    .find_map(program)
            })
            // The metadata holds powers, which nothing differentiates.
            .or_else(|| {
                noise
                    .replay
                    .iter()
                    .find_map(|inner| assignment_defect(inner, &postfix))
            })
            .or_else(|| noise.gains.iter().flatten().find_map(program))
    }

    /// The Jacobian entries of each stamp program that can be other than zero,
    /// in order. A model has an entry for every unknown that might reach a
    /// contribution; most of a compact model's never do.
    pub(crate) fn nonzero_jacobians(&self) -> Vec<Vec<usize>> {
        self.jacobians
            .iter()
            .map(|programs| {
                programs
                    .iter()
                    .enumerate()
                    .filter(|(_, program)| !program.is_zero())
                    .map(|(entry, _)| entry)
                    .collect()
            })
            .collect()
    }

    /// The variables an evaluation of this plan may write, in order: what its
    /// assignment passes and its prelude store. Every other entry is handed
    /// the variables read-only.
    pub(crate) fn evaluated_variables(&self) -> Vec<usize> {
        fn assigned(assignments: &[NativeAssignment], written: &mut BTreeSet<usize>) {
            for assignment in assignments {
                match assignment {
                    NativeAssignment::Direct { var_index, .. } => {
                        written.insert(*var_index);
                    }
                    NativeAssignment::Indexed { base, len, .. } => {
                        written.extend(*base..base.saturating_add(*len));
                    }
                    NativeAssignment::Loop { body, .. } => assigned(body, written),
                    NativeAssignment::Task(_) => {}
                }
            }
        }
        let mut written = BTreeSet::new();
        assigned(&self.assignments, &mut written);
        assigned(&self.post_assignments, &mut written);
        let mut store = |op: NativeOp| {
            if let NativeOp::StoreVariable(slot) = op {
                written.insert(slot);
            }
        };
        match self.prelude.as_ref().map(|prelude| &prelude.program) {
            Some(PlanProgram::Postfix(program)) => {
                program.ops().iter().copied().for_each(&mut store);
            }
            Some(PlanProgram::Blocks(program)) => program
                .ssa()
                .instructions()
                .iter()
                .map(|instruction| instruction.op())
                .for_each(&mut store),
            None => {}
        }
        written.into_iter().collect()
    }

    /// How many `f64` prelude slots an evaluation of this plan writes.
    pub(crate) fn prelude_slot_count(&self) -> usize {
        self.prelude
            .as_ref()
            .map_or(0, |prelude| prelude.slot_count)
    }

    pub(crate) fn validate_shape(&self, model: &CompiledModel) -> JitResult<()> {
        let stamp_count = model.stamp_programs.len();
        let noise_count = model.noise_sources.len();
        if self.parameter_defaults.len() != model.parameters.len() {
            return Err(shape_error(format!(
                "native plan has {} parameter defaults for {} parameters",
                self.parameter_defaults.len(),
                model.parameters.len()
            )));
        }
        if self.setup.constraints.len() != model.parameters.len()
            || self.setup.equation_abstols.len() != model.branch_sources.len()
        {
            return Err(shape_error(format!(
                "native plan constrains {} parameters of {} and has tolerances for {} branch \
                 sources of {}",
                self.setup.constraints.len(),
                model.parameters.len(),
                self.setup.equation_abstols.len(),
                model.branch_sources.len()
            )));
        }
        for (name, actual) in [
            ("static conditions", self.static_conditions.len()),
            ("stamp values", self.stamp_values.len()),
            ("limiter corrections", self.limiter_corrections.len()),
            ("Jacobian rows", self.jacobians.len()),
            ("reactive-Jacobian rows", self.reactive_jacobians.len()),
            (
                "published current-pair rows",
                self.published_current_pairs.len(),
            ),
        ] {
            if actual != stamp_count {
                return Err(shape_error(format!(
                    "native plan has {actual} {name} for {stamp_count} stamps"
                )));
            }
        }
        for (name, actual) in [
            ("noise PSD entries", self.noise_psd.len()),
            ("noise exponent entries", self.noise_exponents.len()),
        ] {
            if actual != noise_count {
                return Err(shape_error(format!(
                    "native plan has {actual} {name} for {noise_count} noise sources"
                )));
            }
        }
        if self.noise.refused.is_some() {
            if !self.noise.gains.is_empty() || !self.noise.replay.is_empty() {
                return Err(shape_error(
                    "native plan refuses its noise measurement and still carries gains",
                ));
            }
        } else if !self.noise.gains.is_empty() || !model.noise_sources.is_empty() {
            if self.noise.gains.len() != noise_count {
                return Err(shape_error(format!(
                    "native plan has gains for {} noise sources of {noise_count}",
                    self.noise.gains.len()
                )));
            }
            for (source_index, (planned, compiled)) in self
                .noise
                .gains
                .iter()
                .zip(&model.noise_sources)
                .enumerate()
            {
                if planned.len() != compiled.injections.len() {
                    return Err(shape_error(format!(
                        "native plan noise source {source_index} has {} gains for {} injections",
                        planned.len(),
                        compiled.injections.len()
                    )));
                }
            }
        }
        for (stamp_index, (planned, compiled)) in
            self.jacobians.iter().zip(&model.stamp_programs).enumerate()
        {
            if self.limiter_corrections[stamp_index].is_some()
                != compiled.limiter_correction.is_some()
            {
                return Err(shape_error(format!(
                    "native plan stamp {stamp_index} limiter correction does not match compiled program"
                )));
            }
            if planned.len() != compiled.jacobian_programs.len() {
                return Err(shape_error(format!(
                    "native plan stamp {stamp_index} has {} Jacobians for {} compiled entries",
                    planned.len(),
                    compiled.jacobian_programs.len()
                )));
            }
        }
        for (stamp_index, (planned, compiled)) in self
            .reactive_jacobians
            .iter()
            .zip(&model.stamp_programs)
            .enumerate()
        {
            if planned.len() != compiled.reactive_jacobians.len() {
                return Err(shape_error(format!(
                    "native plan stamp {stamp_index} has {} reactive Jacobians for {} compiled entries",
                    planned.len(),
                    compiled.reactive_jacobians.len()
                )));
            }
        }
        Ok(())
    }
}

fn shape_error(detail: impl Into<String>) -> JitError {
    JitError::InternalCompilerError {
        model: "native-model-plan".into(),
        detail: detail.into().into(),
    }
}
