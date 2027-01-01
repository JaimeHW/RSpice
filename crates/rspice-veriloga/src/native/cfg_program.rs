//! Lowering one analog [`CfgFunction`] output onto the native block model.
//!
//! The shipped native route lowers MIR: a flat postfix stream per equation,
//! with every conditional already dissolved into a select. This is the other
//! route — the canonical CFG's blocks, terminators and typed block parameters
//! carried straight onto [`ssa::Program`]'s, so a conditional stays a branch
//! and a loop stays a loop.
//!
//! # What it is not
//!
//! Not a second semantic authority. Every runtime name it produces comes from
//! somewhere that already owned it: parameter and node indices from
//! [`MirModel`], branch-unknown indices from the map the shipped planner
//! builds, and analog-operator state records from
//! [`CfgStateAllocation`], which is the composition of the executed
//! correspondence with [`CanonicalStateLayout`]. Nothing here invents an index.
//!
//! # Total, or refused by name
//!
//! [`CfgValueKind`] spans both halves of Verilog-AMS and every analog operator
//! the language has. This lowering covers the analog kinds the shipped bundle
//! actually contains and refuses every other kind by naming it, rather than
//! folding an unhandled case into a plausible default. A refusal is a
//! [`JitError::UnsupportedCanonicalOp`] carrying the kind, so a census can
//! report exactly which construct stopped which model.
//!
//! # The discrete-domain half is refused, and this is what it needs
//!
//! A digital process function is a [`CfgFunction`] like any other, and every
//! part of it is refused here by name: [`CfgTerminator::Wait`], the four-state
//! and integer value types, and each discrete-domain
//! [`CfgValueKind`]. Landing half of it would be worse than landing none,
//! because a process that lowered its arithmetic and dropped its suspension
//! would run to completion and be wrong at every tick. What it needs is
//! settled here so the next lane implements a decision rather than making one.
//!
//! **A four-state value is a pair of `I64` SSA values, and its width rides on
//! the instruction.** [`ValueType`] gains `I64`; a value of
//! [`CfgValueType::FourState`] becomes two of them, the `aval` and `bval`
//! planes, and a value wider than 64 bits becomes a fixed number of such pairs
//! — fixed because the CFG makes the width static. The alternatives were
//! considered and rejected. Packing both planes into one 128-bit value needs a
//! register class none of the three backends has: WebAssembly's `v128` is
//! behind the SIMD proposal the shipped module does not enable. Carrying the
//! planes as two `F64`s would tunnel integers through the floating-point bank,
//! which is exactly what [`CfgValueType::Integer`]'s own documentation refuses
//! at the level above — "a discrete-domain index, shift count, or delay is an
//! integer whose wrapping and division behaviour is defined, and rounding it
//! out of a float at each use is how those definitions get lost". Two separate
//! SSA values rather than one two-field value is what lets the existing block
//! parameters carry a four-state value across a merge with no new merge kind:
//! it is two parameters. And because every value the analog path produces
//! stays `F64`, adding the variant moves no analog code and no shipped image.
//!
//! **`Wait` is a terminator that returns the resume state as data.** The
//! interpreter's contract (see
//! [`digital_eval`](crate::canonical_ir::digital_eval)) is that a suspension
//! carries the resume block and the values that bind to its parameters, and
//! that resuming starts from an *empty* value table and rebinds only those
//! parameters. A `Suspend { wait, resume: Edge }` terminator reproduces it
//! exactly: it writes the resume block's id and the edge's arguments into the
//! caller's frame and returns. Resuming is a second entry point that switches
//! on the block id and rebinds that block's parameters from the frame before
//! falling into it — a jump table every backend can emit. The sensitivity list
//! is compile-time data hung off the program for the scheduler, not code.
//!
//! Two of this model's invariants have to be restated before that compiles: a
//! program has exactly one `Return`, which a process with several suspensions
//! does not; and a state write must dominate the exit, which is a statement
//! about analog operator history and has no meaning for a process. Both are
//! properties of an *analog* function, and the honest change is a program kind
//! rather than a weakening of the rules the analog path depends on.
//!
//! What remains, named: `ValueType::I64` and the roughly thirty four-state
//! `NativeOp`s the discrete kinds need; the signal-store ABI (`read_signal`,
//! `write_signal`, `defer_update`, `drive_signal`) as helper calls; the
//! `Suspend` terminator and the resume entry on x64, AArch64 and WebAssembly;
//! and an event-for-event agreement harness against
//! [`digital_eval`](crate::canonical_ir::digital_eval) over `tests/verilog`,
//! the sixteen-case oracle corpus, the twelve-circuit scale suite and
//! `tests/verilog/ams`.
//!
//! # Layout
//!
//! [`ssa::Program`] numbers blocks in layout order and requires every forward
//! edge to run forward in it, each natural loop to occupy one contiguous
//! range, and the single `Return` to be last. A CFG carries none of that: its
//! block ids are creation order, in which a conditional's join precedes the
//! blocks of its arms. [`layout_order`] is what reconciles the two, and it
//! refuses rather than guesses when it cannot.

#![cfg_attr(not(feature = "native"), allow(dead_code))]

use smol_str::SmolStr;

use crate::canonical_ir::{
    BlockId as CfgBlockId, CanonicalStateOperator, CfgBinaryOp, CfgFunction, CfgStateAllocation,
    CfgTerminator, CfgUnaryOp, CfgValueKind, CfgValueType, ContributionId, MirEquationKind,
    MirModel, NodeId, ValueId as CfgValueId,
};
use crate::codegen::ZiRuntimeLayout;
use crate::jit::expr::{
    BinaryMathOp, BranchUnknownRuntimeMapping, CompareOp, ExtremumOp, FramedOperator, LogicalOp,
    NativeOp, UnaryMathOp, VoltageNode,
};
use crate::jit::ssa::{
    BlockId, BuilderTerminator, BuilderValue, Program, ProgramBuilder, ValueType,
};
use crate::jit::{JitError, JitResult};
use crate::vm::{CURRENT_PAIR_GROUND, terminal_pair_current_index};

/// The runtime numbering a lowered program addresses.
///
/// Held apart from the CFG because the CFG names things canonically and the
/// runtime names them positionally, and the translation belongs to whoever
/// owns both — never to the CFG level, which must stay independent of any one
/// backend's storage layout.
#[derive(Debug, Clone)]
pub(crate) struct CfgRuntimeBindings {
    pub(crate) model: SmolStr,
    pub(crate) terminal_count: usize,
    pub(crate) internal_node_count: usize,
    pub(crate) parameter_count: usize,
    /// Indexed by canonical `BranchUnknownId`.
    pub(crate) branch_unknowns: Vec<BranchUnknownRuntimeMapping>,
    /// Runtime variable slot of each event-controlled procedural state, indexed
    /// by the CFG's dense event-state slot.
    ///
    /// The two numbering spaces are different: the CFG numbers the state
    /// variables of one module in declaration order, while the runtime numbers
    /// every variable the model has. The caller owns both and supplies the
    /// correspondence, for the same reason it supplies the branch-unknown map.
    ///
    /// `None` for a slot the caller could not match, which is refused by name
    /// rather than dropped: dropping one would renumber every slot after it,
    /// and a renumbered event state reads another variable's history.
    pub(crate) event_state_variables: Vec<Option<usize>>,
    /// Every current contribution's branch and storage slot, in the shipped
    /// route's equation order.
    ///
    /// What [`CfgValueKind::ContributedCurrent`] is translated through. The CFG
    /// names the probe's endpoints canonically and says which contribution the
    /// probe was taken after; this says where the runtime keeps each of them,
    /// which is the half the CFG deliberately does not know.
    pub(crate) contributed_currents: Vec<CfgContributedCurrent>,
    /// Each MIR branch's endpoints, indexed by `BranchId`: what a
    /// [`CfgValueKind::BranchFlow`] reads the terminal-pair current of.
    pub(crate) branch_endpoints: Vec<(Option<NodeId>, Option<NodeId>)>,
    /// Whether the program may evaluate a filter: a `transition`, a `slew`, an
    /// `absdelay`, a `laplace_*` or a `zi_*`.
    ///
    /// A noise measurement may. It runs on a copy of the device, at a point the
    /// analysis has already solved, so reading a filter there steps nothing.
    /// An evaluation plan may not: a module with a filter keeps the postfix
    /// route, whose assignment pass owns the filter's one step per evaluation.
    pub(crate) reads_filters: bool,
    /// Preserve the physical derivative scales in the AC tape.
    pub(crate) dynamic_ddx: bool,
}

/// One current contribution, as the runtime stores it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CfgContributedCurrent {
    pub(crate) contribution: ContributionId,
    pub(crate) pos_node: Option<NodeId>,
    pub(crate) neg_node: Option<NodeId>,
    /// The slot `NativeOp::LoadPriorCurrent` reads. It is the equation's own
    /// index, which is what the shipped planner registers a prior-current probe
    /// under — see `push_prior_current_probe_aliases` in
    /// [`crate::jit::plan_builder`].
    pub(crate) current_index: usize,
}

impl CfgRuntimeBindings {
    /// Read every numbering this lowering needs out of MIR.
    ///
    /// `branch_unknowns` is supplied rather than derived: matching a canonical
    /// branch unknown to a runtime branch source needs the compiled model, and
    /// the shipped planner already owns that correlation.
    pub(crate) fn from_mir(
        model: impl Into<SmolStr>,
        mir: &MirModel,
        branch_unknowns: Vec<BranchUnknownRuntimeMapping>,
        event_state_variables: Vec<Option<usize>>,
    ) -> Self {
        let terminal_count = mir.nodes.iter().filter(|node| node.is_external).count();
        // Derived rather than supplied, unlike `branch_unknowns`: the shipped
        // route's prior-current slot for an equation *is* that equation's index
        // — `prior_named_branch_current_indices` in [`crate::native`] reads it
        // straight off `mir.equations` — so there is no correlation with the
        // compiled model to be had here, only a re-derivation of one.
        let contributed_currents = mir
            .equations
            .iter()
            .enumerate()
            .filter(|(_, equation)| equation.kind == MirEquationKind::Current)
            .map(|(index, equation)| CfgContributedCurrent {
                contribution: equation.contribution,
                pos_node: equation.branch.pos_node,
                neg_node: equation.branch.neg_node,
                current_index: index,
            })
            .collect();
        Self {
            model: model.into(),
            terminal_count,
            internal_node_count: mir.nodes.len() - terminal_count,
            parameter_count: mir.parameters.len(),
            branch_unknowns,
            event_state_variables,
            contributed_currents,
            branch_endpoints: mir
                .branches
                .iter()
                .map(|branch| (branch.pos_node, branch.neg_node))
                .collect(),
            reads_filters: false,
            dynamic_ddx: false,
        }
    }
}

/// The column each operator derivative of one CFG function differentiates
/// along, at a `ddt` and at a site a periodic solver carries, encoded as
/// compiled code passes it ([`crate::vm::encode_derivative_column`]).
///
/// The interpreter knows the column from the program it runs; the CFG route
/// knows it from the derivative lane a value was scalarized from. A function
/// lowered under a frame passes every carried derivative its column or is
/// refused ([`UNTAGGED_PERIODIC_DERIVATIVE`]); the default is a function no
/// frame ever runs, the noise programs', whose derivatives lower to the
/// operators' own.
#[derive(Debug, Clone, Default)]
pub(crate) struct PeriodicColumns {
    /// The `ddt` state slots a periodic solver carries; `None` when no frame
    /// runs the function.
    carried: Option<std::collections::HashSet<u32>>,
    columns: std::collections::HashMap<CfgValueId, f64>,
}

/// Why the CFG route refuses a function that would differentiate a carried
/// operator site without the column a periodic frame records it under.
pub(crate) const UNTAGGED_PERIODIC_DERIVATIVE: &str =
    "carried operator derivative has no periodic column";

impl PeriodicColumns {
    /// Columns for a function a periodic frame may run.
    pub(crate) fn framed(
        carried: &[u32],
        columns: std::collections::HashMap<CfgValueId, f64>,
    ) -> Self {
        Self {
            carried: Some(carried.iter().copied().collect()),
            columns,
        }
    }

    /// The column a derivative of `operator` at `slot` passes: `Ok(None)`
    /// when nothing records it, and `Err(())` when a frame carries the site
    /// and the value has no column. A `ddt` no frame carries passes that it
    /// has none.
    fn framed_column(
        &self,
        value: CfgValueId,
        operator: FramedOperator,
        slot: usize,
    ) -> Result<Option<f64>, ()> {
        let Some(carried) = &self.carried else {
            return Ok(None);
        };
        match self.columns.get(&value) {
            Some(&column) => Ok(Some(column)),
            None if operator == FramedOperator::Ddt
                && !u32::try_from(slot).is_ok_and(|slot| carried.contains(&slot)) =>
            {
                let none = crate::vm::DerivativeColumn::Value;
                Ok(Some(crate::vm::encode_derivative_column(none)))
            }
            None => Err(()),
        }
    }

    /// [`crate::canonical_ir::prune_cfg_to_outputs`], with the columns of the
    /// values that survive it renumbered alongside them.
    pub(crate) fn prune(
        &self,
        function: &CfgFunction,
        outputs: &[CfgValueId],
    ) -> (CfgFunction, Vec<CfgValueId>, Self) {
        let tracked: Vec<CfgValueId> = self.columns.keys().copied().collect();
        let (pruned, outputs, moved) = crate::canonical_ir::cfg_opt::prune_to_outputs_with_tracking(
            function, outputs, &tracked,
        );
        let columns = tracked
            .iter()
            .zip(moved)
            .filter_map(|(old, new)| Some((new?, self.columns[old])))
            .collect();
        let carried = self.carried.clone();
        (pruned, outputs, Self { carried, columns })
    }
}

