//! Does the CFG prelude fit in a stack frame?
//!
//! A plan-size census measured the
//! problem: every entry the CFG route builds carries its own copy of the shared
//! body, and `Σ cone / union` reaches 383 on asmhemt. The repair is a prelude —
//! the union, lowered once, publishing each entry output into a per-evaluation
//! slot. This measures whether that repair is *representable*.
//!
//! # What determines whether the frame fits
//!
//! A prelude computes tens of thousands of values in one program. Every value
//! the register allocator cannot keep in a register goes to a spill slot in the
//! program's own stack frame. Live-range reuse and the number of available
//! registers determine how many slots that frame needs.
//!
//! AArch64 can address slots 0 through 4095 directly from SP with a scaled
//! unsigned 12-bit `LDR`/`STR` immediate. For deeper slots `stack_operand`
//! adds a page offset or materializes the address. Exercise the production
//! emitter and verifier for every prelude requiring that extra addressing.
//!
//! # What each line reports
//!
//! One line per model: the union's instruction count (the shared work, counted
//! once), the prelude's block instruction count and their ratio, the two
//! backends' spill-slot counts and the AArch64 spill bytes against the direct
//! addressing range, the slot count (one per distinct entry output), and — under
//! `RSPICE_PRELUDE_CENSUS_IMAGE=1` — the x64 image of the prelude alone. A
//! model with noise sources gets a line before it saying how many magnitudes
//! the plan builder resolved and how many of them the prelude publishes.
//!
//! The magnitudes are in the entry set because since W-F13a the prelude
//! publishes them, and a prelude measured without them is not the one
//! production builds — which would make this census answer the frame question
//! about a program nothing compiles.
//!
//! `#[ignore]`d: this is measurement work. Run it with
//! `--release --features native -- --ignored --nocapture`, narrowed with
//! `RSPICE_CFG_CENSUS_FILTER`.

use std::time::Instant;

use super::census_models::{SHIPPED_CENSUS_MODELS, shipped_census_models_matching};
use super::model_plan::NativePrelude;
use super::plan_program::{BlockProgram, PlanProgram};
use crate::canonical_ir::cfg_lower::CfgModel;
use crate::canonical_ir::charge::stored_charges;
use crate::canonical_ir::{
    CfgFunction, CfgStateAllocation, ValueId, differentiate, prune_cfg_to_outputs,
};
use crate::codegen::state_renumbering::StateSlotMapping;
use crate::jit::cfg_lanes::scalarize_lanes;
use crate::jit::cfg_plan_builder::{
    CfgPlanEntry, CfgPlanRefusal, ShippedColumnLanes, derivative_seeds, noise_magnitude_plans,
};
use crate::jit::cfg_prelude::{CfgPrelude, LiveCurrentTaint};
use crate::jit::cfg_program::CfgRuntimeBindings;
use crate::jit::plan_builder::{
    build_model_plan_with_canonical_ir, canonical_branch_unknown_runtime_map,
};
use crate::jit::ssa::RegisterAllocation;

/// Number of doubleword slots reachable by one scaled SP-relative load/store.
const AARCH64_DIRECT_SPILL_SLOTS: usize = 1 << 12;

const WORD_BYTES: usize = 8;

fn cfg_instructions(function: &CfgFunction) -> usize {
    function
        .blocks
        .iter()
        .map(|block| block.instructions.len())
        .sum()
}

/// Everything the prelude needs for one module, walked in the plan builder's
/// own order.
pub(super) struct PreludeInputs {
    pub(super) function: CfgFunction,
    pub(super) entries: Vec<(CfgPlanEntry, ValueId)>,
    pub(super) state: CfgStateAllocation,
    pub(super) bindings: CfgRuntimeBindings,
    pub(super) slots: StateSlotMapping,
}

