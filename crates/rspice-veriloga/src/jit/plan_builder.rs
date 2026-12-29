//! Canonical model-plan construction shared by x64, AArch64, and WebAssembly.
//!
//! This module owns all semantic matching, entry lowering, dependency
//! discovery, and assignment scheduling. Backend emitters receive the same
//! validated [`NativeModelPlan`] and may only choose target representation.

use super::assignment::NativeAssignment;
use super::current_dependencies::JitCurrentDependencies as NativeCurrentDependencies;
use super::expr::{
    BranchUnknownRuntimeMapping, CanonicalDerivativeAxis, EntryKind, NativeIdentifierIndex,
    NativeLoweringLimits, NativeOp, NativeProgram, PriorCurrentProbe, canonical_state_site_scan,
    constant_dynamic_variable_slot, format_current_pair, native_op_stack_effect,
    pair_canonical_state_slots,
};
#[cfg(any(feature = "native", target_arch = "wasm32", test))]
use super::model_plan::NativeObservationPlan;
use super::model_plan::{
    NativeAssignmentCoverage, NativeModelPlan, NativeNoisePlan, NativeNoiseReads, NativeSetupPlan,
    NoiseEntryReads,
};
use super::plan_program::PlanProgram;
use super::{JitError, JitResult};
use crate::canonical_ir::hir::conditional_chain;
use crate::canonical_ir::{
    CanonicalIrArtifact, CanonicalStateOperator, EquationId, ExprId, HirAnalogOperator,
    HirAssignment, HirExprKind, HirExprRef, HirExpression, HirLoop, HirModel, HirStatement,
    MirModel, NodeId, SourceSpanRef,
};
use crate::codegen::assignment_liveness::{
    AssignmentEffects, assignment_range_live, assignment_step_is_live, mark_program_variable_reads,
    propagate_live_assignment_slots,
};
use crate::codegen::{
    AssignmentStep, BytecodeProgram, ColumnAxis, CompiledModel, CompiledNoiseSource, Instruction,
    JacobianEntry, StampIndex, StampProgram,
};
use crate::derivative_rules::SHADOW_MARKER;
use crate::vm::{CURRENT_PAIR_GROUND, terminal_pair_current_index};
use smol_str::SmolStr;
use std::collections::{HashMap, HashSet};

mod shadow_writes;
mod staged_assignments;

/// What keeps a lowered assignment alive in the plan a model will execute.
///
/// The assignment pass exists to publish variable slots that something later in
/// the same evaluation reads. Which "something" that is depends on the plan
/// being built, and until W-F14 only one answer was ever asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AssignmentRootPolicy {
    /// Every value entry of the plan is a postfix program that reads the
    /// variable array directly, so what those entries read is a root.
    PostfixEntries,
    /// The plan's residual, Jacobian, reactive-Jacobian and noise entries are
    /// prelude-slot loads. A slot load reads the prelude's slot array and never
    /// a variable, so the postfix entries' reads are not roots of *this* plan;
    /// keeping them was keeping a pass alive for programs the image no longer
    /// holds.
    ///
    /// Neither is the externally observable set. An evaluation exists to
    /// produce residuals, Jacobians and noise, and a name no part of it reads
    /// is published only for a caller that may never ask; the one that does ask
    /// gets it from the observation pass, compiled when it asks and not before.
    ///
    /// What still reads a variable under this plan is named by
    /// [`mark_cfg_plan_variable_roots`].
    CfgPreludeSlots,
    /// The canonical body owns source-ordered assignments, task calls and publications.
    CfgSourceEvaluation,
    /// Nothing in this plan reads a variable: the plan *is* the variables.
    ///
    /// This is the observation pass — the program
    /// [`VerilogADevice::observe_variables`](crate::device::VerilogADevice::observe_variables)
    /// runs to bring the whole named-variable array up to date from the last
    /// evaluation's context, and its only roots are the externally observable
    /// names. It carries no entries, so there is nothing else it could root on.
    ///
    /// Native-only: the browser route has no way to publish a second module on
    /// demand and serves a readback from the bytecode the `CompiledModel`
    /// already carries.
    #[cfg(all(test, feature = "native", target_arch = "x86_64"))]
    ObservationPass,
}

/// Build the architecture-neutral native plan consumed by every machine
/// backend. The lowering implementation is still colocated here while the
/// original x64 model compiler is split into planning and image-emission
/// phases; no A64-specific decision enters this plan.
pub(crate) fn build_model_plan_with_canonical_ir(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
) -> JitResult<NativeModelPlan> {
    validate_canonical_artifact_for_model(model, artifact)?;
    let mut plan =
        build_model_plan_inner(model, Some(artifact), AssignmentRootPolicy::PostfixEntries)?;
    plan.one_step_dae_split_safe =
        crate::canonical_ir::charge::validated_one_step_split(model, artifact);
    Ok(plan)
}

/// [`build_model_plan_with_canonical_ir`], with the assignment pass rooted on
/// what a CFG plan reads rather than on what a postfix plan reads.
///
/// This is the plan
/// [`build_model_plan_from_canonical_cfg`](crate::jit::cfg_plan_builder::build_model_plan_from_canonical_cfg)
/// uses for shared setup. Residual and Jacobian entries and their read sets
/// remain empty until that constructor supplies them and validates the complete
/// plan. Assignments are rooted on what the CFG plan actually reads. A refused
/// CFG module rebuilds the complete postfix plan through the other constructor.
pub(crate) fn build_model_plan_with_canonical_ir_for_cfg(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
) -> JitResult<NativeModelPlan> {
    validate_canonical_artifact_for_model(model, artifact)?;
    let policy = if requires_source_evaluation(model) {
        AssignmentRootPolicy::CfgSourceEvaluation
    } else {
        AssignmentRootPolicy::CfgPreludeSlots
    };
    build_model_plan_inner(model, Some(artifact), policy)
}

#[cfg(feature = "native-bytecode-contract-tests")]
pub(crate) fn build_model_plan_from_bytecode(model: &CompiledModel) -> JitResult<NativeModelPlan> {
    build_model_plan_inner(model, None, AssignmentRootPolicy::PostfixEntries)
}

/// Publish final named variables through canonical control flow and AD.
/// The caller runs this after the numerical pass, with completed contribution
/// currents and the same immutable procedural inputs. Equation values and
/// readback values therefore share derivative semantics at every finite order.
#[cfg(any(feature = "native", target_arch = "wasm32", test))]
pub(crate) fn build_observation_plan(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
) -> JitResult<NativeObservationPlan> {
    validate_canonical_artifact_for_model(model, artifact)?;
    super::coverage::validate_jit_coverage(model)?;
    super::cfg_observation::build(model, artifact)
}

/// The completed contribution currents an assignment may probe, in stamp order.
///
/// Shared by the model plan and the observation plan so the two lower the same
/// assignment against the same probe aliases: an observation that saw a
/// different probe set would publish a different value than the evaluation did.
fn assignment_prior_current_probes(model: &CompiledModel) -> Vec<PriorCurrentProbe> {
    let mut probes = Vec::new();
    for (stamp_index, stamp) in model.stamp_programs.iter().enumerate() {
        if stamp.branch_ordinal.is_none()
            && let Some((pos, neg)) = infer_current_unified_pair(model, stamp)
        {
            push_completed_current_probe_aliases(
                &mut probes,
                stamp_index,
                pos,
                neg,
                model.num_terminals,
            );
        }
    }
    probes
}

fn build_model_plan_inner(
    model: &CompiledModel,
    canonical_artifact: Option<&CanonicalIrArtifact>,
    policy: AssignmentRootPolicy,
) -> JitResult<NativeModelPlan> {
    super::coverage::validate_jit_coverage(model)?;
    let canonical_mir = canonical_artifact.map(|artifact| &artifact.mir);
    let canonical_branch_unknown_map = match canonical_mir {
        Some(mir) => canonical_branch_unknown_runtime_map(model, mir)?,
        None => Vec::new(),
    };
    let identifier_index =
        canonical_mir.map(|mir| NativeIdentifierIndex::new(mir, &model.variable_names));
    let base_limits = NativeLoweringLimits::for_model(model)
        .with_canonical_branch_unknown_map(&canonical_branch_unknown_map);
    let base_limits = match &identifier_index {
        Some(identifier_index) => base_limits.with_identifier_index(identifier_index),
        None => base_limits,
    };
    let base_limits = if canonical_mir.is_some() {
        base_limits.with_prevalidated_mir()
    } else {
        base_limits
    };
    // Process-level noise can originate in procedural assignments and pass
    // through dynamic operators before reaching several equations.  The
    // legacy canonical extractor is equation-local and cannot represent that
    // graph.  Scalar PSD/exponent programs are still compiled into the
    // selected native/WASM backend from the source-digest-authenticated
    // executable artifact; gains are measured once per operating point by
    // the small-signal extraction.
    let grouped_noise = model.noise_process_schema >= 1;
    let canonical_noise_plan = match canonical_mir {
        Some(mir) if !grouped_noise => Some(build_canonical_noise_plan(model, mir)?),
        None => None,
        Some(_) => None,
    };
    let assignment_prior_current_probes = if canonical_mir.is_some() {
        assignment_prior_current_probes(model)
    } else {
        Vec::new()
    };
    let assignment_limits = base_limits.with_prior_current_probes(&assignment_prior_current_probes);

    let setup = lower_setup(model, canonical_artifact, base_limits)?;

    let parameter_defaults = model
        .parameters
        .iter()
        .enumerate()
        .map(|(parameter_index, parameter)| {
            parameter
                .default_program
                .as_ref()
                .map(|program| {
                    lower_parameter_default_program(
                        model,
                        canonical_mir,
                        parameter_index,
                        program,
                        base_limits,
                    )
                    .map(PlanProgram::Postfix)
                })
                .transpose()
        })
        .collect::<JitResult<Vec<_>>>()?;

    let selections =
        canonical_artifact.map(|artifact| base_limits.equation_selections(&artifact.hir, model));
    let base_limits = match &selections {
        Some(selections) => base_limits.with_equation_selections(selections),
        None => base_limits,
    };
    let mut static_conditions = Vec::with_capacity(model.stamp_programs.len());
    let mut static_condition_branch_unknown_dependencies =
        Vec::with_capacity(model.stamp_programs.len());
    let mut stamp_values = Vec::with_capacity(model.stamp_programs.len());
    let mut limiter_corrections = Vec::with_capacity(model.stamp_programs.len());
    let mut stamp_value_current_dependencies = Vec::with_capacity(model.stamp_programs.len());
    let mut stamp_value_prior_current_dependencies = Vec::with_capacity(model.stamp_programs.len());
    let mut stamp_value_branch_unknown_dependencies =
        Vec::with_capacity(model.stamp_programs.len());
    let mut jacobians = Vec::with_capacity(model.stamp_programs.len());
    let mut jacobian_current_dependencies = Vec::with_capacity(model.stamp_programs.len());
    let mut jacobian_prior_current_dependencies = Vec::with_capacity(model.stamp_programs.len());
    let mut jacobian_branch_unknown_dependencies = Vec::with_capacity(model.stamp_programs.len());
    let mut reactive_jacobians = Vec::with_capacity(model.stamp_programs.len());
    let mut reactive_jacobian_current_dependencies = Vec::with_capacity(model.stamp_programs.len());
    let mut reactive_jacobian_prior_current_dependencies =
        Vec::with_capacity(model.stamp_programs.len());
    let mut reactive_jacobian_branch_unknown_dependencies =
        Vec::with_capacity(model.stamp_programs.len());
    let mut available_current_pairs = Vec::new();
    let mut prior_current_probes = Vec::new();

    for (stamp_index, stamp) in model.stamp_programs.iter().enumerate() {
        // Every entry of this equation — condition, residual, Jacobian,
        // reactive Jacobian — reads one program point, so one table serves all
        // of them.
        let snapshot_identifiers = equation_snapshot_identifiers(model, base_limits, stamp_index);
        let base_limits = match &snapshot_identifiers {
            Some(identifiers) => base_limits.with_identifier_index(identifiers),
            None => base_limits,
        };
        let static_condition = stamp
            .static_condition
            .as_ref()
            .map(|condition| {
                lower_static_condition_program(
                    model,
                    canonical_mir,
                    stamp_index,
                    condition,
                    base_limits,
                )
                .map(PlanProgram::Postfix)
            })
            .transpose()?;
        static_condition_branch_unknown_dependencies.push(
            static_condition.as_ref().map_or_else(Vec::new, |program| {
                program.branch_unknown_dependencies().to_vec()
            }),
        );
        static_conditions.push(static_condition);

        // The CFG constructor supplies these entries and their read sets.
        // Lowering discarded postfix entries would both duplicate compilation
        // and impose their derivative-order limits on the CFG backend.
        if !matches!(
            policy,
            AssignmentRootPolicy::CfgPreludeSlots | AssignmentRootPolicy::CfgSourceEvaluation
        ) {
            let sites =
                CanonicalExpressionStateSlots::for_stamp(model, canonical_mir, stamp_index)?;
            let base_limits = sites.apply(base_limits);
            let value_limits = base_limits
                .with_available_current_pairs(&available_current_pairs)
                .with_prior_current_probes(&prior_current_probes);
            let value = PlanProgram::Postfix(lower_stamp_value_program(
                model,
                canonical_mir,
                stamp_index,
                &stamp.value_program,
                value_limits,
            )?);
            let correction = stamp
                .limiter_correction
                .as_ref()
                .map(|program| {
                    lower_limiter_correction_program(
                        model,
                        canonical_mir,
                        stamp_index,
                        program,
                        value_limits,
                    )
                    .map(PlanProgram::Postfix)
                })
                .transpose()?;
            // The residual and its affine correction are evaluated at the
            // same program point. Their combined reads govern dispatch order.
            let reads = |read: fn(&PlanProgram) -> &[usize]| {
                let mut indices = read(&value).to_vec();
                if let Some(correction) = &correction {
                    indices.extend_from_slice(read(correction));
                    indices.sort_unstable();
                    indices.dedup();
                }
                indices
            };
            stamp_value_current_dependencies.push(reads(PlanProgram::current_pair_dependencies));
            stamp_value_prior_current_dependencies
                .push(reads(PlanProgram::prior_current_dependencies));
            stamp_value_branch_unknown_dependencies
                .push(reads(PlanProgram::branch_unknown_dependencies));
            limiter_corrections.push(correction);
            stamp_values.push(value);

            let mut jacobian_current_pairs = available_current_pairs.clone();
            if let Some((pos, neg)) = infer_current_terminal_pair(stamp) {
                push_current_pair_indices(
                    model,
                    &mut jacobian_current_pairs,
                    model.num_terminals,
                    pos,
                    neg,
                )?;
            }
            let mut jacobian_prior_current_probes = prior_current_probes.clone();
            if stamp.branch_ordinal.is_none()
                && let Some((pos, neg)) = infer_current_unified_pair(model, stamp)
            {
                push_prior_current_probe_aliases(
                    &mut jacobian_prior_current_probes,
                    stamp_index,
                    pos,
                    neg,
                );
            }
            let jacobian_limits = base_limits
                .with_available_current_pairs(&jacobian_current_pairs)
                .with_prior_current_probes(&jacobian_prior_current_probes);
            let mut stamp_jacobians = Vec::with_capacity(stamp.jacobian_programs.len());
            let mut stamp_jacobian_current_dependencies =
                Vec::with_capacity(stamp.jacobian_programs.len());
            let mut stamp_jacobian_prior_current_dependencies =
                Vec::with_capacity(stamp.jacobian_programs.len());
            let mut stamp_jacobian_branch_unknown_dependencies =
                Vec::with_capacity(stamp.jacobian_programs.len());
            for jacobian in &stamp.jacobian_programs {
                let program = PlanProgram::Postfix(lower_jacobian_program(
                    model,
                    canonical_mir,
                    stamp_index,
                    jacobian,
                    jacobian_limits,
                )?);
                stamp_jacobian_current_dependencies
                    .push(program.current_pair_dependencies().to_vec());
                stamp_jacobian_prior_current_dependencies
                    .push(program.prior_current_dependencies().to_vec());
                stamp_jacobian_branch_unknown_dependencies
                    .push(program.branch_unknown_dependencies().to_vec());
                stamp_jacobians.push(program);
            }
            jacobians.push(stamp_jacobians);
            jacobian_current_dependencies.push(stamp_jacobian_current_dependencies);
            jacobian_prior_current_dependencies.push(stamp_jacobian_prior_current_dependencies);
            jacobian_branch_unknown_dependencies.push(stamp_jacobian_branch_unknown_dependencies);

            let canonical_reactive_mir = match canonical_mir {
                Some(mir) if !stamp.reactive_jacobians.is_empty() => Some(canonical_reactive_mir(
                    model,
                    mir,
                    canonical_equation_id(model, stamp_index)?,
                )?),
                _ => None,
            };
            let mut stamp_reactive_jacobians = Vec::with_capacity(stamp.reactive_jacobians.len());
            let mut stamp_reactive_jacobian_current_dependencies =
                Vec::with_capacity(stamp.reactive_jacobians.len());
            let mut stamp_reactive_jacobian_prior_current_dependencies =
                Vec::with_capacity(stamp.reactive_jacobians.len());
            let mut stamp_reactive_jacobian_branch_unknown_dependencies =
                Vec::with_capacity(stamp.reactive_jacobians.len());
            for reactive_jacobian in &stamp.reactive_jacobians {
                let program = PlanProgram::Postfix(lower_reactive_jacobian_program(
                    model,
                    canonical_reactive_mir.as_ref(),
                    stamp_index,
                    reactive_jacobian,
                    base_limits,
                )?);
                stamp_reactive_jacobian_current_dependencies
                    .push(program.current_pair_dependencies().to_vec());
                stamp_reactive_jacobian_prior_current_dependencies
                    .push(program.prior_current_dependencies().to_vec());
                stamp_reactive_jacobian_branch_unknown_dependencies
                    .push(program.branch_unknown_dependencies().to_vec());
                stamp_reactive_jacobians.push(program);
            }
            reactive_jacobians.push(stamp_reactive_jacobians);
            reactive_jacobian_current_dependencies
                .push(stamp_reactive_jacobian_current_dependencies);
            reactive_jacobian_prior_current_dependencies
                .push(stamp_reactive_jacobian_prior_current_dependencies);
            reactive_jacobian_branch_unknown_dependencies
                .push(stamp_reactive_jacobian_branch_unknown_dependencies);
        }

        if let Some((pos, neg)) = infer_current_terminal_pair(stamp) {
            push_current_pair_indices(
                model,
                &mut available_current_pairs,
                model.num_terminals,
                pos,
                neg,
            )?;
        }
        if stamp.branch_ordinal.is_none()
            && let Some((pos, neg)) = infer_current_unified_pair(model, stamp)
        {
            push_prior_current_probe_aliases(&mut prior_current_probes, stamp_index, pos, neg);
        }
    }

    let noise_limits = base_limits
        .with_available_current_pairs(&available_current_pairs)
        .with_prior_current_probes(&prior_current_probes);
    let mut noise_psd = Vec::with_capacity(model.noise_sources.len());
    let mut noise_psd_current_dependencies = Vec::with_capacity(model.noise_sources.len());
    let mut noise_psd_prior_current_dependencies = Vec::with_capacity(model.noise_sources.len());
    let mut noise_psd_branch_unknown_dependencies = Vec::with_capacity(model.noise_sources.len());
    let mut noise_exponents = Vec::with_capacity(model.noise_sources.len());
    let mut noise_exponent_current_dependencies = Vec::with_capacity(model.noise_sources.len());
    let mut noise_exponent_prior_current_dependencies =
        Vec::with_capacity(model.noise_sources.len());
    let mut noise_exponent_branch_unknown_dependencies =
        Vec::with_capacity(model.noise_sources.len());
    for (source_index, source) in model.noise_sources.iter().enumerate() {
        let psd = PlanProgram::Postfix(lower_noise_psd_program(
            model,
            canonical_noise_plan.as_ref(),
            source_index,
            source,
            &source.psd_program,
            noise_limits,
        )?);
        noise_psd_current_dependencies.push(psd.current_pair_dependencies().to_vec());
        noise_psd_prior_current_dependencies.push(psd.prior_current_dependencies().to_vec());
        noise_psd_branch_unknown_dependencies.push(psd.branch_unknown_dependencies().to_vec());
        noise_psd.push(psd);

        let exponent = source
            .exponent_program
            .as_ref()
            .map(|program| {
                lower_noise_exponent_program(
                    model,
                    canonical_noise_plan.as_ref(),
                    source_index,
                    source,
                    program,
                    noise_limits,
                )
                .map(PlanProgram::Postfix)
            })
            .transpose()?;
        noise_exponent_current_dependencies.push(
            exponent.as_ref().map_or_else(Vec::new, |program| {
                program.current_pair_dependencies().to_vec()
            }),
        );
        noise_exponent_prior_current_dependencies.push(
            exponent.as_ref().map_or_else(Vec::new, |program| {
                program.prior_current_dependencies().to_vec()
            }),
        );
        noise_exponent_branch_unknown_dependencies.push(
            exponent.as_ref().map_or_else(Vec::new, |program| {
                program.branch_unknown_dependencies().to_vec()
            }),
        );
        noise_exponents.push(exponent);
    }
    let noise = lower_noise_measurement(model, noise_limits);

    // Read liveness directly from the entries we will execute. Rebuilding
    // these just to find their variable reads used to differentiate every
    // postfix Jacobian twice. The lowered loads already name the selected
    // snapshots and derivative shadows for each equation.
    let postfix_reads = (canonical_mir.is_some() && policy == AssignmentRootPolicy::PostfixEntries)
        .then(|| {
            let mut reads = vec![false; model.num_variables];
            for entry in static_conditions
                .iter()
                .flatten()
                .chain(&stamp_values)
                .chain(limiter_corrections.iter().flatten())
                .chain(jacobians.iter().flatten())
                .chain(reactive_jacobians.iter().flatten())
                .chain(&noise_psd)
                .chain(noise_exponents.iter().flatten())
            {
                let PlanProgram::Postfix(program) = entry else {
                    unreachable!("postfix plan has only postfix entries")
                };
                mark_native_program_variable_reads(program, &mut reads);
            }
            reads
        });
    let (assignments, post_assignments, assignment_dependencies, post_assignment_dependencies) =
        lower_assignment_phases(
            model,
            canonical_artifact,
            assignment_limits,
            policy,
            postfix_reads,
        )?;

    let published_current_pairs = model
        .stamp_programs
        .iter()
        .map(|stamp| {
            let Some((pos, neg)) = (stamp.branch_ordinal.is_none())
                .then(|| infer_current_terminal_pair(stamp))
                .flatten()
            else {
                return Ok(None);
            };
            let forward = terminal_pair_current_index(pos, neg, model.num_terminals)
                .ok_or_else(|| current_pair_unavailable(model, pos, neg))?;
            let reverse = terminal_pair_current_index(neg, pos, model.num_terminals)
                .ok_or_else(|| current_pair_unavailable(model, neg, pos))?;
            Ok(Some((forward, reverse)))
        })
        .collect::<JitResult<Vec<_>>>()?;
    let current_dependencies = NativeCurrentDependencies {
        // The postfix route has no prelude, so there is nothing here to read.
        prelude_branch_unknowns: Vec::new(),
        assignment_current_pairs: assignment_dependencies.current_pairs,
        assignment_prior_currents: assignment_dependencies.prior_currents,
        assignment_branch_unknowns: assignment_dependencies.branch_unknowns,
        post_assignment_current_pairs: post_assignment_dependencies.current_pairs,
        post_assignment_prior_currents: post_assignment_dependencies.prior_currents,
        post_assignment_branch_unknowns: post_assignment_dependencies.branch_unknowns,
        static_condition_branch_unknowns: static_condition_branch_unknown_dependencies,
        stamp_values: stamp_value_current_dependencies,
        stamp_value_prior_currents: stamp_value_prior_current_dependencies,
        stamp_value_branch_unknowns: stamp_value_branch_unknown_dependencies,
        jacobians: jacobian_current_dependencies,
        jacobian_prior_currents: jacobian_prior_current_dependencies,
        jacobian_branch_unknowns: jacobian_branch_unknown_dependencies,
        reactive_jacobians: reactive_jacobian_current_dependencies,
        reactive_jacobian_prior_currents: reactive_jacobian_prior_current_dependencies,
        reactive_jacobian_branch_unknowns: reactive_jacobian_branch_unknown_dependencies,
        noise_psd: noise_psd_current_dependencies,
        noise_psd_prior_currents: noise_psd_prior_current_dependencies,
        noise_psd_branch_unknowns: noise_psd_branch_unknown_dependencies,
        noise_exponents: noise_exponent_current_dependencies,
        noise_exponent_prior_currents: noise_exponent_prior_current_dependencies,
        noise_exponent_branch_unknowns: noise_exponent_branch_unknown_dependencies,
    };
    let plan = NativeModelPlan {
        one_step_dae_split_safe: false,
        periodic_frame_defect: None,
        // The postfix route has always had an assignment pass of its own; this
        // field is the CFG route's, and this route never builds one.
        prelude: None,
        assignments,
        post_assignments,
        parameter_defaults,
        static_conditions,
        stamp_values,
        limiter_corrections,
        jacobians,
        reactive_jacobians,
        noise_psd,
        noise_exponents,
        published_current_pairs,
        current_dependencies,
        assignment_coverage: match policy {
            AssignmentRootPolicy::PostfixEntries => NativeAssignmentCoverage::ObservableVariables,
            AssignmentRootPolicy::CfgSourceEvaluation => {
                NativeAssignmentCoverage::ObservableVariables
            }
            AssignmentRootPolicy::CfgPreludeSlots => NativeAssignmentCoverage::CfgPlanReads,
            #[cfg(all(test, feature = "native", target_arch = "x86_64"))]
            AssignmentRootPolicy::ObservationPass => NativeAssignmentCoverage::ObservableVariables,
        },
        noise,
        setup,
    };
    // The CFG caller installs every deferred entry before validating the
    // completed plan. Empty entry vectors cannot be executed as a valid plan.
    if !matches!(
        policy,
        AssignmentRootPolicy::CfgPreludeSlots | AssignmentRootPolicy::CfgSourceEvaluation
    ) {
        plan.validate_shape(model)?;
    }
    Ok(plan)
}

