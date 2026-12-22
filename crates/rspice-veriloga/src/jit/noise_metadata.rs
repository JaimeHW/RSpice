//! Grouped-noise metadata, compiled.
//!
//! The canonical function the interpreter evaluates for a module's grouped
//! noise ([`GroupedNoiseMetadata`]) lowered onto the block model, publishing
//! each output into the variable past the module's own that its position
//! names. Every backend compiles it into the model's image beside the
//! evaluation, so measuring noise runs no interpreter.

use super::cfg_lanes::scalarize_lanes;
use super::cfg_program::{CfgRuntimeBindings, lower_cfg_function_to_publications};
use super::model_plan::{NativeNoiseMetadataPlan, NoiseEntryReads};
use super::plan_builder::canonical_branch_unknown_runtime_map;
use super::plan_program::{BlockProgram, PlanProgram};
use crate::canonical_ir::{
    CanonicalIrArtifact, CfgFunction, CfgStateAllocation, CfgUnaryOp, CfgValueKind,
    prune_cfg_to_outputs,
};
use crate::codegen::CompiledModel;
use crate::codegen::state_renumbering::StateSlotMapping;
use crate::device::{GroupedNoiseMetadata, NoisePrimals, NoiseRefusal};

/// `model`'s grouped-noise metadata as a compiled program, or why it cannot
/// be one, and what that program reads.
///
/// A refusal is not a compile failure. It names a construct only noise
/// depends on, so the image is still built and every other analysis runs; a
/// noise analysis of the module reports the refusal.
pub(crate) fn build(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
) -> (NativeNoiseMetadataPlan, NoiseEntryReads) {
    if !GroupedNoiseMetadata::required_for(model) {
        return (NativeNoiseMetadataPlan::Absent, NoiseEntryReads::default());
    }
    match lower(model, artifact) {
        Ok((program, outputs)) => {
            let reads = NoiseEntryReads::of_program(&program);
            (
                NativeNoiseMetadataPlan::Compiled { program, outputs },
                reads,
            )
        }
        Err(refusal) => (
            NativeNoiseMetadataPlan::Refused(refusal),
            NoiseEntryReads::default(),
        ),
    }
}

fn lower(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
) -> Result<(PlanProgram, usize), NoiseRefusal> {
    let mut metadata = GroupedNoiseMetadata::build(artifact, model, NoisePrimals::Evaluated)
        .map_err(|error| error.detail())?;
    read_limited_values_as_proposed(&mut metadata.function);
    let scalarized = scalarize_lanes(&metadata.function).map_err(|error| {
        format!("canonical grouped-noise metadata could not be compiled: {error}")
    })?;
    let outputs = metadata
        .outputs
        .iter()
        .map(|value| {
            scalarized.scalar(*value).ok_or_else(|| {
                "canonical grouped-noise metadata output has no scalar value".to_string()
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (function, outputs) = prune_cfg_to_outputs(&scalarized.function, &outputs);
    let state = CfgStateAllocation::build(&artifact.hir, &function).map_err(|errors| {
        format!("canonical grouped-noise metadata state could not be allocated: {errors:?}")
    })?;
    // The metadata reads an event-controlled variable's *accepted* value,
    // which the runtime seeds into that variable's slot before the entry
    // runs; names are what the CFG's numbering and the runtime's share.
    let event_state_variables: Vec<Option<usize>> = artifact
        .hir
        .variables
        .iter()
        .filter(|variable| variable.is_state)
        .map(|variable| {
            model
                .variable_names
                .iter()
                .position(|name| *name == variable.name)
        })
        .collect();
    // The interpreter hands the canonical function the accepted values in the
    // runtime's event-state order; this seeds the same values by slot, which
    // is the same reading only while the two orders agree.
    if event_state_variables.len() != model.event_state_variables.len()
        || event_state_variables
            .iter()
            .zip(&model.event_state_variables)
            .any(|(canonical, runtime)| *canonical != Some(*runtime))
    {
        return Err(
            "canonical grouped-noise event state disagrees with the runtime layout"
                .to_string()
                .into(),
        );
    }
    let branch_unknowns = canonical_branch_unknown_runtime_map(model, &artifact.mir)
        .map_err(|error| error.to_string())?;
    let bindings = CfgRuntimeBindings {
        reads_filters: true,
        ..CfgRuntimeBindings::from_mir(
            model.name.as_str(),
            &artifact.mir,
            branch_unknowns,
            event_state_variables,
        )
    };
    let publications: Vec<_> = outputs
        .iter()
        .enumerate()
        .map(|(position, value)| (*value, model.num_variables + position))
        .collect();
    let program = lower_cfg_function_to_publications(
        &function,
        &[],
        &publications,
        model.num_variables + outputs.len(),
        &state,
        &bindings,
        &Default::default(),
    )
    .map_err(|error| NoiseRefusal {
        operators: operators_with_state(&function),
        detail: error.to_string(),
    })?;
    let slots = StateSlotMapping::build(model, &artifact.hir, &artifact.mir);
    let program = BlockProgram::adopt(model.name.as_str(), program, &slots)
        .map_err(|error| error.to_string())?;
    Ok((PlanProgram::Blocks(program), outputs.len()))
}

/// The analog operators with state `function` reads, each once, by the name a
/// module writes.
fn operators_with_state(function: &CfgFunction) -> Vec<String> {
    let names: std::collections::BTreeSet<_> = function
        .values
        .iter()
        .filter_map(|value| {
            use crate::canonical_ir::CanonicalStateOperator as Operator;
            Some(match value.kind.state_site()?.1 {
                Operator::Laplace => "laplace_*",
                Operator::Zi => crate::vm::ZI,
                // A `cross` is an event, which a measurement never fires.
                Operator::Cross => "last_crossing",
                operator => operator.name(),
            })
        })
        .collect();
    names.into_iter().map(str::to_string).collect()
}

/// Read every `$limit`ed value as its proposed argument, which is what the
/// interpreter reads for one in this function (`cfg_eval`): noise is measured
/// at the converged operating point, where limiting has nothing left to damp.
/// An observation reads its variables there too, and in the same way.
/// The limiter body each site carried is then dead and is pruned with the rest.
pub(crate) fn read_limited_values_as_proposed(function: &mut CfgFunction) {
    for value in &mut function.values {
        let proposed = match &value.kind {
            CfgValueKind::Limit { proposed, .. } | CfgValueKind::LimitPrevious { proposed, .. } => {
                *proposed
            }
            _ => continue,
        };
        value.kind = CfgValueKind::Unary {
            op: CfgUnaryOp::FreezeDerivative,
            input: proposed,
        };
    }
}