/// What a lowered CFG function does with the values it was pruned to.
///
/// One lowering, two publications. A plan entry is pruned to a single value
/// and *returns* it, which is the shape every backend's value ABI already has.
/// A prelude is pruned to every entry output at once and cannot return them,
/// so it publishes each one into a per-evaluation slot with
/// [`NativeOp::StorePreludeSlot`] and returns a constant nothing reads.
///
/// Publishing at the definition rather than at the exit is the whole reason a
/// prelude fits in a frame: a value stored where it is computed dies there, so
/// the register allocator holds one live value per slot for the length of one
/// instruction instead of holding every one of them until the return.
#[derive(Debug, Clone, Copy)]
pub(crate) enum CfgOutputs<'a> {
    /// One value, returned. What every plan entry is.
    Returned(CfgValueId),
    /// Shared values and optional final model variables, published once.
    Published {
        prelude: &'a [(CfgValueId, usize)],
        variables: &'a [(CfgValueId, usize)],
        variable_count: usize,
    },
}

/// Lower `function`, pruned to `output`, onto the block model.
///
/// The caller prunes: [`crate::canonical_ir::prune_cfg_to_outputs`] already
/// exists, knows the CFG's own dead-code rules, and returns the renumbered
/// output, so doing it here would be a second implementation of it.
///
/// Each operator derivative `columns` names is passed its column.
pub(crate) fn lower_cfg_function_with_columns(
    function: &CfgFunction,
    output: CfgValueId,
    state: &CfgStateAllocation,
    bindings: &CfgRuntimeBindings,
    columns: &PeriodicColumns,
) -> JitResult<Program> {
    lower_cfg_outputs(
        function,
        CfgOutputs::Returned(output),
        state,
        bindings,
        columns,
    )
}

/// [`lower_cfg_function_with_columns`] with no columns.
#[cfg(test)]
pub(crate) fn lower_cfg_function(
    function: &CfgFunction,
    output: CfgValueId,
    state: &CfgStateAllocation,
    bindings: &CfgRuntimeBindings,
) -> JitResult<Program> {
    lower_cfg_function_with_columns(
        function,
        output,
        state,
        bindings,
        &PeriodicColumns::default(),
    )
}

/// Lower `function`, pruned to every published value, as one program that
/// writes each of them into its prelude slot.
///
/// The same lowering, the same hoisting and the same refusals: only the
/// publication differs, which is why this extends [`lower_cfg_function_with_columns`]
/// rather than forking it. A slot whose value is computed on a block that runs
/// conditionally, or once per iteration of a loop, is refused by [`Program`]'s
/// own effect discipline — the rule that already governs every analog
/// operator.s state write — rather than by a second rule written here.
pub(crate) fn lower_cfg_function_to_prelude_slots(
    function: &CfgFunction,
    publications: &[(CfgValueId, usize)],
    state: &CfgStateAllocation,
    bindings: &CfgRuntimeBindings,
    columns: &PeriodicColumns,
) -> JitResult<Program> {
    lower_cfg_outputs(
        function,
        CfgOutputs::Published {
            prelude: publications,
            variables: &[],
            variable_count: 0,
        },
        state,
        bindings,
        columns,
    )
}

#[cfg(any(feature = "native", target_arch = "wasm32", test))]
pub(crate) fn lower_cfg_function_to_variables(
    function: &CfgFunction,
    publications: &[(CfgValueId, usize)],
    variable_count: usize,
    state: &CfgStateAllocation,
    bindings: &CfgRuntimeBindings,
) -> JitResult<Program> {
    lower_cfg_outputs(
        function,
        CfgOutputs::Published {
            prelude: &[],
            variables: publications,
            variable_count,
        },
        state,
        bindings,
        &PeriodicColumns::default(),
    )
}

pub(crate) fn lower_cfg_function_to_publications(
    function: &CfgFunction,
    prelude: &[(CfgValueId, usize)],
    variables: &[(CfgValueId, usize)],
    variable_count: usize,
    state: &CfgStateAllocation,
    bindings: &CfgRuntimeBindings,
    columns: &PeriodicColumns,
) -> JitResult<Program> {
    lower_cfg_outputs(
        function,
        CfgOutputs::Published {
            prelude,
            variables,
            variable_count,
        },
        state,
        bindings,
        columns,
    )
}

fn lower_cfg_outputs(
    function: &CfgFunction,
    outputs: CfgOutputs<'_>,
    state: &CfgStateAllocation,
    bindings: &CfgRuntimeBindings,
    columns: &PeriodicColumns,
) -> JitResult<Program> {
    // A prefix count validates each indexed range in constant time. Scalar-only
    // models do not need this auxiliary table.
    let mut missing_event_bindings = Vec::new();
    if function
        .values
        .iter()
        .any(|value| matches!(value.kind, CfgValueKind::EvaluationInputIndexed { .. }))
    {
        missing_event_bindings.reserve(bindings.event_state_variables.len() + 1);
        missing_event_bindings.push(0usize);
        for binding in &bindings.event_state_variables {
            missing_event_bindings.push(
                missing_event_bindings.last().copied().unwrap() + usize::from(binding.is_none()),
            );
        }
    }
    Lowerer {
        function,
        state,
        bindings,
        missing_event_bindings,
        columns,
        limiter_prelude: matches!(outputs, CfgOutputs::Published { prelude, .. } if !prelude.is_empty()),
    }
    .run(outputs)
}

struct Lowerer<'a> {
    function: &'a CfgFunction,
    state: &'a CfgStateAllocation,
    bindings: &'a CfgRuntimeBindings,
    missing_event_bindings: Vec<usize>,
    columns: &'a PeriodicColumns,
    // A Newton candidate belongs to one shared evaluation. Never publish it
    // from individual entry cones or a variables-only observation. Models
    // needing affine corrections still use the production postfix plan.
    limiter_prelude: bool,
}