/// Lower what configuring an instance runs (see [`NativeSetupPlan`]).
fn lower_setup(
    model: &CompiledModel,
    canonical_artifact: Option<&CanonicalIrArtifact>,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<NativeSetupPlan> {
    use rspice_veriloga_runtime::AnalogEvaluationPhase;
    // None of these runs where a solution exists to read.
    let solution_read = |dependencies: &AssignmentDependencies| {
        if dependencies.current_pairs.is_empty()
            && dependencies.prior_currents.is_empty()
            && dependencies.branch_unknowns.is_empty()
        {
            Ok(())
        } else {
            Err(JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: "configuring an instance reads a branch current".into(),
            })
        }
    };
    let value = |program: &BytecodeProgram| {
        let program = NativeProgram::from_bytecode(
            model.name.clone(),
            EntryKind::StampValue,
            program,
            limits,
        )?;
        let mut dependencies = AssignmentDependencies::default();
        collect_assignment_program_dependencies(&program, &mut dependencies);
        solution_read(&dependencies)?;
        Ok::<_, JitError>(PlanProgram::Postfix(program))
    };
    let slots = match canonical_artifact {
        Some(artifact) if model.has_initialization() => {
            crate::analog_occurrences::counter_slots(model, artifact).map_err(|error| {
                JitError::InvalidCanonicalIr {
                    model: model.name.clone(),
                    detail: error.to_string().into(),
                }
            })?
        }
        _ => Vec::new(),
    };
    let phase = |phase| {
        let mut steps = model
            .initialization_steps(phase)
            .filter(|step| !matches!(step, AssignmentStep::Initialization { .. }))
            .map(|step| lower_assignment_step_with_limits(model, step, limits))
            .collect::<JitResult<Vec<_>>>()?;
        let mut dependencies = AssignmentDependencies::default();
        collect_assignment_dependencies(&steps, &mut dependencies);
        solution_read(&dependencies)?;
        track_analog_counter_writes(&mut steps, &slots)?;
        Ok::<_, JitError>(steps)
    };
    Ok(NativeSetupPlan {
        constraints: model
            .parameters
            .iter()
            .map(|parameter| parameter.constraint_programs().map(value).collect())
            .collect::<JitResult<_>>()?,
        equation_abstols: model
            .branch_sources
            .iter()
            .map(|source| source.equation_abstol.as_ref().map(value).transpose())
            .collect::<JitResult<_>>()?,
        operands: crate::device::parameter_operands(model)
            .iter()
            .map(value)
            .collect::<JitResult<_>>()?,
        declarations: phase(AnalogEvaluationPhase::Declarations)?,
        initialization: phase(AnalogEvaluationPhase::Initialization)?,
    })
}

fn lower_parameter_default_program(
    model: &CompiledModel,
    canonical_mir: Option<&MirModel>,
    parameter_index: usize,
    bytecode_program: &BytecodeProgram,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<NativeProgram> {
    if let Some(mir) = canonical_mir {
        let parameter =
            mir.parameters
                .get(parameter_index)
                .ok_or_else(|| JitError::InvalidCanonicalIr {
                    model: model.name.clone(),
                    detail: format!(
                        "canonical parameter index {parameter_index} is outside parameter table"
                    )
                    .into(),
                })?;
        let expr = parameter
            .default_expr
            .as_ref()
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical parameter '{}' is missing dependent default expression",
                    parameter.name
                )
                .into(),
            })?;
        return NativeProgram::from_mir_expression(
            model.name.clone(),
            EntryKind::ParameterDefault,
            mir,
            expr.id,
            limits,
        );
    }

    NativeProgram::from_bytecode(
        model.name.clone(),
        EntryKind::ParameterDefault,
        bytecode_program,
        limits,
    )
}

fn lower_limiter_correction_program(
    model: &CompiledModel,
    canonical_mir: Option<&MirModel>,
    stamp_index: usize,
    program: &BytecodeProgram,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<NativeProgram> {
    let limits = limits.with_derivative_column(crate::vm::DerivativeColumn::Limiter);
    if let Some(mir) = canonical_mir {
        let equation_id = canonical_equation_id(model, stamp_index)?;
        return NativeProgram::from_mir_derivative(
            model.name.clone(),
            EntryKind::Jacobian,
            mir,
            equation_id,
            CanonicalDerivativeAxis::LimiterCorrection,
            limits,
        );
    }
    NativeProgram::from_bytecode(model.name.clone(), EntryKind::Jacobian, program, limits)
}

fn lower_jacobian_program(
    model: &CompiledModel,
    canonical_mir: Option<&MirModel>,
    stamp_index: usize,
    jacobian: &JacobianEntry,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<NativeProgram> {
    let limits = limits.with_derivative_column(jacobian_column(&jacobian.col_axis));
    if let Some(mir) = canonical_mir {
        let equation_id = canonical_equation_id(model, stamp_index)?;
        let axis = canonical_derivative_axis_for_column(model, mir, &jacobian.col_axis)?;
        return NativeProgram::from_mir_derivative(
            model.name.clone(),
            EntryKind::Jacobian,
            mir,
            equation_id,
            axis,
            limits,
        );
    }

    NativeProgram::from_bytecode(
        model.name.clone(),
        EntryKind::Jacobian,
        &jacobian.program,
        limits,
    )
}

fn lower_reactive_jacobian_program(
    model: &CompiledModel,
    canonical_reactive_mir: Option<&MirModel>,
    stamp_index: usize,
    reactive_jacobian: &JacobianEntry,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<NativeProgram> {
    let limits = limits.with_derivative_column(jacobian_column(&reactive_jacobian.col_axis));
    if let Some(reactive_mir) = canonical_reactive_mir {
        let equation_id = canonical_equation_id(model, stamp_index)?;
        let axis =
            canonical_derivative_axis_for_column(model, reactive_mir, &reactive_jacobian.col_axis)?;
        return NativeProgram::from_mir_derivative(
            model.name.clone(),
            EntryKind::ReactiveJacobian,
            reactive_mir,
            equation_id,
            axis,
            limits,
        );
    }

    NativeProgram::from_bytecode(
        model.name.clone(),
        EntryKind::ReactiveJacobian,
        &reactive_jacobian.program,
        limits,
    )
}

/// The name table one equation's entries resolve identifiers through.
///
/// `None` — the case for every equation of every module that reads no
/// reassigned variable — leaves the lowering on the model-wide table, so the
/// programs it produces are exactly the ones it produced before snapshots
/// existed. An equation the compiler redirected gets a table of its own, in
/// which the names it was written with answer with the snapshot slots holding
/// the definitions that reach it.
fn equation_snapshot_identifiers(
    model: &CompiledModel,
    limits: NativeLoweringLimits<'_>,
    equation: usize,
) -> Option<NativeIdentifierIndex> {
    if model.reaching_snapshots.reads.is_empty() {
        return None;
    }
    let reads = model
        .reaching_snapshots
        .reads
        .iter()
        .find(|entry| entry.equation == equation)?;
    Some(limits.identifier_index()?.with_snapshot_reads(&reads.reads))
}

fn canonical_equation_id(model: &CompiledModel, stamp_index: usize) -> JitResult<EquationId> {
    u32::try_from(stamp_index)
        .map(EquationId::new)
        .map_err(|_| JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!("stamp index {stamp_index} exceeds canonical equation id range").into(),
        })
}

fn canonical_reactive_mir(
    model: &CompiledModel,
    mir: &MirModel,
    equation_id: EquationId,
) -> JitResult<MirModel> {
    let equation_index = usize::from(equation_id);
    let equation = mir
        .equations
        .get(equation_index)
        .filter(|equation| equation.id == equation_id)
        .ok_or_else(|| JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!("canonical equation {equation_id} is outside equation arena").into(),
        })?;
    let mut reactive_mir = mir.clone();
    let root =
        canonical_extract_reactive_charge(model, &mut reactive_mir, equation.expression.id)?
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "compiled reactive Jacobian for stamp {equation_index} has no canonical ddt charge expression"
                )
                .into(),
            })?;
    let root_ref = canonical_expr_ref(model, &reactive_mir, root)?;
    reactive_mir.equations[equation_index].expression = root_ref;
    Ok(reactive_mir)
}

fn canonical_is_ddt_call(name: &str) -> bool {
    name.strip_prefix('$')
        .unwrap_or(name)
        .eq_ignore_ascii_case("ddt")
}

/// Mirror the direct charge projection in `ir::extract_charge`. A nested or
/// nonlinear use of `ddt` contributes no direct charge here. The complete
/// Jacobian still linearizes it, including when a sibling term has a direct
/// charge and therefore needs this separate program.
fn canonical_extract_reactive_charge(
    model: &CompiledModel,
    mir: &mut MirModel,
    expr_id: ExprId,
) -> JitResult<Option<ExprId>> {
    let expression = canonical_expression(model, mir, expr_id)?.clone();
    match expression.kind {
        HirExprKind::Call { name, args } if canonical_is_ddt_call(name.as_str()) => {
            match args.as_slice() {
                [expr] => Ok(Some(*expr)),
                _ => Err(JitError::InvalidCanonicalIr {
                    model: model.name.clone(),
                    detail: format!(
                        "canonical ddt call {expr_id} has {} operands, expected 1",
                        args.len()
                    )
                    .into(),
                }),
            }
        }
        HirExprKind::Binary { op, left, right } if op == "Add" || op == "Sub" => {
            let left_charge = canonical_extract_reactive_charge(model, mir, left)?;
            let right_charge = canonical_extract_reactive_charge(model, mir, right)?;
            if left_charge.is_none() && right_charge.is_none() {
                return Ok(None);
            }
            let zero = append_canonical_number(mir, 0.0, "0.0", expression.span);
            let left = left_charge.unwrap_or(zero);
            let right = right_charge.unwrap_or(zero);
            Ok(Some(append_canonical_binary(
                mir,
                if op == "Add" { "Add" } else { "Sub" },
                left,
                right,
                expression.span,
            )))
        }
        HirExprKind::Binary { op, left, right } if op == "Mul" => {
            let left_has_ddt = canonical_expr_contains_ddt(model, mir, left)?;
            let right_has_ddt = canonical_expr_contains_ddt(model, mir, right)?;
            match (left_has_ddt, right_has_ddt) {
                (false, false) => Ok(None),
                (false, true) => {
                    let charge = canonical_extract_reactive_charge(model, mir, right)?;
                    let left = append_canonical_frozen_derivative(mir, left, expression.span);
                    Ok(charge.map(|charge| {
                        append_canonical_binary(mir, "Mul", left, charge, expression.span)
                    }))
                }
                (true, false) => {
                    let charge = canonical_extract_reactive_charge(model, mir, left)?;
                    let right = append_canonical_frozen_derivative(mir, right, expression.span);
                    Ok(charge.map(|charge| {
                        append_canonical_binary(mir, "Mul", charge, right, expression.span)
                    }))
                }
                (true, true) => Ok(None),
            }
        }
        HirExprKind::Binary { op, left, right } if op == "Div" => {
            if canonical_expr_contains_ddt(model, mir, right)? {
                return Ok(None);
            }
            let charge = canonical_extract_reactive_charge(model, mir, left)?;
            let right = append_canonical_frozen_derivative(mir, right, expression.span);
            Ok(charge
                .map(|charge| append_canonical_binary(mir, "Div", charge, right, expression.span)))
        }
        HirExprKind::Unary { op, operand } if op == "Neg" || op == "Pos" => {
            let charge = canonical_extract_reactive_charge(model, mir, operand)?;
            Ok(charge.map(|charge| {
                append_canonical_expr(
                    mir,
                    HirExprKind::Unary {
                        op: op.clone(),
                        operand: charge,
                    },
                    expression.span,
                )
            }))
        }
        HirExprKind::Conditional { .. } => {
            // A right-nested chain is extracted in a loop, appending what
            // extracting each arm's else-branch in turn would, in order.
            let (arms, tail) = conditional_chain(&mir.expressions, expr_id);
            let mut then_charges = Vec::with_capacity(arms.len());
            for [_, _, then_expr] in &arms {
                then_charges.push(canonical_extract_reactive_charge(model, mir, *then_expr)?);
            }
            let mut charge = canonical_extract_reactive_charge(model, mir, tail)?;
            for ([conditional, condition, _], then_charge) in
                arms.into_iter().zip(then_charges).rev()
            {
                if then_charge.is_none() && charge.is_none() {
                    continue;
                }
                let span = canonical_expression(model, mir, conditional)?.span;
                let zero = append_canonical_number(mir, 0.0, "0.0", span);
                charge = Some(append_canonical_expr(
                    mir,
                    HirExprKind::Conditional {
                        condition,
                        then_expr: then_charge.unwrap_or(zero),
                        else_expr: charge.unwrap_or(zero),
                    },
                    span,
                ));
            }
            Ok(charge)
        }
        _ => Ok(None),
    }
}

fn canonical_expr_contains_ddt(
    model: &CompiledModel,
    mir: &MirModel,
    expr_id: ExprId,
) -> JitResult<bool> {
    let expression = canonical_expression(model, mir, expr_id)?;
    match &expression.kind {
        HirExprKind::Call { name, .. } if canonical_is_ddt_call(name.as_str()) => Ok(true),
        HirExprKind::NullArgument
        | HirExprKind::Number { .. }
        | HirExprKind::StringLiteral { .. }
        | HirExprKind::Identifier { .. }
        | HirExprKind::BranchAccess { .. }
        | HirExprKind::NamedBranchAccess { .. } => Ok(false),
        HirExprKind::SystemFunction { args, .. }
        | HirExprKind::Call { args, .. }
        | HirExprKind::ArrayLiteral { elements: args, .. }
        | HirExprKind::NoiseSource { operands: args, .. } => {
            canonical_expr_list_contains_ddt(model, mir, args)
        }
        HirExprKind::Unary { operand, .. } | HirExprKind::ArrayIndex { operand, .. } => {
            canonical_expr_contains_ddt(model, mir, *operand)
        }
        HirExprKind::ArrayAccess { index, packed, .. } => {
            Ok(canonical_expr_contains_ddt(model, mir, *index)?
                || match packed {
                    Some(packed) => canonical_expr_contains_ddt(model, mir, packed.bit)?,
                    None => false,
                })
        }
        HirExprKind::Binary { left, right, .. } => {
            Ok(canonical_expr_contains_ddt(model, mir, *left)?
                || canonical_expr_contains_ddt(model, mir, *right)?)
        }
        HirExprKind::Conditional { .. } => {
            // A right-nested chain is searched in a loop.
            let (arms, tail) = conditional_chain(&mir.expressions, expr_id);
            for [_, condition, then_expr] in arms {
                if canonical_expr_contains_ddt(model, mir, condition)?
                    || canonical_expr_contains_ddt(model, mir, then_expr)?
                {
                    return Ok(true);
                }
            }
            canonical_expr_contains_ddt(model, mir, tail)
        }
        HirExprKind::AnalogOperator { op } => {
            canonical_analog_operator_contains_ddt(model, mir, op)
        }
    }
}

fn canonical_expr_list_contains_ddt(
    model: &CompiledModel,
    mir: &MirModel,
    exprs: &[ExprId],
) -> JitResult<bool> {
    for expr in exprs {
        if canonical_expr_contains_ddt(model, mir, *expr)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn canonical_analog_operator_contains_ddt(
    model: &CompiledModel,
    mir: &MirModel,
    op: &HirAnalogOperator,
) -> JitResult<bool> {
    match op {
        HirAnalogOperator::Limit {
            proposed,
            candidate,
            type_metadata,
            ..
        } => Ok(canonical_expr_contains_ddt(model, mir, *proposed)?
            || canonical_expr_contains_ddt(model, mir, *candidate)?
            || canonical_optional_expr_contains_ddt(model, mir, *type_metadata)?),
        HirAnalogOperator::LimiterArgument { .. } => Ok(false),
    }
}

fn canonical_optional_expr_contains_ddt(
    model: &CompiledModel,
    mir: &MirModel,
    expr: Option<ExprId>,
) -> JitResult<bool> {
    match expr {
        Some(expr) => canonical_expr_contains_ddt(model, mir, expr),
        None => Ok(false),
    }
}

fn canonical_expr_ref(
    model: &CompiledModel,
    mir: &MirModel,
    expr_id: ExprId,
) -> JitResult<HirExprRef> {
    let expression = canonical_expression(model, mir, expr_id)?;
    Ok(HirExprRef {
        id: expr_id,
        kind: expression.kind.label().into(),
        span: expression.span,
    })
}

fn canonical_derivative_axis_for_column(
    model: &CompiledModel,
    mir: &MirModel,
    col_axis: &ColumnAxis,
) -> JitResult<CanonicalDerivativeAxis> {
    match col_axis {
        ColumnAxis::Node(node) => {
            let canonical_node = canonical_node_id_for_compiled_axis(model, mir, *node)?;
            Ok(CanonicalDerivativeAxis::Node(canonical_node))
        }
        ColumnAxis::Branch(branch) if *branch < model.branch_sources.len() => {
            Ok(CanonicalDerivativeAxis::Branch(*branch))
        }
        ColumnAxis::Branch(branch) => Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "compiled jacobian branch axis {branch} exceeds branch source count {}",
                model.branch_sources.len()
            )
            .into(),
        }),
    }
}

