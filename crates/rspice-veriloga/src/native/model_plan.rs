//! Architecture-neutral native model plan.
//!
//! Canonical lowering produces this complete set of typed programs and
//! dependency metadata exactly once. Machine backends only decide how those
//! entries are encoded, laid out, verified, and published.

#![cfg_attr(not(feature = "native"), allow(dead_code))]

use super::assignment::NativeAssignment;
use super::current_dependencies::JitCurrentDependencies;
use super::plan_program::PlanProgram;
use super::{JitError, JitResult};
use crate::codegen::CompiledModel;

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
    /// The program publishing each integrating contribution's charge of a
    /// model that routes one by bias, one slot per lane (see
    /// `crate::jit::cfg_row_charges`). `None` for every other model, and then
    /// nothing a backend emits changes.
    ///
    /// It runs outside the evaluation, over the node potentials an
    /// evaluation recorded, into a slot array of its own: it shares no slot
    /// with [`Self::prelude`] and no kernel calls it.
    pub(crate) row_charges: Option<NativePrelude>,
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