impl Lowerer<'_> {
    fn run(&self, outputs: CfgOutputs<'_>) -> JitResult<Program> {
        let layout = layout_order(self.function)?;
        let order = &layout.order;
        let mut position = vec![usize::MAX; self.function.blocks.len()];
        for (index, block) in order.iter().enumerate() {
            position[usize::from(*block)] = index;
        }

        let parameters = order
            .iter()
            .map(|block| {
                self.function
                    .block(*block)
                    .params
                    .iter()
                    .map(|param| self.value_type(*param))
                    .collect::<JitResult<Vec<_>>>()
            })
            .collect::<JitResult<Vec<_>>>()?;
        let mut builder = ProgramBuilder::new(&parameters)?;

        // Values the CFG pins to a block: instruction results and block
        // parameters. Everything else it reads is a leaf, which the CFG
        // deliberately leaves unpinned so that any block may read one, and
        // which is materialized here in the entry block — the one block that
        // dominates every use by construction.
        let unpinned = self.unpinned_leaves(order, outputs)?;
        // One hoist decision per site and one record advance per operator,
        // whichever publication this is: the hoist is a property of the
        // function, and the prelude lowers the function once.
        let hoist = self.hoisted_state_operators(&layout)?;
        let mut publications = self.publication_slots(outputs)?;
        let mut exit_publications = Vec::new();
        if matches!(outputs, CfgOutputs::Published { variables, .. } if !variables.is_empty()) {
            // A loop parameter is also its final value on the exit edge.
            // Publishing it at its definition would write once per trip.
            // Keep only these loop-carried readbacks live until function exit;
            // straight-line readbacks still die at their publication site.
            for block in &self.function.blocks {
                if !layout.in_loop[usize::from(block.id)] {
                    continue;
                }
                for value in block.params.iter().copied().chain(
                    block
                        .instructions
                        .iter()
                        .map(|instruction| instruction.result),
                ) {
                    if let Some(ops) = publications.get_mut(usize::from(value))
                        && !ops.is_empty()
                    {
                        let (variables, prelude): (Vec<_>, Vec<_>) = std::mem::take(ops)
                            .into_iter()
                            .partition(|op| matches!(op, NativeOp::StoreVariable(_)));
                        *ops = prelude;
                        exit_publications.push((value, variables));
                    }
                }
            }
        }

        let mut lowered: Vec<Option<BuilderValue>> = vec![None; self.function.values.len()];
        for (index, block) in order.iter().enumerate() {
            let id = BlockId::new(index)?;
            builder.begin_block(id)?;
            for (slot, param) in self.function.block(*block).params.iter().enumerate() {
                let emitted = builder.parameter(id, slot)?;
                lowered[usize::from(*param)] = Some(emitted);
                self.publish(&mut builder, &publications, *param, emitted)?;
            }
            if index == 0 {
                for leaf in &unpinned {
                    let emitted = self.emit(&mut builder, &lowered, *leaf)?;
                    lowered[usize::from(*leaf)] = Some(emitted);
                    self.publish(&mut builder, &publications, *leaf, emitted)?;
                }
            }
            for instruction in &self.function.block(*block).instructions {
                if lowered[usize::from(instruction.result)].is_some() {
                    continue;
                }
                let emitted = self.emit(&mut builder, &lowered, instruction.result)?;
                lowered[usize::from(instruction.result)] = Some(emitted);
                self.publish(&mut builder, &publications, instruction.result, emitted)?;
            }
            // A speculated cone value may appear in more than one operator's
            // cone, and a speculated value may also be one this block already
            // computes; either way it is emitted once.
            for value in &hoist.at[usize::from(*block)] {
                if lowered[usize::from(*value)].is_some() {
                    continue;
                }
                let emitted = match hoist.merges[usize::from(*value)] {
                    // The select the two-arm merge computes; the parameter
                    // itself is bound where its join begins, later in the
                    // layout, and holds the same value there.
                    Some([condition, then_value, else_value]) => builder.push(
                        NativeOp::IfElse,
                        &[
                            self.read(&lowered, condition)?,
                            self.read(&lowered, then_value)?,
                            self.read(&lowered, else_value)?,
                        ],
                        self.value_type(*value)?,
                    )?,
                    None => self.emit(&mut builder, &lowered, *value)?,
                };
                lowered[usize::from(*value)] = Some(emitted);
                self.publish(&mut builder, &publications, *value, emitted)?;
            }
            // A publishing program has no value to return, and the block model
            // has exactly one `Return`. The constant is that return: it costs
            // one instruction, reads nothing, and keeps the exit terminator the
            // same shape for both publications.
            if usize::from(*block) == layout.exit {
                for (value, ops) in &exit_publications {
                    let value = self.read(&lowered, *value)?;
                    for op in ops {
                        builder.push(*op, &[value], ValueType::F64)?;
                    }
                }
            }
            let returned = match outputs {
                CfgOutputs::Returned(_) => None,
                CfgOutputs::Published { .. }
                    if matches!(
                        self.function.block(*block).terminator,
                        CfgTerminator::Return
                    ) =>
                {
                    Some(builder.push(NativeOp::Const(0.0), &[], ValueType::F64)?)
                }
                CfgOutputs::Published { .. } => None,
            };
            let terminator = self.terminator(*block, &position, &lowered, outputs, returned)?;
            builder.end_block(terminator)?;
        }

        builder
            .finish(BlockId::new(0)?, BlockId::new(position[layout.exit])?)?
            .with_shared_values()
    }

    /// The prelude slots each value is published into, indexed by CFG value.
    ///
    /// Empty for a returning lowering, which publishes nothing. A `Vec` per
    /// value rather than one slot, because the caller is allowed to give two
    /// entries the same value; the alternative would be for it to deduplicate
    /// and for this to trust that it did.
    fn publication_slots(&self, outputs: CfgOutputs<'_>) -> JitResult<Vec<Vec<NativeOp>>> {
        let CfgOutputs::Published {
            prelude,
            variables,
            variable_count,
        } = outputs
        else {
            return Ok(Vec::new());
        };
        let mut publications: Vec<Vec<NativeOp>> = vec![Vec::new(); self.function.values.len()];
        let mut variable_slots = std::collections::HashSet::new();
        for &(value, slot) in variables {
            if slot >= variable_count || !variable_slots.insert(slot) {
                return Err(self.refuse(format!(
                    "variable publication slot {slot} is out of bounds or duplicated in a layout of {variable_count} variables"
                )));
            }
            let ops = publications.get_mut(usize::from(value)).ok_or_else(|| {
                self.refuse(format!(
                    "variable publication names missing CFG value {value}"
                ))
            })?;
            ops.push(NativeOp::StoreVariable(slot));
        }
        for &(value, slot) in prelude {
            let ops = publications.get_mut(usize::from(value)).ok_or_else(|| {
                self.refuse(format!(
                    "prelude publication names missing CFG value {value}"
                ))
            })?;
            ops.push(NativeOp::StorePreludeSlot(slot));
        }
        Ok(publications)
    }

    /// Write `lowered` into every prelude slot `value` was assigned, here,
    /// where it has just been computed.
    fn publish(
        &self,
        builder: &mut ProgramBuilder,
        publications: &[Vec<NativeOp>],
        value: CfgValueId,
        lowered: BuilderValue,
    ) -> JitResult<()> {
        let Some(slots) = publications.get(usize::from(value)) else {
            return Ok(());
        };
        for op in slots {
            builder.push(*op, &[lowered], ValueType::F64)?;
        }
        Ok(())
    }

    /// The nearest enclosing arm whose guards stay fixed throughout this
    /// analysis. Jump across reconverged branches so a two-arm operand merge
    /// is still lowered as a select, but inside the fixed outer guard.
    fn fixed_arm(
        &self,
        layout: &Layout,
        definition: &[Option<usize>],
        mut block: usize,
    ) -> Option<usize> {
        if layout.in_loop[block] {
            return None;
        }
        let mut target = None;
        let mut pending = Vec::new();
        while !dominates(&layout.idom, block, layout.exit) {
            let parent = layout.idom[block]?;
            if parent == block {
                return None;
            }
            if let CfgTerminator::Branch { condition, .. } = self.function.blocks[parent].terminator
                && layout.ipdom[parent] != Some(block)
            {
                target.get_or_insert(block);
                pending.push(condition);
            }
            block = parent;
        }
        let mut seen = rustc_hash::FxHashSet::default();
        while let Some(value) = pending.pop() {
            if !seen.insert(value) {
                continue;
            }
            match &self.function.value(value).kind {
                CfgValueKind::Parameter(_)
                | CfgValueKind::ParameterGiven(_)
                | CfgValueKind::PortConnected(_)
                | CfgValueKind::BooleanConstant(_)
                | CfgValueKind::RealConstant(_) => {}
                CfgValueKind::Analysis(name)
                    if analysis_code(name).is_none_or(super::ssa::fixed_analysis) => {}
                // Logical short circuiting lowers to a diamond. Its result is
                // fixed only if the selector AND both incoming values are.
                CfgValueKind::BlockParameter => {
                    let join = definition[usize::from(value)]?;
                    pending.extend(self.two_arm_merge(layout, join, value)?);
                }
                CfgValueKind::Select {
                    condition,
                    then_value,
                    else_value,
                } => {
                    pending.extend([*condition, *then_value, *else_value]);
                }
                CfgValueKind::Unary { input, .. } | CfgValueKind::IntegerBitwiseNot { input } => {
                    pending.push(*input)
                }
                CfgValueKind::Binary { left, right, .. }
                | CfgValueKind::IntegerArithmetic { left, right, .. }
                | CfgValueKind::IntegerBitwise { left, right, .. } => {
                    pending.extend([*left, *right])
                }
                _ => return None,
            }
        }
        target
    }

    /// Schedule history writes by CFG block. An enabled site's record must
    /// advance once per evaluation, including when a mutable guard changes.
    /// Move its operator to the deepest block that dominates the exit and
    /// still follows each operand. The result is read only where the source
    /// read it. A fixed guard can disable an integration site for the
    /// whole analysis, in which case its operands may be undefined.
    ///
    /// When the operator's own operand is computed inside the conditional, the
    /// operand's cone is *speculated*: moved to the same block, so that it too
    /// is evaluated on the path the source did not take. See
    /// [`Self::speculation_cone`] for exactly how far that reaches and what it
    /// refuses.
    fn hoisted_state_operators(&self, layout: &Layout) -> JitResult<Hoist> {
        let mut definition = self.definition_blocks();
        let mut hoisted: Vec<Vec<CfgValueId>> = vec![Vec::new(); self.function.blocks.len()];
        let mut merges = vec![None; self.function.values.len()];
        for block in &layout.order {
            let index = usize::from(*block);
            if dominates(&layout.idom, index, layout.exit) {
                continue;
            }
            let mut fixed_arm = None;
            for instruction in &self.function.block(*block).instructions {
                let value = self.function.value(instruction.result);
                // Only the primal ddt/idt/idtmod advances history. A tangent
                // reads that record and publishes an AC cut or frame partial
                // only when its source arm runs. Hoisting the read can put
                // an inactive integrator's pole on the zero-frequency tape.
                // A limiter likewise owns only the active Newton history.
                if value.kind.state_site().is_none()
                    || matches!(
                        value.kind,
                        CfgValueKind::DdtDerivative { .. }
                            | CfgValueKind::IntegralDerivative { .. }
                            | CfgValueKind::LimitPrevious { .. }
                            | CfgValueKind::Limit { .. }
                    )
                {
                    continue;
                }
                let gate = if matches!(
                    value.kind,
                    CfgValueKind::Ddt { .. }
                        | CfgValueKind::Idt { .. }
                        | CfgValueKind::IdtMod { .. }
                ) {
                    *fixed_arm.get_or_insert_with(|| self.fixed_arm(layout, &definition, index))
                } else {
                    None
                };
                let target = if let Some(arm) = gate {
                    if arm == index {
                        continue;
                    }
                    // A fixed arm may start at a loop header. A history write
                    // after the loop must never move into the loop. Preserve
                    // the existing proof that its inputs are independent of
                    // loop-carried values, then leave the write at its site.
                    if layout.in_loop[arm] {
                        let parent = layout.idom[arm].expect("a fixed arm has a branch parent");
                        self.speculation_cone(
                            layout,
                            &definition,
                            instruction.result,
                            parent,
                            &mut merges,
                        )?;
                        continue;
                    }
                    arm
                } else {
                    // Mutable guards require the deepest dominator of the exit.
                    let mut target = index;
                    while !dominates(&layout.idom, target, layout.exit) {
                        target = layout.idom[target].filter(|&parent| parent != target).ok_or_else(|| {
                            self.refuse(format!(
                                "canonical analog operator {} runs in a block with no dominator that reaches the exit",
                                kind_name(&value.kind)
                            ))
                        })?;
                    }
                    target
                };
                let cone = self.speculation_cone(
                    layout,
                    &definition,
                    instruction.result,
                    target,
                    &mut merges,
                )?;
                // Later operators must see the schedule we have already
                // proved, rather than the original conditional locations.
                // In particular, a tangent reads its primal's state record;
                // reusing the primal at its planned dominator does not run it
                // again. Publish locations only after the whole cone passes
                // the speculation checks, in the same dependency order in
                // which run() will emit these values exactly once.
                for value in &cone {
                    definition[usize::from(*value)] = Some(target);
                }
                definition[usize::from(instruction.result)] = Some(target);
                hoisted[target].extend(cone);
                hoisted[target].push(instruction.result);
            }
        }
        Ok(Hoist {
            at: hoisted,
            merges,
        })
    }

    /// The values an operator's operands need that are not available where the
    /// operator is being moved to, in an order that defines each before it is
    /// read.
    ///
    /// # What is speculated, and why that is the compatible answer
    ///
    /// Only records requiring unconditional advancement reach this step.
    /// Their operands must also be available on the untaken path. This
    /// preserves the select schedule for bias-dependent branches.
    ///
    /// Verilog-AMS LRM 2.4 section 4.4.1 restricts where an analog operator may
    /// appear at all, and a model putting one under a bias-dependent condition
    /// is already outside it; the standard does not define what such a model
    /// means, so the shipped route's answer is the only compatibility bar there
    /// is, and this meets it.
    ///
    /// # What is refused, by name
    ///
    /// Speculation is safe exactly when re-evaluating a value on a path that
    /// did not ask for it is unobservable. Three classes are not, and each is
    /// refused with the kind named:
    ///
    /// * **Values that own a state record.** Advancing a second operator's
    ///   history because a first one had to move would corrupt it. Such an
    ///   operator is hoisted in its own right by the loop above, which is where
    ///   the decision about its record belongs. A previously scheduled operator
    ///   that dominates the destination is already available and is reused.
    /// * **Values that can raise a runtime error** — `$param_given` and
    ///   `$port_connected`, whose native loads are bounds-checked, and the
    ///   integration-scale readbacks. A guard exists to keep exactly these off
    ///   a path, and stepping over it would turn a well-formed evaluation into
    ///   a reported failure.
    /// * **Block parameters a select cannot carry.** A parameter is a merge of
    ///   the arms that reach it. A two-arm `if`/`else` merge is exactly
    ///   `select(condition, then value, else value)`, which is what the shipped
    ///   MIR route computes for it, so that one is speculated as that select
    ///   (see [`Self::two_arm_merge`]). Any other merge has no single value to
    ///   move, and is refused.
    ///
    /// Every operator that reaches this hoist sits under conditions that
    /// cannot change during the simulation. Verilog-AMS LRM 2.4 section 4.5.15
    /// requires every analog operator to be evaluated at every iteration, and
    /// forbids one under a condition unless the conditional expression
    /// "consists of terms which can not change their value during the course
    /// of a simulation"; the semantic pass refuses the rest before a CFG
    /// exists (`validate_stateful_analog_operator_placement`). OpenVAF draws
    /// the same line: `sim_back/src/topology/lineralize.rs` gives a `ddt`
    /// reached through an operating-point-dependent conditional its own
    /// implicit equation. So the merge a select carries here is one whose
    /// operator runs on a path fixed for the whole run; the select only makes
    /// the untaken arm's value exist, as the shipped route's does.
    ///
    /// Everything admitted is a pure load or arithmetic. A call to a libm
    /// helper is *not* a hazard, though the block model's `Effects` groups
    /// `MAY_CALL` with the two above: that grouping is about register
    /// allocation and result sharing, not about observability, and `exp` on an
    /// untaken path is what the select form already computes.
    fn speculation_cone(
        &self,
        layout: &Layout,
        definition: &[Option<usize>],
        operator: CfgValueId,
        target: usize,
        merges: &mut [Option<[CfgValueId; 3]>],
    ) -> JitResult<Vec<CfgValueId>> {
        let mut cone = Vec::new();
        let mut visited = vec![false; self.function.values.len()];
        // Post-order over the operand graph, so a value is pushed after
        // everything it reads. Explicit rather than recursive: a compact
        // model's expression cone is tens of thousands of values deep in the
        // worst case, which is a blown stack rather than a diagnostic.
        let mut stack: Vec<(CfgValueId, bool)> = self
            .function
            .value(operator)
            .kind
            .operands()
            .into_iter()
            .map(|operand| (operand, false))
            .collect();
        while let Some((value, expanded)) = stack.pop() {
            let index = usize::from(value);
            if expanded {
                cone.push(value);
                continue;
            }
            if visited[index] {
                continue;
            }
            // Available already: a leaf, which the entry block materializes, or
            // a value whose block dominates the destination.
            let defined = match definition[index] {
                None => continue,
                Some(defined) if dominates(&layout.idom, defined, target) => continue,
                Some(defined) => defined,
            };
            visited[index] = true;
            let kind = &self.function.value(value).kind;
            let operands = match kind {
                CfgValueKind::BlockParameter => {
                    let Some(arms) = self.two_arm_merge(layout, defined, value) else {
                        return Err(self.refuse(format!(
                            "canonical analog operator {} runs under a condition and its operand \
                             cone contains BlockParameter, a merge of the arms reaching it other \
                             than the two-arm if/else a select carries",
                            kind_name(&self.function.value(operator).kind),
                        )));
                    };
                    merges[index] = Some(arms);
                    arms.to_vec()
                }
                kind => {
                    if let Some(hazard) = speculation_hazard(kind) {
                        return Err(self.refuse(format!(
                            "canonical analog operator {} runs under a condition and its operand \
                             cone contains {}, which {hazard}",
                            kind_name(&self.function.value(operator).kind),
                            kind_name(kind)
                        )));
                    }
                    kind.operands()
                }
            };
            stack.push((value, true));
            for operand in operands {
                stack.push((operand, false));
            }
        }
        Ok(cone)
    }

    /// The `(condition, then value, else value)` a block parameter equals, when
    /// its join is a two-arm `if`/`else`.
    ///
    /// The shape admitted is the one a structured conditional lowers to and
    /// nothing looser: the join has exactly two incoming edges and is outside any
    /// loop; its immediate dominator ends in a `Branch` with two distinct
    /// targets unless both arms are empty. Each target is either the join itself
    /// (an empty arm) or a block only the branch enters, and each
    /// predecessor lies in a different arm, reaching the join by a plain jump.
    /// Then every execution that reaches the join took exactly one arm, and
    /// took the then arm exactly when the condition held — so the parameter
    /// holds the then value when the condition holds and the else value
    /// otherwise, which is the select. The block model's branch and its
    /// `IfElse` read a condition the same way; `branch_agreement` measures that
    /// over the shipped corpus.
    fn two_arm_merge(
        &self,
        layout: &Layout,
        join: usize,
        parameter: CfgValueId,
    ) -> Option<[CfgValueId; 3]> {
        let predecessors = &layout.predecessors[join];
        if layout.in_loop[join] {
            return None;
        }
        let branch = layout.idom[join].filter(|branch| *branch != join)?;
        if layout.in_loop[branch] {
            return None;
        }
        let CfgTerminator::Branch {
            condition,
            then_target,
            then_args,
            else_target,
            else_args,
        } = &self.function.blocks[branch].terminator
        else {
            return None;
        };
        let (then_target, else_target) = (usize::from(*then_target), usize::from(*else_target));
        let slot = self.function.blocks[join]
            .params
            .iter()
            .position(|param| *param == parameter)?;
        if then_target == join && else_target == join && predecessors.as_slice() == [branch] {
            return Some([*condition, *then_args.get(slot)?, *else_args.get(slot)?]);
        }
        if then_target == else_target || predecessors.len() != 2 {
            return None;
        }
        // What one arm hands the join: the branch's own edge for an empty arm,
        // otherwise the jump of the one predecessor that arm dominates.
        let arm = |entry: usize, edge_args: &[CfgValueId]| -> Option<(usize, CfgValueId)> {
            if entry == join {
                return edge_args.get(slot).map(|value| (branch, *value));
            }
            if layout.predecessors[entry] != [branch] {
                return None;
            }
            let mut within = predecessors
                .iter()
                .copied()
                .filter(|predecessor| dominates(&layout.idom, entry, *predecessor));
            let predecessor = within.next()?;
            if within.next().is_some() {
                return None;
            }
            match &self.function.blocks[predecessor].terminator {
                CfgTerminator::Jump { target, args } if usize::from(*target) == join => {
                    args.get(slot).map(|value| (predecessor, *value))
                }
                _ => None,
            }
        };
        let (then_from, then_value) = arm(then_target, then_args)?;
        let (else_from, else_value) = arm(else_target, else_args)?;
        (then_from != else_from).then_some([*condition, then_value, else_value])
    }

    /// Which block defines each value, or `None` for an unpinned leaf.
    fn definition_blocks(&self) -> Vec<Option<usize>> {
        let mut definition: Vec<Option<usize>> = vec![None; self.function.values.len()];
        for block in &self.function.blocks {
            let index = usize::from(block.id);
            for param in &block.params {
                definition[usize::from(*param)] = Some(index);
            }
            for instruction in &block.instructions {
                definition[usize::from(instruction.result)] = Some(index);
            }
        }
        definition
    }

    /// Values that are read but that no block defines, in value order.
    ///
    /// Derived from the function rather than from a copy of the CFG level's
    /// leaf predicate: a value nothing defines and something reads *is* a
    /// leaf, and one that turns out to have operands is a malformed function
    /// rather than a kind this lowering forgot.
    fn unpinned_leaves(
        &self,
        order: &[CfgBlockId],
        outputs: CfgOutputs<'_>,
    ) -> JitResult<Vec<CfgValueId>> {
        let mut pinned = vec![false; self.function.values.len()];
        let mut read = vec![false; self.function.values.len()];
        let mark = |value: CfgValueId, flags: &mut Vec<bool>| {
            if let Some(flag) = flags.get_mut(usize::from(value)) {
                *flag = true;
            }
        };
        // A published value is read by its own store exactly as a returned one
        // is read by the return, so a leaf that only an output names still has
        // to be materialized.
        match outputs {
            CfgOutputs::Returned(output) => mark(output, &mut read),
            CfgOutputs::Published {
                prelude, variables, ..
            } => {
                for (value, _) in prelude.iter().chain(variables) {
                    mark(*value, &mut read);
                }
            }
        }
        for block in order {
            let block = self.function.block(*block);
            for param in &block.params {
                mark(*param, &mut pinned);
            }
            for instruction in &block.instructions {
                mark(instruction.result, &mut pinned);
                for operand in self.function.value(instruction.result).kind.operands() {
                    mark(operand, &mut read);
                }
            }
            match &block.terminator {
                CfgTerminator::Jump { args, .. } => {
                    for arg in args {
                        mark(*arg, &mut read);
                    }
                }
                CfgTerminator::Branch {
                    condition,
                    then_args,
                    else_args,
                    ..
                } => {
                    mark(*condition, &mut read);
                    for arg in then_args.iter().chain(else_args) {
                        mark(*arg, &mut read);
                    }
                }
                CfgTerminator::Return | CfgTerminator::Wait { .. } | CfgTerminator::Unset => {}
            }
        }
        let mut leaves = Vec::new();
        for value in &self.function.values {
            let index = usize::from(value.id);
            if pinned[index] || !read[index] {
                continue;
            }
            if !value.kind.operands().is_empty() {
                return Err(self.refuse(format!(
                    "CFG value {index} is read but no block defines it, and it is not a leaf"
                )));
            }
            leaves.push(value.id);
        }
        Ok(leaves)
    }

    fn terminator(
        &self,
        block: CfgBlockId,
        position: &[usize],
        lowered: &[Option<BuilderValue>],
        outputs: CfgOutputs<'_>,
        published_return: Option<BuilderValue>,
    ) -> JitResult<BuilderTerminator> {
        let target = |block: CfgBlockId| BlockId::new(position[usize::from(block)]);
        let arguments = |args: &[CfgValueId]| {
            args.iter()
                .map(|value| self.read(lowered, *value))
                .collect::<JitResult<Vec<_>>>()
        };
        Ok(match &self.function.block(block).terminator {
            CfgTerminator::Return => BuilderTerminator::Return(match outputs {
                CfgOutputs::Returned(output) => self.read(lowered, output)?,
                CfgOutputs::Published { .. } => published_return.ok_or_else(|| {
                    self.refuse(
                        "a publishing lowering reached its return with no constant to return"
                            .to_string(),
                    )
                })?,
            }),
            CfgTerminator::Jump { target: to, args } => BuilderTerminator::Jump {
                target: target(*to)?,
                arguments: arguments(args)?,
            },
            CfgTerminator::Branch {
                condition,
                then_target,
                then_args,
                else_target,
                else_args,
            } => BuilderTerminator::Branch {
                condition: self.read(lowered, *condition)?,
                then_target: target(*then_target)?,
                then_arguments: arguments(then_args)?,
                else_target: target(*else_target)?,
                else_arguments: arguments(else_args)?,
            },
            CfgTerminator::Wait { .. } => {
                return Err(self.refuse(
                    "digital process suspension (Wait) has no analog block-model counterpart"
                        .to_string(),
                ));
            }
            CfgTerminator::Unset => {
                return Err(
                    self.refuse(format!("CFG block {} is unterminated", usize::from(block)))
                );
            }
        })
    }

    fn read(&self, lowered: &[Option<BuilderValue>], value: CfgValueId) -> JitResult<BuilderValue> {
        lowered
            .get(usize::from(value))
            .copied()
            .flatten()
            .ok_or_else(|| {
                self.refuse(format!(
                    "CFG value {} is read before the block that defines it",
                    usize::from(value)
                ))
            })
    }

    fn value_type(&self, value: CfgValueId) -> JitResult<ValueType> {
        match self.function.value(value).value_type {
            CfgValueType::Real | CfgValueType::Boolean | CfgValueType::AnalogEffect => Ok(ValueType::F64),
            other => Err(self.refuse(format!(
                "CFG value {} carries type {other:?}, which the native block model has no register class for",
                usize::from(value)
            ))),
        }
    }

    fn emit(
        &self,
        builder: &mut ProgramBuilder,
        lowered: &[Option<BuilderValue>],
        value: CfgValueId,
    ) -> JitResult<BuilderValue> {
        let entry = self.function.value(value);
        let value_type = self.value_type(value)?;
        let mut push = |op: NativeOp, operands: &[BuilderValue]| -> JitResult<BuilderValue> {
            builder.push(op, operands, value_type)
        };
        let operand = |value: CfgValueId| self.read(lowered, value);
        match &entry.kind {
            CfgValueKind::AnalogCounter {
                slot,
                counter,
                occurrence_source,
            } => {
                let [group, member] =
                    crate::analog_occurrences::AnalogOccurrenceSource::operands(*occurrence_source);
                let group = builder.push(NativeOp::Const(group), &[], ValueType::F64)?;
                let member = builder.push(NativeOp::Const(member), &[], ValueType::F64)?;
                builder.push(
                    NativeOp::RecordAnalogCounter,
                    &[operand(*counter)?, operand(*slot)?, group, member],
                    value_type,
                )
            }
            CfgValueKind::AnalogTasksEnabled => push(NativeOp::AnalogTasksEnabled, &[]),
            CfgValueKind::AnalogTaskGuard(value) => {
                push(NativeOp::AnalogTaskGuard, &[operand(*value)?])
            }
            CfgValueKind::AnalogTask(task) => {
                if task.guard.is_some() {
                    return Err(
                        self.refuse("task guard was not lowered before its arguments".into())
                    );
                }
                if let Some(values) = task.output_operands() {
                    let operands = values
                        .into_iter()
                        .map(|value| operand(*value))
                        .collect::<Result<Vec<_>, _>>()?;
                    return push(
                        NativeOp::AnalogOutput {
                            site: task.site,
                            kind: task.kind,
                            arguments: operands.len(),
                        },
                        &operands,
                    );
                }
                let value = task.finish_operand().ok_or_else(|| {
                    self.refuse("unsupported canonical analog task or argument type".into())
                })?;
                push(NativeOp::AnalogFinish(task.site), &[operand(*value)?])
            }
            CfgValueKind::RealConstant(constant) => push(NativeOp::Const(*constant), &[]),
            CfgValueKind::BooleanConstant(constant) => {
                push(NativeOp::Const(f64::from(u8::from(*constant))), &[])
            }
            CfgValueKind::Parameter(id) => {
                let index = self.parameter_index(usize::from(*id))?;
                push(NativeOp::LoadParam(index), &[])
            }
            CfgValueKind::ParameterGiven(id) => {
                let index = self.parameter_index(usize::from(*id))?;
                push(NativeOp::LoadParamGiven(index), &[])
            }
            CfgValueKind::PortConnected(port) => {
                let index = usize::try_from(*port).unwrap_or(usize::MAX);
                if index >= self.bindings.terminal_count {
                    return Err(self.refuse(format!(
                        "CFG $port_connected names terminal {index} of {}",
                        self.bindings.terminal_count
                    )));
                }
                push(NativeOp::LoadPortConnected(index), &[])
            }
            // The accepted value of one event-controlled procedural variable,
            // which the runtime restores into that variable's slot before an
            // evaluation begins. A separate op would be a second ABI for a
            // value the variable array already holds.
            CfgValueKind::EventState(slot) => {
                let slot = usize::try_from(*slot).unwrap_or(usize::MAX);
                let index = self
                    .bindings
                    .event_state_variables
                    .get(slot)
                    .copied()
                    .flatten()
                    .ok_or_else(|| {
                        self.refuse(format!(
                            "CFG event-state slot {slot} has no runtime variable; the module declares {} of them",
                            self.bindings.event_state_variables.len()
                        ))
                    })?;
                push(NativeOp::LoadVariable(index), &[])
            }
            CfgValueKind::EvaluationInput(slot) => {
                let slot = *slot as usize;
                if self
                    .bindings
                    .event_state_variables
                    .get(slot)
                    .copied()
                    .flatten()
                    .is_none()
                {
                    return Err(self.refuse(format!(
                        "CFG evaluation-input slot {slot} has no runtime binding"
                    )));
                }
                push(NativeOp::LoadEvaluationState(slot), &[])
            }
            CfgValueKind::EvaluationInputIndexed { base, len, index } => {
                let start = *base as usize;
                let end = start
                    .checked_add(*len as usize)
                    .ok_or_else(|| self.refuse("CFG evaluation-input range overflows".into()))?;
                if *len == 0
                    || end >= self.missing_event_bindings.len()
                    || self.missing_event_bindings[start] != self.missing_event_bindings[end]
                {
                    return Err(self.refuse(
                        "CFG evaluation-input array has an unavailable runtime binding".into(),
                    ));
                }
                let offset = push(
                    NativeOp::CheckedArrayIndex {
                        len: *len as usize,
                        lower: 0,
                    },
                    &[operand(*index)?],
                )?;
                let slot = push(NativeOp::AddConst(f64::from(*base)), &[offset])?;
                push(NativeOp::LoadEvaluationStateDyn, &[slot])
            }
            CfgValueKind::Temperature => push(NativeOp::LoadTemperature, &[]),
            CfgValueKind::ThermalVoltage => push(NativeOp::LoadThermalVoltage, &[]),
            CfgValueKind::ThermalVoltagePerKelvin => {
                push(NativeOp::LoadThermalVoltagePerKelvin, &[])
            }
            CfgValueKind::Multiplicity => push(NativeOp::LoadMfactor, &[]),
            CfgValueKind::Time => push(NativeOp::LoadTime, &[]),
            CfgValueKind::Analysis(name) => match analysis_code(name) {
                Some(code) => push(NativeOp::Analysis(code), &[]),
                // The same answer the shipped lowering gives an analysis name
                // no runtime reports: it is not active.
                None => push(NativeOp::Const(0.0), &[]),
            },
            CfgValueKind::SimParamValue(parameter) => {
                push(NativeOp::LoadSimParamValue(*parameter), &[])
            }
            CfgValueKind::SimParamPresent(parameter) => {
                push(NativeOp::LoadSimParamPresent(*parameter), &[])
            }
            CfgValueKind::NodePotential(node) => {
                let pos = self.voltage_node(Some(*node))?;
                push(
                    NativeOp::LoadVoltage {
                        pos,
                        neg: VoltageNode::Ground,
                    },
                    &[],
                )
            }
            CfgValueKind::BranchUnknownFlow(unknown) => {
                let mapping = self
                    .bindings
                    .branch_unknowns
                    .get(usize::from(*unknown))
                    .copied()
                    .ok_or_else(|| {
                        self.refuse(format!(
                            "CFG branch unknown {} has no runtime source",
                            usize::from(*unknown)
                        ))
                    })?;
                let loaded = push(NativeOp::LoadBranchUnknown(mapping.runtime_index), &[])?;
                if mapping.inverted {
                    push(NativeOp::Neg, &[loaded])
                } else {
                    Ok(loaded)
                }
            }
            CfgValueKind::ContributedCurrent { pos, neg, through } => {
                self.contributed_current(builder, *pos, *neg, *through, value_type)
            }
            // Identically zero in the large signal; only the derivative pass
            // gives it an amplitude.
            CfgValueKind::NoiseProcess(_) => push(NativeOp::Const(0.0), &[]),
            CfgValueKind::IdtScale => {
                let one = push(NativeOp::Const(1.0), &[])?;
                push(NativeOp::IdtJacobian, &[one])
            }
            CfgValueKind::Ddt { operator, input } => {
                let slot = self.state_slot(*operator, CanonicalStateOperator::Ddt)?;
                let input = operand(*input)?;
                push(NativeOp::DdtState(slot), &[input])
            }
            CfgValueKind::Cross {
                operator,
                input,
                direction,
                time_tol,
                expr_tol,
                enable,
            } => {
                let slot = self.state_slot(*operator, CanonicalStateOperator::Cross)?;
                push(
                    NativeOp::CrossState(slot),
                    &[
                        operand(*input)?,
                        operand(*direction)?,
                        operand(*time_tol)?,
                        operand(*expr_tol)?,
                        operand(*enable)?,
                    ],
                )
            }
            CfgValueKind::Above {
                operator,
                input,
                time_tol,
                expr_tol,
                enable,
            } => {
                let slot = self.state_slot(*operator, CanonicalStateOperator::Above)?;
                push(
                    NativeOp::AboveState(slot),
                    &[
                        operand(*input)?,
                        operand(*time_tol)?,
                        operand(*expr_tol)?,
                        operand(*enable)?,
                    ],
                )
            }
            CfgValueKind::Timer {
                operator,
                start,
                period,
                time_tol,
                enable,
            } => {
                let slot = self.state_slot(*operator, CanonicalStateOperator::Timer)?;
                push(
                    NativeOp::TimerState(slot),
                    &[
                        operand(*start)?,
                        operand(*period)?,
                        operand(*time_tol)?,
                        operand(*enable)?,
                    ],
                )
            }
            CfgValueKind::LastCrossing {
                operator,
                input,
                direction,
            } => {
                let slot = self.state_slot(*operator, CanonicalStateOperator::Cross)?;
                push(
                    NativeOp::LastCrossingState(slot),
                    &[operand(*input)?, operand(*direction)?],
                )
            }
            CfgValueKind::Transition {
                operator,
                input,
                timing: [delay, rise, fall],
            } if self.bindings.reads_filters => {
                let slot = self.state_slot(*operator, CanonicalStateOperator::Transition)?;
                push(
                    NativeOp::TransitionState(slot),
                    &[
                        operand(*input)?,
                        operand(*delay)?,
                        operand(*rise)?,
                        operand(*fall)?,
                    ],
                )
            }
            CfgValueKind::Slew {
                operator,
                input,
                max_rise,
                max_fall,
            } if self.bindings.reads_filters => {
                let slot = self.state_slot(*operator, CanonicalStateOperator::Slew)?;
                let input = operand(*input)?;
                let max_rise = operand(*max_rise)?;
                // An omitted falling rate is the rising one negated.
                let max_fall = match max_fall {
                    Some(max_fall) => operand(*max_fall)?,
                    None => push(NativeOp::Neg, &[max_rise])?,
                };
                push(NativeOp::SlewState(slot), &[input, max_rise, max_fall])
            }
            CfgValueKind::AbsDelay {
                operator,
                input,
                delay,
                max_delay,
            } if self.bindings.reads_filters => {
                let slot = self.state_slot(*operator, CanonicalStateOperator::Absdelay)?;
                let input = operand(*input)?;
                let delay = operand(*delay)?;
                match max_delay {
                    Some(max_delay) => push(
                        NativeOp::AbsDelayStateMax(slot),
                        &[input, delay, operand(*max_delay)?],
                    ),
                    None => push(NativeOp::AbsDelayState(slot), &[input, delay]),
                }
            }
            // The transfer function is in the filter the slot names, which the
            // device realized from the same constants.
            CfgValueKind::Laplace {
                operator, input, ..
            } if self.bindings.reads_filters => {
                let slot = self.state_slot(*operator, CanonicalStateOperator::Laplace)?;
                push(NativeOp::LaplaceState(slot), &[operand(*input)?])
            }
            CfgValueKind::Zi {
                operator,
                input,
                numerator,
                denominator,
                period,
                transition,
                first_transition,
                direct_assignment,
            } if self.bindings.reads_filters => {
                let layout = ZiRuntimeLayout {
                    filter_id: self.state_slot(*operator, CanonicalStateOperator::Zi)?,
                    numerator: numerator.layout(),
                    denominator: denominator.layout(),
                    direct_assignment: *direct_assignment,
                };
                layout
                    .validate_operand_budget()
                    .map_err(|error| self.refuse(error.to_string()))?;
                let operands = numerator
                    .operands()
                    .into_iter()
                    .chain(denominator.operands())
                    .chain([*period, *first_transition, *input, *transition])
                    .map(&operand)
                    .collect::<JitResult<Vec<_>>>()?;
                push(NativeOp::ZiState(layout), &operands)
            }
            CfgValueKind::LimitPrevious { operator, proposed } if self.limiter_prelude => {
                let slot = self.state_slot(*operator, CanonicalStateOperator::Limit)?;
                // CFG lowering supplies the oriented first proposal (zero
                // for limexp), not necessarily the value the store receives.
                push(NativeOp::LimiterPrevious(slot), &[operand(*proposed)?])
            }
            CfgValueKind::Limit {
                operator,
                proposed,
                candidate,
                ..
            } if self.limiter_prelude => {
                let slot = self.state_slot(*operator, CanonicalStateOperator::Limit)?;
                push(
                    NativeOp::LimiterStore(slot),
                    &[operand(*proposed)?, operand(*candidate)?],
                )
            }
            CfgValueKind::Idt {
                operator,
                input,
                ic,
            } => {
                let slot = self.state_slot(*operator, CanonicalStateOperator::Idt)?;
                let input = operand(*input)?;
                let ic = operand(*ic)?;
                push(NativeOp::IdtState(slot), &[input, ic])
            }
            CfgValueKind::DdtDerivative {
                operator,
                primal,
                input_derivative,
            } => {
                let slot = self.state_slot(*operator, CanonicalStateOperator::Ddt)?;
                let primal = operand(*primal)?;
                let input = operand(*input_derivative)?;
                match self.periodic_column(value, FramedOperator::Ddt, slot)? {
                    Some(column) => {
                        let column = push(NativeOp::Const(column), &[])?;
                        push(
                            NativeOp::FramedDerivative {
                                operator: FramedOperator::Ddt,
                                slot,
                            },
                            &[primal, input, column],
                        )
                    }
                    None => push(NativeOp::DdtDerivativeState(slot), &[primal, input]),
                }
            }
            CfgValueKind::IdtMod {
                operator,
                input,
                ic,
                modulus,
                offset,
            } => {
                let slot = self.state_slot(*operator, CanonicalStateOperator::IdtMod)?;
                let input = operand(*input)?;
                let ic = operand(*ic)?;
                let modulus = operand(*modulus)?;
                let offset = operand(*offset)?;
                push(NativeOp::IdtModState(slot), &[input, ic, modulus, offset])
            }
            CfgValueKind::IntegralDerivative {
                operator,
                primal,
                input_derivative,
                ic_derivative,
                wrap,
            } => {
                let kind = if wrap.is_some() {
                    CanonicalStateOperator::IdtMod
                } else {
                    CanonicalStateOperator::Idt
                };
                let slot = self.state_slot(*operator, kind)?;
                let primal = operand(*primal)?;
                let input = operand(*input_derivative)?;
                let ic = operand(*ic_derivative)?;
                if let Some((modulus, offset, derivative)) = wrap {
                    let modulus = operand(*modulus)?;
                    let offset = operand(*offset)?;
                    let derivative = operand(*derivative)?;
                    match self.periodic_column(value, FramedOperator::IdtMod, slot)? {
                        Some(column) => {
                            let column = push(NativeOp::Const(column), &[])?;
                            push(
                                NativeOp::FramedDerivative {
                                    operator: FramedOperator::IdtMod,
                                    slot,
                                },
                                &[primal, modulus, offset, input, ic, derivative, column],
                            )
                        }
                        None => push(
                            NativeOp::IdtModDerivativeState(slot),
                            &[primal, modulus, offset, input, ic, derivative],
                        ),
                    }
                } else if let Some(column) =
                    self.periodic_column(value, FramedOperator::Idt, slot)?
                {
                    let column = push(NativeOp::Const(column), &[])?;
                    push(
                        NativeOp::FramedDerivative {
                            operator: FramedOperator::Idt,
                            slot,
                        },
                        &[primal, input, ic, column],
                    )
                } else {
                    push(NativeOp::IdtDerivativeState(slot), &[primal, input, ic])
                }
            }
            // `limexp`'s derivative is a clamp rather than a call, and the
            // block model already has every piece of it. Spelling it out here
            // rather than adding a `NativeOp` is what keeps this route from
            // touching the shipped instruction set — a new op would renumber
            // nothing today but would be a shipped surface change for a value
            // only the derivative route computes.
            //
            // The constants come from the workspace's one definition:
            // `cfg_eval`'s `limited_exp_derivative`, the generated bundle's
            // `rspice_limited_exp_derivative` and the complex-step oracle all
            // read `rspice_veriloga_runtime::LIMITED_EXP_THRESHOLD`, and this
            // route is defined against that interpreter.
            CfgValueKind::Unary {
                op: CfgUnaryOp::LimitedExpDerivative,
                input,
            } => {
                let input = operand(*input)?;
                let exponential = push(NativeOp::UnaryMath(UnaryMathOp::Exp), &[input])?;
                let zero = push(NativeOp::Const(0.0), &[])?;
                let floor = push(NativeOp::Const(-LIMEXP_DERIVATIVE_THRESHOLD), &[])?;
                let underflowed = push(NativeOp::Compare(CompareOp::Lt), &[input, floor])?;
                let lower = push(NativeOp::IfElse, &[underflowed, zero, exponential])?;
                let ceiling = push(NativeOp::Const(LIMEXP_DERIVATIVE_THRESHOLD), &[])?;
                let saturated = push(NativeOp::Const(LIMEXP_DERIVATIVE_MAX), &[])?;
                let overflowed = push(NativeOp::Compare(CompareOp::Gt), &[input, ceiling])?;
                push(NativeOp::IfElse, &[overflowed, saturated, lower])
            }
            CfgValueKind::Unary {
                op: CfgUnaryOp::FreezeDerivative,
                input,
            } => {
                let scale = operand(*input)?;
                if self.bindings.dynamic_ddx {
                    let zero = push(NativeOp::Const(0.0), &[])?;
                    push(NativeOp::CheckedValue, &[zero, scale])
                } else {
                    Ok(scale)
                }
            }
            // Boolean SSA values are already 0.0 or 1.0. Reuse that
            // representation for double negation and conjunction. A real
            // operand still needs its own conversion to a truth value.
            CfgValueKind::Unary {
                op: CfgUnaryOp::Not,
                input,
            } if let CfgValueKind::Unary {
                op: CfgUnaryOp::Not,
                input: inner,
            } = self.function.value(*input).kind
                && self.function.value(inner).value_type == CfgValueType::Boolean =>
            {
                operand(inner)
            }
            CfgValueKind::Binary {
                op: CfgBinaryOp::And,
                left,
                right,
            } if self.function.value(*left).value_type == CfgValueType::Boolean
                && self.function.value(*right).value_type == CfgValueType::Boolean =>
            {
                push(NativeOp::Mul, &[operand(*left)?, operand(*right)?])
            }
            CfgValueKind::Unary { op, input } => {
                let input = operand(*input)?;
                let native = unary_op(*op).ok_or_else(|| {
                    self.refuse(format!(
                        "CFG unary operator {op:?} has no native block-model lowering"
                    ))
                })?;
                push(native, &[input])
            }
            CfgValueKind::Binary { op, left, right } => {
                let left = operand(*left)?;
                let right = operand(*right)?;
                push(binary_op(*op), &[left, right])
            }
            CfgValueKind::SumProductsDiv { terms, divisor } => {
                let mut inputs = Vec::with_capacity(2 * terms.len() + 1);
                for &(a, b) in terms {
                    inputs.push(operand(a)?);
                    inputs.push(operand(b)?);
                }
                inputs.push(operand(*divisor)?);
                push(NativeOp::SumProductsDiv(terms.len()), &inputs)
            }
            CfgValueKind::Select {
                condition,
                then_value,
                else_value,
            } => {
                let condition = operand(*condition)?;
                let then_value = operand(*then_value)?;
                let else_value = operand(*else_value)?;
                push(NativeOp::IfElse, &[condition, then_value, else_value])
            }
            CfgValueKind::ArrayIndex { input, len, lower } => push(
                NativeOp::CheckedArrayIndex {
                    len: *len as usize,
                    lower: *lower,
                },
                &[operand(*input)?],
            ),
            CfgValueKind::IntegerArithmetic { op, left, right } => {
                let left = operand(*left)?;
                let right = operand(*right)?;
                push(
                    NativeOp::IntegerBinary(super::expr::IntegerBinaryOp::Arithmetic(*op)),
                    &[left, right],
                )
            }
            CfgValueKind::IntegerBitwise { op, left, right } => {
                use super::expr::IntegerBinaryOp;
                use crate::canonical_ir::cfg::CfgIntegerBitwiseOp;
                let left = operand(*left)?;
                if *op == CfgIntegerBitwiseOp::Or
                    && matches!(
                        self.function.value(*right).kind,
                        CfgValueKind::RealConstant(0.0)
                    )
                {
                    return push(NativeOp::IntegerCast, &[left]);
                }
                let right = operand(*right)?;
                let op = match op {
                    CfgIntegerBitwiseOp::And => IntegerBinaryOp::BitAnd,
                    CfgIntegerBitwiseOp::Or => IntegerBinaryOp::BitOr,
                    CfgIntegerBitwiseOp::Xor => IntegerBinaryOp::BitXor,
                    CfgIntegerBitwiseOp::Shl => IntegerBinaryOp::Shl,
                    CfgIntegerBitwiseOp::Shr => IntegerBinaryOp::Shr,
                };
                push(NativeOp::IntegerBinary(op), &[left, right])
            }
            CfgValueKind::IntegerBitwiseNot { input } => {
                let input = operand(*input)?;
                let mask = push(NativeOp::Const(-1.0), &[])?;
                push(
                    NativeOp::IntegerBinary(super::expr::IntegerBinaryOp::BitXor),
                    &[input, mask],
                )
            }
            // The flow of a branch the body does not compute, read where the
            // grouped-noise metadata reads it: the operating point's
            // terminal-pair current. The interpreter refuses a branch with an
            // internal endpoint there, and so does this, before anything runs.
            CfgValueKind::BranchFlow(branch) => {
                let index = usize::from(*branch);
                let (pos, neg) = self
                    .bindings
                    .branch_endpoints
                    .get(index)
                    .copied()
                    .ok_or_else(|| {
                        self.refuse(format!(
                            "canonical grouped-noise branch flow {index} is outside the branch table"
                        ))
                    })?;
                let endpoint = |node: Option<NodeId>| -> JitResult<usize> {
                    match self.voltage_node(node)? {
                        VoltageNode::Ground => Ok(CURRENT_PAIR_GROUND),
                        VoltageNode::Terminal(terminal) => Ok(terminal),
                        VoltageNode::Internal(_) => Err(self.refuse(format!(
                            "canonical grouped-noise metadata reads unsupported internal-node branch flow {}",
                            node.map_or(usize::MAX, usize::from)
                        ))),
                    }
                };
                let pair = terminal_pair_current_index(
                    endpoint(pos)?,
                    endpoint(neg)?,
                    self.bindings.terminal_count,
                )
                .ok_or_else(|| {
                    self.refuse(format!(
                        "canonical grouped-noise branch flow {index} has no terminal-pair current"
                    ))
                })?;
                push(NativeOp::LoadCurrent(pair), &[])
            }
            other => Err(self.refuse(format!(
                "CFG value kind {} has no native block-model lowering",
                kind_name(other)
            ))),
        }
    }

    fn parameter_index(&self, index: usize) -> JitResult<usize> {
        if index >= self.bindings.parameter_count {
            return Err(self.refuse(format!(
                "CFG parameter {index} is outside the runtime's {} parameters",
                self.bindings.parameter_count
            )));
        }
        Ok(index)
    }

    /// A probe of a branch's already-contributed current, read from the storage
    /// the shipped route keeps it in.
    ///
    /// The two forms are the shipped route's two forms, chosen by the shipped
    /// route's own test and in its own order — see `lower_branch_access` in
    /// [`crate::native::expr`]. A pair of terminals (ground counts as one) has
    /// a running total of its own, and one load reads it. Anything with an
    /// internal endpoint does not, so the answer is the sum of the individual
    /// contributions' slots, in equation order, each negated where the probe
    /// reads the branch backwards — which is the same expression, term for term
    /// and association for association, that `lower_prior_current_probe`
    /// assembles.
    ///
    /// `through` bounds the sum to the contributions the probe was taken after.
    /// The shipped route bounds it the same way and by construction: it
    /// registers a contribution's probe only once it has lowered that
    /// contribution, so a later entry sees more slots than an earlier one.
    fn contributed_current(
        &self,
        builder: &mut ProgramBuilder,
        pos: Option<NodeId>,
        neg: Option<NodeId>,
        through: ContributionId,
        value_type: ValueType,
    ) -> JitResult<BuilderValue> {
        let pos_endpoint = self.current_endpoint(pos)?;
        let neg_endpoint = self.current_endpoint(neg)?;
        if let Some(pair) =
            terminal_pair_current_index(pos_endpoint, neg_endpoint, self.bindings.terminal_count)
        {
            return builder.push(NativeOp::LoadCurrent(pair), &[], value_type);
        }

        let bound = self
            .bindings
            .contributed_currents
            .iter()
            .position(|entry| entry.contribution == through)
            .ok_or_else(|| {
                self.refuse(format!(
                    "CFG contribution {through} has no runtime current slot; the module has {} of them",
                    self.bindings.contributed_currents.len()
                ))
            })?;

        let mut total: Option<BuilderValue> = None;
        for entry in &self.bindings.contributed_currents[..=bound] {
            let reversed = if entry.pos_node == pos && entry.neg_node == neg {
                false
            } else if entry.pos_node == neg && entry.neg_node == pos {
                true
            } else {
                continue;
            };
            let loaded = builder.push(
                NativeOp::LoadPriorCurrent(entry.current_index),
                &[],
                value_type,
            )?;
            let term = if reversed {
                builder.push(NativeOp::Neg, &[loaded], value_type)?
            } else {
                loaded
            };
            total = Some(match total {
                Some(total) => builder.push(NativeOp::Add, &[total, term], value_type)?,
                None => term,
            });
        }
        total.ok_or_else(|| {
            self.refuse(format!(
                "CFG contribution-current probe through {through} matches no contribution to its \
                 own branch"
            ))
        })
    }

    /// The runtime endpoint numbering a current pair is addressed in: terminals
    /// first, then internal nodes, with ground its own sentinel. The same
    /// numbering `lower_current_endpoint` produces in [`crate::native::expr`].
    fn current_endpoint(&self, node: Option<NodeId>) -> JitResult<usize> {
        match self.voltage_node(node)? {
            VoltageNode::Ground => Ok(CURRENT_PAIR_GROUND),
            VoltageNode::Terminal(index) => Ok(index),
            VoltageNode::Internal(index) => Ok(self.bindings.terminal_count + index),
        }
    }

    fn voltage_node(&self, node: Option<NodeId>) -> JitResult<VoltageNode> {
        let Some(node) = node else {
            return Ok(VoltageNode::Ground);
        };
        let index = usize::from(node);
        if index < self.bindings.terminal_count {
            return Ok(VoltageNode::Terminal(index));
        }
        let internal = index - self.bindings.terminal_count;
        if internal < self.bindings.internal_node_count {
            return Ok(VoltageNode::Internal(internal));
        }
        Err(self.refuse(format!(
            "CFG node {index} is outside the runtime's {} terminals and {} internal nodes",
            self.bindings.terminal_count, self.bindings.internal_node_count
        )))
    }

    /// The runtime record a CFG operator owns, or the refusal
    /// [`CfgStateAllocation`] would give for it.
    /// [`PeriodicColumns::framed_column`], refusing a carried derivative
    /// with no column.
    fn periodic_column(
        &self,
        value: CfgValueId,
        operator: FramedOperator,
        slot: usize,
    ) -> JitResult<Option<f64>> {
        self.columns
            .framed_column(value, operator, slot)
            .map_err(|()| {
                self.refuse(format!(
                    "{operator:?} derivative {value} at state slot {slot}: \
                     {UNTAGGED_PERIODIC_DERIVATIVE}"
                ))
            })
    }

    fn state_slot(
        &self,
        operator: crate::canonical_ir::ExprId,
        expected: CanonicalStateOperator,
    ) -> JitResult<usize> {
        let site = self.state.site(operator).ok_or_else(|| {
            self.refuse(format!(
                "canonical {} operator {operator} owns no state record in this module's layout",
                expected.name()
            ))
        })?;
        if site.kind.family() != expected.family() {
            return Err(self.refuse(format!(
                "canonical {} operator {operator} resolves to a {} record",
                expected.name(),
                site.kind.name()
            )));
        }
        usize::try_from(site.slot).map_err(|_| {
            self.refuse(format!(
                "canonical {} operator {operator} owns slot {} outside the host index space",
                expected.name(),
                site.slot
            ))
        })
    }

    fn refuse(&self, detail: String) -> JitError {
        JitError::UnsupportedCanonicalOp {
            model: self.bindings.model.clone(),
            op: detail.into(),
        }
    }
}

