//! AArch64 machine backend.
//!
//! The checked encoder, independent verifier, shared canonical model plan,
//! executable image builder, and platform unwind publisher form the complete
//! production path used by native AArch64 target dispatch.

// Non-AArch64 hosts still compile this module in contract tests so the checked
// encoder and metadata formats remain portable-testable without executing A64.
#![cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]

pub(crate) mod calling_convention;
pub(crate) mod codegen;
pub(crate) mod digital;
#[cfg(any(test, feature = "digital-oracle-a64"))]
pub(crate) mod digital_emulator;
pub(crate) mod encoder;
pub(crate) mod image;
#[cfg(all(
    test,
    feature = "native",
    feature = "rust-codegen",
    target_arch = "x86_64"
))]
mod prelude_census;
pub(crate) mod stored;
pub(crate) mod unwind;
pub(crate) mod verifier;

#[cfg(target_arch = "aarch64")]
use self::image::A64ImageBuilder;
#[cfg(target_arch = "aarch64")]
use self::stored::A64Image;
#[cfg(target_arch = "aarch64")]
use super::JitResult;
#[cfg(target_arch = "aarch64")]
use super::model::{
    NativeEntryOffsets, NativeModel, NativeNoiseEntries, NativeNoiseMetadataEntry,
    NativeSetupEntries,
};
#[cfg(target_arch = "aarch64")]
use super::model_plan::{
    NativeAssignmentCoverage, NativeModelPlan, NativeNoiseMetadataPlan, NativeNoisePlan,
    NativeObservationPlan, NativeSetupPlan,
};
#[cfg(target_arch = "aarch64")]
use super::stored::{StorableImage, StoredImageLayout};
#[cfg(target_arch = "aarch64")]
use crate::codegen::CompiledModel;

#[cfg(target_arch = "aarch64")]
pub(super) fn compile_model_plan(
    model: &CompiledModel,
    plan: &NativeModelPlan,
) -> JitResult<NativeModel> {
    emit_model_plan(model, plan)?.install(model)
}