fn canonical_node_id_for_compiled_axis(
    model: &CompiledModel,
    mir: &MirModel,
    node: usize,
) -> JitResult<NodeId> {
    let node_count = model
        .num_terminals
        .checked_add(model.internal_nodes)
        .ok_or_else(|| JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: "compiled node count overflows usize".into(),
        })?;
    if node >= node_count {
        return Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!("compiled jacobian node axis {node} exceeds node count {node_count}")
                .into(),
        });
    }
    let node_id =
        u32::try_from(node)
            .map(NodeId::new)
            .map_err(|_| JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "compiled jacobian node axis {node} exceeds canonical node id range"
                )
                .into(),
            })?;
    let canonical_node = mir
        .nodes
        .get(node)
        .filter(|canonical_node| canonical_node.id == node_id)
        .ok_or_else(|| JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!("canonical node {node_id} is outside MIR node table").into(),
        })?;
    let expected_external = node < model.num_terminals;
    if canonical_node.is_external != expected_external {
        return Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical node {node_id} external flag {} does not match compiled jacobian node axis {node}",
                canonical_node.is_external
            )
            .into(),
        });
    }
    Ok(node_id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CanonicalNoiseKind {
    White,
    Flicker,
    Table,
}

impl CanonicalNoiseKind {
    fn from_canonical_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "white" => Some(Self::White),
            "flicker" => Some(Self::Flicker),
            "table" => Some(Self::Table),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::White => "white",
            Self::Flicker => "flicker",
            Self::Table => "table",
        }
    }
}

#[derive(Debug, Clone)]
struct CanonicalNoiseEntry {
    equation_id: EquationId,
    kind: CanonicalNoiseKind,
    name: Option<SmolStr>,
    psd_expr: ExprId,
    exponent_expr: Option<ExprId>,
    table_points: Option<Vec<(f64, f64)>>,
}

struct CanonicalNoiseLoweringPlan {
    mir: MirModel,
    entries: Vec<CanonicalNoiseEntry>,
}

impl CanonicalNoiseLoweringPlan {
    fn entry(&self, model: &CompiledModel, source_index: usize) -> JitResult<&CanonicalNoiseEntry> {
        self.entries
            .get(source_index)
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical noise plan is missing compiled noise source {source_index}"
                )
                .into(),
            })
    }
}

fn lower_noise_psd_program(
    model: &CompiledModel,
    canonical_noise_plan: Option<&CanonicalNoiseLoweringPlan>,
    source_index: usize,
    source: &CompiledNoiseSource,
    bytecode_program: &BytecodeProgram,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<NativeProgram> {
    if let Some(plan) = canonical_noise_plan {
        let entry = plan.entry(model, source_index)?;
        validate_canonical_noise_entry_matches_source(model, source_index, source, entry)?;
        return NativeProgram::from_mir_expression_for_equation(
            model.name.clone(),
            EntryKind::StampValue,
            &plan.mir,
            entry.equation_id,
            entry.psd_expr,
            limits,
        );
    }

    NativeProgram::from_bytecode(
        model.name.clone(),
        EntryKind::StampValue,
        bytecode_program,
        limits,
    )
}

fn lower_noise_exponent_program(
    model: &CompiledModel,
    canonical_noise_plan: Option<&CanonicalNoiseLoweringPlan>,
    source_index: usize,
    source: &CompiledNoiseSource,
    bytecode_program: &BytecodeProgram,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<NativeProgram> {
    if let Some(plan) = canonical_noise_plan {
        let entry = plan.entry(model, source_index)?;
        validate_canonical_noise_entry_matches_source(model, source_index, source, entry)?;
        let expr = entry
            .exponent_expr
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical noise source {source_index} is missing flicker exponent expression"
                )
                .into(),
            })?;
        return NativeProgram::from_mir_expression_for_equation(
            model.name.clone(),
            EntryKind::StampValue,
            &plan.mir,
            entry.equation_id,
            expr,
            limits,
        );
    }

    NativeProgram::from_bytecode(
        model.name.clone(),
        EntryKind::StampValue,
        bytecode_program,
        limits,
    )
}

fn build_canonical_noise_plan(
    model: &CompiledModel,
    canonical_mir: &MirModel,
) -> JitResult<CanonicalNoiseLoweringPlan> {
    let mut mir = canonical_mir.clone();
    let mut canonical_by_equation = Vec::with_capacity(model.stamp_programs.len());

    for equation_index in 0..model.stamp_programs.len() {
        let expected_count = model
            .noise_sources
            .iter()
            .filter(|source| source.program_idx == equation_index)
            .count();
        if expected_count == 0 {
            canonical_by_equation.push(Vec::new());
            continue;
        }

        let root = mir
            .equations
            .get(equation_index)
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!("canonical equation {equation_index} is outside equation table")
                    .into(),
            })?
            .expression
            .id;
        let entries = extract_canonical_noise_entries(model, &mut mir, equation_index, root)?;
        if entries.len() != expected_count {
            return Err(JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical equation {equation_index} has {} noise sources but compiled model has {expected_count}",
                    entries.len()
                )
                .into(),
            });
        }
        canonical_by_equation.push(entries);
    }

    let mut next_by_equation = vec![0_usize; model.stamp_programs.len()];
    let mut entries = Vec::with_capacity(model.noise_sources.len());
    for (source_index, source) in model.noise_sources.iter().enumerate() {
        let Some(next) = next_by_equation.get_mut(source.program_idx) else {
            return Err(JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "compiled noise source {source_index} references stamp {} outside canonical equation table",
                    source.program_idx
                )
                .into(),
            });
        };
        let entry = canonical_by_equation[source.program_idx]
            .get(*next)
            .cloned()
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical equation {} is missing noise source ordinal {}",
                    source.program_idx, *next
                )
                .into(),
            })?;
        *next += 1;
        validate_canonical_noise_entry_matches_source(model, source_index, source, &entry)?;
        entries.push(entry);
    }

    Ok(CanonicalNoiseLoweringPlan { mir, entries })
}

fn extract_canonical_noise_entries(
    model: &CompiledModel,
    mir: &mut MirModel,
    equation_index: usize,
    root: ExprId,
) -> JitResult<Vec<CanonicalNoiseEntry>> {
    let span = mir
        .equations
        .get(equation_index)
        .map(|equation| equation.span)
        .ok_or_else(|| JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!("canonical equation {equation_index} is outside equation table").into(),
        })?;
    let amplitude = append_canonical_number(mir, 1.0, "1.0", span);
    let mut entries = Vec::new();
    extract_canonical_noise_expr(model, mir, equation_index, root, amplitude, &mut entries)?;
    Ok(entries)
}

fn extract_canonical_noise_expr(
    model: &CompiledModel,

    mir: &mut MirModel,
    equation_index: usize,
    expr_id: ExprId,
    amplitude: ExprId,
    out: &mut Vec<CanonicalNoiseEntry>,
) -> JitResult<()> {
    if !canonical_expr_contains_noise(model, mir, expr_id)? {
        return Ok(());
    }

    let expression = canonical_expression(model, mir, expr_id)?.clone();
    match expression.kind {
        HirExprKind::NoiseSource {
            source,
            operands,
            name,
            ..
        } => {
            if canonical_expr_list_contains_noise(model, mir, &operands)? {
                return Err(unsupported_canonical_noise_position(
                    model,
                    equation_index,
                    "noise-source operand",
                ));
            }
            let kind =
                CanonicalNoiseKind::from_canonical_name(source.as_str()).ok_or_else(|| {
                    JitError::InvalidCanonicalIr {
                        model: model.name.clone(),
                        detail: format!(
                            "canonical equation {equation_index} has unsupported noise source '{}'",
                            source
                        )
                        .into(),
                    }
                })?;
            let amplitude_square =
                append_canonical_binary(mir, "Mul", amplitude, amplitude, expression.span);
            let (psd_expr, exponent_expr, table_points) = match kind {
                CanonicalNoiseKind::White => {
                    require_canonical_noise_operand_count(
                        model,
                        equation_index,
                        kind,
                        &operands,
                        1,
                    )?;
                    let psd = append_canonical_binary(
                        mir,
                        "Mul",
                        amplitude_square,
                        operands[0],
                        expression.span,
                    );
                    (psd, None, None)
                }
                CanonicalNoiseKind::Flicker => {
                    require_canonical_noise_operand_count(
                        model,
                        equation_index,
                        kind,
                        &operands,
                        2,
                    )?;
                    let psd = append_canonical_binary(
                        mir,
                        "Mul",
                        amplitude_square,
                        operands[0],
                        expression.span,
                    );
                    (psd, Some(operands[1]), None)
                }
                CanonicalNoiseKind::Table => {
                    let table_points =
                        canonical_table_points(model, mir, equation_index, &operands)?;
                    (amplitude_square, None, Some(table_points))
                }
            };
            out.push(CanonicalNoiseEntry {
                equation_id: canonical_equation_id(model, equation_index)?,
                kind,
                name,
                psd_expr,
                exponent_expr,
                table_points,
            });
            Ok(())
        }
        HirExprKind::SystemFunction { name, args } | HirExprKind::Call { name, args } => {
            let Some(kind) = canonical_noise_intrinsic_kind(name.as_str()) else {
                return Err(unsupported_canonical_noise_position(
                    model,
                    equation_index,
                    "function call",
                ));
            };
            let name = canonical_optional_noise_name(model, mir, equation_index, &args, kind)?;
            let amplitude_square =
                append_canonical_binary(mir, "Mul", amplitude, amplitude, expression.span);
            let (psd_expr, exponent_expr, table_points) = match kind {
                CanonicalNoiseKind::White => {
                    require_canonical_noise_arg_range(
                        model,
                        equation_index,
                        kind,
                        args.len(),
                        1,
                        2,
                    )?;
                    reject_nested_canonical_noise(model, mir, equation_index, &args[..1])?;
                    let psd = append_canonical_binary(
                        mir,
                        "Mul",
                        amplitude_square,
                        args[0],
                        expression.span,
                    );
                    (psd, None, None)
                }
                CanonicalNoiseKind::Flicker => {
                    require_canonical_noise_arg_range(
                        model,
                        equation_index,
                        kind,
                        args.len(),
                        2,
                        3,
                    )?;
                    reject_nested_canonical_noise(model, mir, equation_index, &args[..2])?;
                    let psd = append_canonical_binary(
                        mir,
                        "Mul",
                        amplitude_square,
                        args[0],
                        expression.span,
                    );
                    (psd, Some(args[1]), None)
                }
                CanonicalNoiseKind::Table => {
                    require_canonical_noise_arg_range(
                        model,
                        equation_index,
                        kind,
                        args.len(),
                        1,
                        2,
                    )?;
                    reject_nested_canonical_noise(model, mir, equation_index, &args[..1])?;
                    let table_points =
                        canonical_table_points_from_expr(model, mir, equation_index, args[0])?;
                    (amplitude_square, None, Some(table_points))
                }
            };
            out.push(CanonicalNoiseEntry {
                equation_id: canonical_equation_id(model, equation_index)?,
                kind,
                name,
                psd_expr,
                exponent_expr,
                table_points,
            });
            Ok(())
        }
        HirExprKind::Binary { op, left, right } => match op.as_str() {
            "Add" | "Sub" => {
                extract_canonical_noise_expr(model, mir, equation_index, left, amplitude, out)?;
                extract_canonical_noise_expr(model, mir, equation_index, right, amplitude, out)
            }
            "Mul" => {
                let left_has_noise = canonical_expr_contains_noise(model, mir, left)?;
                let right_has_noise = canonical_expr_contains_noise(model, mir, right)?;
                match (left_has_noise, right_has_noise) {
                    (true, true) => Err(unsupported_canonical_noise_position(
                        model,
                        equation_index,
                        "product of noise terms",
                    )),
                    (true, false) => {
                        let scaled_amplitude =
                            append_canonical_binary(mir, "Mul", amplitude, right, expression.span);
                        extract_canonical_noise_expr(
                            model,
                            mir,
                            equation_index,
                            left,
                            scaled_amplitude,
                            out,
                        )
                    }
                    (false, true) => {
                        let scaled_amplitude =
                            append_canonical_binary(mir, "Mul", amplitude, left, expression.span);
                        extract_canonical_noise_expr(
                            model,
                            mir,
                            equation_index,
                            right,
                            scaled_amplitude,
                            out,
                        )
                    }
                    (false, false) => Ok(()),
                }
            }
            "Div" => {
                if canonical_expr_contains_noise(model, mir, right)? {
                    return Err(unsupported_canonical_noise_position(
                        model,
                        equation_index,
                        "divisor",
                    ));
                }
                let scaled_amplitude =
                    append_canonical_binary(mir, "Div", amplitude, right, expression.span);
                extract_canonical_noise_expr(
                    model,
                    mir,
                    equation_index,
                    left,
                    scaled_amplitude,
                    out,
                )
            }
            _ => Err(unsupported_canonical_noise_position(
                model,
                equation_index,
                "nonlinear binary expression",
            )),
        },
        HirExprKind::Unary { op, operand } => match op.as_str() {
            "Neg" | "Pos" => {
                extract_canonical_noise_expr(model, mir, equation_index, operand, amplitude, out)
            }
            _ => Err(unsupported_canonical_noise_position(
                model,
                equation_index,
                "nonlinear unary expression",
            )),
        },
        HirExprKind::Conditional { .. } => {
            // A right-nested chain is extracted in a loop: each arm gates the
            // amplitude its else-branch carries on into the next, appending
            // what extracting each else-branch in turn would, in order.
            let (arms, tail) = conditional_chain(&mir.expressions, expr_id);
            // Whether the chain from each arm on (the tail's last) carries
            // noise, in one pass from the innermost arm out.
            let mut noisy = vec![canonical_expr_contains_noise(model, mir, tail)?; arms.len() + 1];
            for (index, [_, condition, then_expr]) in arms.iter().enumerate().rev() {
                noisy[index] = noisy[index + 1]
                    || canonical_expr_contains_noise(model, mir, *condition)?
                    || canonical_expr_contains_noise(model, mir, *then_expr)?;
            }
            let mut amplitude = amplitude;
            for (index, [conditional, condition, then_expr]) in arms.into_iter().enumerate() {
                let span = canonical_expression(model, mir, conditional)?.span;
                if canonical_expr_contains_noise(model, mir, condition)? {
                    return Err(unsupported_canonical_noise_position(
                        model,
                        equation_index,
                        "conditional guard",
                    ));
                }
                if canonical_expr_contains_noise(model, mir, then_expr)? {
                    let one = append_canonical_number(mir, 1.0, "1.0", span);
                    let zero = append_canonical_number(mir, 0.0, "0.0", span);
                    let gate = append_canonical_expr(
                        mir,
                        HirExprKind::Conditional {
                            condition,
                            then_expr: one,
                            else_expr: zero,
                        },
                        span,
                    );
                    let gated_amplitude =
                        append_canonical_binary(mir, "Mul", amplitude, gate, span);
                    extract_canonical_noise_expr(
                        model,
                        mir,
                        equation_index,
                        then_expr,
                        gated_amplitude,
                        out,
                    )?;
                }
                if !noisy[index + 1] {
                    return Ok(());
                }
                let one = append_canonical_number(mir, 1.0, "1.0", span);
                let zero = append_canonical_number(mir, 0.0, "0.0", span);
                let gate = append_canonical_expr(
                    mir,
                    HirExprKind::Conditional {
                        condition,
                        then_expr: zero,
                        else_expr: one,
                    },
                    span,
                );
                amplitude = append_canonical_binary(mir, "Mul", amplitude, gate, span);
            }
            extract_canonical_noise_expr(model, mir, equation_index, tail, amplitude, out)
        }
        _ => Err(unsupported_canonical_noise_position(
            model,
            equation_index,
            "nonlinear or dynamic position",
        )),
    }
}

fn canonical_expr_contains_noise(
    model: &CompiledModel,
    mir: &MirModel,
    expr_id: ExprId,
) -> JitResult<bool> {
    let expression = canonical_expression(model, mir, expr_id)?;
    match &expression.kind {
        HirExprKind::NoiseSource { .. } => Ok(true),
        HirExprKind::SystemFunction { name, .. } | HirExprKind::Call { name, .. }
            if canonical_noise_intrinsic_kind(name.as_str()).is_some() =>
        {
            Ok(true)
        }
        HirExprKind::NullArgument
        | HirExprKind::Number { .. }
        | HirExprKind::StringLiteral { .. }
        | HirExprKind::Identifier { .. }
        | HirExprKind::BranchAccess { .. }
        | HirExprKind::NamedBranchAccess { .. } => Ok(false),
        HirExprKind::SystemFunction { args, .. }
        | HirExprKind::Call { args, .. }
        | HirExprKind::ArrayLiteral { elements: args, .. } => {
            canonical_expr_list_contains_noise(model, mir, args)
        }
        HirExprKind::Unary { operand, .. } | HirExprKind::ArrayIndex { operand, .. } => {
            canonical_expr_contains_noise(model, mir, *operand)
        }
        HirExprKind::ArrayAccess { index, packed, .. } => {
            Ok(canonical_expr_contains_noise(model, mir, *index)?
                || match packed {
                    Some(packed) => canonical_expr_contains_noise(model, mir, packed.bit)?,
                    None => false,
                })
        }
        HirExprKind::Binary { left, right, .. } => {
            Ok(canonical_expr_contains_noise(model, mir, *left)?
                || canonical_expr_contains_noise(model, mir, *right)?)
        }
        HirExprKind::Conditional { .. } => {
            // A right-nested chain is searched in a loop.
            let (arms, tail) = conditional_chain(&mir.expressions, expr_id);
            for [_, condition, then_expr] in arms {
                if canonical_expr_contains_noise(model, mir, condition)?
                    || canonical_expr_contains_noise(model, mir, then_expr)?
                {
                    return Ok(true);
                }
            }
            canonical_expr_contains_noise(model, mir, tail)
        }
        HirExprKind::AnalogOperator { op } => {
            canonical_analog_operator_contains_noise(model, mir, op)
        }
    }
}

fn canonical_analog_operator_contains_noise(
    model: &CompiledModel,
    mir: &MirModel,
    op: &HirAnalogOperator,
) -> JitResult<bool> {
    match op {
        HirAnalogOperator::Limit {
            proposed,
            candidate,
            type_metadata,
            ..
        } => Ok(canonical_expr_contains_noise(model, mir, *proposed)?
            || canonical_expr_contains_noise(model, mir, *candidate)?
            || canonical_optional_expr_contains_noise(model, mir, *type_metadata)?),
        HirAnalogOperator::LimiterArgument { .. } => Ok(false),
    }
}

fn canonical_expr_list_contains_noise(
    model: &CompiledModel,
    mir: &MirModel,
    exprs: &[ExprId],
) -> JitResult<bool> {
    for expr in exprs {
        if canonical_expr_contains_noise(model, mir, *expr)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn reject_nested_canonical_noise(
    model: &CompiledModel,
    mir: &MirModel,
    equation_index: usize,
    exprs: &[ExprId],
) -> JitResult<()> {
    if canonical_expr_list_contains_noise(model, mir, exprs)? {
        return Err(unsupported_canonical_noise_position(
            model,
            equation_index,
            "noise-source operand",
        ));
    }
    Ok(())
}

fn canonical_optional_expr_contains_noise(
    model: &CompiledModel,
    mir: &MirModel,
    expr: Option<ExprId>,
) -> JitResult<bool> {
    match expr {
        Some(expr) => canonical_expr_contains_noise(model, mir, expr),
        None => Ok(false),
    }
}

fn canonical_table_points(
    model: &CompiledModel,
    mir: &MirModel,
    equation_index: usize,
    operands: &[ExprId],
) -> JitResult<Vec<(f64, f64)>> {
    if operands.len() % 2 != 0 {
        return Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical equation {equation_index} table noise has odd operand count {}",
                operands.len()
            )
            .into(),
        });
    }

    let mut points = Vec::with_capacity(operands.len() / 2);
    for pair in operands.chunks_exact(2) {
        points.push((
            canonical_number_value(model, mir, pair[0])?,
            canonical_number_value(model, mir, pair[1])?,
        ));
    }
    points.sort_by(|left, right| left.0.total_cmp(&right.0));
    Ok(points)
}

fn canonical_table_points_from_expr(
    model: &CompiledModel,
    mir: &MirModel,
    equation_index: usize,
    expr_id: ExprId,
) -> JitResult<Vec<(f64, f64)>> {
    match &canonical_expression(model, mir, expr_id)?.kind {
        HirExprKind::ArrayLiteral { elements, .. } => {
            canonical_table_points(model, mir, equation_index, elements)
        }
        other => Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical equation {equation_index} table noise data is {}, expected array literal",
                other.label()
            )
            .into(),
        }),
    }
}

fn canonical_number_value(
    model: &CompiledModel,
    mir: &MirModel,
    expr_id: ExprId,
) -> JitResult<f64> {
    match &canonical_expression(model, mir, expr_id)?.kind {
        HirExprKind::Number { value, .. } => Ok(*value),
        other => Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical table noise point expression {expr_id} is {}, expected number",
                other.label()
            )
            .into(),
        }),
    }
}

fn canonical_noise_intrinsic_kind(name: &str) -> Option<CanonicalNoiseKind> {
    let normalized = name.trim_start_matches('$').to_ascii_lowercase();
    match normalized.as_str() {
        "white_noise" => Some(CanonicalNoiseKind::White),
        "flicker_noise" => Some(CanonicalNoiseKind::Flicker),
        "noise_table" | "noise_table_log" => Some(CanonicalNoiseKind::Table),
        _ => None,
    }
}

fn canonical_optional_noise_name(
    model: &CompiledModel,
    mir: &MirModel,
    equation_index: usize,
    args: &[ExprId],
    kind: CanonicalNoiseKind,
) -> JitResult<Option<SmolStr>> {
    let name_index = match kind {
        CanonicalNoiseKind::White | CanonicalNoiseKind::Table => 1,
        CanonicalNoiseKind::Flicker => 2,
    };
    let Some(expr_id) = args.get(name_index).copied() else {
        return Ok(None);
    };
    match &canonical_expression(model, mir, expr_id)?.kind {
        HirExprKind::StringLiteral { value } => Ok(Some(value.clone())),
        other => Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical equation {equation_index} {} noise name argument is {}, expected string",
                kind.as_str(),
                other.label()
            )
            .into(),
        }),
    }
}