/// The native op for one CFG unary operator, or `None` where the runtime has
/// no counterpart.
///
/// `LimitedExpDerivative` is the one `None`. It is the derivative of the
/// runtime's clamped exponential, which the derivative pass introduces and
/// which no primal analog body contains, so there is nothing to lower rather
/// than something to approximate.
/// Where the clamped exponential's derivative stops following the exponential.
///
/// The workspace's one figure, shared with `crate::canonical_ir::cfg_eval` and
/// `rspice_veriloga_runtime::rspice_limited_exp_derivative` rather than
/// transcribed again.
const LIMEXP_DERIVATIVE_THRESHOLD: f64 = rspice_veriloga_runtime::LIMITED_EXP_THRESHOLD;

/// The value the derivative holds above the threshold: `exp(80)`.
const LIMEXP_DERIVATIVE_MAX: f64 = rspice_veriloga_runtime::LIMEXP_MAX;

fn unary_op(op: CfgUnaryOp) -> Option<NativeOp> {
    let math = |op| Some(NativeOp::UnaryMath(op));
    match op {
        CfgUnaryOp::Neg => Some(NativeOp::Neg),
        CfgUnaryOp::Not => Some(NativeOp::Logical(LogicalOp::Not)),
        CfgUnaryOp::Exp => math(UnaryMathOp::Exp),
        CfgUnaryOp::LimExp => math(UnaryMathOp::Limexp),
        CfgUnaryOp::LimitedExp => math(UnaryMathOp::LimitedExp),
        CfgUnaryOp::LimitedExpDerivative | CfgUnaryOp::FreezeDerivative => None,
        CfgUnaryOp::Ln => math(UnaryMathOp::Log),
        CfgUnaryOp::Log10 => math(UnaryMathOp::Log10),
        CfgUnaryOp::Sqrt => Some(NativeOp::Sqrt),
        CfgUnaryOp::Abs => Some(NativeOp::Abs),
        CfgUnaryOp::Sin => math(UnaryMathOp::Sin),
        CfgUnaryOp::Cos => math(UnaryMathOp::Cos),
        CfgUnaryOp::Tan => math(UnaryMathOp::Tan),
        CfgUnaryOp::Sinh => math(UnaryMathOp::Sinh),
        CfgUnaryOp::Cosh => math(UnaryMathOp::Cosh),
        CfgUnaryOp::Tanh => math(UnaryMathOp::Tanh),
        CfgUnaryOp::Asin => math(UnaryMathOp::Asin),
        CfgUnaryOp::Acos => math(UnaryMathOp::Acos),
        CfgUnaryOp::Atan => math(UnaryMathOp::Atan),
        CfgUnaryOp::Asinh => math(UnaryMathOp::Asinh),
        CfgUnaryOp::Acosh => math(UnaryMathOp::Acosh),
        CfgUnaryOp::Atanh => math(UnaryMathOp::Atanh),
        CfgUnaryOp::ExpM1 => math(UnaryMathOp::ExpM1),
        CfgUnaryOp::Ln1p => math(UnaryMathOp::Ln1p),
        CfgUnaryOp::Floor => math(UnaryMathOp::Floor),
        CfgUnaryOp::Ceil => math(UnaryMathOp::Ceil),
    }
}