/// Reproduce the CFG plan builder's traversal as far as the entry outputs.
///
/// A second copy of that traversal rather than a hook inside it, for the same
/// reason the plan-size census kept one: the production builder must
/// stay a builder. Shared with the round-trip fixture beside it so that the
/// gate and the measurement are looking at the same entry set.
pub(super) fn prelude_inputs(
    module: &str,
    model: &crate::codegen::CompiledModel,
    artifact: &crate::canonical_ir::CanonicalIrArtifact,
) -> Option<PreludeInputs> {
    let Ok(mut cfg) = CfgModel::from_hir_for_executable_backend(&artifact.hir, &artifact.mir)
    else {
        println!("prelude model={module} refused=cfg-lowering");
        return None;
    };
    if model.stamp_programs.len() != cfg.residuals.len() {
        println!("prelude model={module} refused=equations-unpaired");
        return None;
    }
    let charges = stored_charges(&mut cfg.function, &cfg.residuals);
    let Ok(state) = CfgStateAllocation::build(&artifact.hir, &cfg.function) else {
        println!("prelude model={module} refused=state-allocation");
        return None;
    };
    let (seeds, correction_lane) = derivative_seeds(&cfg, &artifact.mir);
    let mut differentiated = match differentiate(&cfg.function, &seeds) {
        Ok(differentiated) => differentiated,
        Err(error) => {
            println!("prelude model={module} refused=differentiate:{error:?}");
            return None;
        }
    };
    let jacobian_rows: Vec<Vec<Option<ValueId>>> = cfg
        .residuals
        .iter()
        .map(|residual| differentiated.derivative_row(*residual))
        .collect();
    let reactive_rows: Vec<Vec<Option<ValueId>>> = charges
        .iter()
        .map(|charge| match charge {
            Some(charge) => differentiated.derivative_row(*charge),
            None => Vec::new(),
        })
        .collect();
    let Ok(scalarized) = scalarize_lanes(&differentiated.function) else {
        println!("prelude model={module} refused=scalarize");
        return None;
    };
    let Ok(branch_unknowns) = canonical_branch_unknown_runtime_map(model, &artifact.mir) else {
        println!("prelude model={module} refused=branch-unknown-map");
        return None;
    };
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
    let bindings = CfgRuntimeBindings::from_mir(
        module,
        &artifact.mir,
        branch_unknowns,
        event_state_variables,
    );
    let Ok(column_lanes) = ShippedColumnLanes::build(model, &artifact.mir) else {
        println!("prelude model={module} refused=lane-unmapped");
        return None;
    };

    let mut entries = Vec::new();
    for (stamp_index, stamp) in model.stamp_programs.iter().enumerate() {
        if let Some(scalar) = scalarized.scalar(cfg.residuals[stamp_index]) {
            entries.push((CfgPlanEntry::StampValue(stamp_index), scalar));
        }
        let derivatives =
            stamp
                .jacobian_programs
                .iter()
                .enumerate()
                .map(|(entry_index, jacobian)| {
                    (
                        CfgPlanEntry::Jacobian(stamp_index, entry_index),
                        &jacobian.col_axis,
                        &jacobian_rows[stamp_index],
                    )
                })
                .chain(stamp.reactive_jacobians.iter().enumerate().map(
                    |(entry_index, reactive)| {
                        (
                            CfgPlanEntry::ReactiveJacobian(stamp_index, entry_index),
                            &reactive.col_axis,
                            &reactive_rows[stamp_index],
                        )
                    },
                ));
        for (entry, axis, source) in derivatives {
            let value = column_lanes
                .lane(axis)
                .filter(|lane| Some(*lane) != correction_lane)
                .and_then(|lane| source.get(lane).copied().flatten())
                .and_then(|value| scalarized.scalar(value));
            if let Some(scalar) = value {
                entries.push((entry, scalar));
            }
        }
    }

    // The noise magnitudes, through the plan builder's own decision procedure.
    // A prelude measured without them is not the one production builds, and
    // this census is the only thing that says whether the production prelude
    // fits an AArch64 frame.
    match build_model_plan_with_canonical_ir(model, artifact)
        .map_err(|error| error.to_string())
        .and_then(|shipped| {
            noise_magnitude_plans(module, model, &shipped, &cfg)
                .map_err(|refused| refused.to_string())
        }) {
        Ok(magnitudes) => {
            let mut published = 0_usize;
            for magnitude in magnitudes.iter().filter(|plan| plan.publishable()) {
                if let Some(scalar) = scalarized.scalar(magnitude.exit) {
                    entries.push((magnitude.entry, scalar));
                    published += 1;
                }
            }
            if !magnitudes.is_empty() {
                println!(
                    "prelude model={module} noise_magnitudes={} noise_published={published}",
                    magnitudes.len()
                );
            }
        }
        Err(error) => println!("prelude model={module} noise_refused={error}"),
    }

    // The same partition the plan builder makes: an entry whose value reads a
    // contribution current keeps its own cone, because the prelude runs before
    // the first of them is published. Measuring the prelude *with* those
    // entries would measure a program the builder never builds — and, since
    // `CfgPrelude::build` refuses one, would report the module as refused.
    let taint = LiveCurrentTaint::build(&scalarized.function);
    let deferred = entries.len();
    entries.retain(|(_, value)| taint.publishable(*value));
    let deferred = deferred - entries.len();
    if deferred > 0 {
        println!("prelude model={module} live_current_entries={deferred}");
    }

    Some(PreludeInputs {
        function: scalarized.function,
        entries,
        state,
        bindings,
        slots: StateSlotMapping::build(model, &artifact.hir, &artifact.mir),
    })
}