fn validate_canonical_noise_entry_matches_source(
    model: &CompiledModel,
    source_index: usize,
    source: &CompiledNoiseSource,
    entry: &CanonicalNoiseEntry,
) -> JitResult<()> {
    let compiled_kind = compiled_noise_kind(source);
    if entry.kind != compiled_kind {
        return Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical noise source {source_index} kind '{}' does not match compiled kind '{}'",
                entry.kind.as_str(),
                compiled_kind.as_str()
            )
            .into(),
        });
    }
    if entry.name != source.name {
        return Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical noise source {source_index} name {:?} does not match compiled name {:?}",
                entry.name, source.name
            )
            .into(),
        });
    }
    if entry.exponent_expr.is_some() != source.exponent_program.is_some() {
        return Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical noise source {source_index} exponent presence does not match compiled model"
            )
            .into(),
        });
    }
    if let Some((compiled_points, _)) = &source.table {
        let Some(canonical_points) = &entry.table_points else {
            return Err(JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical noise source {source_index} is missing table point metadata"
                )
                .into(),
            });
        };
        if !noise_table_points_match(canonical_points, compiled_points) {
            return Err(JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical noise source {source_index} table points do not match compiled model"
                )
                .into(),
            });
        }
    }
    Ok(())
}

fn compiled_noise_kind(source: &CompiledNoiseSource) -> CanonicalNoiseKind {
    if source.table.is_some() {
        CanonicalNoiseKind::Table
    } else if source.exponent_program.is_some() {
        CanonicalNoiseKind::Flicker
    } else {
        CanonicalNoiseKind::White
    }
}

fn noise_table_points_match(canonical: &[(f64, f64)], compiled: &[(f64, f64)]) -> bool {
    canonical.len() == compiled.len()
        && canonical.iter().zip(compiled).all(|((cf, cp), (bf, bp))| {
            cf.to_bits() == bf.to_bits() && cp.to_bits() == bp.to_bits()
        })
}

fn require_canonical_noise_operand_count(
    model: &CompiledModel,
    equation_index: usize,
    kind: CanonicalNoiseKind,
    operands: &[ExprId],
    expected: usize,
) -> JitResult<()> {
    if operands.len() == expected {
        return Ok(());
    }
    Err(JitError::InvalidCanonicalIr {
        model: model.name.clone(),
        detail: format!(
            "canonical equation {equation_index} {} noise source has {} operands, expected {expected}",
            kind.as_str(),
            operands.len()
        )
        .into(),
    })
}

fn require_canonical_noise_arg_range(
    model: &CompiledModel,
    equation_index: usize,
    kind: CanonicalNoiseKind,
    actual: usize,
    min: usize,
    max: usize,
) -> JitResult<()> {
    if (min..=max).contains(&actual) {
        return Ok(());
    }
    Err(JitError::InvalidCanonicalIr {
        model: model.name.clone(),
        detail: format!(
            "canonical equation {equation_index} {} noise source has {actual} arguments, expected {min}..={max}",
            kind.as_str()
        )
        .into(),
    })
}

fn unsupported_canonical_noise_position(
    model: &CompiledModel,
    equation_index: usize,
    position: &str,
) -> JitError {
    JitError::InvalidCanonicalIr {
        model: model.name.clone(),
        detail: format!(
            "canonical equation {equation_index} places noise source in a {position}, which cannot be lowered as a native noise-analysis entry"
        )
        .into(),
    }
}

pub(crate) fn lower_static_condition_program(
    model: &CompiledModel,
    canonical_mir: Option<&MirModel>,
    stamp_index: usize,
    bytecode_program: &BytecodeProgram,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<NativeProgram> {
    if let Some(mir) = canonical_mir {
        let expr = canonical_static_condition_expr(model, mir, stamp_index)?;
        return NativeProgram::from_mir_expression(
            model.name.clone(),
            EntryKind::StaticCondition,
            mir,
            expr,
            limits,
        );
    }

    NativeProgram::from_bytecode(
        model.name.clone(),
        EntryKind::StaticCondition,
        bytecode_program,
        limits,
    )
}

fn canonical_static_condition_expr(
    model: &CompiledModel,
    canonical_mir: &MirModel,
    stamp_index: usize,
) -> JitResult<ExprId> {
    let equation =
        canonical_mir
            .equations
            .get(stamp_index)
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!("canonical equation {stamp_index} is outside equation table")
                    .into(),
            })?;
    extract_leading_static_condition(model, canonical_mir, stamp_index, equation.expression.id)
}

/// The statement guard the compiled model peeled into this equation's static
/// condition: the one `guard ? value : 0` wrapper the analyzer folds around a
/// guarded contribution. A conditional inside the value is the source's own
/// expression and stays in the residual, exactly as the compiled model keeps it.
///
/// An equation that sums several statements (`semantic::branch_equations`) is
/// their sum, left to right, and the compiled model peeled a condition from it
/// only because every statement carries the same one: the first statement's
/// guard is the equation's.
fn extract_leading_static_condition(
    model: &CompiledModel,
    mir: &MirModel,
    stamp_index: usize,
    root: ExprId,
) -> JitResult<ExprId> {
    let mut root = root;
    loop {
        match &canonical_expression(model, mir, root)?.kind {
            HirExprKind::Conditional {
                condition: guard,
                else_expr,
                ..
            } if is_canonical_zero(model, mir, *else_expr)? => return Ok(*guard),
            HirExprKind::Binary { op, left, .. } if op == "Add" => root = *left,
            _ => {
                return Err(JitError::InvalidCanonicalIr {
                    model: model.name.clone(),
                    detail: format!(
                        "canonical equation {stamp_index} is missing leading static-condition guard"
                    )
                    .into(),
                });
            }
        }
    }
}

fn is_canonical_zero(model: &CompiledModel, mir: &MirModel, expr_id: ExprId) -> JitResult<bool> {
    match &canonical_expression(model, mir, expr_id)?.kind {
        HirExprKind::Number { value, .. } => Ok(value.to_bits() == 0.0_f64.to_bits()),
        _ => Ok(false),
    }
}

fn canonical_expression<'a>(
    model: &CompiledModel,
    mir: &'a MirModel,
    expr_id: ExprId,
) -> JitResult<&'a HirExpression> {
    mir.expressions
        .get(usize::from(expr_id))
        .ok_or_else(|| JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!("canonical expression {expr_id} is outside MIR expression arena")
                .into(),
        })
}

fn append_canonical_frozen_derivative(
    mir: &mut MirModel,
    operand: ExprId,
    span: SourceSpanRef,
) -> ExprId {
    append_canonical_expr(
        mir,
        HirExprKind::Unary {
            op: crate::canonical_ir::FROZEN_DERIVATIVE_UNARY.into(),
            operand,
        },
        span,
    )
}

fn append_canonical_binary(
    mir: &mut MirModel,
    op: &'static str,
    left: ExprId,
    right: ExprId,
    span: SourceSpanRef,
) -> ExprId {
    append_canonical_expr(
        mir,
        HirExprKind::Binary {
            op: op.into(),
            left,
            right,
        },
        span,
    )
}

fn append_canonical_number(
    mir: &mut MirModel,
    value: f64,
    raw: &'static str,
    span: SourceSpanRef,
) -> ExprId {
    append_canonical_expr(
        mir,
        HirExprKind::Number {
            value,
            raw: raw.into(),
        },
        span,
    )
}

fn append_canonical_expr(mir: &mut MirModel, kind: HirExprKind, span: SourceSpanRef) -> ExprId {
    let id = ExprId::from(mir.expressions.len());
    mir.expressions.push(HirExpression { id, kind, span });
    id
}

fn validate_canonical_artifact_for_model(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
) -> JitResult<()> {
    validate_canonical_artifact_identity_for_model(model, artifact)?;

    Ok(())
}

pub(crate) fn validate_canonical_artifact_identity_for_model(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
) -> JitResult<()> {
    crate::canonical_compat::validate_canonical_artifact_identity_for_model(model, artifact)
        .map_err(|detail| JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: detail.into(),
        })
}

pub(crate) fn canonical_branch_unknown_runtime_map(
    model: &CompiledModel,
    mir: &MirModel,
) -> JitResult<Vec<BranchUnknownRuntimeMapping>> {
    if mir.branch_unknowns.is_empty() {
        return Ok(Vec::new());
    }

    let runtime_sources = model
        .branch_sources
        .iter()
        .enumerate()
        .map(|(index, source)| {
            Ok((
                index,
                source.declared_name.as_ref(),
                compiled_branch_endpoint(model, &source.pos)?,
                compiled_branch_endpoint(model, &source.neg)?,
            ))
        })
        .collect::<JitResult<Vec<_>>>()?;

    mir.branch_unknowns
        .iter()
        .map(|unknown| {
            let pos = canonical_branch_endpoint(model, mir, unknown.pos_node)?;
            let neg = canonical_branch_endpoint(model, mir, unknown.neg_node)?;
            let Some(mapping) =
                runtime_sources
                    .iter()
                    .find_map(|(index, source_name, source_pos, source_neg)| {
                        if *source_name != unknown.declared_name.as_ref() {
                            return None;
                        }
                        if *source_pos == pos && *source_neg == neg {
                            Some(BranchUnknownRuntimeMapping {
                                runtime_index: *index,
                                inverted: false,
                            })
                        } else if *source_pos == neg && *source_neg == pos {
                            Some(BranchUnknownRuntimeMapping {
                                runtime_index: *index,
                                inverted: true,
                            })
                        } else {
                            None
                        }
                    })
            else {
                return Err(JitError::InvalidCanonicalIr {
                    model: model.name.clone(),
                    detail: format!(
                        "canonical branch unknown {} for {} has no compiled solver branch source",
                        unknown.id,
                        format_current_pair(pos, neg)
                    )
                    .into(),
                });
            };
            Ok(mapping)
        })
        .collect()
}

fn compiled_branch_endpoint(model: &CompiledModel, index: &StampIndex) -> JitResult<usize> {
    match index {
        StampIndex::Terminal(term) if *term < model.num_terminals => Ok(*term),
        StampIndex::Terminal(term) => Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "compiled branch source terminal {term} exceeds terminal count {}",
                model.num_terminals
            )
            .into(),
        }),
        StampIndex::Internal(internal) if *internal < model.internal_nodes => {
            Ok(model.num_terminals + *internal)
        }
        StampIndex::Internal(internal) => Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),

            detail: format!(
                "compiled branch source internal node {internal} exceeds internal node count {}",
                model.internal_nodes
            )
            .into(),
        }),
        StampIndex::Ground => Ok(CURRENT_PAIR_GROUND),
        StampIndex::Branch(branch) => Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "compiled branch source endpoint unexpectedly references branch {branch}"
            )
            .into(),
        }),
    }
}

fn canonical_branch_endpoint(
    model: &CompiledModel,
    mir: &MirModel,
    node_id: Option<NodeId>,
) -> JitResult<usize> {
    let Some(node_id) = node_id else {
        return Ok(CURRENT_PAIR_GROUND);
    };
    let node_index = usize::from(node_id);
    let node = mir
        .nodes
        .get(node_index)
        .filter(|node| node.id == node_id)
        .ok_or_else(|| JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!("canonical branch endpoint node {node_id} is outside MIR node table")
                .into(),
        })?;

    if node.is_external {
        let Some(terminal_name) = model.terminal_names.get(node_index) else {
            return Err(JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical branch endpoint terminal {node_index} exceeds compiled terminal count {}",
                    model.num_terminals
                )
                .into(),
            });
        };
        if terminal_name != &node.name {
            return Err(JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical branch endpoint terminal {node_index} names '{}' but compiled terminal is '{}'",
                    node.name, terminal_name
                )
                .into(),
            });
        }
        return Ok(node_index);
    }

    let external_count = mir.nodes.iter().filter(|node| node.is_external).count();
    let internal_index =
        node_index
            .checked_sub(external_count)
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical internal branch endpoint {} appears before external nodes",
                    node.name
                )
                .into(),
            })?;
    if internal_index < model.internal_nodes {
        return Ok(model.num_terminals + internal_index);
    }

    Err(JitError::InvalidCanonicalIr {
        model: model.name.clone(),
        detail: format!(
            "canonical branch endpoint internal node {internal_index} exceeds compiled internal node count {}",
            model.internal_nodes
        )
        .into(),
    })
}

fn lower_stamp_value_program(
    model: &CompiledModel,
    canonical_mir: Option<&MirModel>,
    stamp_index: usize,
    bytecode_program: &crate::codegen::BytecodeProgram,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<NativeProgram> {
    if let Some(mir) = canonical_mir {
        return NativeProgram::from_mir_equation(
            model.name.clone(),
            EntryKind::StampValue,
            mir,
            canonical_equation_id(model, stamp_index)?,
            limits,
        );
    }

    NativeProgram::from_bytecode(
        model.name.clone(),
        EntryKind::StampValue,
        bytecode_program,
        limits,
    )
}

/// The noise replay and every injection gain, lowered from the bytecode the
/// interpreter ran.
///
/// The replay is the live part of the module's noise pass, chosen and filtered
/// exactly as [`crate::device`] replayed it: live with respect to what the gains
/// read, with no task and no initialization. Each gain is its own value entry,
/// read where every contribution current has been published.
///
/// A replay or a gain that cannot be lowered refuses the measurement rather
/// than failing the image: it names a construct only noise depends on, so
/// every other analysis still runs and a noise analysis of the module reports
/// the refusal.
fn lower_noise_measurement(
    model: &CompiledModel,
    limits: NativeLoweringLimits<'_>,
) -> NativeNoisePlan {
    lower_noise_gains(model, limits).unwrap_or_else(|error| NativeNoisePlan {
        refused: Some(error.to_string()),
        ..NativeNoisePlan::default()
    })
}

/// [`lower_noise_measurement`], failing on the first replay step or gain
/// that cannot be lowered.
fn lower_noise_gains(
    model: &CompiledModel,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<NativeNoisePlan> {
    let limits = limits.with_row_integration_read_as_zero();
    let live = crate::device::noise_gain_live_variables(model);
    let replay = lower_noise_replay(model, model.noise_assignment_replay(), &live, limits)?;
    let mut replay_reads = AssignmentDependencies::default();
    collect_assignment_dependencies(&replay, &mut replay_reads);
    let mut gains = Vec::with_capacity(model.noise_sources.len());
    let mut gain_reads = Vec::with_capacity(model.noise_sources.len());
    for (process, source) in model.noise_sources.iter().enumerate() {
        let limits = limits.with_derivative_column(crate::vm::DerivativeColumn::Noise(process));
        let mut programs = Vec::with_capacity(source.injections.len());
        let mut reads = Vec::with_capacity(source.injections.len());
        for injection in &source.injections {
            let program = PlanProgram::Postfix(NativeProgram::from_bytecode(
                model.name.clone(),
                EntryKind::StampValue,
                &injection.gain_program,
                limits,
            )?);
            reads.push(NoiseEntryReads::of_program(&program));
            programs.push(program);
        }
        gains.push(programs);
        gain_reads.push(reads);
    }
    Ok(NativeNoisePlan {
        refused: None,
        replay,
        gains,
        metadata: Default::default(),
        reads: NativeNoiseReads {
            replay: NoiseEntryReads {
                current_pairs: replay_reads.current_pairs,
                prior_currents: replay_reads.prior_currents,
                branch_unknowns: replay_reads.branch_unknowns,
            },
            metadata: NoiseEntryReads::default(),
            gains: gain_reads,
        },
    })
}

/// `steps`, as the noise replay runs them: only the steps `live` marks, and
/// neither a task nor an initialization among them.
fn lower_noise_replay(
    model: &CompiledModel,
    steps: &[AssignmentStep],
    live: &[bool],
    limits: NativeLoweringLimits<'_>,
) -> JitResult<Vec<NativeAssignment>> {
    let mut lowered = Vec::new();
    if live.is_empty() {
        return Ok(lowered);
    }
    for step in steps {
        if !assignment_step_is_live(step, live, AssignmentEffects::SkipTasks) {
            continue;
        }
        match step {
            AssignmentStep::Task(_) | AssignmentStep::Initialization { .. } => {}
            AssignmentStep::Assign(_) | AssignmentStep::AssignIndexed { .. } => {
                lowered.push(lower_assignment_step_with_limits(model, step, limits)?);
            }
            AssignmentStep::Loop { condition, body } => {
                let condition = NativeProgram::from_bytecode(
                    model.name.clone(),
                    EntryKind::Assignment,
                    condition,
                    limits,
                )?;
                let body = lower_noise_replay(model, body, live, limits)?;
                lowered.push(NativeAssignment::Loop { condition, body });
            }
        }
    }
    Ok(lowered)
}

#[derive(Debug, Default)]
struct AssignmentDependencies {
    current_pairs: Vec<usize>,
    prior_currents: Vec<usize>,
    branch_unknowns: Vec<usize>,
}

fn lower_assignment_phases(
    model: &CompiledModel,
    canonical_artifact: Option<&CanonicalIrArtifact>,
    limits: NativeLoweringLimits<'_>,
    policy: AssignmentRootPolicy,
    postfix_reads: Option<Vec<bool>>,
) -> JitResult<(
    Vec<NativeAssignment>,
    Vec<NativeAssignment>,
    AssignmentDependencies,
    AssignmentDependencies,
)> {
    let (mut assignments, mut post_assignments) = match canonical_artifact {
        Some(artifact) => {
            refuse_pre_current_variable_produced_after_a_current(model, &artifact.mir, limits)?;
            let mut assignments = lower_live_canonical_assignment_statements(
                model,
                &artifact.hir,
                &artifact.mir,
                limits,
                policy,
                postfix_reads,
            )?;
            let slots =
                crate::analog_occurrences::counter_slots(model, artifact).map_err(|error| {
                    JitError::InvalidCanonicalIr {
                        model: model.name.clone(),
                        detail: error.to_string().into(),
                    }
                })?;
            track_analog_counter_writes(&mut assignments, &slots)?;
            let post_assignments = split_canonical_assignment_phases(&mut assignments);
            (assignments, post_assignments)
        }
        None => {
            let live_assignment_steps = live_native_assignment_steps(model);
            let assignments = live_assignment_steps
                .iter()
                .filter(|step| !matches!(step, AssignmentStep::Initialization { .. }))
                .map(|step| lower_assignment_step_with_limits(model, step, limits))
                .collect::<JitResult<Vec<_>>>()?;
            (assignments, Vec::new())
        }
    };
    for phase in [&mut assignments, &mut post_assignments] {
        super::assignment::mark_fixed_guards(
            phase,
            &model.variable_names,
            &model.event_state_variables,
        );
    }
    let mut assignment_dependencies = AssignmentDependencies::default();
    collect_assignment_dependencies(&assignments, &mut assignment_dependencies);
    let mut post_assignment_dependencies = AssignmentDependencies::default();
    collect_assignment_dependencies(&post_assignments, &mut post_assignment_dependencies);
    Ok((
        assignments,
        post_assignments,
        assignment_dependencies,
        post_assignment_dependencies,
    ))
}

fn track_analog_counter_writes(
    assignments: &mut [NativeAssignment],
    slots: &[usize],
) -> JitResult<()> {
    if slots.is_empty() {
        return Ok(());
    }
    for assignment in assignments {
        match assignment {
            NativeAssignment::Direct { var_index, program }
                if slots.binary_search(var_index).is_ok() =>
            {
                program.record_analog_counter(*var_index, None)?;
            }
            NativeAssignment::Indexed {
                base,
                len,
                lower,
                index,
                value,
            } if slots.binary_search(base).is_ok() => {
                value.record_analog_counter(*base, Some((index, *len, *lower)))?;
            }
            NativeAssignment::Loop { body, .. } => track_analog_counter_writes(body, slots)?,
            _ => {}
        }
    }
    Ok(())
}

fn split_canonical_assignment_phases(
    assignments: &mut Vec<NativeAssignment>,
) -> Vec<NativeAssignment> {
    let Some(split_index) = assignments
        .iter()
        .position(native_assignment_reads_contribution_current)
    else {
        return Vec::new();
    };
    assignments.split_off(split_index)
}

/// Refuse a module that needs a variable before the currents that produce it.
///
/// A variable the equations read before the contribution currents exist may not
/// be one the currents produce. The refusal is a statement about the *module*,
/// and it is read off the module's own statements for that reason: a plan route
/// is not allowed to decide whether the module is well formed, and the pass a
/// plan emits is the one thing here that varies.
///
/// It has to stay a refusal, on every route, because the routes do not agree on
/// what such a module means. A CFG plan reads the contribution accumulated so
/// far, which before the first write of a branch is zero; the postfix plan's
/// pass, the bytecode interpreter and the small-signal replay all read the
/// current cache, which holds the previous evaluation's total. One source, two
/// numbers, and a deck that ran a DC sweep and an AC sweep would get one of
/// each.
///
/// `emitted` is the set of slots a pass would publish, so a dead statement
/// cannot make a well-formed module fail: an assignment nothing reads is not
/// emitted, and the current it reads is never fetched.
fn refuse_pre_current_variable_produced_after_a_current(
    model: &CompiledModel,
    mir: &MirModel,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<()> {
    let emitted = live_assignment_slots(model);
    let mut post_targets = vec![false; model.num_variables];
    let mut after_current = false;
    mark_assignment_targets_after_a_current_read(
        &model.assignment_steps,
        &emitted,
        &mut after_current,
        &mut post_targets,
    );
    if !after_current {
        return Ok(());
    }

    let mut pre_current_roots = vec![false; model.num_variables];
    mark_canonical_entry_variable_roots(model, mir, limits, false, &mut pre_current_roots)?;
    propagate_live_assignment_slots(
        &model.assignment_steps,
        &mut pre_current_roots,
        AssignmentEffects::IncludeTasks,
    );

    if let Some(slot) = post_targets
        .iter()
        .zip(&pre_current_roots)
        .position(|(post, required)| *post && *required)
    {
        let name = model
            .variable_names
            .get(slot)
            .map(SmolStr::as_str)
            .unwrap_or("<unnamed>");
        return Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "assignment variable '{name}' (slot {slot}) depends on a contribution current but is required before contribution-current evaluation"
            )
            .into(),
        });
    }

    Ok(())
}