fn binary_op(op: CfgBinaryOp) -> NativeOp {
    match op {
        CfgBinaryOp::CheckedValue => NativeOp::CheckedValue,
        CfgBinaryOp::DiscreteValue => NativeOp::DiscreteValue,
        CfgBinaryOp::Add => NativeOp::Add,
        CfgBinaryOp::Sub => NativeOp::Sub,
        CfgBinaryOp::Mul => NativeOp::Mul,
        CfgBinaryOp::Div => NativeOp::Div,
        CfgBinaryOp::Mod => NativeOp::BinaryMath(BinaryMathOp::Mod),
        CfgBinaryOp::RemainderQuotient => NativeOp::BinaryMath(BinaryMathOp::RemainderQuotient),
        CfgBinaryOp::ExpTail => NativeOp::BinaryMath(BinaryMathOp::ExpTail),
        CfgBinaryOp::Pow => NativeOp::BinaryMath(BinaryMathOp::Pow),
        CfgBinaryOp::Min => NativeOp::Extremum(ExtremumOp::Min),
        CfgBinaryOp::Max => NativeOp::Extremum(ExtremumOp::Max),
        CfgBinaryOp::Hypot => NativeOp::BinaryMath(BinaryMathOp::Hypot),
        CfgBinaryOp::Atan2 => NativeOp::BinaryMath(BinaryMathOp::Atan2),
        CfgBinaryOp::Eq => NativeOp::Compare(CompareOp::Eq),
        CfgBinaryOp::Ne => NativeOp::Compare(CompareOp::Ne),
        CfgBinaryOp::Lt => NativeOp::Compare(CompareOp::Lt),
        CfgBinaryOp::Le => NativeOp::Compare(CompareOp::Le),
        CfgBinaryOp::Gt => NativeOp::Compare(CompareOp::Gt),
        CfgBinaryOp::Ge => NativeOp::Compare(CompareOp::Ge),
        CfgBinaryOp::And => NativeOp::Logical(LogicalOp::And),
        CfgBinaryOp::Or => NativeOp::Logical(LogicalOp::Or),
    }
}