/// The image of `plan`, verified and not yet executable.
#[cfg(target_arch = "aarch64")]
pub(super) fn emit_model_plan(
    model: &CompiledModel,
    plan: &NativeModelPlan,
) -> JitResult<A64Image> {
    plan.validate_shape(model)?;
    let mut image = A64ImageBuilder::new();
    let assignment = image.append_assignment_pass(&plan.assignments, "assignment")?;
    let post_assignment = if plan.post_assignments.is_empty() {
        None
    } else {
        image.append_assignment_pass(&plan.post_assignments, "post-assignment")?
    };
    // The CFG route's assignment pass, emitted before every entry that reads a
    // slot it publishes. It is a value function of `(ctx, vars)` like any other,
    // so it goes through the same appender; both fused kernels call this copy.
    let prelude = plan
        .prelude
        .as_ref()
        .map(|prelude| image.append_value(prelude.program.borrow(), "prelude"))
        .transpose()?;

    let parameter_defaults = plan
        .parameter_defaults
        .iter()
        .enumerate()
        .map(|(index, program)| {
            program
                .as_ref()
                .map(|program| {
                    image.append_value(program.borrow(), &format!("parameter default {index}"))
                })
                .transpose()
        })
        .collect::<JitResult<Vec<_>>>()?;
    let static_conditions = plan
        .static_conditions
        .iter()
        .enumerate()
        .map(|(index, program)| {
            program
                .as_ref()
                .map(|program| {
                    image.append_value(program.borrow(), &format!("static condition {index}"))
                })
                .transpose()
        })
        .collect::<JitResult<Vec<_>>>()?;
    let stamp_values = plan
        .stamp_values
        .iter()
        .enumerate()
        .map(|(index, program)| {
            image.append_value(program.borrow(), &format!("stamp value {index}"))
        })
        .collect::<JitResult<Vec<_>>>()?;
    let limiter_corrections = plan
        .limiter_corrections
        .iter()
        .enumerate()
        .map(|(index, program)| {
            program
                .as_ref()
                .map(|program| {
                    image.append_value(program.borrow(), &format!("limiter correction {index}"))
                })
                .transpose()
        })
        .collect::<JitResult<Vec<_>>>()?;
    let jacobians = plan
        .jacobians
        .iter()
        .enumerate()
        .map(|(stamp, programs)| {
            programs
                .iter()
                .enumerate()
                .map(|(entry, program)| {
                    image.append_value(program.borrow(), &format!("Jacobian {stamp}.{entry}"))
                })
                .collect::<JitResult<Vec<_>>>()
        })
        .collect::<JitResult<Vec<_>>>()?;
    let reactive_jacobians = plan
        .reactive_jacobians
        .iter()
        .enumerate()
        .map(|(stamp, programs)| {
            programs
                .iter()
                .enumerate()
                .map(|(entry, program)| {
                    image.append_value(
                        program.borrow(),
                        &format!("reactive Jacobian {stamp}.{entry}"),
                    )
                })
                .collect::<JitResult<Vec<_>>>()
        })
        .collect::<JitResult<Vec<_>>>()?;
    let noise_psd = plan
        .noise_psd
        .iter()
        .enumerate()
        .map(|(index, program)| image.append_value(program.borrow(), &format!("noise PSD {index}")))
        .collect::<JitResult<Vec<_>>>()?;
    let noise_exponents = plan
        .noise_exponents
        .iter()
        .enumerate()
        .map(|(index, program)| {
            program
                .as_ref()
                .map(|program| {
                    image.append_value(program.borrow(), &format!("noise exponent {index}"))
                })
                .transpose()
        })
        .collect::<JitResult<Vec<_>>>()?;
    let noise = append_noise_entries(&mut image, &plan.noise)?;
    let setup = append_setup_entries(&mut image, &plan.setup)?;
    let evaluation_kernel = image.append_fused_evaluation_kernel(
        assignment,
        prelude,
        &plan.stamp_values,
        &stamp_values,
        &plan.published_current_pairs,
    )?;
    let stamp_kernel = image.append_fused_stamp_kernel(
        assignment,
        prelude,
        &plan.stamp_values,
        &plan.jacobians,
        &stamp_values,
        &jacobians,
        &plan.published_current_pairs,
    )?;
    let entries = NativeEntryOffsets {
        assignment,
        prelude,
        post_assignment,
        evaluation_kernel: Some(evaluation_kernel),
        stamp_kernel: Some(stamp_kernel),
        parameter_defaults,
        static_conditions,
        stamp_values,
        limiter_corrections,
        jacobians,
        reactive_jacobians,
        noise_psd,
        noise_exponents,
        setup,
    };
    Ok(A64Image::new(
        image.finish_image()?,
        StoredImageLayout {
            entries,
            entry_starts: Vec::new(),
            current_dependencies: plan.current_dependencies.clone(),
            prelude_slots: plan.prelude_slot_count(),
            evaluated_variables: plan.evaluated_variables(),
            nonzero_jacobians: plan.nonzero_jacobians(),
            jacobian_dependencies: crate::device::linear::JacobianDependencies::for_jit(plan),
            assignment_coverage: plan.assignment_coverage,
            one_step_dae_split_safe: plan.one_step_dae_split_safe,
            periodic_frame_defect: plan.periodic_frame_defect,
            noise,
        },
    ))
}

/// Emit what measuring the module's noise runs: the replay as an assignment
/// pass, each gain and the metadata as value entries. The x64 counterpart is
/// `crate::native::x64`'s `append_noise_entries`.
#[cfg(target_arch = "aarch64")]
fn append_noise_entries(
    image: &mut A64ImageBuilder,
    plan: &NativeNoisePlan,
) -> JitResult<NativeNoiseEntries> {
    let replay = image.append_assignment_pass(&plan.replay, "noise replay")?;
    let gains = plan
        .gains
        .iter()
        .enumerate()
        .map(|(source, row)| {
            row.iter()
                .enumerate()
                .map(|(injection, program)| {
                    image.append_value(
                        program.borrow(),
                        &format!("noise gain {source}.{injection}"),
                    )
                })
                .collect::<JitResult<Vec<_>>>()
        })
        .collect::<JitResult<Vec<_>>>()?;
    let metadata = match &plan.metadata {
        NativeNoiseMetadataPlan::Absent => NativeNoiseMetadataEntry::Absent,
        NativeNoiseMetadataPlan::Compiled { program, outputs } => {
            NativeNoiseMetadataEntry::Compiled {
                entry: image.append_value(program.borrow(), "noise metadata")?,
                outputs: *outputs,
            }
        }
        NativeNoiseMetadataPlan::Refused(refusal) => {
            NativeNoiseMetadataEntry::Refused(refusal.clone())
        }
    };
    Ok(NativeNoiseEntries {
        refused: plan.refused.clone(),
        replay,
        gains,
        metadata,
        reads: plan.reads.clone(),
    })
}