/// Mark every slot an emitted assignment writes at or after the module's first
/// emitted read of a contribution current, and say whether there was one.
///
/// A loop counts as one statement, exactly as it does when the lowered pass is
/// partitioned: a loop whose body reads a current puts its whole body after the
/// boundary, because the trips run in an order the split cannot cut through.
fn mark_assignment_targets_after_a_current_read(
    steps: &[AssignmentStep],
    emitted: &[bool],
    after_current: &mut bool,
    targets: &mut [bool],
) {
    for step in steps {
        if !assignment_step_is_live(step, emitted, AssignmentEffects::IncludeTasks) {
            continue;
        }
        if !*after_current && bytecode_assignment_step_reads_current(step) {
            *after_current = true;
        }
        if *after_current {
            mark_bytecode_assignment_targets(std::slice::from_ref(step), targets);
        }
    }
}

pub(crate) fn bytecode_assignment_step_reads_current(step: &AssignmentStep) -> bool {
    match step {
        AssignmentStep::Initialization { .. } => false,
        AssignmentStep::Task(task) => task.expressions().any(bytecode_program_reads_current),
        AssignmentStep::Assign(assignment) => bytecode_program_reads_current(&assignment.program),
        AssignmentStep::AssignIndexed { index, value, .. } => {
            bytecode_program_reads_current(index) || bytecode_program_reads_current(value)
        }
        AssignmentStep::Loop { condition, body } => {
            bytecode_program_reads_current(condition)
                || body.iter().any(bytecode_assignment_step_reads_current)
        }
    }
}

fn bytecode_program_reads_current(program: &BytecodeProgram) -> bool {
    program
        .instructions
        .iter()
        .any(|instruction| matches!(instruction, Instruction::PushCurrent(_, _)))
}

pub(crate) fn mark_bytecode_assignment_targets(steps: &[AssignmentStep], targets: &mut [bool]) {
    for step in steps {
        match step {
            AssignmentStep::Initialization { .. } => {}
            AssignmentStep::Task(_) => {}
            AssignmentStep::Assign(assignment) => {
                if let Some(target) = targets.get_mut(assignment.var_index) {
                    *target = true;
                }
            }
            AssignmentStep::AssignIndexed { base, len, .. } => {
                let end = base.saturating_add(*len).min(targets.len());
                for target in targets.iter_mut().take(end).skip(*base) {
                    *target = true;
                }
            }
            AssignmentStep::Loop { body, .. } => mark_bytecode_assignment_targets(body, targets),
        }
    }
}

fn native_assignment_reads_contribution_current(assignment: &NativeAssignment) -> bool {
    match assignment {
        NativeAssignment::Task(task) => task
            .expressions()
            .any(native_program_reads_contribution_current),
        NativeAssignment::Direct { program, .. } => {
            native_program_reads_contribution_current(program)
        }
        NativeAssignment::Indexed { index, value, .. } => {
            native_program_reads_contribution_current(index)
                || native_program_reads_contribution_current(value)
        }
        NativeAssignment::Loop { condition, body } => {
            native_program_reads_contribution_current(condition)
                || body
                    .iter()
                    .any(native_assignment_reads_contribution_current)
        }
    }
}

fn native_program_reads_contribution_current(program: &NativeProgram) -> bool {
    !program.current_pair_dependencies().is_empty()
        || !program.prior_current_dependencies().is_empty()
}

fn collect_assignment_dependencies(
    assignments: &[NativeAssignment],
    dependencies: &mut AssignmentDependencies,
) {
    for assignment in assignments {
        match assignment {
            NativeAssignment::Task(task) => {
                for program in task.expressions() {
                    collect_assignment_program_dependencies(program, dependencies);
                }
            }
            NativeAssignment::Direct { program, .. } => {
                collect_assignment_program_dependencies(program, dependencies);
            }
            NativeAssignment::Indexed { index, value, .. } => {
                collect_assignment_program_dependencies(index, dependencies);
                collect_assignment_program_dependencies(value, dependencies);
            }
            NativeAssignment::Loop { condition, body } => {
                collect_assignment_program_dependencies(condition, dependencies);
                collect_assignment_dependencies(body, dependencies);
            }
        }
    }
}

fn collect_assignment_program_dependencies(
    program: &NativeProgram,
    dependencies: &mut AssignmentDependencies,
) {
    push_unique_indices(
        &mut dependencies.current_pairs,
        program.current_pair_dependencies(),
    );
    push_unique_indices(
        &mut dependencies.prior_currents,
        program.prior_current_dependencies(),
    );
    push_unique_indices(
        &mut dependencies.branch_unknowns,
        program.branch_unknown_dependencies(),
    );
}

fn push_unique_indices(target: &mut Vec<usize>, source: &[usize]) {
    for index in source {
        if !target.contains(index) {
            target.push(*index);
        }
    }
}

fn live_native_assignment_steps(model: &CompiledModel) -> Vec<AssignmentStep> {
    let live = live_assignment_slots(model);
    filter_live_assignment_steps(&model.assignment_steps, &live)
}

fn live_assignment_slots(model: &CompiledModel) -> Vec<bool> {
    let mut live = native_assignment_roots(model);
    propagate_live_assignment_slots(
        &model.assignment_steps,
        &mut live,
        AssignmentEffects::IncludeTasks,
    );
    live
}

pub(crate) fn requires_source_evaluation(model: &CompiledModel) -> bool {
    fn has_tasks(steps: &[AssignmentStep]) -> bool {
        steps.iter().any(|step| match step {
            AssignmentStep::Task(_) => true,
            AssignmentStep::Loop { body, .. } => has_tasks(body),
            _ => false,
        })
    }
    // Task arguments must use the reaching source values and canonical AD.
    // Branch kinds are accepted discontinuity state, but their writes are
    // ordinary source evaluation. They cannot replay a procedural event when
    // named values are observed. The canonical prelude publishes their candidates.
    // Resettable integrals also consume the current reset and IC after
    // evaluation. The ordinary prelude publishes only the retained origin.
    has_tasks(&model.assignment_steps)
        || model.evaluation_input_variables.iter().any(|&origin| {
            crate::semantic::integral_temporaries(&model.variable_names, origin).is_some()
        })
        || model.event_state_variables.iter().any(|slot| {
            model
                .evaluation_input_variables
                .binary_search(slot)
                .is_err()
                && model.switch_branch_variables.binary_search(slot).is_err()
        })
}

pub(crate) fn live_canonical_assignment_slots(
    model: &CompiledModel,
    mir: &MirModel,
    limits: NativeLoweringLimits<'_>,
    policy: AssignmentRootPolicy,
    postfix_reads: Option<Vec<bool>>,
) -> JitResult<Vec<bool>> {
    let have_entries = postfix_reads.is_some();
    let mut live = postfix_reads.unwrap_or_else(|| vec![false; model.num_variables]);
    for name in mir
        .digital_observations
        .iter()
        .filter(|_| policy != AssignmentRootPolicy::CfgSourceEvaluation)
    {
        let slot = model
            .variable_names
            .iter()
            .position(|variable| variable == name)
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!("digital observation names missing analog variable `{name}`")
                    .into(),
            })?;
        let retained = live
            .get_mut(slot)
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!("digital observation `{name}` exceeds variable storage").into(),
            })?;
        *retained = true;
    }
    match policy {
        AssignmentRootPolicy::CfgSourceEvaluation => {
            mark_static_condition_variable_roots(model, mir, limits, &mut live)?;
        }
        AssignmentRootPolicy::PostfixEntries => {
            mark_observable_variable_roots(model, &mut live);
            if !have_entries {
                mark_canonical_entry_variable_roots(model, mir, limits, true, &mut live)?;
            }
            mark_effect_assignment_roots(model, &model.assignment_steps, &mut live);
        }
        AssignmentRootPolicy::CfgPreludeSlots => {
            mark_cfg_plan_variable_roots(model, mir, limits, &mut live)?;
        }
        // The observable set, and nothing beyond it: this pass exists to
        // publish those names and runs no entry that could read anything else.
        #[cfg(all(test, feature = "native", target_arch = "x86_64"))]
        AssignmentRootPolicy::ObservationPass => mark_observable_variable_roots(model, &mut live),
    }
    propagate_live_assignment_slots(
        &model.assignment_steps,
        &mut live,
        if policy == AssignmentRootPolicy::CfgSourceEvaluation {
            AssignmentEffects::SkipTasks
        } else {
            AssignmentEffects::IncludeTasks
        },
    );
    Ok(live)
}

struct AssignmentShadowIndex<'hir> {
    cells: HashMap<&'hir str, (&'hir str, i64)>,
    scalar: HashMap<String, Vec<ScalarDerivativeShadow>>,
    arrays: HashMap<String, Vec<ArrayDerivativeShadow>>,
    other_arrays: HashMap<String, Vec<OtherArrayDerivativeShadow>>,
}

#[derive(Default)]
struct AssignmentProgramCursor<'a> {
    tasks_in_cfg: bool,
    tasks: HashMap<
        u32,
        &'a crate::analog_tasks::AnalogTaskCall<
            BytecodeProgram,
            crate::canonical_ir::SourceSpanRef,
        >,
    >,
    scalar: HashMap<usize, Vec<ScalarAssignmentSite<'a>>>,
    scalar_next: HashMap<usize, usize>,
    indexed: HashMap<(usize, usize, i64), Vec<IndexedAssignmentSite<'a>>>,
    indexed_next: HashMap<(usize, usize, i64), usize>,
    staging_slots: HashSet<usize>,
    emitted_staging: HashSet<usize>,
}

#[derive(Clone, Copy)]
struct ScalarAssignmentSite<'a> {
    program: &'a BytecodeProgram,
    staging: Option<&'a [AssignmentStep]>,
    shadows: &'a [AssignmentStep],
}

#[derive(Clone, Copy)]
struct IndexedAssignmentSite<'a> {
    index: &'a BytecodeProgram,
    value: &'a BytecodeProgram,
    staging: Option<&'a [AssignmentStep]>,
    shadows: &'a [AssignmentStep],
}

impl<'a> AssignmentProgramCursor<'a> {
    fn for_model(model: &'a CompiledModel, hir: &HirModel) -> JitResult<Self> {
        let declared: HashSet<_> = hir.variables.iter().map(|var| var.name.as_str()).collect();
        let mut cursor = Self {
            staging_slots: model
                .variable_names
                .iter()
                .enumerate()
                .filter_map(|(slot, name)| {
                    (name.starts_with(crate::derivative_rules::DDX_UPDATE_PREFIX)
                        && !declared.contains(name.as_str()))
                    .then_some(slot)
                })
                .collect(),
            ..Self::default()
        };
        cursor.collect_steps(model, &model.assignment_steps)?;
        Ok(cursor)
    }

    fn collect_steps(
        &mut self,
        model: &CompiledModel,
        steps: &'a [AssignmentStep],
    ) -> JitResult<()> {
        let mut positions = HashMap::new();
        for (position, step) in steps.iter().enumerate() {
            match step {
                AssignmentStep::Initialization { .. } => {}
                AssignmentStep::Task(task) => {
                    self.tasks.insert(task.site, task);
                }
                AssignmentStep::Assign(assignment) => {
                    let staging = staged_assignments::prefix_start(
                        model,
                        &assignment.program,
                        &self.staging_slots,
                        &positions,
                    )?
                    .map(|start| &steps[start..=position]);
                    self.scalar.entry(assignment.var_index).or_default().push(
                        ScalarAssignmentSite {
                            program: &assignment.program,
                            staging,
                            shadows: shadow_writes::preceding(model, steps, position),
                        },
                    );
                    if self.staging_slots.contains(&assignment.var_index) {
                        positions.insert(assignment.var_index, position);
                    }
                }
                AssignmentStep::AssignIndexed {
                    base,
                    len,
                    lower,
                    index,
                    value,
                    ..
                } => {
                    let start = [index, value]
                        .into_iter()
                        .filter_map(|program| {
                            staged_assignments::prefix_start(
                                model,
                                program,
                                &self.staging_slots,
                                &positions,
                            )
                            .transpose()
                        })
                        .collect::<JitResult<Vec<_>>>()?
                        .into_iter()
                        .min();
                    self.indexed.entry((*base, *len, *lower)).or_default().push(
                        IndexedAssignmentSite {
                            index,
                            value,
                            staging: start.map(|start| &steps[start..=position]),
                            shadows: shadow_writes::preceding(model, steps, position),
                        },
                    );
                }
                AssignmentStep::Loop { body, .. } => self.collect_steps(model, body)?,
            }
        }
        Ok(())
    }

    fn next_scalar(&mut self, var_index: usize) -> Option<&'a BytecodeProgram> {
        self.next_scalar_site(var_index).map(|site| site.program)
    }

    fn next_scalar_site(&mut self, var_index: usize) -> Option<ScalarAssignmentSite<'a>> {
        let next = self.scalar_next.entry(var_index).or_default();
        let program = self
            .scalar
            .get(&var_index)
            .and_then(|programs| programs.get(*next))
            .copied();
        *next += usize::from(program.is_some());
        program
    }

    fn next_indexed(
        &mut self,
        base: usize,
        len: usize,
        lower: i64,
    ) -> Option<IndexedAssignmentSite<'a>> {
        let key = (base, len, lower);
        let next = self.indexed_next.entry(key).or_default();
        let programs = self
            .indexed
            .get(&key)
            .and_then(|programs| programs.get(*next))
            .copied();
        *next += usize::from(programs.is_some());
        programs
    }
}

struct ScalarDerivativeShadow {
    var_index: usize,
    name: SmolStr,
    axes: Vec<CanonicalDerivativeAxis>,
}

struct ArrayDerivativeShadow {
    suffix: String,
    axes: Vec<CanonicalDerivativeAxis>,
    base: usize,
    len: usize,
    lower: i64,
}

struct OtherArrayDerivativeShadow {
    slot: usize,
    logical_index: i64,
    name: SmolStr,
    grouped_noise: bool,
}

struct ArrayDerivativeShadowAccumulator {
    axes: Vec<CanonicalDerivativeAxis>,
    slots: Vec<(i64, usize)>,
}

impl<'hir> AssignmentShadowIndex<'hir> {
    fn for_model(
        model: &CompiledModel,
        hir: &'hir HirModel,
        snapshots: &ReachingSnapshotCopies,
    ) -> JitResult<Self> {
        // A scalar snapshot of an array element (and its derivatives) belongs
        // to the copy program, never to the array's indexed shadow writes.
        let copies: HashSet<usize> = snapshots.groups.values().flatten().copied().collect();
        // A single HIR layout owns both dynamic writes and scalar writes
        // to known elements. A bracketed name alone cannot identify a cell
        // or give its offset in a multidimensional run.
        let mut cells = HashMap::new();
        for array in &hir.arrays {
            let base = usize::from(array.base);
            let end = base.saturating_add(array.len as usize);
            let elements =
                hir.variables
                    .get(base..end)
                    .ok_or_else(|| JitError::InvalidCanonicalIr {
                        model: model.name.clone(),
                        detail: format!(
                            "array '{}' extends past the HIR variable table",
                            array.name
                        )
                        .into(),
                    })?;
            for (offset, element) in elements.iter().enumerate() {
                let index = checked_logical_index(model, &array.name, array.lower, offset)?;
                cells.insert(element.name.as_str(), (array.name.as_str(), index));
            }
        }
        let mut scalar: HashMap<String, Vec<ScalarDerivativeShadow>> = HashMap::new();
        let mut array_accumulators: HashMap<(String, String), ArrayDerivativeShadowAccumulator> =
            HashMap::new();
        let mut array_order: Vec<(String, String)> = Vec::new();
        let mut other_arrays: HashMap<String, Vec<OtherArrayDerivativeShadow>> = HashMap::new();

        for (slot, name) in model.variable_names.iter().enumerate() {
            let name_str = name.as_str();
            if copies.contains(&slot) {
                continue;
            }
            if !cells.is_empty()
                && let Some((base, raw_suffix)) = name_str.split_once(SHADOW_MARKER)
                && let Some(&(array_name, logical_index)) = cells.get(base)
            {
                let suffix = &name_str[base.len()..];
                if let Some(axes) = derivative_shadow_axes_from_suffix(raw_suffix) {
                    let key = (array_name.to_string(), suffix.to_string());
                    if !array_accumulators.contains_key(&key) {
                        array_order.push(key.clone());
                    }
                    array_accumulators
                        .entry(key)
                        .or_insert_with(|| ArrayDerivativeShadowAccumulator {
                            axes,
                            slots: Vec::new(),
                        })
                        .slots
                        .push((logical_index, slot));
                } else {
                    other_arrays
                        .entry(array_name.to_string())
                        .or_default()
                        .push(OtherArrayDerivativeShadow {
                            slot,
                            logical_index,
                            name: name.clone(),
                            grouped_noise: grouped_noise_shadow_suffix(model, raw_suffix),
                        });
                }
                continue;
            }

            let Some((base, axes)) = scalar_derivative_shadow(name_str) else {
                continue;
            };
            scalar
                .entry(base.to_string())
                .or_default()
                .push(ScalarDerivativeShadow {
                    var_index: slot,
                    name: name.clone(),
                    axes,
                });
        }

        let mut arrays: HashMap<String, Vec<ArrayDerivativeShadow>> = HashMap::new();
        for key in array_order {
            let Some(mut accumulator) = array_accumulators.remove(&key) else {
                continue;
            };
            accumulator.slots.sort_by_key(|(index, _)| *index);
            let Some((lower, base)) = accumulator.slots.first().copied() else {
                continue;
            };
            for (offset, (logical_index, slot)) in accumulator.slots.iter().enumerate() {
                let expected_index = checked_logical_index(model, key.0.as_str(), lower, offset)?;
                let expected_slot = base + offset;
                if *logical_index != expected_index || *slot != expected_slot {
                    return Err(JitError::InvalidCanonicalIr {
                        model: model.name.clone(),
                        detail: format!(
                            "canonical indexed assignment '{}' shadow suffix '{}' is not contiguous in compiled variable storage",
                            key.0, key.1
                        )
                        .into(),
                    });
                }
            }
            arrays
                .entry(key.0)
                .or_default()
                .push(ArrayDerivativeShadow {
                    suffix: key.1,
                    axes: accumulator.axes,
                    base,
                    len: accumulator.slots.len(),
                    lower,
                });
        }

        // Higher orders read lower-order shadows of the old value. Publish
        // them first when an assignment updates a variable or array in place.
        for shadows in scalar.values_mut() {
            shadows.sort_by_key(|shadow| std::cmp::Reverse(shadow.axes.len()));
        }
        for shadows in arrays.values_mut() {
            shadows.sort_by_key(|shadow| std::cmp::Reverse(shadow.axes.len()));
        }

        Ok(Self {
            cells,
            scalar,
            arrays,
            other_arrays,
        })
    }

    fn scalar_shadows(&self, target_name: &str) -> &[ScalarDerivativeShadow] {
        self.scalar.get(target_name).map_or(&[], Vec::as_slice)
    }

    fn array_shadows(&self, array_name: &str) -> &[ArrayDerivativeShadow] {
        self.arrays.get(array_name).map_or(&[], Vec::as_slice)
    }

    fn other_array_shadows(&self, array_name: &str) -> &[OtherArrayDerivativeShadow] {
        self.other_arrays.get(array_name).map_or(&[], Vec::as_slice)
    }
}

fn checked_logical_upper_bound(
    model: &CompiledModel,
    label: &str,
    lower: i64,
    len: usize,
) -> JitResult<i128> {
    let len = i64::try_from(len).map_err(|_| JitError::InvalidCanonicalIr {
        model: model.name.clone(),
        detail: format!("canonical indexed assignment '{label}' length {len} does not fit i64")
            .into(),
    })?;
    // The exclusive end can be i64::MAX + 1 for a valid final element.
    let upper = i128::from(lower) + i128::from(len);
    (upper <= i128::from(i64::MAX) + 1).then_some(upper).ok_or_else(|| JitError::InvalidCanonicalIr {
        model: model.name.clone(),
        detail: format!(
            "canonical indexed assignment '{label}' logical range {lower} plus length {len} overflows i64"
        )
        .into(),
    })
}

pub(crate) fn checked_logical_index(
    model: &CompiledModel,
    label: &str,
    lower: i64,
    offset: usize,
) -> JitResult<i64> {
    let offset = i64::try_from(offset).map_err(|_| JitError::InvalidCanonicalIr {
        model: model.name.clone(),
        detail: format!("canonical indexed assignment '{label}' offset {offset} does not fit i64")
            .into(),
    })?;
    lower
        .checked_add(offset)
        .ok_or_else(|| JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical indexed assignment '{label}' logical index {lower} plus offset {offset} overflows i64"
            )
            .into(),
        })
}

pub(crate) fn ranges_overlap(
    model: &CompiledModel,
    label: &str,
    left_lower: i64,
    left_len: usize,
    right_lower: i64,
    right_len: usize,
) -> JitResult<bool> {
    let left_upper = checked_logical_upper_bound(model, label, left_lower, left_len)?;
    let right_upper = checked_logical_upper_bound(model, label, right_lower, right_len)?;
    Ok(i128::from(left_lower) < right_upper && i128::from(right_lower) < left_upper)
}

fn lower_live_canonical_assignment_statements(
    model: &CompiledModel,
    hir: &HirModel,
    mir: &MirModel,
    limits: NativeLoweringLimits<'_>,
    policy: AssignmentRootPolicy,
    postfix_reads: Option<Vec<bool>>,
) -> JitResult<Vec<NativeAssignment>> {
    let live = live_canonical_assignment_slots(model, mir, limits, policy, postfix_reads)?;
    let snapshots = ReachingSnapshotCopies::for_model(model)?;
    let shadow_index = AssignmentShadowIndex::for_model(model, hir, &snapshots)?;
    let mut program_cursor = AssignmentProgramCursor::for_model(model, hir)?;
    program_cursor.tasks_in_cfg = policy == AssignmentRootPolicy::CfgSourceEvaluation;
    let mut assignments = snapshots.lower_after(model, None, &live, &mut program_cursor, limits)?;
    for (index, statement) in hir.statements.iter().enumerate() {
        assignments.extend(lower_canonical_assignment_statement(
            model,
            hir,
            mir,
            statement,
            &live,
            &shadow_index,
            &mut program_cursor,
            limits,
        )?);
        assignments.extend(snapshots.lower_after(
            model,
            Some(index),
            &live,
            &mut program_cursor,
            limits,
        )?);
    }
    staged_assignments::validate_complete(model, &live, &program_cursor)?;
    Ok(assignments)
}