fn analysis_code(name: &str) -> Option<u8> {
    rspice_veriloga_runtime::analysis_query_id(name)
}

/// What [`layout_order`] settles about one CFG: the order its blocks are laid
/// out in, and the dominance the lowering reads back from that walk.
/// Where the hoist puts the analog operators that run under a condition.
struct Hoist {
    /// Values each block emits after its own instructions, indexed by CFG
    /// block, in an order that defines each before it is read.
    at: Vec<Vec<CfgValueId>>,
    /// The block parameters speculated as the select their two-arm merge
    /// computes, `[condition, then value, else value]`, indexed by CFG value.
    merges: Vec<Option<[CfgValueId; 3]>>,
}

struct Layout {
    order: Vec<CfgBlockId>,
    /// Immediate dominators over the CFG, indexed by raw block index.
    idom: Vec<Option<usize>>,
    /// Immediate post-dominators identify branches already rejoined.
    ipdom: Vec<Option<usize>>,
    /// Each block's predecessors, indexed the same way.
    predecessors: Vec<Vec<usize>>,
    /// The block that returns.
    exit: usize,
    /// Blocks inside a natural loop, indexed by raw CFG block index.
    in_loop: Vec<bool>,
}

/// A layout order for `function`'s blocks that satisfies the block model.
///
/// Three properties have to hold at once, and a CFG's creation order gives
/// none of them — a conditional's join block is created before the blocks of
/// its arms: every edge that is not a loop back edge must run forward, each
/// branch's two arms must form one contiguous single-entry region that
/// reconverges, and each natural loop must occupy one contiguous range with
/// the single `Return` last.
///
/// Reverse postorder gives only the first of those. What gives all three is
/// walking the *regions* rather than the edges, which the CFG is structured
/// enough to allow: a two-way branch's arms rejoin at its immediate
/// post-dominator, and a loop header's immediate post-dominator is the block
/// the loop exits to. So emitting a branch, then each arm up to that block,
/// then that block, reproduces the source's nesting exactly — and a back edge
/// is simply an arm reaching a block already emitted, which stops the walk.
///
/// The result is checked rather than assumed: every edge must run forward
/// unless its target dominates its source, and an irreducible graph — which
/// Verilog-A cannot express, having no `goto` and no `break` — is refused by
/// name.
fn layout_order(function: &CfgFunction) -> JitResult<Layout> {
    let count = function.blocks.len();
    let refuse = |detail: String| JitError::InvalidCanonicalIr {
        model: "canonical-cfg-layout".into(),
        detail: detail.into(),
    };
    let entry = usize::from(function.entry);
    let exit = function
        .blocks
        .iter()
        .position(|block| matches!(block.terminator, CfgTerminator::Return))
        .ok_or_else(|| refuse("CFG function has no Return terminator".to_string()))?;

    let successors: Vec<Vec<usize>> = function
        .blocks
        .iter()
        .map(|block| {
            block
                .successors()
                .into_iter()
                .map(usize::from)
                .collect::<Vec<_>>()
        })
        .collect();
    let mut predecessors: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (source, targets) in successors.iter().enumerate() {
        for target in targets.iter().copied() {
            predecessors[target].push(source);
        }
    }
    let idom = dominator_tree(count, entry, &successors, &predecessors);
    let ipdom = dominator_tree(count, exit, &predecessors, &successors);

    let mut order = Vec::with_capacity(count);
    let mut emitted = vec![false; count];
    emit_region(
        entry,
        None,
        function,
        &ipdom,
        &mut emitted,
        &mut order,
        &refuse,
    )?;

    let mut position = vec![usize::MAX; count];
    for (index, block) in order.iter().enumerate() {
        position[*block] = index;
    }
    let mut in_loop = vec![false; count];
    for (source, targets) in successors.iter().enumerate() {
        if position[source] == usize::MAX {
            // Unreachable from the entry: the block model only admits blocks
            // that run, and the CFG level's own pruning is what removes these.
            continue;
        }
        for target in targets.iter().copied() {
            if position[target] == usize::MAX {
                return Err(refuse(format!(
                    "CFG block {source} reaches block {target}, which the layout never placed"
                )));
            }
            let backwards = position[target] <= position[source];
            if backwards && !dominates(&idom, target, source) {
                return Err(refuse(format!(
                    "CFG edge {source} -> {target} closes a cycle whose target does not dominate its source; the control-flow graph is irreducible"
                )));
            }
            if backwards {
                for &block in &order[position[target]..=position[source]] {
                    in_loop[block] = true;
                }
            }
        }
    }
    Ok(Layout {
        order: order.into_iter().map(CfgBlockId::from).collect::<Vec<_>>(),
        idom,
        ipdom,
        predecessors,
        exit,
        in_loop,
    })
}