/// The entries configuring an instance.
#[cfg(target_arch = "aarch64")]
fn append_setup_entries(
    image: &mut A64ImageBuilder,
    plan: &NativeSetupPlan,
) -> JitResult<NativeSetupEntries> {
    Ok(NativeSetupEntries {
        constraints: plan
            .constraints
            .iter()
            .enumerate()
            .map(|(parameter, programs)| {
                programs
                    .iter()
                    .map(|program| {
                        image.append_value(
                            program.borrow(),
                            &format!("constraint of parameter {parameter}"),
                        )
                    })
                    .collect()
            })
            .collect::<JitResult<_>>()?,
        equation_abstols: plan
            .equation_abstols
            .iter()
            .enumerate()
            .map(|(source, program)| {
                program
                    .as_ref()
                    .map(|program| {
                        image
                            .append_value(program.borrow(), &format!("equation tolerance {source}"))
                    })
                    .transpose()
            })
            .collect::<JitResult<_>>()?,
        operands: plan
            .operands
            .iter()
            .enumerate()
            .map(|(index, program)| {
                image.append_value(program.borrow(), &format!("operator operand {index}"))
            })
            .collect::<JitResult<_>>()?,
        declarations: image.append_assignment_pass(&plan.declarations, "declarations")?,
        initialization: image.append_assignment_pass(&plan.initialization, "initialization")?,
    })
}

/// Emit the observation pass on its own: two functions, no entries, no kernels.
///
/// The x64 counterpart is `crate::native::x64::compile_observation_image`, and
/// the two produce the same two entry points from the same plan for the same
/// reason — the pass is the code an evaluation used to run, so it goes through
/// the backend's own appender, verifier and unwind publisher unchanged.
#[cfg(target_arch = "aarch64")]
pub(super) fn compile_observation_image(
    model: &CompiledModel,
    plan: &NativeObservationPlan,
) -> JitResult<NativeModel> {
    emit_observation_image(model, plan)?.install(model)
}

/// The observation image of `plan`, verified and not yet executable.
#[cfg(target_arch = "aarch64")]
pub(super) fn emit_observation_image(
    model: &CompiledModel,
    plan: &NativeObservationPlan,
) -> JitResult<A64Image> {
    let mut image = A64ImageBuilder::new();
    let assignment = Some(image.append_value(plan.program.borrow(), "canonical observation")?);
    let entries = NativeEntryOffsets {
        assignment,
        prelude: None,
        post_assignment: None,
        evaluation_kernel: None,
        stamp_kernel: None,
        parameter_defaults: vec![None; model.parameters.len()],
        static_conditions: Vec::new(),
        stamp_values: Vec::new(),
        limiter_corrections: Vec::new(),
        jacobians: Vec::new(),
        reactive_jacobians: Vec::new(),
        noise_psd: Vec::new(),
        noise_exponents: Vec::new(),
        setup: Default::default(),
    };
    Ok(A64Image::new(
        image.finish_image()?,
        StoredImageLayout {
            entries,
            entry_starts: Vec::new(),
            current_dependencies: plan.current_dependencies.clone(),
            prelude_slots: 0,
            evaluated_variables: Vec::new(),
            nonzero_jacobians: Vec::new(),
            jacobian_dependencies: Default::default(),
            assignment_coverage: NativeAssignmentCoverage::ObservableVariables,
            one_step_dae_split_safe: false,
            periodic_frame_defect: None,
            noise: NativeNoiseEntries::default(),
        },
    ))
}