/// The snapshot copies this route has to place, grouped by the statement each
/// one follows.
///
/// The copies are in `model.assignment_steps` and nowhere in the canonical HIR,
/// because [`crate::reaching_definition`] splices them into the compiled
/// sequence after the canonical IR is built from the same analyzed module. A
/// route that replays statements therefore never reaches them, and the slots
/// they write stay zero — which is the whole defect on this route.
/// [`crate::ir::ReachingSnapshotPlan`] says which statement each copy belongs
/// after; this places it there, with the copy's own compiled program.
struct ReachingSnapshotCopies {
    /// Slots to copy, keyed by the statement they follow. `None` is the group
    /// that runs before the block's first statement.
    groups: HashMap<Option<usize>, Vec<usize>>,
}

impl ReachingSnapshotCopies {
    fn for_model(model: &CompiledModel) -> JitResult<Self> {
        let mut groups: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
        let mut definitions = HashMap::with_capacity(model.reaching_snapshots.copies.len());
        for copy in &model.reaching_snapshots.copies {
            let name = model
                .variable_names
                .get(copy.slot)
                .ok_or_else(|| JitError::InvalidCanonicalIr {
                    model: model.name.clone(),
                    detail: format!(
                        "reaching-definition snapshot slot {} is outside the compiled variable table",
                        copy.slot
                    )
                    .into(),
                })?;
            definitions.insert(name.as_str(), copy.definition_statement);
            groups
                .entry(copy.definition_statement)
                .or_default()
                .push(copy.slot);
        }
        // Derivative shadows run with the copy they differentiate. Scan the
        // slot table once even when an entire array has to be captured.
        if !definitions.is_empty() {
            for (slot, shadow) in model.variable_names.iter().enumerate() {
                for (end, _) in shadow.match_indices(SHADOW_MARKER) {
                    if let Some(&site) = definitions.get(&shadow[..end]) {
                        groups.entry(site).or_default().push(slot);
                        break;
                    }
                }
            }
        }
        for group in groups.values_mut() {
            group.sort_unstable();
            group.dedup();
        }
        Ok(Self { groups })
    }

    /// Lower the copies that follow `statement`, advancing the shared program
    /// cursor over their compiled programs.
    ///
    /// Every slot here is written exactly once in the whole module — a snapshot
    /// captures one definition and a shadow of one — so the cursor's occurrence
    /// counting resolves each to the copy's own program whatever order the
    /// statements around it claimed theirs in.
    fn lower_after(
        &self,
        model: &CompiledModel,
        statement: Option<usize>,
        live: &[bool],
        program_cursor: &mut AssignmentProgramCursor<'_>,
        limits: NativeLoweringLimits<'_>,
    ) -> JitResult<Vec<NativeAssignment>> {
        let Some(group) = self.groups.get(&statement) else {
            return Ok(Vec::new());
        };
        let mut assignments = Vec::with_capacity(group.len());
        for &slot in group {
            let program = program_cursor.next_scalar(slot);
            if !live.get(slot).copied().unwrap_or(false) {
                continue;
            }
            validate_assignment_target(model, slot)?;
            let program = program.ok_or_else(|| JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "reaching-definition snapshot '{}' has no compiled assignment program",
                    model.variable_names[slot]
                )
                .into(),
            })?;
            assignments.push(NativeAssignment::Direct {
                var_index: slot,
                program: NativeProgram::from_bytecode(
                    model.name.clone(),
                    EntryKind::Assignment,
                    program,
                    limits.with_derivative_column(assignment_column(model, slot)),
                )?,
            });
        }
        Ok(assignments)
    }
}

fn lower_canonical_assignment_statements(
    model: &CompiledModel,
    hir: &HirModel,
    mir: &MirModel,
    statements: &[HirStatement],
    live: &[bool],
    shadow_index: &AssignmentShadowIndex,
    program_cursor: &mut AssignmentProgramCursor<'_>,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<Vec<NativeAssignment>> {
    let mut assignments = Vec::new();
    for statement in statements {
        assignments.extend(lower_canonical_assignment_statement(
            model,
            hir,
            mir,
            statement,
            live,
            shadow_index,
            program_cursor,
            limits,
        )?);
    }
    Ok(assignments)
}

fn lower_canonical_assignment_statement(
    model: &CompiledModel,
    hir: &HirModel,
    mir: &MirModel,
    statement: &HirStatement,
    live: &[bool],
    shadow_index: &AssignmentShadowIndex,
    program_cursor: &mut AssignmentProgramCursor<'_>,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<Vec<NativeAssignment>> {
    match statement {
        HirStatement::Initialization { .. } => Ok(Vec::new()),
        HirStatement::Task(task) => {
            if program_cursor.tasks_in_cfg {
                return Ok(Vec::new());
            }
            let bytecode = program_cursor.tasks.get(&task.site).ok_or_else(|| {
                JitError::InvalidCanonicalIr {
                    model: model.name.clone(),
                    detail: format!("missing executable analog task site {}", task.site).into(),
                }
            })?;
            let mut programs = bytecode.expressions();
            let lowered = task.try_map(task.span, |expression| {
                let program = programs
                    .next()
                    .ok_or_else(|| JitError::InvalidCanonicalIr {
                        model: model.name.clone(),
                        detail: "analog task operand correspondence is incomplete".into(),
                    })?;
                lower_canonical_assignment_expression_program(
                    model,
                    mir,
                    expression.id,
                    program,
                    limits,
                )
            })?;
            if programs.next().is_some() {
                return Err(JitError::InvalidCanonicalIr {
                    model: model.name.clone(),
                    detail: "analog task has excess executable operands".into(),
                });
            }
            Ok(vec![NativeAssignment::Task(plan_task(lowered))])
        }
        HirStatement::Assignment(assignment) => lower_canonical_assignment(
            model,
            hir,
            mir,
            assignment,
            live,
            shadow_index,
            program_cursor,
            limits,
        ),
        HirStatement::Loop(loop_statement) => lower_canonical_assignment_loop(
            model,
            hir,
            mir,
            loop_statement,
            live,
            shadow_index,
            program_cursor,
            limits,
        ),
    }
}

fn lower_canonical_assignment(
    model: &CompiledModel,
    hir: &HirModel,
    mir: &MirModel,
    assignment: &HirAssignment,
    live: &[bool],
    shadow_index: &AssignmentShadowIndex,
    program_cursor: &mut AssignmentProgramCursor<'_>,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<Vec<NativeAssignment>> {
    if let Some(index) = &assignment.index {
        return lower_canonical_indexed_assignment(
            model,
            hir,
            mir,
            assignment,
            index.id,
            live,
            shadow_index,
            program_cursor,
            limits,
        );
    }

    let var_index = validate_canonical_scalar_assignment_target(model, assignment)?;
    let site = program_cursor.next_scalar_site(var_index);
    if let Some(staging) = site.and_then(|site| site.staging) {
        return staged_assignments::lower(
            model,
            hir,
            mir,
            assignment,
            staging,
            live,
            shadow_index,
            program_cursor,
            limits,
        );
    }
    let bytecode_program = site.map(|site| site.program);
    let mut assignments = canonical_scalar_shadow_assignments(
        model,
        mir,
        assignment.target_name.as_str(),
        assignment.expr.id,
        bytecode_program,
        site.map_or(&[], |site| site.shadows),
        live,
        shadow_index,
        limits,
    )?;
    if live.get(var_index).copied().unwrap_or(false) {
        let bytecode_program = bytecode_program.ok_or_else(|| JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical assignment '{}' has no matching compiled assignment program",
                assignment.target_name
            )
            .into(),
        })?;
        let program = lower_canonical_assignment_expression_program(
            model,
            mir,
            assignment.expr.id,
            bytecode_program,
            limits,
        )?;
        let program = program.with_analog_occurrence_source(assignment.occurrence_source);
        trace_assignment_program_stack(model, assignment.target_name.as_str(), &program);
        assignments.push(NativeAssignment::Direct { var_index, program });
    }
    Ok(assignments)
}

fn lower_canonical_indexed_assignment(
    model: &CompiledModel,
    hir: &HirModel,
    mir: &MirModel,
    assignment: &HirAssignment,
    index_expr: ExprId,
    live: &[bool],
    shadow_index: &AssignmentShadowIndex,
    program_cursor: &mut AssignmentProgramCursor<'_>,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<Vec<NativeAssignment>> {
    let (base, len, lower) = canonical_assignment_array_range(model, hir, assignment)?;
    let site = program_cursor.next_indexed(base, len, lower);
    if let Some(staging) = site.and_then(|site| site.staging) {
        return staged_assignments::lower(
            model,
            hir,
            mir,
            assignment,
            staging,
            live,
            shadow_index,
            program_cursor,
            limits,
        );
    }
    let bytecode_programs = site.map(|site| (site.index, site.value));
    let mut assignments = canonical_array_shadow_assignments(
        model,
        mir,
        assignment.target_name.as_str(),
        base,
        len,
        lower,
        index_expr,
        assignment.expr.id,
        bytecode_programs,
        site.map_or(&[], |site| site.shadows),
        live,
        shadow_index,
        limits,
    )?;
    if !assignment_range_live(base, len, live) {
        return Ok(assignments);
    }
    let (index_program, value_program) =
        bytecode_programs.ok_or_else(|| JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical indexed assignment '{}' has no matching compiled assignment program",
                assignment.target_name
            )
            .into(),
        })?;
    let index = lower_canonical_assignment_expression_program(
        model,
        mir,
        index_expr,
        index_program,
        limits,
    )?;
    let value = lower_canonical_assignment_expression_program(
        model,
        mir,
        assignment.expr.id,
        value_program,
        limits,
    )?;
    let value = value.with_analog_occurrence_source(assignment.occurrence_source);
    trace_assignment_program_stack(model, assignment.target_name.as_str(), &value);
    if let Some(var_index) = constant_indexed_assignment_slot(&index, base, len, lower) {
        validate_assignment_target(model, var_index)?;
        assignments.push(NativeAssignment::Direct {
            var_index,
            program: value,
        });
        return Ok(assignments);
    }
    assignments.push(NativeAssignment::Indexed {
        base,
        len,
        lower,
        index,
        value,
    });
    Ok(assignments)
}

fn lower_canonical_assignment_loop(
    model: &CompiledModel,
    hir: &HirModel,
    mir: &MirModel,
    loop_statement: &HirLoop,
    live: &[bool],
    shadow_index: &AssignmentShadowIndex,
    program_cursor: &mut AssignmentProgramCursor<'_>,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<Vec<NativeAssignment>> {
    let body = lower_canonical_assignment_statements(
        model,
        hir,
        mir,
        &loop_statement.body,
        live,
        shadow_index,
        program_cursor,
        limits,
    )?;
    if body.is_empty() {
        return Ok(Vec::new());
    }
    let condition = NativeProgram::from_mir_expression(
        model.name.clone(),
        EntryKind::Assignment,
        mir,
        loop_statement.condition.id,
        limits,
    )?;
    Ok(vec![NativeAssignment::Loop { condition, body }])
}

fn canonical_scalar_shadow_assignments(
    model: &CompiledModel,
    mir: &MirModel,
    target_name: &str,
    expr_id: ExprId,
    bytecode_program: Option<&BytecodeProgram>,
    shadow_writes: &[AssignmentStep],
    live: &[bool],
    shadow_index: &AssignmentShadowIndex,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<Vec<NativeAssignment>> {
    let mut assignments = Vec::new();
    let mut append = |var_index: usize,
                      name: &str,
                      axes: &[CanonicalDerivativeAxis]|
     -> JitResult<()> {
        if !live.get(var_index).copied().unwrap_or(false)
            || !shadow_writes::contains_scalar(shadow_writes, var_index)
        {
            return Ok(());
        }
        validate_assignment_target(model, var_index)?;
        let bytecode_program = bytecode_program.ok_or_else(|| JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical assignment '{target_name}' derivative shadow '{}' has no matching compiled assignment program",
                name
            )
            .into(),
        })?;
        let program = lower_canonical_shadow_program(
            model,
            mir,
            expr_id,
            bytecode_program,
            axes,
            limits.with_derivative_column(assignment_column(model, var_index)),
        )?;
        trace_assignment_program_stack(model, name, &program);
        assignments.push(NativeAssignment::Direct { var_index, program });
        Ok(())
    };
    for shadow in shadow_index.scalar_shadows(target_name) {
        append(shadow.var_index, shadow.name.as_str(), &shadow.axes)?;
    }
    // Constant-index writes (including unrolled loops) are scalar HIR
    // assignments. Their shadows still occupy the array's contiguous runs.
    if let Some(&(array, index)) = shadow_index.cells.get(target_name) {
        for shadow in shadow_index.array_shadows(array) {
            let upper = checked_logical_upper_bound(model, array, shadow.lower, shadow.len)?;
            if index >= shadow.lower && i128::from(index) < upper {
                let slot = shadow.base + (index - shadow.lower) as usize;
                append(slot, model.variable_names[slot].as_str(), &shadow.axes)?;
            }
        }
    }
    Ok(assignments)
}

fn canonical_array_shadow_assignments(
    model: &CompiledModel,
    mir: &MirModel,
    array_name: &str,
    source_base: usize,
    source_len: usize,
    source_lower: i64,
    index_expr: ExprId,
    value_expr: ExprId,
    bytecode_programs: Option<(&BytecodeProgram, &BytecodeProgram)>,
    shadow_writes: &[AssignmentStep],
    live: &[bool],
    shadow_index: &AssignmentShadowIndex,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<Vec<NativeAssignment>> {
    let mut assignments = Vec::new();
    let source_upper = checked_logical_upper_bound(model, array_name, source_lower, source_len)?;
    for shadow in shadow_index.other_array_shadows(array_name) {
        if shadow.logical_index >= source_lower && i128::from(shadow.logical_index) < source_upper {
            // Grouped noise owns derivatives with respect to its unit process
            // sources. Those are not node/current derivatives and the normal
            // assignment pass must not recreate them. Only omit a recognized
            // source shadow when this pass has no consumer for its slot; the
            // grouped-noise CFG computes the actual PSD and complex gain.
            if shadow.grouped_noise && !live.get(shadow.slot).copied().unwrap_or(true) {
                continue;
            }
            return Err(JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical indexed assignment '{array_name}' has malformed derivative shadow '{}'",
                    shadow.name
                )
                .into(),
            });
        }
    }
    for shadow in shadow_index.array_shadows(array_name) {
        if !ranges_overlap(
            model,
            array_name,
            shadow.lower,
            shadow.len,
            source_lower,
            source_len,
        )? {
            continue;
        }
        if shadow.len != source_len || shadow.lower != source_lower {
            let shadow_upper =
                checked_logical_upper_bound(model, array_name, shadow.lower, shadow.len)?;
            return Err(JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical indexed assignment '{array_name}' shadow suffix '{}' range {}..{} does not match source range {source_lower}..{}",
                    shadow.suffix,
                    shadow.lower,
                    shadow_upper,
                    source_upper
                )
                .into(),
            });
        }
        if shadow.base == source_base {
            return Err(JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical indexed assignment '{array_name}' shadow suffix '{}' aliases source array storage",
                    shadow.suffix
                )
                .into(),
            });
        }
        if !assignment_range_live(shadow.base, shadow.len, live)
            || !shadow_writes::contains_indexed(
                shadow_writes,
                shadow.base,
                shadow.len,
                shadow.lower,
            )
        {
            continue;
        }

        let (index_program, value_program) =
            bytecode_programs.ok_or_else(|| JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical indexed assignment '{array_name}' derivative shadow '{}' has no matching compiled assignment program",
                    shadow.suffix
                )
                .into(),
            })?;
        let index = lower_canonical_assignment_expression_program(
            model,
            mir,
            index_expr,
            index_program,
            limits,
        )?;
        let value = lower_canonical_shadow_program(
            model,
            mir,
            value_expr,
            value_program,
            &shadow.axes,
            limits.with_derivative_column(array_assignment_column(model, shadow.base, shadow.len)?),
        )?;
        trace_assignment_program_stack(model, &format!("{array_name}{}", shadow.suffix), &value);
        if let Some(var_index) =
            constant_indexed_assignment_slot(&index, shadow.base, shadow.len, shadow.lower)
        {
            validate_assignment_target(model, var_index)?;
            assignments.push(NativeAssignment::Direct {
                var_index,
                program: value,
            });
        } else {
            assignments.push(NativeAssignment::Indexed {
                base: shadow.base,
                len: shadow.len,
                lower: shadow.lower,
                index,
                value,
            });
        }
    }
    Ok(assignments)
}

fn lower_canonical_assignment_expression_program(
    model: &CompiledModel,
    mir: &MirModel,
    expr_id: ExprId,
    bytecode_program: &BytecodeProgram,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<NativeProgram> {
    let slots =
        CanonicalExpressionStateSlots::for_expression(model, mir, expr_id, bytecode_program)?;
    NativeProgram::from_mir_expression(
        model.name.clone(),
        EntryKind::Assignment,
        mir,
        expr_id,
        slots.apply(limits),
    )
}

#[derive(Default)]
struct CanonicalExpressionStateSlots {
    ddt: Vec<(ExprId, usize)>,
    idt: Vec<(ExprId, usize)>,
    idtmod: Vec<(ExprId, usize)>,
    transition: Vec<(ExprId, usize)>,
    slew: Vec<(ExprId, usize)>,
    absdelay: Vec<(ExprId, usize)>,
    laplace: Vec<(ExprId, usize)>,
    zi: Vec<(ExprId, usize)>,
    cross: Vec<(ExprId, usize)>,
    above: Vec<(ExprId, usize)>,
    timer: Vec<(ExprId, usize)>,
    limit: Vec<(ExprId, usize)>,
    table_lookup: Vec<(ExprId, usize)>,
}

impl CanonicalExpressionStateSlots {
    /// Bind the whole equation to its primal program once, before lowering
    /// any derivative. Charge extraction preserves operator expression IDs
    /// but drops the outer ddt, and the derivative can omit or repeat other
    /// state reads. Neither transformed tree can be paired by position.
    fn for_stamp(
        model: &CompiledModel,
        mir: Option<&MirModel>,
        stamp_index: usize,
    ) -> JitResult<Self> {
        let Some(mir) = mir else {
            return Ok(Self::default());
        };
        let equation_id = canonical_equation_id(model, stamp_index)?;
        let equation = mir.equations.get(usize::from(equation_id)).ok_or_else(|| {
            JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!("canonical equation {equation_id} is outside MIR equation arena")
                    .into(),
            }
        })?;
        Self::for_expression(
            model,
            mir,
            equation.expression.id,
            &model.stamp_programs[stamp_index].value_program,
        )
    }

    fn for_expression(
        model: &CompiledModel,
        mir: &MirModel,
        expr_id: ExprId,
        bytecode_program: &BytecodeProgram,
    ) -> JitResult<Self> {
        if !crate::codegen::state_slots::carries_state(bytecode_program) {
            return Ok(Self::default());
        }
        // One traversal, thirteen answers. Every canonical expression owns at
        // most one state record, so the scan classifies each node once and
        // files it under the family it belongs to; asking thirteen separate
        // questions of the same tree was work proportional to the number of
        // families rather than to the number of sites.
        let scan = canonical_state_site_scan(&model.name, mir, expr_id)?;
        let collect = |operator| {
            pair_canonical_state_slots(
                model.name.clone(),
                expr_id,
                &scan,
                bytecode_program,
                operator,
            )
        };
        Ok(Self {
            ddt: collect(CanonicalStateOperator::Ddt)?,
            idt: collect(CanonicalStateOperator::Idt)?,
            idtmod: collect(CanonicalStateOperator::IdtMod)?,
            transition: collect(CanonicalStateOperator::Transition)?,
            slew: collect(CanonicalStateOperator::Slew)?,
            absdelay: collect(CanonicalStateOperator::Absdelay)?,
            laplace: collect(CanonicalStateOperator::Laplace)?,
            zi: collect(CanonicalStateOperator::Zi)?,
            cross: collect(CanonicalStateOperator::Cross)?,
            above: collect(CanonicalStateOperator::Above)?,
            timer: collect(CanonicalStateOperator::Timer)?,
            limit: collect(CanonicalStateOperator::Limit)?,
            table_lookup: collect(CanonicalStateOperator::TableLookup)?,
        })
    }

    fn apply<'a>(&'a self, limits: NativeLoweringLimits<'a>) -> NativeLoweringLimits<'a> {
        limits
            .with_canonical_ddt_slots(&self.ddt)
            .with_canonical_idt_slots(&self.idt)
            .with_canonical_idtmod_slots(&self.idtmod)
            .with_canonical_transition_slots(&self.transition)
            .with_canonical_slew_slots(&self.slew)
            .with_canonical_absdelay_slots(&self.absdelay)
            .with_canonical_laplace_slots(&self.laplace)
            .with_canonical_zi_slots(&self.zi)
            .with_canonical_cross_slots(&self.cross)
            .with_canonical_above_slots(&self.above)
            .with_canonical_timer_slots(&self.timer)
            .with_canonical_limit_slots(&self.limit)
            .with_canonical_table_lookup_slots(&self.table_lookup)
    }
}

fn trace_assignment_program_stack(model: &CompiledModel, label: &str, program: &NativeProgram) {
    if std::env::var_os("RSPICE_NATIVE_TRACE_ASSIGNMENT_STACK").is_some()
        && program.max_stack_depth() > 16
    {
        let mut depth = 0usize;
        let mut max_depth = 0usize;
        let mut max_index = 0usize;
        for (index, op) in program.ops().iter().enumerate() {
            let (pop, push) = native_op_stack_effect(op);
            depth = depth.saturating_sub(pop) + push;
            if depth > max_depth {
                max_depth = depth;
                max_index = index;
            }
        }
        let start = max_index.saturating_sub(24);
        let end = (max_index + 24).min(program.ops().len());
        eprintln!(
            "native-assignment-stack model={} target={} depth={} max_index={} window={:?}",
            model.name,
            label,
            program.max_stack_depth(),
            max_index,
            &program.ops()[start..end]
        );
    }
}

