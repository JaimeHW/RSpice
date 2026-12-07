//! The compiled program a routed contribution's charge comes from.
//!
//! A runtime model that routes a charge by bias keeps each integrating
//! contribution's charge in a state lane of its own (see
//! [`crate::row_charge`]), and reads it at the point the last evaluation saw,
//! once per point the solver settles on. The plan carries the canonical body
//! sliced to those charges, a pure function of the parameters, the node
//! potentials and the temperature. This lowers it once, with the model and
//! through the lowering every plan entry takes, into one program that
//! publishes lane `i`'s charge into slot `i` of the slot array it is handed.
//! Each backend emits it beside the model's other entries and runs it over
//! the node potentials the evaluation recorded, so interpreting the slice
//! stays the interpreter backend's route alone.

use super::cfg_lanes::scalarize_lanes;
use super::cfg_program::{CfgRuntimeBindings, lower_cfg_function_to_prelude_slots};
use super::expr::NativeOp;
use super::model_plan::NativePrelude;
use super::plan_program::{BlockProgram, PlanProgram};
use super::{JitError, JitResult};
use crate::canonical_ir::{CanonicalIrArtifact, CfgStateAllocation, prune_cfg_to_outputs};
use crate::codegen::CompiledModel;
use crate::codegen::state_renumbering::StateSlotMapping;

/// The program publishing each lane's charge of `model`'s row-charge plan,
/// one slot per lane in lane order, or `None` for a model without a plan.
pub(crate) fn build(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
) -> JitResult<Option<NativePrelude>> {
    let Some(plan) = model.row_charges.as_ref() else {
        return Ok(None);
    };
    let refuse = |detail: String| JitError::InvalidCanonicalIr {
        model: model.name.clone(),
        detail: detail.into(),
    };
    let function = plan.function();
    let state = CfgStateAllocation::build(&artifact.hir, function)
        .map_err(|errors| refuse(format!("row-charge state allocation: {errors:?}")))?;
    // The slice reads no branch unknown and no event-controlled state: the
    // plan holds only a body whose charges read neither.
    let bindings =
        CfgRuntimeBindings::from_mir(model.name.as_str(), &artifact.mir, Vec::new(), Vec::new());
    let scalarized = scalarize_lanes(function)
        .map_err(|error| refuse(format!("row-charge scalarization: {error}")))?;
    let charges = plan
        .charges()
        .iter()
        .map(|charge| {
            scalarized
                .scalar(*charge)
                .ok_or_else(|| refuse("a row charge has no scalar value".into()))
        })
        .collect::<JitResult<Vec<_>>>()?;
    let (pruned, charges) = prune_cfg_to_outputs(&scalarized.function, &charges);
    let publications: Vec<_> = charges
        .into_iter()
        .enumerate()
        .map(|(lane, charge)| (charge, lane))
        .collect();
    let program = lower_cfg_function_to_prelude_slots(&pruned, &publications, &state, &bindings)?;
    let slots = StateSlotMapping::build(model, &artifact.hir, &artifact.mir);
    let program = BlockProgram::adopt(model.name.as_str(), program, &slots)
        .map_err(|error| refuse(format!("row-charge state mapping: {error}")))?;
    // Each backend runs the entry over a recorded point with a context that
    // lends it the point and the instance's inputs alone, so a slice that
    // reads anything else is refused here rather than read through null.
    if let Some(op) = program
        .ssa()
        .instructions()
        .iter()
        .map(|instruction| instruction.op())
        .find(|op| !reads_only_the_point(*op))
    {
        return Err(refuse(format!(
            "a row charge reads {op:?}, which its entry is not lent"
        )));
    }
    Ok(Some(NativePrelude {
        program: PlanProgram::Blocks(program),
        slot_count: publications.len(),
    }))
}

/// Whether `op` reads nothing past what the row-charge entry is lent: the
/// parameters, the node potentials, the temperature, the time, the analysis,
/// the multiplicity and the slots it publishes into. The browser lends a
/// simulator parameter only through the runtime session a stamp evaluation
/// holds, so no backend lends one here.
fn reads_only_the_point(op: NativeOp) -> bool {
    use NativeOp as Op;
    matches!(
        op,
        Op::Const(_)
            | Op::LoadParam(_)
            | Op::LoadParamGiven(_)
            | Op::LoadPortConnected(_)
            | Op::LoadVoltage { .. }
            | Op::LoadInternalVoltage(_)
            | Op::LoadTemperature
            | Op::LoadThermalVoltage
            | Op::LoadTime
            | Op::Analysis(_)
            | Op::LoadMfactor
            | Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::AddConst(_)
            | Op::SubConst(_)
            | Op::MulConst(_)
            | Op::DivConst(_)
            | Op::SubFromConst(_)
            | Op::DivFromConst(_)
            | Op::Neg
            | Op::Abs
            | Op::Square
            | Op::Sqrt
            | Op::Compare(_)
            | Op::CompareConst(..)
            | Op::Logical(_)
            | Op::LogicalConst(..)
            | Op::IfElse
            | Op::Extremum(_)
            | Op::ExtremumConst(..)
            | Op::ExtremumConstLhs(..)
            | Op::UnaryMath(_)
            | Op::BinaryMath(_)
            | Op::ProductRatio
            | Op::SumProductsDiv(_)
            | Op::CheckedValue
            | Op::DiscreteValue
            | Op::CheckedArrayIndex { .. }
            | Op::IntegerCast
            | Op::IntegerBinary(_)
            | Op::IntegerShiftConst(..)
            | Op::IntegerBinaryConst(..)
            | Op::LoadPreludeSlot(_)
            | Op::StorePreludeSlot(_)
    )
}