/// Emit one single-entry region: `start` and everything it reaches before
/// `stop`, in nesting order.
///
/// A branch's arms, then its join, are walked from a stack of pending
/// regions rather than by recursion: a right-nested `?:` chain lowers to one
/// diamond inside the else arm of the last, as deep as the chain is long.
fn emit_region(
    start: usize,
    stop: Option<usize>,
    function: &CfgFunction,
    ipdom: &[Option<usize>],
    emitted: &mut [bool],
    order: &mut Vec<usize>,
    refuse: &impl Fn(String) -> JitError,
) -> JitResult<()> {
    let mut pending = vec![(start, stop)];
    'regions: while let Some((mut current, stop)) = pending.pop() {
        loop {
            if Some(current) == stop || emitted[current] {
                continue 'regions;
            }
            emitted[current] = true;
            order.push(current);
            match &function.blocks[current].terminator {
                CfgTerminator::Return => continue 'regions,
                CfgTerminator::Jump { target, .. } => current = usize::from(*target),
                CfgTerminator::Branch {
                    then_target,
                    else_target,
                    ..
                } => {
                    let join =
                        ipdom[current].filter(|join| *join != current).ok_or_else(|| {
                            refuse(format!(
                                "CFG block {current} branches without reconverging, which the block model has no structure for"
                            ))
                        })?;
                    // Popped in order: the then arm, the else arm, then the
                    // rest of this region from the join.
                    pending.push((join, stop));
                    pending.push((usize::from(*else_target), Some(join)));
                    pending.push((usize::from(*then_target), Some(join)));
                    continue 'regions;
                }
                CfgTerminator::Wait { .. } => {
                    return Err(refuse(format!(
                        "CFG block {current} ends in a digital process suspension (Wait), which the analog block model has no counterpart for"
                    )));
                }
                CfgTerminator::Unset => {
                    return Err(refuse(format!("CFG block {current} is unterminated")));
                }
            }
        }
    }
    Ok(())
}