fn lower_canonical_shadow_program(
    model: &CompiledModel,
    mir: &MirModel,
    expr_id: ExprId,
    bytecode_program: &BytecodeProgram,
    axes: &[CanonicalDerivativeAxis],
    limits: NativeLoweringLimits<'_>,
) -> JitResult<NativeProgram> {
    let slots =
        CanonicalExpressionStateSlots::for_expression(model, mir, expr_id, bytecode_program)?;
    let limits = slots.apply(limits);
    NativeProgram::from_mir_expression_mixed_derivative(
        model.name.clone(),
        EntryKind::Assignment,
        mir,
        EquationId::new(0),
        expr_id,
        axes,
        limits,
    )
}

/// A literal @ in a source identifier or a function result is part of
/// the base name. Only the reserved marker starts an axis group.
pub(crate) fn scalar_derivative_shadow(name: &str) -> Option<(&str, Vec<CanonicalDerivativeAxis>)> {
    let (base, suffix) = name.split_once(SHADOW_MARKER)?;
    if base.is_empty() {
        return None;
    }
    derivative_shadow_axes_from_suffix(suffix).map(|axes| (base, axes))
}

pub(crate) fn derivative_shadow_axes_from_suffix(
    suffix: &str,
) -> Option<Vec<CanonicalDerivativeAxis>> {
    let mut axes = Vec::new();
    for part in suffix.split(SHADOW_MARKER) {
        axes.push(derivative_shadow_axis(part)?);
    }
    (!axes.is_empty()).then_some(axes)
}

fn grouped_noise_shadow_suffix(model: &CompiledModel, suffix: &str) -> bool {
    if model.noise_process_schema < 1 {
        return false;
    }
    let mut noise = false;
    for part in suffix.split(SHADOW_MARKER) {
        if let Some(index) = part.strip_prefix('N') {
            let Ok(index) = index.parse::<usize>() else {
                return false;
            };
            if !model
                .noise_sources
                .iter()
                .any(|source| source.process_id == index)
            {
                return false;
            }
            noise = true;
        } else if derivative_shadow_axis(part).is_none() {
            return false;
        }
    }
    noise
}

fn derivative_shadow_axis(part: &str) -> Option<CanonicalDerivativeAxis> {
    if part == "L" {
        return Some(CanonicalDerivativeAxis::LimiterCorrection);
    }
    if let Some(index) = part.strip_prefix('I') {
        return index
            .parse::<usize>()
            .ok()
            .map(CanonicalDerivativeAxis::Branch);
    }
    let index = part.parse::<usize>().ok()?;
    Some(CanonicalDerivativeAxis::Node(NodeId::from(index)))
}

fn validate_canonical_scalar_assignment_target(
    model: &CompiledModel,
    assignment: &HirAssignment,
) -> JitResult<usize> {
    let var_index = usize::from(assignment.target);
    validate_assignment_target(model, var_index)?;
    let Some(name) = model.variable_names.get(var_index) else {
        return Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical assignment target {var_index} has no compiled variable name"
            )
            .into(),
        });
    };
    if name != &assignment.target_name {
        return Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical assignment target '{}' at slot {var_index} does not match compiled variable '{}'",
                assignment.target_name, name
            )
            .into(),
        });
    }
    Ok(var_index)
}

fn canonical_assignment_array_range(
    model: &CompiledModel,
    hir: &HirModel,
    assignment: &HirAssignment,
) -> JitResult<(usize, usize, i64)> {
    let array = hir
        .arrays
        .iter()
        .find(|array| array.base == assignment.target && array.name == assignment.target_name)
        .ok_or_else(|| JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "canonical indexed assignment '{}' has no matching array metadata",
                assignment.target_name
            )
            .into(),
        })?;
    let base = usize::from(array.base);
    let len = usize::try_from(array.len).map_err(|_| JitError::InvalidCanonicalIr {
        model: model.name.clone(),
        detail: format!(
            "canonical indexed assignment '{}' length {} does not fit usize",
            array.name, array.len
        )
        .into(),
    })?;
    let lower = array.lower;
    let _upper = checked_logical_upper_bound(model, array.name.as_str(), lower, len)?;
    super::coverage::validate_assignment_range(model, base, len)?;
    let layout = array.layout().ok_or_else(|| JitError::InvalidCanonicalIr {
        model: model.name.clone(),
        detail: "invalid canonical array coordinate layout".into(),
    })?;
    for offset in 0..len {
        let slot = base + offset;
        let expected = crate::array_index::element_name(&array.name, &layout, offset);
        let Some(actual) = model.variable_names.get(slot) else {
            return Err(JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical indexed assignment '{}' slot {slot} has no compiled variable name",
                    array.name
                )
                .into(),
            });
        };
        if actual.as_str() != expected {
            return Err(JitError::InvalidCanonicalIr {
                model: model.name.clone(),
                detail: format!(
                    "canonical indexed assignment '{}' slot {slot} expected compiled variable '{expected}', found '{actual}'",
                    array.name
                )
                .into(),
            });
        }
    }
    Ok((base, len, lower))
}

pub(crate) fn native_assignment_roots(model: &CompiledModel) -> Vec<bool> {
    let mut live = vec![false; model.num_variables];
    mark_observable_variable_roots(model, &mut live);
    mark_bytecode_entry_variable_roots(model, &mut live);
    mark_effect_assignment_roots(model, &model.assignment_steps, &mut live);
    live
}

/// Every slot whose assignment does more than give its value: it runs an
/// event detector (`cross`, `above` or `timer`), or a call that reads a file.
///
/// A detector is evaluated for what it asks of the stepper — a refinement
/// point at a crossing, a timer's next breakpoint — whether or not anything
/// reads its value. `@(cross(e));` reads nothing: the flattened stream holds
/// the detector only in the event's guard snapshot, which has no consumer
/// when the body is empty. A plan that runs that stream would drop the
/// snapshot as dead and put no point at the crossing, where the interpreter,
/// which drops nothing, does. The CFG plan keeps the same detectors through
/// its own dead-code roots.
///
/// A file call moves the position the next one reads from, so
/// `$fgets(line, fd);` skips a line though nothing reads what it returned.
fn mark_effect_assignment_roots(
    model: &CompiledModel,
    steps: &[AssignmentStep],
    live: &mut [bool],
) {
    let has_effect = |program: &BytecodeProgram| {
        program
            .instructions
            .iter()
            .any(|instruction| match instruction {
                Instruction::CrossState(_)
                | Instruction::AboveState(_)
                | Instruction::TimerState(_) => true,
                Instruction::SystemCall { site, .. } => model
                    .analog_system_calls
                    .get(*site as usize)
                    .is_some_and(|call| call.site.function.uses_file_table()),
                _ => false,
            })
    };
    for step in steps {
        match step {
            AssignmentStep::Initialization { .. } | AssignmentStep::Task(_) => {}
            AssignmentStep::Assign(assignment) => {
                if has_effect(&assignment.program)
                    && let Some(slot) = live.get_mut(assignment.var_index)
                {
                    *slot = true;
                }
            }
            AssignmentStep::AssignIndexed {
                base,
                len,
                index,
                value,
                ..
            } => {
                if has_effect(index) || has_effect(value) {
                    let end = base.saturating_add(*len).min(live.len());
                    live.iter_mut()
                        .take(end)
                        .skip(*base)
                        .for_each(|slot| *slot = true);
                }
            }
            AssignmentStep::Loop { body, .. } => mark_effect_assignment_roots(model, body, live),
        }
    }
}

/// Every variable a caller can name through
/// [`VerilogADevice::variable`](crate::device::VerilogADevice::variable).
///
/// A root of the postfix plan, whose entries read the variable array directly
/// and whose evaluation therefore publishes the whole set anyway, and of the
/// observation pass, which exists to publish exactly this. Not a root of the
/// CFG plan: its entries read prelude slots, so publishing a name nothing in
/// the plan reads is a pass held open for a reader that arrives, if at all,
/// through
/// [`observe_variables`](crate::device::VerilogADevice::observe_variables).
fn mark_observable_variable_roots(model: &CompiledModel, live: &mut [bool]) {
    for (index, name) in model.variable_names.iter().enumerate().take(live.len()) {
        if native_assignment_root_is_externally_observable(name.as_str()) {
            live[index] = true;
        }
    }
}

fn mark_bytecode_entry_variable_roots(model: &CompiledModel, live: &mut [bool]) {
    for stamp in &model.stamp_programs {
        if let Some(condition) = &stamp.static_condition {
            mark_program_variable_reads(condition, live);
        }
        mark_program_variable_reads(&stamp.value_program, live);
        if let Some(program) = &stamp.limiter_correction {
            mark_program_variable_reads(program, live);
        }
        for jacobian in &stamp.jacobian_programs {
            mark_program_variable_reads(&jacobian.program, live);
        }
        for jacobian in &stamp.reactive_jacobians {
            mark_program_variable_reads(&jacobian.program, live);
        }
    }
    for source in &model.noise_sources {
        mark_program_variable_reads(&source.psd_program, live);
        if let Some(program) = &source.exponent_program {
            mark_program_variable_reads(program, live);
        }
    }
}

/// The variable slots a CFG plan's own programs read.
///
/// Under [`AssignmentRootPolicy::CfgPreludeSlots`] the residual, Jacobian,
/// reactive-Jacobian and noise entries are `LoadPreludeSlot` reads, and the
/// prelude that publishes those slots is lowered from the canonical body rather
/// than from the variable array. Two things still read a variable:
///
/// * **The static conditions**, which the CFG route does not replace: they stay
///   the shipped plan's postfix programs (`cfg_plan_builder` assigns `prelude`,
///   `stamp_values`, `jacobians`, `reactive_jacobians` and the two noise
///   fields, and nothing else), so what a condition reads is a root exactly as
///   before. The parameter defaults are also kept, and cannot read a procedural
///   variable at all — a default is a function of parameters.
/// * **The event-state variables.** A `CfgValueKind::EventState` leaf lowers to
///   `LoadVariable` on that variable's slot
///   ([`crate::native::cfg_program`]), because the runtime commits and restores
///   the accepted value through the variable array; the assignment that writes
///   it is the one the prelude is reading back. Ordinary retained candidates
///   and switch-branch kinds are instead published by the canonical prelude;
///   their assignments are needed here only for another explicit reader.
/// * **The simulator-control task variables.** `$bound_step` and
///   `$discontinuity` are read back out of the array by
///   [`VerilogADevice::try_transient_bound_step`](crate::device::VerilogADevice::try_transient_bound_step)
///   and
///   [`VerilogADevice::discontinuity_pending`](crate::device::VerilogADevice::discontinuity_pending),
///   on `&self`, between evaluations, to steer the transient stepper. No entry
///   of either plan reads them, and the structured body the CFG is built from
///   does not carry the writes at all — the front end puts them only in the
///   flat statement stream — so this pass is the one thing that computes them.
///   A stepper reading the `+inf` sentinel a dropped assignment leaves behind
///   is a model that compiles, runs, and steps wrongly.
fn mark_cfg_plan_variable_roots(
    model: &CompiledModel,
    mir: &MirModel,
    limits: NativeLoweringLimits<'_>,
    live: &mut [bool],
) -> JitResult<()> {
    mark_static_condition_variable_roots(model, mir, limits, live)?;
    for &slot in &model.event_state_variables {
        if model
            .evaluation_input_variables
            .binary_search(&slot)
            .is_ok()
            || model.switch_branch_variables.binary_search(&slot).is_ok()
        {
            continue;
        }
        if let Some(root) = live.get_mut(slot) {
            *root = true;
        }
    }
    for (slot, name) in model.variable_names.iter().enumerate().take(live.len()) {
        if crate::analog_tasks::SIMULATOR_CONTROL_TASK_VARIABLES.contains(&name.as_str()) {
            live[slot] = true;
        }
    }
    Ok(())
}

fn mark_static_condition_variable_roots(
    model: &CompiledModel,
    mir: &MirModel,
    limits: NativeLoweringLimits<'_>,
    live: &mut [bool],
) -> JitResult<()> {
    for (stamp_index, stamp) in model.stamp_programs.iter().enumerate() {
        let Some(condition) = &stamp.static_condition else {
            continue;
        };
        // The same snapshot-aware limits the entry lowering uses, for the same
        // reason: a condition redirected to a snapshot keeps that snapshot's
        // slot alive.
        let snapshot_identifiers = equation_snapshot_identifiers(model, limits, stamp_index);
        let limits = match &snapshot_identifiers {
            Some(identifiers) => limits.with_identifier_index(identifiers),
            None => limits,
        };
        let program =
            lower_static_condition_program(model, Some(mir), stamp_index, condition, limits)?;
        mark_native_program_variable_reads(&program, live);
    }
    Ok(())
}

fn mark_canonical_entry_variable_roots(
    model: &CompiledModel,
    mir: &MirModel,
    limits: NativeLoweringLimits<'_>,
    include_noise: bool,
    live: &mut [bool],
) -> JitResult<()> {
    let canonical_noise_plan = if model.noise_sources.is_empty() || model.noise_process_schema >= 1
    {
        None
    } else {
        Some(build_canonical_noise_plan(model, mir)?)
    };
    let mut available_current_pairs = Vec::new();
    let mut prior_current_probes = Vec::new();

    for (stamp_index, stamp) in model.stamp_programs.iter().enumerate() {
        // Liveness is read off the lowered entries, so it has to be read off
        // the same lowering the plan will use: an entry redirected to a
        // snapshot keeps that snapshot's slot alive, and the slot the author
        // named alive through the copy.
        let snapshot_identifiers = equation_snapshot_identifiers(model, limits, stamp_index);
        let limits = match &snapshot_identifiers {
            Some(identifiers) => limits.with_identifier_index(identifiers),
            None => limits,
        };
        if let Some(condition) = &stamp.static_condition {
            let program =
                lower_static_condition_program(model, Some(mir), stamp_index, condition, limits)?;
            mark_native_program_variable_reads(&program, live);
        }

        let sites = CanonicalExpressionStateSlots::for_stamp(model, Some(mir), stamp_index)?;
        let limits = sites.apply(limits);
        let value_limits = limits
            .with_available_current_pairs(&available_current_pairs)
            .with_prior_current_probes(&prior_current_probes);
        let program = lower_stamp_value_program(
            model,
            Some(mir),
            stamp_index,
            &stamp.value_program,
            value_limits,
        )?;
        mark_native_program_variable_reads(&program, live);
        if let Some(correction) = &stamp.limiter_correction {
            let program = lower_limiter_correction_program(
                model,
                Some(mir),
                stamp_index,
                correction,
                value_limits,
            )?;
            mark_native_program_variable_reads(&program, live);
        }

        let mut jacobian_current_pairs = available_current_pairs.clone();
        if let Some((pos, neg)) = infer_current_terminal_pair(stamp) {
            push_current_pair_indices(
                model,
                &mut jacobian_current_pairs,
                model.num_terminals,
                pos,
                neg,
            )?;
        }
        let mut jacobian_prior_current_probes = prior_current_probes.clone();
        if stamp.branch_ordinal.is_none()
            && let Some((pos, neg)) = infer_current_unified_pair(model, stamp)
        {
            push_prior_current_probe_aliases(
                &mut jacobian_prior_current_probes,
                stamp_index,
                pos,
                neg,
            );
        }
        let jacobian_limits = limits
            .with_available_current_pairs(&jacobian_current_pairs)
            .with_prior_current_probes(&jacobian_prior_current_probes);

        for jacobian in &stamp.jacobian_programs {
            let program =
                lower_jacobian_program(model, Some(mir), stamp_index, jacobian, jacobian_limits)?;
            mark_native_program_variable_reads(&program, live);
        }

        let reactive_mir = (!stamp.reactive_jacobians.is_empty())
            .then(|| canonical_reactive_mir(model, mir, canonical_equation_id(model, stamp_index)?))
            .transpose()?;
        for reactive_jacobian in &stamp.reactive_jacobians {
            let program = lower_reactive_jacobian_program(
                model,
                reactive_mir.as_ref(),
                stamp_index,
                reactive_jacobian,
                limits,
            )?;
            mark_native_program_variable_reads(&program, live);
        }

        if let Some((pos, neg)) = infer_current_terminal_pair(stamp) {
            push_current_pair_indices(
                model,
                &mut available_current_pairs,
                model.num_terminals,
                pos,
                neg,
            )?;
        }
        if stamp.branch_ordinal.is_none()
            && let Some((pos, neg)) = infer_current_unified_pair(model, stamp)
        {
            push_prior_current_probe_aliases(&mut prior_current_probes, stamp_index, pos, neg);
        }
    }

    if include_noise {
        let noise_limits = limits
            .with_available_current_pairs(&available_current_pairs)
            .with_prior_current_probes(&prior_current_probes);
        for (source_index, source) in model.noise_sources.iter().enumerate() {
            let psd_program = lower_noise_psd_program(
                model,
                canonical_noise_plan.as_ref(),
                source_index,
                source,
                &source.psd_program,
                noise_limits,
            )?;
            mark_native_program_variable_reads(&psd_program, live);

            if let Some(program) = &source.exponent_program {
                let exponent_program = lower_noise_exponent_program(
                    model,
                    canonical_noise_plan.as_ref(),
                    source_index,
                    source,
                    program,
                    noise_limits,
                )?;
                mark_native_program_variable_reads(&exponent_program, live);
            }
        }
    }

    Ok(())
}