/// Only the production CFG builder can integrate charges. For these models
/// measure its actual prelude, with the authored union as a size reference.
/// The standalone builder cannot lower VBIC's previous-limiter reads.
pub(super) fn census_prelude(
    module: &str,
    inputs: &PreludeInputs,
    integrated: Option<NativePrelude>,
) -> Option<(BlockProgram, usize)> {
    if let Some(prelude) = integrated {
        let PlanProgram::Blocks(program) = prelude.program else {
            panic!("{module}: integrated prelude is not a block program")
        };
        return Some((program, prelude.slot_count));
    }
    match CfgPrelude::build(
        module,
        &inputs.function,
        &inputs.entries,
        &inputs.state,
        &inputs.bindings,
        &inputs.slots,
    ) {
        Ok(prelude) => {
            let slots = prelude.slot_count();
            Some((prelude.into_program(), slots))
        }
        Err(refused)
            if matches!(
                module,
                "vbic13" | "vbic13_4t" | "vbic13_3t_et" | "vbic_4T_et_cf"
            ) && refused.class == CfgPlanRefusal::Lowering
                && refused.detail.contains("LimitPrevious") =>
        {
            println!("prelude model={module} refused={refused}");
            None
        }
        Err(refused) => panic!("{module}: unexpected prelude refusal: {refused}"),
    }
}

/// Measure, per shipped module, whether one prelude fits one frame.
#[test]
#[ignore = "measurement; run with --release --features native -- --ignored --nocapture"]
fn the_cfg_prelude_frame_census() {
    let filter = std::env::var("RSPICE_CFG_CENSUS_FILTER").ok();
    let images = std::env::var("RSPICE_PRELUDE_CENSUS_IMAGE").is_ok_and(|value| value == "1");
    let mut models = 0_usize;
    let mut deep_frames = 0;
    for shipped in shipped_census_models_matching(filter.as_deref()) {
        let (shipped, integrated) = shipped.postfix_and_integrated_prelude();
        let module = shipped.name.clone();
        models += 1;
        let inputs = prelude_inputs(&module, &shipped.model, &shipped.canonical_ir)
            .unwrap_or_else(|| panic!("{module}: missing prelude inputs"));

        let outputs: Vec<ValueId> = inputs.entries.iter().map(|(_, value)| *value).collect();
        let (union_function, _) = prune_cfg_to_outputs(&inputs.function, &outputs);
        let union_instructions = cfg_instructions(&union_function);
        let union_values = union_function.values.len();
        drop(union_function);

        let started = Instant::now();
        let Some((prelude, slots)) = census_prelude(&module, &inputs, integrated) else {
            continue;
        };
        let build_seconds = started.elapsed().as_secs_f64();
        let ssa = prelude.ssa();
        let block_instructions = ssa.instructions().len();

        let x64_spills =
            RegisterAllocation::build(ssa, crate::native::x64::codegen::X64_VALUE_BANK)
                .map(|allocation| allocation.spill_slot_count());
        let a64_spills =
            RegisterAllocation::build(ssa, crate::native::aarch64::codegen::A64_VALUE_BANK)
                .unwrap_or_else(|error| panic!("{module}: AArch64 prelude allocation: {error}"))
                .spill_slot_count();
        let x64_report = match x64_spills {
            Ok(slots) => slots.to_string(),
            Err(error) => format!("refused({error})"),
        };
        let a64_frame_bytes = a64_spills
            .checked_mul(WORD_BYTES)
            .expect("spill frame size");
        let deep_slots = a64_spills.saturating_sub(AARCH64_DIRECT_SPILL_SLOTS);

        println!(
            "prelude model={module} entries={} slots={} union_instructions={union_instructions} \
             union_values={union_values} block_instructions={block_instructions} \
             block_over_union={:.2} x64_spill_slots={x64_report} a64_spill_slots={a64_spills} \
             a64_frame_bytes={a64_frame_bytes} a64_direct_bytes={} a64_deep_slots={deep_slots} \
             blocks={} seconds={build_seconds:.1}",
            inputs.entries.len(),
            slots,
            block_instructions as f64 / union_instructions.max(1) as f64,
            AARCH64_DIRECT_SPILL_SLOTS * WORD_BYTES,
            ssa.blocks().len(),
        );

        if deep_slots > 0 {
            let bytes = crate::native::aarch64::codegen::compile_value_function_from_ssa(ssa)
                .unwrap_or_else(|error| {
                    panic!("{module}: AArch64 prelude with {a64_spills} spill slots: {error}")
                });
            deep_frames += 1;
            println!("prelude model={module} a64_verified_bytes={}", bytes.len());
        }

        if images {
            let started = Instant::now();
            match crate::native::x64::codegen::compile_value_function_artifact_from_ssa(ssa) {
                Ok(artifact) => println!(
                    "prelude model={module} image bytes={} seconds={:.1}",
                    artifact.bytes().len(),
                    started.elapsed().as_secs_f64(),
                ),
                Err(error) => println!("prelude model={module} image refused={error}"),
            }
        }
    }
    println!("prelude models={models} a64_deep_frames={deep_frames}");
    assert!(models > 0, "the filter matched no shipped module");
    if filter.is_none() {
        assert_eq!(models, SHIPPED_CENSUS_MODELS);
    }
}