/// Immediate dominators of the graph rooted at `root`, by the iterative
/// data-flow algorithm.
///
/// Used twice: once over the CFG for dominance, and once over the reversed
/// CFG rooted at the `Return` block for post-dominance, which is what names a
/// branch's reconvergence point. Creation order is not a topological order —
/// a conditional's join block is created before its arms — so this iterates to
/// a fixed point rather than assuming one pass suffices.
fn dominator_tree(
    count: usize,
    root: usize,
    successors: &[Vec<usize>],
    predecessors: &[Vec<usize>],
) -> Vec<Option<usize>> {
    let mut order = Vec::with_capacity(count);
    let mut seen = vec![false; count];
    let mut stack = vec![(root, 0usize)];
    seen[root] = true;
    while let Some((block, child)) = stack.pop() {
        if child < successors[block].len() {
            stack.push((block, child + 1));
            let next = successors[block][child];
            if !seen[next] {
                seen[next] = true;
                stack.push((next, 0));
            }
        } else {
            order.push(block);
        }
    }
    order.reverse();
    let mut rank = vec![usize::MAX; count];
    for (index, block) in order.iter().enumerate() {
        rank[*block] = index;
    }
    let mut idom: Vec<Option<usize>> = vec![None; count];
    idom[root] = Some(root);
    loop {
        let mut changed = false;
        for block in order.iter().copied() {
            if block == root {
                continue;
            }
            let mut candidate: Option<usize> = None;
            for predecessor in predecessors[block].iter().copied() {
                if idom[predecessor].is_none() {
                    continue;
                }
                candidate = Some(match candidate {
                    None => predecessor,
                    Some(current) => intersect(&idom, &rank, current, predecessor),
                });
            }
            if idom[block] != candidate {
                idom[block] = candidate;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    idom
}

fn intersect(idom: &[Option<usize>], rank: &[usize], left: usize, right: usize) -> usize {
    let mut left = left;
    let mut right = right;
    while left != right {
        while rank[left] > rank[right] {
            match idom[left] {
                Some(parent) if parent != left => left = parent,
                _ => return right,
            }
        }
        while rank[right] > rank[left] {
            match idom[right] {
                Some(parent) if parent != right => right = parent,
                _ => return left,
            }
        }
    }
    left
}

fn dominates(idom: &[Option<usize>], ancestor: usize, block: usize) -> bool {
    let mut cursor = block;
    loop {
        if cursor == ancestor {
            return true;
        }
        match idom[cursor] {
            Some(parent) if parent != cursor => cursor = parent,
            _ => return false,
        }
    }
}

/// The kind's constructor name, for a refusal that says which construct
/// stopped it.
///
/// Taken from the `Debug` rendering rather than from an exhaustive match: the
/// enum has more than seventy variants, and a hand-written table of their
/// names would be a second list to keep in step with no compiler checking it.
/// The rendering starts with the constructor and the payload follows a
/// delimiter, so the leading identifier is exactly the name and nothing of the
/// payload — which carries value ids that mean nothing outside the function —
/// escapes into the message.
/// Why a value may not be evaluated on a path the source did not take, or
/// `None` if it may.
///
/// An allow-list, and deliberately one: the admitted set is the subset of what
/// [`Lowerer::emit`] lowers whose evaluation is unobservable, and a kind added
/// to that lowering later reaches the wildcard here and is refused until
/// somebody rules on it. The other direction — listing the hazards — would let
/// a new kind be speculated by omission, which is the failure that has no
/// symptom.
fn speculation_hazard(kind: &CfgValueKind) -> Option<&'static str> {
    match kind {
        kind if crate::canonical_ir::cfg_opt::checks_input(kind) => {
            Some("can report a runtime error on a skipped path")
        }
        CfgValueKind::Binary { op: crate::canonical_ir::CfgBinaryOp::CheckedValue, .. } => {
            Some("checks a derivative's primal on its guarded path")
        }
        CfgValueKind::RealConstant(_)
        | CfgValueKind::BooleanConstant(_)
        | CfgValueKind::Parameter(_)
        | CfgValueKind::EventState(_)
        | CfgValueKind::EvaluationInput(_)
        | CfgValueKind::Temperature
        | CfgValueKind::ThermalVoltage
        | CfgValueKind::ThermalVoltagePerKelvin
        | CfgValueKind::Multiplicity
        | CfgValueKind::Time
        | CfgValueKind::Analysis(_)
        | CfgValueKind::SimParamValue(_)
        | CfgValueKind::SimParamPresent(_)
        | CfgValueKind::NodePotential(_)
        | CfgValueKind::BranchUnknownFlow(_)
        // A read of storage the entry has already filled, exactly like the
        // branch unknown above it: which path the source took cannot change
        // what the slot holds, and nothing about reading it advances anything.
        | CfgValueKind::ContributedCurrent { .. }
        | CfgValueKind::NoiseProcess(_)
        | CfgValueKind::Unary { .. }
        | CfgValueKind::Binary { .. }
        | CfgValueKind::SumProductsDiv { .. }
        | CfgValueKind::Select { .. } => None,
        CfgValueKind::BlockParameter => {
            Some("is a merge of the arms reaching it and so has no single value to move")
        }
        CfgValueKind::ParameterGiven(_) | CfgValueKind::PortConnected(_) => {
            Some("is a bounds-checked read that can report a runtime error")
        }
        CfgValueKind::IdtScale => {
            Some("reads the integration state the guard exists to keep it off")
        }
        kind if kind.state_site().is_some() => {
            Some("owns a state record that must not advance a second time")
        }
        _ => Some("has no ruling on whether evaluating it off its guarded path is observable"),
    }
}

pub(crate) fn kind_name(kind: &CfgValueKind) -> String {
    format!("{kind:?}")
        .split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
        .next()
        .unwrap_or("value")
        .to_string()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{CfgRuntimeBindings, lower_cfg_function, speculation_hazard};
    use crate::canonical_ir::hir::HirModel;
    use crate::canonical_ir::{
        CfgBinaryOp, CfgStateAllocation, CfgTerminator, CfgUnaryOp, CfgValueKind, CfgValueType,
        CfgVariable, DigitalWait, ParamId, SsaBuilder, VariableId,
    };

    #[test]
    fn source_publications_validate_destinations_and_keep_value_aliases() {
        let mut builder = SsaBuilder::new();
        let entry = builder.create_block();
        builder.seal_block(entry);
        let value = builder.push_leaf(CfgValueType::Real, CfgValueKind::RealConstant(-0.0));
        builder.set_terminator(entry, CfgTerminator::Return);
        let (function, outputs) = builder.finish_with_outputs(entry, &[value]).unwrap();
        let value = outputs[0];
        let state = empty_state();
        let bindings = bindings(0);
        let program = super::lower_cfg_function_to_variables(
            &function,
            &[(value, 0), (value, 1)],
            2,
            &state,
            &bindings,
        )
        .unwrap();
        let stores = program
            .instructions()
            .iter()
            .filter(|instruction| {
                matches!(
                    instruction.op(),
                    crate::jit::expr::NativeOp::StoreVariable(_)
                )
            })
            .count();
        assert_eq!(stores, 2);
        for publications in [
            vec![(value, 2)],
            vec![(value, 0), (value, 0)],
            vec![(crate::canonical_ir::ValueId::from(999usize), 0)],
        ] {
            assert!(
                super::lower_cfg_function_to_variables(
                    &function,
                    &publications,
                    2,
                    &state,
                    &bindings
                )
                .is_err()
            );
        }
    }

    /// `limexp`'s derivative lowers to the canonical level's clamp, not to the
    /// shipped native helper's.
    ///
    /// Checked at the value the two disagree about. `NativeOp::UnaryMath`'s
    /// `Limexp` saturates at 40 and this saturates at 80, so an input of 60 is
    /// `exp(60)` under the canonical definition — the one `cfg_eval`, the
    /// generated bundle and the complex-step oracle all share — and a saturated
    /// constant under the shipped one. Naming the disagreement in a test is
    /// what keeps a later "unify the helpers" change from silently adopting the
    /// wrong side of it.
    #[test]
    fn the_limexp_derivative_clamps_at_the_canonical_threshold() {
        for (input, expected) in [
            (0.0_f64, 1.0_f64),
            // MPFR exp at 256 bits, rounded to binary64.
            (60.0, f64::from_bits(0x4557_9dbc_9dc5_3c66)),
            (-60.0, f64::from_bits(0x3a85_ae19_1a99_585a)),
            (100.0, super::LIMEXP_DERIVATIVE_MAX),
            (-100.0, 0.0),
        ] {
            let mut builder = SsaBuilder::new();
            let entry = builder.create_block();
            builder.seal_block(entry);
            let argument = builder.push_leaf(
                CfgValueType::Real,
                CfgValueKind::Parameter(ParamId::from(0usize)),
            );
            let derivative = builder.push(
                entry,
                CfgValueType::Real,
                CfgValueKind::Unary {
                    op: CfgUnaryOp::LimitedExpDerivative,
                    input: argument,
                },
            );
            builder.set_terminator(entry, CfgTerminator::Return);
            let (function, outputs) = builder
                .finish_with_outputs(entry, &[derivative])
                .expect("valid CFG");
            let program = lower_cfg_function(&function, outputs[0], &empty_state(), &bindings(1))
                .expect("the limexp derivative lowers");
            let snapshot =
                crate::canonical_ir::evaluate_cfg(&function, &interpreter_inputs(vec![input]))
                    .expect("the interpreter evaluates it");
            let reference = snapshot.value(outputs[0]).expect("a value");
            assert_eq!(
                reference, expected,
                "the interpreter disagrees with this test's own expectation at {input}"
            );
            assert!(
                program.instructions().len() > 1,
                "the clamp must lower to more than one instruction at {input}"
            );
        }
    }

    fn interpreter_inputs(parameters: Vec<f64>) -> crate::canonical_ir::CfgEvalInputs<f64> {
        crate::canonical_ir::CfgEvalInputs {
            parameter_given: vec![false; parameters.len()],
            parameters,
            port_connected: Vec::new(),
            event_state: Vec::new(),
            event_controls: std::collections::HashMap::new(),
            node_potentials: Vec::new(),
            branch_flows: Vec::new(),
            branch_unknown_flows: Vec::new(),
            temperature: 300.15,
            thermal_voltage: 0.025_852,
            thermal_voltage_per_kelvin: rspice_veriloga_runtime::THERMAL_VOLTAGE_PER_K,
            multiplicity: 1.0,
            time: 0.0,
            analyses: std::collections::HashSet::new(),
            simparams: Default::default(),
            ddt: 0.0,
            ddt_scale: 0.0,
            idt: 0.0,
            idt_scale: 0.0,
            integral_derivatives: Default::default(),
            staged: Vec::new(),
        }
    }

    /// The speculation allow-list admits arithmetic and refuses the three
    /// classes its documentation names.
    #[test]
    fn speculation_admits_arithmetic_and_refuses_state_faults_and_merges() {
        assert!(speculation_hazard(&CfgValueKind::RealConstant(1.0)).is_none());
        assert!(speculation_hazard(&CfgValueKind::Temperature).is_none());
        assert!(
            speculation_hazard(&CfgValueKind::Binary {
                op: CfgBinaryOp::Mul,
                left: 0usize.into(),
                right: 0usize.into(),
            })
            .is_none()
        );
        assert!(speculation_hazard(&CfgValueKind::BlockParameter).is_some());
        for op in [CfgBinaryOp::DiscreteValue, CfgBinaryOp::CheckedValue] {
            assert!(
                speculation_hazard(&CfgValueKind::Binary {
                    op,
                    left: 0usize.into(),
                    right: 0usize.into()
                })
                .is_some()
            );
        }
        assert!(speculation_hazard(&CfgValueKind::ParameterGiven(ParamId::from(0usize))).is_some());
        assert!(
            speculation_hazard(&CfgValueKind::Ddt {
                operator: crate::canonical_ir::ExprId::from(0usize),
                input: 0usize.into(),
            })
            .is_some(),
            "a value owning a state record must never be speculated"
        );
    }

    /// A module with no analog operator, so its state allocation is empty and
    /// every refusal a test sees is about the construct it is testing.
    fn empty_state() -> CfgStateAllocation {
        let hir = HirModel {
            file_opens: Default::default(),
            placed_variables: Default::default(),
            digital_observations: Vec::new(),
            discrete_reads: Vec::new(),
            discrete_inputs: Vec::new(),
            discrete_bindings: Default::default(),
            discrete_selections: Vec::new(),
            discrete_edges: Vec::new(),
            analog_drivers: Vec::new(),
            discrete_event_reads: Vec::new(),
            discrete_event_captures: Vec::new(),
            switch_branch_variables: Vec::new(),
            private_switches: Vec::new(),
            module_id: crate::canonical_ir::ModuleId::from(0usize),
            module_name: "cfg-program-test".into(),
            schema_version: 0,
            source_package: "".into(),
            source_digest: "".into(),
            source_identity: "".into(),
            compiler_version: "".into(),
            feature_flags: Vec::new(),
            default_transition: 0.0,
            ports: Vec::new(),
            formal_ports: Vec::new(),
            parameters: Vec::new(),
            variables: Vec::new(),
            arrays: Vec::new(),
            branches: Vec::new(),
            contributions: Vec::new(),
            statements: Vec::new(),
            prologue_statements: Vec::new(),
            body: Vec::new(),
            executed_correspondence: Default::default(),
            integration_tolerances: Default::default(),
            expressions: Vec::new(),
            internal_nodes: Vec::new(),
            node_tolerances: Vec::new(),
            ground_nodes: Vec::new(),
            external_leaves: Vec::new(),
            hoisted_ports: Vec::new(),
            default_discipline: None,
            node_aliases: Vec::new(),
            noise_branches: Default::default(),
            ac_stimuli: Default::default(),
        };
        let function = {
            let mut builder = SsaBuilder::new();
            let entry = builder.create_block();
            builder.seal_block(entry);
            let zero = builder.push_leaf(CfgValueType::Real, CfgValueKind::RealConstant(0.0));
            let _ = zero;
            builder.set_terminator(entry, CfgTerminator::Return);
            builder.finish(entry).expect("empty function")
        };
        CfgStateAllocation::build(&hir, &function).expect("a module with no operator allocates")
    }

    fn bindings(parameter_count: usize) -> CfgRuntimeBindings {
        CfgRuntimeBindings {
            model: "cfg-program-test".into(),
            terminal_count: 2,
            internal_node_count: 0,
            parameter_count,
            branch_unknowns: Vec::new(),
            event_state_variables: Vec::new(),
            contributed_currents: Vec::new(),
            branch_endpoints: Vec::new(),
            reads_filters: false,
            dynamic_ddx: false,
        }
    }

    /// `if (p0 > 0) r = p0 * 2 else r = p0 + 3`, as the CFG builds it: a
    /// diamond whose join takes the merged result as a block parameter.
    #[test]
    fn a_diamond_lowers_to_a_branch_and_a_block_parameter() {
        let mut builder = SsaBuilder::new();
        let variable = CfgVariable::Local(VariableId::from(0usize));
        builder.declare_variable(variable, CfgValueType::Real);
        let entry = builder.create_block();
        builder.seal_block(entry);
        let parameter = builder.push_leaf(
            CfgValueType::Real,
            CfgValueKind::Parameter(ParamId::from(0usize)),
        );
        let zero = builder.push_leaf(CfgValueType::Real, CfgValueKind::RealConstant(0.0));
        let condition = builder.push(
            entry,
            CfgValueType::Boolean,
            CfgValueKind::Binary {
                op: CfgBinaryOp::Gt,
                left: parameter,
                right: zero,
            },
        );
        let then_block = builder.create_block();
        let else_block = builder.create_block();
        let join = builder.create_block();
        builder.set_terminator(
            entry,
            CfgTerminator::Branch {
                condition,
                then_target: then_block,
                then_args: Vec::new(),
                else_target: else_block,
                else_args: Vec::new(),
            },
        );
        builder.seal_block(then_block);
        builder.seal_block(else_block);

        let two = builder.push_leaf(CfgValueType::Real, CfgValueKind::RealConstant(2.0));
        let product = builder.push(
            then_block,
            CfgValueType::Real,
            CfgValueKind::Binary {
                op: CfgBinaryOp::Mul,
                left: parameter,
                right: two,
            },
        );
        builder.write_variable(variable, then_block, product);
        builder.set_terminator(
            then_block,
            CfgTerminator::Jump {
                target: join,
                args: Vec::new(),
            },
        );

        let three = builder.push_leaf(CfgValueType::Real, CfgValueKind::RealConstant(3.0));
        let sum = builder.push(
            else_block,
            CfgValueType::Real,
            CfgValueKind::Binary {
                op: CfgBinaryOp::Add,
                left: parameter,
                right: three,
            },
        );
        builder.write_variable(variable, else_block, sum);
        builder.set_terminator(
            else_block,
            CfgTerminator::Jump {
                target: join,
                args: Vec::new(),
            },
        );

        builder.seal_block(join);
        let merged = builder
            .read_variable(variable, join)
            .expect("the join merges both arms");
        builder.set_terminator(join, CfgTerminator::Return);
        let (function, outputs) = builder
            .finish_with_outputs(entry, &[merged])
            .expect("valid CFG");

        let program = lower_cfg_function(&function, outputs[0], &empty_state(), &bindings(1))
            .expect("the diamond lowers");
        assert_eq!(program.blocks().len(), 4, "branch, two arms, join");
        assert_eq!(
            program.block_parameter_count(),
            1,
            "the merged variable arrives as one block parameter"
        );
    }

    /// A `while` loop, as `runtime_loop` builds it: a header the entry edge and
    /// the back edge both reach.
    #[test]
    fn a_loop_lowers_to_a_back_edge_the_block_model_admits() {
        let mut builder = SsaBuilder::new();
        let counter = CfgVariable::Local(VariableId::from(0usize));
        builder.declare_variable(counter, CfgValueType::Real);
        let entry = builder.create_block();
        builder.seal_block(entry);
        let zero = builder.push_leaf(CfgValueType::Real, CfgValueKind::RealConstant(0.0));
        let one = builder.push_leaf(CfgValueType::Real, CfgValueKind::RealConstant(1.0));
        let limit = builder.push_leaf(
            CfgValueType::Real,
            CfgValueKind::Parameter(ParamId::from(0usize)),
        );
        builder.write_variable(counter, entry, zero);

        let header = builder.create_block();
        builder.set_terminator(
            entry,
            CfgTerminator::Jump {
                target: header,
                args: Vec::new(),
            },
        );
        let current = builder
            .read_variable(counter, header)
            .expect("the header reads the carried counter");
        let test = builder.push(
            header,
            CfgValueType::Boolean,
            CfgValueKind::Binary {
                op: CfgBinaryOp::Lt,
                left: current,
                right: limit,
            },
        );
        let body = builder.create_block();
        let exit = builder.create_block();
        builder.set_terminator(
            header,
            CfgTerminator::Branch {
                condition: test,
                then_target: body,
                then_args: Vec::new(),
                else_target: exit,
                else_args: Vec::new(),
            },
        );
        builder.seal_block(body);
        let advanced = builder.push(
            body,
            CfgValueType::Real,
            CfgValueKind::Binary {
                op: CfgBinaryOp::Add,
                left: current,
                right: one,
            },
        );
        builder.write_variable(counter, body, advanced);
        builder.set_terminator(
            body,
            CfgTerminator::Jump {
                target: header,
                args: Vec::new(),
            },
        );
        builder.seal_block(header);
        builder.seal_block(exit);
        let result = builder
            .read_variable(counter, exit)
            .expect("the exit reads the counter the loop left");
        builder.set_terminator(exit, CfgTerminator::Return);
        let (function, outputs) = builder
            .finish_with_outputs(entry, &[result])
            .expect("valid CFG");

        let program = lower_cfg_function(&function, outputs[0], &empty_state(), &bindings(1))
            .expect("the loop lowers");
        let loops = program.loop_ranges().expect("loop ranges");
        assert_eq!(loops.len(), 1, "one natural loop, from one back edge");
        assert!(
            program.block_parameter_count() >= 1,
            "the counter is carried around the loop as a block parameter"
        );
    }

    /// Compile the source behind a split loop header. The same lowered
    /// program also runs in Wasmi, including the conditional array access.
    pub(crate) fn guarded_loop(condition: &str) -> crate::jit::ssa::Program {
        let source = format!(
            "module guarded(a);inout a;electrical a;
            parameter real start=0; integer n;real v,limit[0:2];
            analog begin v=start;n=0;limit[0]=5;limit[1]=5;limit[2]=5;
            while({condition}) begin v=v+1;n=n+1;end I(a)<+v; end endmodule"
        );
        let report = crate::VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap();
        let ir = &report.canonical_ir;
        let cfg = crate::canonical_ir::cfg_lower::CfgModel::from_hir(&ir.hir, &ir.mir).unwrap();
        let (function, values) =
            crate::canonical_ir::prune_cfg_to_outputs(&cfg.function, &cfg.residuals);
        let bindings = bindings(1);
        let state = empty_state();
        super::lower_cfg_function_to_prelude_slots(
            &function,
            &[(values[0], 0)],
            &state,
            &bindings,
            &Default::default(),
        )
        .expect("guarded loop in prelude");
        lower_cfg_function(&function, values[0], &state, &bindings)
            .expect("guarded loop in value program")
    }

    #[test]
    fn guarded_loop_exits_at_the_join_of_its_condition() {
        for condition in ["n<3 && v<5", "n<3 || v<5", "n<3 ? v<5 : 0"] {
            let program = guarded_loop(condition);
            let ranges = program.loop_ranges().unwrap();
            assert_eq!(ranges.len(), 1);
            assert!(ranges[0].test() > ranges[0].header());
            assert!(ranges[0].test() < ranges[0].latch());
        }
    }

    /// The pinned refusal for the discrete-domain half.
    ///
    /// A process function's suspension is the one construct that cannot be
    /// dropped quietly: a lowering that ignored it would run the process to
    /// completion and be wrong at every tick. See this module's documentation
    /// for what the terminator needs.
    #[test]
    fn a_process_suspension_is_refused_by_name() {
        let mut builder = SsaBuilder::new();
        let entry = builder.create_block();
        builder.seal_block(entry);
        let resume = builder.create_block();
        builder.set_terminator(
            entry,
            CfgTerminator::Wait {
                wait: DigitalWait::Event(Vec::new()),
                resume,
                resume_args: Vec::new(),
            },
        );
        builder.seal_block(resume);
        let zero = builder.push_leaf(CfgValueType::Real, CfgValueKind::RealConstant(0.0));
        builder.set_terminator(resume, CfgTerminator::Return);
        let (function, outputs) = builder
            .finish_with_outputs(entry, &[zero])
            .expect("valid CFG");
        let error = lower_cfg_function(&function, outputs[0], &empty_state(), &bindings(0))
            .expect_err("a suspension has no analog counterpart");
        assert!(
            error.to_string().contains("suspension"),
            "unexpected refusal: {error}"
        );
    }
}