fn mark_native_program_variable_reads(program: &NativeProgram, live: &mut [bool]) {
    for op in program.ops() {
        match op {
            NativeOp::LoadVariable(index) | NativeOp::LoadFixedGuard(index)
                if *index < live.len() =>
            {
                live[*index] = true;
            }
            NativeOp::LoadDiscreteVariableDyn {
                base,
                validity_base,
                len,
                ..
            } => {
                for base in [*base, *validity_base] {
                    let end = base.saturating_add(*len).min(live.len());
                    live.iter_mut()
                        .take(end)
                        .skip(base)
                        .for_each(|slot| *slot = true);
                }
            }
            NativeOp::LoadVariableDyn { base, len, .. } => {
                let end = base.saturating_add(*len).min(live.len());
                for slot in live.iter_mut().take(end).skip(*base) {
                    *slot = true;
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn native_assignment_root_is_externally_observable(name: &str) -> bool {
    !name.contains(" @")
        && !name.starts_with(crate::derivative_rules::DDX_UPDATE_PREFIX)
        && !crate::derivative_rules::guard_snapshot(name)
}

fn filter_live_assignment_steps(steps: &[AssignmentStep], live: &[bool]) -> Vec<AssignmentStep> {
    steps
        .iter()
        .filter_map(|step| match step {
            AssignmentStep::Initialization { .. } => None,
            AssignmentStep::Task(_) => Some(step.clone()),
            AssignmentStep::Assign(assignment) => (assignment.var_index < live.len()
                && live[assignment.var_index])
                .then(|| step.clone()),
            AssignmentStep::AssignIndexed { base, len, .. } => {
                assignment_range_live(*base, *len, live).then(|| step.clone())
            }
            AssignmentStep::Loop { condition, body } => {
                let body = filter_live_assignment_steps(body, live);
                (!body.is_empty()).then(|| AssignmentStep::Loop {
                    condition: condition.clone(),
                    body,
                })
            }
        })
        .collect()
}

#[cfg(all(test, target_arch = "x86_64"))]
#[cfg(feature = "native")]
pub(crate) fn lower_assignment_step(
    model: &CompiledModel,
    step: &AssignmentStep,
) -> JitResult<NativeAssignment> {
    lower_assignment_step_with_limits(model, step, NativeLoweringLimits::for_model(model))
}

/// The column an assignment to `slot` differentiates along.
pub(super) fn assignment_column(model: &CompiledModel, slot: usize) -> crate::vm::DerivativeColumn {
    model
        .variable_names
        .get(slot)
        .map_or(crate::vm::DerivativeColumn::Value, |name| {
            crate::vm::assignment_column(name)
        })
}

/// The column of an indexed assignment into `base..base + len`. Every element
/// of one shadow array is its member's shadow along the array's axis, so the
/// elements agree; a layout whose elements did not would have no one column.
pub(super) fn array_assignment_column(
    model: &CompiledModel,
    base: usize,
    len: usize,
) -> JitResult<crate::vm::DerivativeColumn> {
    let column = assignment_column(model, base);
    if (base..base.saturating_add(len)).any(|slot| assignment_column(model, slot) != column) {
        return Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: format!(
                "the elements of the array at variable {base} differentiate along different columns"
            )
            .into(),
        });
    }
    Ok(column)
}

/// The column a Jacobian entry differentiates along.
fn jacobian_column(axis: &crate::codegen::ColumnAxis) -> crate::vm::DerivativeColumn {
    axis.into()
}

fn lower_assignment_step_with_limits(
    model: &CompiledModel,
    step: &AssignmentStep,
    limits: NativeLoweringLimits<'_>,
) -> JitResult<NativeAssignment> {
    // Only an assignment's value differentiates along its target's column.
    let limits = limits.with_derivative_column(crate::vm::DerivativeColumn::Value);
    match step {
        AssignmentStep::Initialization { .. } => Err(JitError::InvalidCanonicalIr {
            model: model.name.clone(),
            detail: "initialization region reached Newton assignment lowering".into(),
        }),
        AssignmentStep::Task(task) => Ok(NativeAssignment::Task(plan_task(task.try_map(
            task.span,
            |program| {
                NativeProgram::from_bytecode(
                    model.name.clone(),
                    EntryKind::Assignment,
                    program,
                    limits,
                )
            },
        )?))),
        AssignmentStep::Assign(assignment) => {
            validate_assignment_target(model, assignment.var_index)?;
            let program = NativeProgram::from_bytecode(
                model.name.clone(),
                EntryKind::Assignment,
                &assignment.program,
                limits.with_derivative_column(assignment_column(model, assignment.var_index)),
            )?;
            let program = program.with_analog_occurrence_source(assignment.occurrence_source);
            Ok(NativeAssignment::Direct {
                var_index: assignment.var_index,
                program,
            })
        }
        AssignmentStep::AssignIndexed {
            base,
            len,
            lower,
            index,
            value,
            occurrence_source,
        } => {
            let index = NativeProgram::from_bytecode(
                model.name.clone(),
                EntryKind::Assignment,
                index,
                limits,
            )?;
            let value = NativeProgram::from_bytecode(
                model.name.clone(),
                EntryKind::Assignment,
                value,
                limits.with_derivative_column(array_assignment_column(model, *base, *len)?),
            )?;
            let value = value.with_analog_occurrence_source(*occurrence_source);
            if let Some(var_index) = constant_indexed_assignment_slot(&index, *base, *len, *lower) {
                validate_assignment_target(model, var_index)?;
                return Ok(NativeAssignment::Direct {
                    var_index,
                    program: value,
                });
            }
            Ok(NativeAssignment::Indexed {
                base: *base,
                len: *len,
                lower: *lower,
                index,
                value,
            })
        }
        AssignmentStep::Loop { condition, body } => {
            let condition = NativeProgram::from_bytecode(
                model.name.clone(),
                EntryKind::Assignment,
                condition,
                limits,
            )?;
            let body = body
                .iter()
                .filter(|step| !matches!(step, AssignmentStep::Initialization { .. }))
                .map(|step| lower_assignment_step_with_limits(model, step, limits))
                .collect::<JitResult<Vec<_>>>()?;
            Ok(NativeAssignment::Loop { condition, body })
        }
    }
}

/// A plan executes an output task as one program that journals its own
/// operands (`NativeProgram::analog_output`); a `$finish` keeps its level.
fn plan_task(
    task: crate::analog_tasks::AnalogTaskCall<NativeProgram, crate::canonical_ir::SourceSpanRef>,
) -> crate::analog_tasks::AnalogTaskCall<NativeProgram, crate::canonical_ir::SourceSpanRef> {
    use crate::analog_tasks::{AnalogTaskCall, AnalogTaskOperand};
    if !task.kind.records_operands() {
        return task;
    }
    let programs = task
        .arguments
        .into_iter()
        .filter_map(|argument| match argument {
            AnalogTaskOperand::Real(program)
            | AnalogTaskOperand::Integer(program)
            | AnalogTaskOperand::StringIndex { index: program, .. } => Some(program),
            AnalogTaskOperand::String(_) => None,
        })
        .collect();
    AnalogTaskCall {
        arguments: vec![AnalogTaskOperand::Real(NativeProgram::analog_output(
            task.site, task.kind, programs,
        ))],
        ..task
    }
}

fn validate_assignment_target(model: &CompiledModel, var_index: usize) -> JitResult<()> {
    if var_index >= model.num_variables {
        return Err(JitError::InternalCompilerError {
            model: model.name.clone(),
            detail: format!(
                "native assignment target variable {var_index} outside variable storage length {}",
                model.num_variables
            )
            .into(),
        });
    }

    Ok(())
}

fn constant_indexed_assignment_slot(
    index: &NativeProgram,
    base: usize,
    len: usize,
    lower: i64,
) -> Option<usize> {
    match index.ops() {
        [NativeOp::Const(raw_index)] => {
            constant_dynamic_variable_slot(*raw_index, base, len, lower)
        }
        _ => None,
    }
}

pub(crate) fn infer_current_terminal_pair(program: &StampProgram) -> Option<(usize, usize)> {
    let mut pos_endpoint = None;
    let mut neg_endpoint = None;

    for loc in &program.stamp_locations {
        let endpoint = match loc.row {
            StampIndex::Terminal(term) => term,
            StampIndex::Ground => CURRENT_PAIR_GROUND,
            _ => continue,
        };

        if loc.sign < 0.0 {
            if pos_endpoint.replace(endpoint).is_some() {
                return None;
            }
        } else if loc.sign > 0.0 && neg_endpoint.replace(endpoint).is_some() {
            return None;
        }
    }

    match (pos_endpoint, neg_endpoint) {
        (Some(pos), Some(neg)) if pos != neg => Some((pos, neg)),
        _ => None,
    }
}

pub(crate) fn infer_current_unified_pair(
    model: &CompiledModel,
    program: &StampProgram,
) -> Option<(usize, usize)> {
    let mut pos_endpoint = None;
    let mut neg_endpoint = None;

    for loc in &program.stamp_locations {
        let endpoint = stamp_row_unified_endpoint(model, &loc.row)?;

        if loc.sign < 0.0 {
            if pos_endpoint.replace(endpoint).is_some() {
                return None;
            }
        } else if loc.sign > 0.0 && neg_endpoint.replace(endpoint).is_some() {
            return None;
        }
    }

    match (pos_endpoint, neg_endpoint) {
        (Some(pos), Some(neg)) if pos != neg => Some((pos, neg)),
        _ => None,
    }
}

fn stamp_row_unified_endpoint(model: &CompiledModel, index: &StampIndex) -> Option<usize> {
    match index {
        StampIndex::Terminal(term) if *term < model.num_terminals => Some(*term),
        StampIndex::Internal(internal) if *internal < model.internal_nodes => {
            Some(model.num_terminals + *internal)
        }
        StampIndex::Ground => Some(CURRENT_PAIR_GROUND),
        _ => None,
    }
}

pub(crate) fn push_prior_current_probe_aliases(
    probes: &mut Vec<PriorCurrentProbe>,
    current_index: usize,
    pos: usize,
    neg: usize,
) {
    push_prior_current_probe_alias(
        probes,
        PriorCurrentProbe {
            pos,
            neg,
            current_index,
            inverted: false,
        },
    );
    if pos != neg {
        push_prior_current_probe_alias(
            probes,
            PriorCurrentProbe {
                pos: neg,
                neg: pos,
                current_index,
                inverted: true,
            },
        );
    }
}

fn push_completed_current_probe_aliases(
    probes: &mut Vec<PriorCurrentProbe>,
    current_index: usize,
    pos: usize,
    neg: usize,
    terminal_count: usize,
) {
    push_prior_current_probe_aliases(probes, current_index, pos, neg);
    if pos < terminal_count {
        push_prior_current_probe_alias(
            probes,
            PriorCurrentProbe {
                pos,
                neg: CURRENT_PAIR_GROUND,
                current_index,
                inverted: false,
            },
        );
        push_prior_current_probe_alias(
            probes,
            PriorCurrentProbe {
                pos: CURRENT_PAIR_GROUND,
                neg: pos,
                current_index,
                inverted: true,
            },
        );
    }
    if neg < terminal_count {
        push_prior_current_probe_alias(
            probes,
            PriorCurrentProbe {
                pos: neg,
                neg: CURRENT_PAIR_GROUND,
                current_index,
                inverted: true,
            },
        );
        push_prior_current_probe_alias(
            probes,
            PriorCurrentProbe {
                pos: CURRENT_PAIR_GROUND,
                neg,
                current_index,
                inverted: false,
            },
        );
    }
}

fn push_prior_current_probe_alias(probes: &mut Vec<PriorCurrentProbe>, probe: PriorCurrentProbe) {
    if !probes.contains(&probe) {
        probes.push(probe);
    }
}

fn push_current_pair_indices(
    model: &CompiledModel,
    available_current_pairs: &mut Vec<usize>,
    terminal_count: usize,
    pos: usize,
    neg: usize,
) -> JitResult<()> {
    let forward = terminal_pair_current_index(pos, neg, terminal_count)
        .ok_or_else(|| current_pair_unavailable(model, pos, neg))?;
    if !available_current_pairs.contains(&forward) {
        available_current_pairs.push(forward);
    }

    let reverse = terminal_pair_current_index(neg, pos, terminal_count)
        .ok_or_else(|| current_pair_unavailable(model, neg, pos))?;
    if !available_current_pairs.contains(&reverse) {
        available_current_pairs.push(reverse);
    }

    Ok(())
}

fn current_pair_unavailable(model: &CompiledModel, pos: usize, neg: usize) -> JitError {
    JitError::InvalidCanonicalIr {
        model: model.name.clone(),
        detail: format!(
            "PushCurrent terminal pair {} cannot be represented",
            format_current_pair(pos, neg)
        )
        .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompilerOptions, VerilogACompiler};

    /// Build a plan the way both machine backends and the browser emitter do.
    fn plan(source: &str, module: &str) -> (CompiledModel, NativeModelPlan) {
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let report = compiler
            .compile_runtime(source, Some(module))
            .expect("compile runtime artifacts");
        let plan = build_model_plan_with_canonical_ir(&report.model, &report.canonical_ir)
            .expect("build canonical model plan");
        (report.model, plan)
    }

    const RESISTOR: &str = r#"
`include "disciplines.vams"
module plan_resistor(p, n);
  inout p, n;
  electrical p, n;
  parameter real resistance = 2.0 from (0:inf);
  real voltage;
  analog begin
    voltage = V(p, n);
    I(p, n) <+ voltage / resistance;
  end
endmodule
"#;

    /// Everything downstream trusts the plan's shape, so it is validated
    /// against the compiled model it was derived from rather than assumed.
    #[test]
    fn canonical_plan_shape_matches_its_compiled_model() {
        let (model, plan) = plan(RESISTOR, "plan_resistor");
        plan.validate_shape(&model)
            .expect("planned shape must match the compiled model");
        assert_eq!(plan.stamp_values.len(), model.stamp_programs.len());
        assert_eq!(plan.parameter_defaults.len(), model.parameters.len());
        assert_eq!(
            plan.published_current_pairs.len(),
            model.stamp_programs.len()
        );
        assert!(!plan.assignments.is_empty(), "the model assigns a variable");
    }

    /// The bytecode lane must produce the same shape as the canonical lane,
    /// because the contract tests compile through it and the production path
    /// does not.
    #[cfg(feature = "native-bytecode-contract-tests")]
    #[test]
    fn bytecode_and_canonical_lanes_agree_on_plan_shape() {
        let (model, canonical) = plan(RESISTOR, "plan_resistor");
        let bytecode = build_model_plan_from_bytecode(&model).expect("build bytecode plan");
        bytecode
            .validate_shape(&model)
            .expect("bytecode plan shape must match the compiled model");
        assert_eq!(bytecode.stamp_values.len(), canonical.stamp_values.len());
        assert_eq!(bytecode.jacobians.len(), canonical.jacobians.len());
        assert_eq!(
            bytecode.published_current_pairs,
            canonical.published_current_pairs
        );
    }

    /// `@(cross(e));` and `@(timer(t));` read nothing: in the flattened stream
    /// each detector lives only in its event's guard snapshot, which nothing
    /// consumes when the body is empty. The postfix plan runs that stream, so
    /// unless the snapshot is a root the detector never runs and the stepper
    /// is asked for no point at the crossing or the timer.
    #[test]
    fn an_event_detector_with_an_empty_body_stays_in_the_postfix_assignment_pass() {
        const BARE_EVENTS: &str = r#"
`include "disciplines.vams"
module plan_bare_events(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    @(cross(V(p, n) - 0.5, 0));
    @(timer(1.0e-9));
    I(p, n) <+ V(p, n) / 1.0e3;
  end
endmodule
"#;
        let (model, plan) = plan(BARE_EVENTS, "plan_bare_events");
        let detector_slots: Vec<usize> = model
            .assignment_steps
            .iter()
            .filter_map(|step| match step {
                AssignmentStep::Assign(assignment)
                    if assignment.program.instructions.iter().any(|instruction| {
                        matches!(
                            instruction,
                            Instruction::CrossState(_) | Instruction::TimerState(_)
                        )
                    }) =>
                {
                    Some(assignment.var_index)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            detector_slots.len(),
            2,
            "each detector is one guard snapshot in the flattened stream"
        );
        let emitted: Vec<usize> = plan
            .assignments
            .iter()
            .chain(&plan.post_assignments)
            .filter_map(|assignment| match assignment {
                NativeAssignment::Direct { var_index, .. } => Some(*var_index),
                _ => None,
            })
            .collect();
        let roots = native_assignment_roots(&model);
        for slot in detector_slots {
            let name = &model.variable_names[slot];
            assert!(
                emitted.contains(&slot),
                "the postfix pass must run the detector snapshot `{name}`"
            );
            assert!(
                roots[slot],
                "the bytecode-only plan must root the detector snapshot `{name}`"
            );
        }
    }

    /// A model whose expressions read no earlier contribution must be eligible
    /// to fuse. Both the machine backends and the browser emitter gate their
    /// whole-model drivers on this, so a regression here silently costs the
    /// browser one JavaScript round trip per scalar.
    #[test]
    fn a_model_without_prior_current_reads_is_fusion_eligible() {
        let (_, plan) = plan(RESISTOR, "plan_resistor");
        assert!(plan.current_dependencies.evaluation_kernel_order_safe());
        assert!(plan.current_dependencies.stamp_kernel_order_safe());
    }

    #[test]
    fn ddt_and_noise_intrinsics_are_recognized_by_exact_name() {
        assert!(canonical_is_ddt_call("ddt"));
        assert!(!canonical_is_ddt_call("ddx"));
        assert!(!canonical_is_ddt_call("ddt_"));
        assert!(canonical_noise_intrinsic_kind("white_noise").is_some());
        assert!(canonical_noise_intrinsic_kind("flicker_noise").is_some());
        assert!(canonical_noise_intrinsic_kind("noise_table").is_some());
        assert!(canonical_noise_intrinsic_kind("white_noise_").is_none());
        assert!(canonical_noise_intrinsic_kind("exp").is_none());
    }

    /// The shape `ekv3_302.00` has: a scratch variable a contribution reads
    /// and a later statement reassigns.
    const REUSED_AFTER_READ: &str = r#"
`include "disciplines.vams"
module plan_reuse(p, n);
  inout p, n;
  electrical p, n;
  real tmp;
  real reported;
  analog begin
    tmp = 2.5e-3;
    I(p, n) <+ V(p, n) * tmp;
    tmp = 1.25;
    reported = tmp;
  end
endmodule
"#;

    fn direct_assignment_targets(plan: &NativeModelPlan) -> Vec<usize> {
        plan.assignments
            .iter()
            .filter_map(|assignment| match assignment {
                NativeAssignment::Direct { var_index, .. } => Some(*var_index),
                _ => None,
            })
            .collect()
    }

    fn slot_of(model: &CompiledModel, name: &str) -> usize {
        model
            .variable_names
            .iter()
            .position(|variable| variable == name)
            .unwrap_or_else(|| panic!("no variable '{name}' in {:?}", model.variable_names))
    }

    /// The property that keeps every model without the construct exactly where
    /// it was.
    ///
    /// Both decisions this repair adds to the canonical route are keyed off the
    /// plan the compiler recorded — one places the copies, the other rebuilds
    /// one equation's name table — and a module that reads no reassigned
    /// variable records neither. Nothing is placed, no table is rebuilt, and
    /// every program in the plan is the one the pre-repair builder emitted.
    #[test]
    fn a_module_without_reuse_leaves_the_canonical_plan_exactly_where_it_was() {
        let (model, plan) = plan(RESISTOR, "plan_resistor");
        assert!(
            model.reaching_snapshots.is_empty(),
            "{:?}",
            model.reaching_snapshots
        );
        assert!(
            !model
                .variable_names
                .iter()
                .any(|name| name.contains("@snap")),
            "{:?}",
            model.variable_names
        );
        assert!(
            ReachingSnapshotCopies::for_model(&model)
                .expect("snapshot copies")
                .groups
                .is_empty(),
            "no copy is placed on a module that captured none"
        );
        assert!(
            model.reaching_snapshots.reads.is_empty(),
            "no equation's name table is rebuilt"
        );
        let targets = direct_assignment_targets(&plan);
        assert!(
            targets.contains(&slot_of(&model, "voltage")),
            "the plan assigns the variable the module declares: {targets:?}"
        );
        assert!(
            targets.iter().all(|target| {
                let name = model.variable_names[*target].as_str();
                name == "voltage" || name.starts_with("voltage @d")
            }),
            "and nothing else — no copy and no shadow of one: {:?}",
            targets
                .iter()
                .map(|target| model.variable_names[*target].as_str())
                .collect::<Vec<_>>()
        );
    }

    /// The same assertion with the construct present, so the one above is a
    /// measurement rather than a tautology: here a copy *is* placed, and it is
    /// placed immediately after the definition it captures — before the
    /// statement that overwrites it.
    #[test]
    fn a_snapshot_copy_is_planned_immediately_after_the_definition_it_captures() {
        let (model, plan) = plan(REUSED_AFTER_READ, "plan_reuse");
        let snapshot = model
            .variable_names
            .iter()
            .position(|name| name.contains("@snap"))
            .expect("the module captures one definition");
        assert_eq!(model.reaching_snapshots.copies.len(), 1);
        assert_eq!(model.reaching_snapshots.copies[0].slot, snapshot);
        assert_eq!(
            model.reaching_snapshots.reads.len(),
            1,
            "one contribution reads the captured definition"
        );

        let targets = direct_assignment_targets(&plan);
        let tmp = slot_of(&model, "tmp");
        let copy = targets
            .iter()
            .position(|target| *target == snapshot)
            .expect("the copy is planned");
        assert_eq!(
            targets[copy - 1],
            tmp,
            "the copy runs straight after the definition it captures: {targets:?}"
        );
        assert!(
            targets[copy + 1..].contains(&tmp),
            "and before the statement that overwrites it: {targets:?}"
        );
    }

    #[test]
    fn postfix_equation_selects_the_snapshot_run_and_its_derivatives() {
        let (model, plan) = plan(
            "module saved(p,q); inout p,q; electrical p,q;
             real a[2:3];
             analog begin
                a[2]=V(p); a[3]=2*V(p);
                I(p)<+a[V(q)];
                a[2]=0;
             end endmodule",
            "saved",
        );
        let base = model.reaching_snapshots.copies[0].slot;
        let shadow = slot_of(&model, &format!("{} @d0", model.variable_names[base]));
        let assigned = direct_assignment_targets(&plan);
        for (entry, expected) in [
            (&plan.stamp_values[0], base),
            (&plan.jacobians[0][0], shadow),
        ] {
            for slot in expected..expected + 2 {
                assert!(
                    assigned.contains(&slot),
                    "missing snapshot write for slot {slot}"
                );
            }
            let PlanProgram::Postfix(program) = entry else {
                panic!("expected a postfix plan")
            };
            assert!(
                program.ops().iter().any(|op| matches!(op,
                    NativeOp::LoadVariableDyn { base, len: 2, lower: 2 } if *base == expected
                )),
                "{:?}",
                program.ops()
            );
        }
    }

    #[test]
    fn derivative_shadow_axes_reject_malformed_suffixes() {
        assert!(scalar_derivative_shadow("x@d0").is_none());
        assert!(derivative_shadow_axes_from_suffix("").is_none());
        assert!(derivative_shadow_axes_from_suffix("@").is_none());
        assert!(derivative_shadow_axes_from_suffix("not_an_axis").is_none());
    }

    /// A function with an `output` argument is expanded into statements whose
    /// targets are named `__fn1_square @result` and `__fn1_square @local_v`.
    const OUTPUT_ARGUMENT_FUNCTION: &str = r#"
`include "disciplines.vams"
module plan_output_function(p, n);
  inout p, n;
  electrical p, n;
  real current, copy;
  analog function real square;
    input v;
    output o;
    real v, o;
    begin
      o = v;
      square = 1.0e-3 * v * v;
    end
  endfunction
  analog begin
    current = square(V(p, n), copy);
    I(p, n) <+ current;
  end
endmodule
"#;

    /// Every derivative shadow of an expanded function's result and locals is
    /// computed by the postfix plan. Their names hold two `@`, and the plan
    /// once split them at the first: it found no shadow of
    /// `__fn1_square @result`, never computed one, and so stamped a zero
    /// conductance for everything the function returned. MVSG's `calc_iq`
    /// is such a function, and its operating point did not converge.
    #[test]
    fn an_expanded_function_keeps_its_derivative_shadows_in_the_postfix_plan() {
        let (model, plan) = plan(OUTPUT_ARGUMENT_FUNCTION, "plan_output_function");
        let planned = direct_assignment_targets(&plan);
        for base in ["__fn1_square @result", "__fn1_square @local_v", "current"] {
            let shadows: Vec<&SmolStr> = model
                .variable_names
                .iter()
                .filter(|name| {
                    scalar_derivative_shadow(name)
                        .is_some_and(|(shadow_base, _)| shadow_base == base)
                })
                .collect();
            assert!(
                !shadows.is_empty(),
                "the compiler allocates derivative shadows of '{base}': {:?}",
                model.variable_names
            );
            for shadow in shadows {
                assert!(
                    planned.contains(&slot_of(&model, shadow)),
                    "the postfix plan computes derivative shadow '{shadow}'"
                );
            }
        }
        assert_eq!(
            scalar_derivative_shadow("__fn1_square @local_v @d0 @d1")
                .map(|(base, axes)| (base, axes.len())),
            Some(("__fn1_square @local_v", 2))
        );
        assert_eq!(
            scalar_derivative_shadow("current @d0").map(|(base, _)| base),
            Some("current")
        );
        assert!(scalar_derivative_shadow("__fn1_square @result").is_none());
    }

    #[test]
    fn logical_index_and_range_overlap_reject_out_of_range_arrays() {
        let (model, _) = plan(RESISTOR, "plan_resistor");
        assert_eq!(
            checked_logical_index(&model, "array", 0, 3).expect("in-range offset"),
            3
        );
        assert!(
            checked_logical_index(&model, "array", i64::MAX, 1).is_err(),
            "an offset that overflows the logical index space must be rejected"
        );

        // Ranges are half-open, so touching endpoints do not overlap.
        assert!(!ranges_overlap(&model, "array", 0, 2, 2, 2).expect("disjoint ranges"));
        assert!(ranges_overlap(&model, "array", 0, 3, 2, 2).expect("overlapping ranges"));
        assert!(!ranges_overlap(&model, "array", 5, 2, 0, 2).expect("disjoint reversed ranges"));
    }
}