/// Publish one value function per SSA program in one executable image, and
/// the offset of each: the SPICE expression kernels' route, through the
/// same emitter, verifier and unwind publication as a model's value entries.
#[cfg(target_arch = "aarch64")]
pub(crate) fn publish_spice_kernels(
    programs: &[&crate::jit::ssa::Program],
) -> JitResult<(crate::native::runtime::ExecutableMemory, Vec<usize>)> {
    use crate::native::runtime::ExecutableMemory;
    let mut image = A64ImageBuilder::new();
    let mut starts = Vec::with_capacity(programs.len());
    for program in programs {
        let bytes = codegen::compile_value_function_from_ssa(program)?;
        starts.push(image.append_function(bytes, "SPICE expression")?.as_usize());
    }
    let finished = image.finish_image()?;
    #[cfg(windows)]
    let executable = {
        let mut bytes = finished.bytes;
        let runtime_functions =
            unwind::append_windows_unwind_data(&mut bytes, &finished.unwind_functions)?;
        ExecutableMemory::allocate_with_aarch64_unwind(&bytes, &runtime_functions)?
    };
    #[cfg(unix)]
    let executable = ExecutableMemory::allocate_with_aarch64_unwind(
        &finished.bytes,
        &finished.unwind_functions,
    )?;
    #[cfg(not(any(unix, windows)))]
    let executable = ExecutableMemory::allocate(&finished.bytes)?;
    Ok((executable, starts))
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::compile_model_plan;
    use crate::codegen::CompiledModel;
    use crate::native::EvalContext;
    use crate::native::assignment::NativeAssignment;
    use crate::native::expr::{NativeOp, NativeProgram};
    use crate::native::model::{NativeCurrentDependencies, NativeStampKernelIo};
    use crate::native::model_plan::{NativeAssignmentCoverage, NativeModelPlan};
    use smol_str::SmolStr;

    fn empty_model(num_variables: usize) -> CompiledModel {
        CompiledModel {
            name: SmolStr::new("aarch64_model_plan_test"),
            source_digest: SmolStr::default(),
            limexp: crate::LimexpMode::Legacy,
            requires_nodeset_phase: false,
            has_ddx: false,
            has_dynamic_ddx: false,
            num_terminals: 0,
            terminal_names: Vec::new(),
            parameters: Vec::new(),
            num_variables,
            variable_names: Vec::new(),
            event_state_variables: Vec::new(),
            timer_explicit_tolerances: None,
            integration_tolerances: Vec::new(),
            evaluation_input_variables: Vec::new(),
            evaluation_input_derivatives: Vec::new(),
            event_state_derivatives: Vec::new(),
            switch_branch_variables: Vec::new(),
            assignment_steps: Vec::new(),
            initialization_prologue_variables: Vec::new(),
            noise_assignment_steps: Vec::new(),
            analog_task_origins: Vec::new(),
            analog_system_calls: Vec::new(),
            contribution_sources: Vec::new(),
            analog_operator_origins: Vec::new(),
            periodic_derivative_slots: Some(Vec::new()),
            nested_derivatives: Some(Vec::new()),
            one_step_proof: None,
            rate_flow: crate::codegen::RateFlow::default(),
            noise_operators: Vec::new(),
            noise_moves_at_fixed_bias: false,
            row_charges: None,
            stamp_programs: Vec::new(),
            lookup_tables: Vec::new(),
            internal_nodes: 0,
            internal_state_nodes: Vec::new(),
            node_tolerances: Vec::new(),
            branch_sources: Vec::new(),
            shorting_switches: Vec::new(),
            transition_tolerances: Vec::new(),
            coupled_laplace_tolerances: Vec::new(),
            laplace_filters: Vec::new(),
            zi_filters: Vec::new(),
            zi_filter_definitions: Vec::new(),
            noise_process_schema: 1,
            noise_sources: Vec::new(),
            reaching_snapshots: crate::ir::ReachingSnapshotPlan::default(),
        }
    }

    fn constant(value: f64) -> NativeProgram {
        NativeProgram::from_ops_for_test(vec![NativeOp::Const(value)], 1, Vec::new(), Vec::new())
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn shared_model_plan_publishes_through_aarch64_backend() {
        let model = empty_model(1);
        let plan = NativeModelPlan {
            // The answer `build_model_plan_inner` starts every plan on. The
            // proof is read off a canonical artifact, this fixture builds its
            // plan by hand and has none, and the backend only copies the field
            // onto the published image — so the conservative answer is both the
            // one the builder would carry here and the one that cannot make a
            // caller split a DAE this plan never proved splittable.
            one_step_dae_split_safe: false,
            periodic_frame_defect: None,
            // A postfix plan, which is what production compiles: no CFG
            // prelude, and a pass rooted on the observable set.
            prelude: None,
            assignment_coverage: NativeAssignmentCoverage::ObservableVariables,
            noise: Default::default(),
            // A model without parameters or branch sources configures nothing.
            setup: Default::default(),
            assignments: vec![NativeAssignment::Direct {
                var_index: 0,
                program: constant(3.0),
            }],
            post_assignments: Vec::new(),
            parameter_defaults: Vec::new(),
            static_conditions: Vec::new(),
            stamp_values: Vec::new(),
            limiter_corrections: Vec::new(),
            jacobians: Vec::new(),
            reactive_jacobians: Vec::new(),
            noise_psd: Vec::new(),
            noise_exponents: Vec::new(),
            published_current_pairs: Vec::new(),
            current_dependencies: NativeCurrentDependencies::default(),
        };
        let native = compile_model_plan(&model, &plan).expect("compile shared AArch64 model plan");
        let context = EvalContext::empty_for_test();
        let mut variables = [0.0_f64];
        native.run_assignments(&context, variables.as_mut_ptr());
        assert_eq!(variables, [3.0]);

        variables[0] = 0.0;
        let io = NativeStampKernelIo {
            program_active: std::ptr::null(),
            jacobians: std::ptr::null_mut(),
        };
        assert!(native.run_evaluation_kernel(&context, variables.as_mut_ptr(), &io));
        assert_eq!(variables, [3.0]);
        assert_eq!(native.plan_stats().total_entry_points(), 3);
        assert!(context.take_runtime_error().is_none());
    }
}
