//! The contributions of a runtime Verilog-A model that integrate their own
//! charge.
//!
//! ngspice integrates an OSDI device's reactive residual per equation row:
//! the history, the companion current and the truncation error are each
//! row's, whichever `ddt` carried which part of its charge, and a generated
//! model does the same (`per_site_derivative_operators`). Xyce's Verilog-A
//! backend puts `c·q` into the charge vector for `c·ddt(q)`, so a coefficient
//! that switches across a step moves the charge, not only its rate.
//!
//! A compact model opts into this convention at compile time. Ordinary
//! Verilog-A keeps the written derivatives, so switching a gain outside
//! `ddt` cannot differentiate the gain. Every `ddt` site outside
//! the ones that keep their own history leaves the residuals, and each
//! contribution that carried a share of their charges gains one `ddt` of its
//! whole charge, as a model written with one `ddt` per contribution does
//! (`charge::integrate_row_charges`). That `ddt` is an ordinary site of the
//! compiled model, numbered after the model's own integration records, so
//! the companion, its candidate, the acceptance, a rejection, a checkpoint and
//! the operating point's promotion all treat it as they treat any site. A
//! row's charge is the signed sum of the charges landing on it, and the
//! companion is linear in the charge, so the contributions' histories sum to
//! the row's; the truncation walk reads each row's sum ([`RowChargePlan::rows`]).
//!
//! The rewrite is one function of the canonical CFG. The compiled backends
//! lower the CFG they rewrite with it; the bytecode, lowered from the device
//! IR, takes each contribution's charge and its derivatives from the same
//! rewrite (`codegen::cfg_bytecode`). A site needed for a report retains
//! its original history through a separate conduction projection.
//!
//! The charges are read off the canonical body. Only a body whose row
//! charges are pure functions of the parameters, the node potentials and
//! the temperature qualifies. A model whose row charge reads anything else,
//! or puts a charge on a branch unknown's row, keeps every site's own
//! history.
//!
//! A plan is made only for a model that routes a charge by bias (see
//! [`routes_by_bias`]): elsewhere each site's own history already integrates
//! its share of every row's charge.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::canonical_ir::cfg::{CfgFunction, CfgTerminator, CfgValueKind};
use crate::canonical_ir::state::CanonicalStateLayout;
use crate::canonical_ir::{CanonicalIrArtifact, CfgModel, ExprId, ValueId};
use crate::codegen::{ColumnAxis, CompiledModel, Instruction, StampIndex};

/// Which contributions of a runtime model integrate their own charge.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RowChargePlan {
    /// The `ddt` operators that keep their own history; every other site's
    /// charge moves to the contributions it reaches.
    held: BTreeSet<ExprId>,
    /// Sites with separate display and row histories.
    observed: BTreeSet<ExprId>,
    observed_slots: BTreeSet<usize>,
    /// The stamp program of each lane: a contribution that integrates its
    /// charge, in stamp-program order.
    programs: Vec<usize>,
    /// Each row's lanes, terminals then internal nodes in model order: a lane
    /// with its charge's sign on the row.
    rows: Vec<Vec<(usize, f64)>>,
    /// The integration record of the first lane; the others follow it,
    /// after every record the model's own sites own.
    first_slot: usize,
    /// The canonical operator of the first lane's `ddt`; the others follow
    /// it, past every expression of the canonical body.
    first_operator: usize,
}

/// What the bytecode takes from the rewrite: the records of the sites whose
/// charge moved, and each lane's charge and its derivatives as code.
pub(crate) struct RowIntegrationCode {
    /// The records of the `ddt` sites whose charge the lanes integrate.
    moved_slots: BTreeSet<usize>,
    /// Each lane's charge, as code that leaves it on the stack.
    charges: Vec<Vec<Instruction>>,
    /// Each lane's charge and its derivative along each node column its
    /// stamp program has, as code that leaves both on the stack.
    derivatives: Vec<BTreeMap<usize, Vec<Instruction>>>,
    /// Direct aliases only need their loads removed in the stamps.
    aliases: BTreeSet<usize>,
    /// A reported rate still runs in the assignment pass. These equations
    /// therefore need their independent conduction terms from the CFG.
    conduction: BTreeMap<usize, Conduction>,
}

struct Conduction {
    value: Vec<Instruction>,
    columns: BTreeMap<usize, Vec<Instruction>>,
}

/// If each reported rate is assigned directly to its own scalar, its
/// conduction value and every partial derivative are zero. Keep the
/// original bytecode of the surrounding equation: e.g. EKV's substrate
/// current also reads retained state, which is not a pure charge input.
/// More general expressions use the independent CFG projection below.
fn direct_rate_aliases(
    model: &CompiledModel,
    observed: &BTreeSet<usize>,
) -> Option<BTreeSet<usize>> {
    use crate::codegen::AssignmentStep;
    use crate::codegen::assignment_liveness::{
        AssignmentEffects, assignment_step_is_live, mark_program_variable_reads,
        propagate_live_assignment_slots,
    };

    let mut aliases = BTreeSet::new();
    let mut sites = BTreeSet::new();
    let mut other_uses = vec![false; model.num_variables];
    let rate = |op: &Instruction| match *op {
        Instruction::DdtState(slot) | Instruction::DdtDerivativeState(slot)
            if observed.contains(&slot) =>
        {
            Some(slot)
        }
        _ => None,
    };
    // A saved copy or a task reading a rate does not change its equation.
    let mut live = vec![false; model.num_variables];
    for stamp in &model.stamp_programs {
        let programs = std::iter::once(&stamp.value_program)
            .chain(stamp.jacobian_programs.iter().map(|entry| &entry.program));
        for program in programs {
            mark_program_variable_reads(program, &mut live);
            if program.instructions.iter().any(|op| {
                rate(op).is_some()
                    || matches!(
                        op,
                        Instruction::PushVariableDyn { .. }
                            | Instruction::PushDiscreteVariableDyn { .. }
                            | Instruction::PushPackedVariableDyn { .. }
                    )
            }) {
                return None;
            }
        }
    }
    let effects = AssignmentEffects::SkipTasks;
    propagate_live_assignment_slots(&model.assignment_steps, &mut live, effects);
    for step in &model.assignment_steps {
        if !assignment_step_is_live(step, &live, effects) {
            continue;
        }
        let AssignmentStep::Assign(assignment) = step else {
            return None;
        };
        mark_program_variable_reads(&assignment.program, &mut other_uses);
        let code = &assignment.program.instructions;
        let index = assignment.var_index;
        if !code.iter().any(|op| rate(op).is_some()) {
            other_uses[index] = true;
            continue;
        }
        if code.iter().any(|op| {
            matches!(
                op,
                Instruction::Jump(_) | Instruction::JumpIfFalse(_) | Instruction::JumpBack(_)
            )
        }) {
            return None;
        }
        sites.insert(rate(code.last()?)?);
        aliases.insert(index);
    }
    (&sites == observed && aliases.iter().all(|&index| !other_uses[index])).then_some(aliases)
}

impl RowChargePlan {
    /// Independent entry for testing the fallback after executable lowering refuses.
    #[cfg(all(test, feature = "native"))]
    pub(crate) fn build(
        model: &CompiledModel,
        artifact: &CanonicalIrArtifact,
        carried: &[ExprId],
    ) -> Option<(Self, RowIntegrationCode)> {
        let cfg = CfgModel::from_hir_with_observations(&artifact.hir, &artifact.mir).ok()?;
        let layout = CanonicalStateLayout::from_hir(&artifact.hir);
        Self::from_observed_graph(model, artifact, &cfg, &layout, carried)
    }

    /// The plan for `model`, and the code its bytecode takes, or `None`
    /// where its rows cannot integrate their charges (see the module
    /// documentation). `carried` are the sites harmonic balance carries,
    /// reading a coefficient that routes a charge as fixed.
    pub(crate) fn from_observed_graph(
        model: &CompiledModel,
        artifact: &CanonicalIrArtifact,
        cfg: &CfgModel,
        layout: &CanonicalStateLayout,
        carried: &[ExprId],
    ) -> Option<(Self, RowIntegrationCode)> {
        use crate::canonical_ir::cfg::{CfgDdxAxis, CfgInstruction, CfgValueType};
        use crate::canonical_ir::charge;
        use crate::canonical_ir::state::{CanonicalStateFamily, CanonicalStateOperator};

        crate::canonical_compat::validate_canonical_artifact_identity_for_model(model, artifact)
            .ok()?;
        if cfg.residuals.len() != model.stamp_programs.len()
            || cfg.observation_roots.len() != artifact.hir.variables.len()
        {
            return None;
        }
        let charge::DerivativeHistories { held, observed } =
            charge::per_site_derivative_operators(artifact, cfg, carried, &cfg.observation_roots)?;
        let integrated: BTreeSet<ExprId> = cfg
            .function
            .values
            .iter()
            .filter_map(|value| match value.kind {
                CfgValueKind::Ddt { operator, .. } if !held.contains(&operator) => Some(operator),
                _ => None,
            })
            .collect();
        if integrated.is_empty() {
            return None;
        }
        let operands: Vec<ValueId> = cfg
            .function
            .values
            .iter()
            .filter_map(|value| match value.kind {
                CfgValueKind::Ddt { operator, input } if integrated.contains(&operator) => {
                    Some(input)
                }
                _ => None,
            })
            .collect();
        let first_operator = artifact.hir.expressions.len();
        // The original graph still feeds harmonic balance and the OneStep
        // proof. Only a candidate with integrable sites needs a private copy.
        let mut function = cfg.function.clone();
        let mut residuals = cfg.residuals.clone();
        let recovered = charge::row_charges_holding(&mut function, &residuals, &held)?;
        let hir = &artifact.hir;
        let slot = |&operator: &ExprId| {
            let site = layout.site(hir.executed_correspondence.executed(operator)?)?;
            (site.kind == CanonicalStateOperator::Ddt).then_some(site.slot as usize)
        };
        let moved_slots = integrated
            .difference(&observed)
            .map(slot)
            .collect::<Option<BTreeSet<_>>>()?;
        let observed_slots = observed.iter().map(slot).collect::<Option<BTreeSet<_>>>()?;
        let aliases = if observed.is_empty() {
            BTreeSet::new()
        } else {
            direct_rate_aliases(model, &observed_slots).unwrap_or_default()
        };
        let projected = if observed.is_empty() || !aliases.is_empty() {
            Vec::new()
        } else {
            charge::project_conduction(&mut function, &mut residuals, &held, &observed)
        };

        let mut charges: Vec<ValueId> = Vec::new();
        let mut programs: Vec<usize> = Vec::new();
        let mut rows: BTreeMap<usize, Vec<(usize, f64)>> = BTreeMap::new();
        for (program, (stamp, charge)) in model.stamp_programs.iter().zip(&recovered).enumerate() {
            let Some(charge) = *charge else {
                continue;
            };
            if stamp.branch_ordinal.is_some() || stamp.indirect {
                return None;
            }
            let term = charges.len();
            charges.push(charge);
            programs.push(program);
            for location in &stamp.stamp_locations {
                let node = match location.row {
                    StampIndex::Terminal(terminal) => terminal,
                    StampIndex::Internal(internal) => model.num_terminals + internal,
                    StampIndex::Ground => continue,
                    StampIndex::Branch(_) => return None,
                };
                // A current contribution leaves its positive node: the
                // row's charge takes the contribution's with its stamp's sign.
                rows.entry(node).or_default().push((term, location.sign));
            }
        }
        if rows.is_empty() {
            return None;
        }

        let watched: Vec<ValueId> = charges.iter().chain(&operands).copied().collect();
        let (routing, watched) =
            crate::canonical_ir::cfg_opt::prune_to_outputs(&function, &watched);
        let (routed_charges, routed_operands) = watched.split_at(charges.len());
        if !routes_by_bias(&routing, routed_charges, routed_operands) {
            return None;
        }

        // Append conduction only for equations sharing a reported rate.
        // All other stamps keep the bytecode already generated for them.
        let mut terms = charges;
        terms.extend(projected.iter().map(|&program| residuals[program]));
        let (mut slice, slice_charges) =
            crate::canonical_ir::cfg_opt::prune_to_outputs(&function, &terms);
        let pure = slice.values.iter().all(|value| match value.kind {
            CfgValueKind::Parameter(parameter) => model
                .parameters
                .get(usize::from(parameter))
                .is_some_and(|parameter| !parameter.is_array),
            ref kind => pure_leaf_or_operation(kind),
        });
        if !pure {
            return None;
        }

        // Each lane's charge, and its derivative along each node it moves
        // with. A charge that moves with a node its contribution has no
        // column for would leave that capacitance unstamped.
        let exit = slice
            .blocks
            .iter()
            .position(|block| matches!(block.terminator, CfgTerminator::Return))?;
        let mut readouts: Vec<BTreeMap<usize, ValueId>> = Vec::with_capacity(programs.len());
        for (&program, &charge) in programs.iter().chain(&projected).zip(&slice_charges) {
            let columns: BTreeSet<usize> = model.stamp_programs[program]
                .jacobian_programs
                .iter()
                .filter_map(|entry| match entry.col_axis {
                    ColumnAxis::Node(node) => Some(node),
                    ColumnAxis::Branch(_) => None,
                })
                .collect();
            let moving = nodes_moving(&slice, charge);
            if !moving.is_subset(&columns) {
                return None;
            }
            let lane = moving
                .into_iter()
                .map(|node| {
                    let readout = charge::push_value(
                        &mut slice,
                        CfgValueType::Real,
                        CfgValueKind::Ddx {
                            value: charge,
                            axis: CfgDdxAxis::Potential {
                                pos_node: Some(node.into()),
                                neg_node: None,
                            },
                        },
                    );
                    slice.blocks[exit]
                        .instructions
                        .push(CfgInstruction { result: readout });
                    (node, readout)
                })
                .collect();
            readouts.push(lane);
        }
        let differentiated = crate::canonical_ir::ad::resolve_ddx_readbacks(&slice).ok()?;
        let mut code_charges = Vec::with_capacity(programs.len());
        let mut code_derivatives = Vec::with_capacity(programs.len());
        let mut conduction = BTreeMap::new();
        for (index, (&charge, readouts)) in slice_charges.iter().zip(&readouts).enumerate() {
            let value = lower(&differentiated, &[charge])?;
            let static_term = index >= programs.len();
            let derivatives = readouts
                .iter()
                .map(|(&node, &readout)| {
                    let outputs = [charge, readout];
                    Some((
                        node,
                        lower(&differentiated, &outputs[usize::from(static_term)..])?,
                    ))
                })
                .collect::<Option<BTreeMap<usize, Vec<Instruction>>>>()?;
            if static_term {
                conduction.insert(
                    projected[index - programs.len()],
                    Conduction {
                        value,
                        columns: derivatives,
                    },
                );
            } else {
                code_charges.push(value);
                code_derivatives.push(derivatives);
            }
        }

        let plan = Self {
            held,
            observed,
            observed_slots,
            programs,
            rows: rows.into_values().collect(),
            first_slot: layout.family_len(CanonicalStateFamily::Integration),
            first_operator,
        };
        let code = RowIntegrationCode {
            moved_slots,
            charges: code_charges,
            derivatives: code_derivatives,
            aliases,
            conduction,
        };
        Some((plan, code))
    }

    /// How many contributions integrate their own charge.
    pub(crate) fn lane_count(&self) -> usize {
        self.programs.len()
    }

    /// The `ddt` operators that keep their own history.
    #[cfg(any(feature = "native", feature = "wasm-jit"))]
    pub(crate) fn held(&self) -> &BTreeSet<ExprId> {
        &self.held
    }

    #[cfg(any(feature = "native", feature = "wasm-jit"))]
    pub(crate) fn observed(&self) -> &BTreeSet<ExprId> {
        &self.observed
    }

    pub(crate) fn observation_only(&self, slot: usize) -> bool {
        self.observed_slots.contains(&slot)
    }

    /// The stamp program each lane integrates the charge of.
    #[cfg(any(feature = "native", feature = "wasm-jit"))]
    pub(crate) fn programs(&self) -> &[usize] {
        &self.programs
    }

    /// The canonical operator of lane `lane`'s `ddt`.
    #[cfg(any(feature = "native", feature = "wasm-jit"))]
    pub(crate) fn lane_operator(&self, lane: usize) -> ExprId {
        ExprId::from(self.first_operator + lane)
    }

    /// The integration record of lane `lane`.
    pub(crate) fn lane_slot(&self, lane: usize) -> usize {
        self.first_slot + lane
    }

    /// Each row's lanes, with the sign each lane's charge has on the row.
    pub(crate) fn rows(&self) -> impl ExactSizeIterator<Item = &[(usize, f64)]> + '_ {
        self.rows.iter().map(Vec::as_slice)
    }

    /// Put the rewrite into `model`'s bytecode: each moved site adds nothing
    /// where it is written, and each lane's contribution adds the `ddt` of
    /// its charge to its value and that `ddt`'s derivative to each of its
    /// node columns.
    ///
    /// The lanes' records follow every integration record the model's
    /// programs address and every one its layout numbers.
    pub(crate) fn integrate_into(&mut self, model: &mut CompiledModel, code: RowIntegrationCode) {
        use crate::canonical_ir::state::{CanonicalStateFamily, CanonicalStateOperator};

        let RowIntegrationCode {
            moved_slots,
            charges,
            derivatives,
            aliases,
            conduction,
        } = code;
        let mut first_slot = self.first_slot;
        crate::codegen::state_renumbering::for_each_program_mut(model, &mut |program| {
            for instruction in &program.instructions {
                for operator in CanonicalStateOperator::ALL {
                    if operator.family() == CanonicalStateFamily::Integration
                        && let Some(slot) = operator.bytecode_slot(instruction)
                    {
                        first_slot = first_slot.max(slot + 1);
                    }
                }
            }
        });
        self.first_slot = first_slot;
        if !aliases.is_empty() {
            for &index in &self.programs {
                let stamp = &mut model.stamp_programs[index];
                let programs = std::iter::once(&mut stamp.value_program).chain(
                    stamp
                        .jacobian_programs
                        .iter_mut()
                        .map(|entry| &mut entry.program),
                );
                for program in programs {
                    for op in &mut program.instructions {
                        if matches!(op, Instruction::PushVariable(index) if aliases.contains(index))
                        {
                            *op = Instruction::PushConst(0.0);
                        }
                    }
                }
            }
        }
        for (program, Conduction { value, columns }) in conduction {
            let stamp = &mut model.stamp_programs[program];
            stamp.value_program.instructions = value;
            for entry in &mut stamp.jacobian_programs {
                if let ColumnAxis::Node(node) = entry.col_axis {
                    entry.program.instructions = columns
                        .get(&node)
                        .cloned()
                        .unwrap_or_else(|| vec![Instruction::PushConst(0.0)]);
                }
            }
        }
        crate::codegen::state_renumbering::for_each_program_mut(model, &mut |program| {
            for instruction in &mut program.instructions {
                match *instruction {
                    Instruction::DdtState(slot) if moved_slots.contains(&slot) => {
                        *instruction = Instruction::RowIntegratedDdt;
                    }
                    Instruction::DdtDerivativeState(slot) if moved_slots.contains(&slot) => {
                        *instruction = Instruction::RowIntegratedDdtDerivative;
                    }
                    _ => {}
                }
            }
        });
        for (lane, ((&program, charge), derivatives)) in self
            .programs
            .iter()
            .zip(charges)
            .zip(derivatives)
            .enumerate()
        {
            let slot = self.lane_slot(lane);
            let stamp = &mut model.stamp_programs[program];
            let value = &mut stamp.value_program.instructions;
            value.extend(charge);
            value.extend([Instruction::DdtState(slot), Instruction::Add]);
            for entry in &mut stamp.jacobian_programs {
                let ColumnAxis::Node(node) = entry.col_axis else {
                    continue;
                };
                if let Some(derivative) = derivatives.get(&node) {
                    let program = &mut entry.program.instructions;
                    program.extend(derivative.iter().cloned());
                    program.extend([Instruction::DdtDerivativeState(slot), Instruction::Add]);
                }
            }
        }
    }
}

/// The nodes `value` of `function` moves with: those its arithmetic reads
/// along a path a derivative follows. A condition, a comparison, a rounding
/// or an integer operation only chooses or steps, so its derivative is zero
/// and the nodes it reads do not move the value.
fn nodes_moving(function: &CfgFunction, value: ValueId) -> BTreeSet<usize> {
    use crate::canonical_ir::{CfgBinaryOp, CfgUnaryOp};

    let mut incoming: HashMap<ValueId, Vec<ValueId>> = HashMap::new();
    for block in &function.blocks {
        let edges = match &block.terminator {
            CfgTerminator::Jump { target, args } => vec![(*target, args)],
            CfgTerminator::Branch {
                then_target,
                then_args,
                else_target,
                else_args,
                ..
            } => vec![(*then_target, then_args), (*else_target, else_args)],
            _ => Vec::new(),
        };
        for (target, args) in edges {
            for (parameter, argument) in function.block(target).params.iter().zip(args) {
                incoming.entry(*parameter).or_default().push(*argument);
            }
        }
    }
    let mut nodes = BTreeSet::new();
    let mut seen = HashSet::new();
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        if !seen.insert(value) {
            continue;
        }
        match &function.value(value).kind {
            CfgValueKind::NodePotential(node) => {
                nodes.insert(usize::from(*node));
            }
            CfgValueKind::BlockParameter => {
                pending.extend(incoming.get(&value).into_iter().flatten().copied());
            }
            CfgValueKind::Select {
                then_value,
                else_value,
                ..
            } => pending.extend([*then_value, *else_value]),
            CfgValueKind::Binary { op, .. }
                if matches!(
                    op,
                    CfgBinaryOp::Eq
                        | CfgBinaryOp::Ne
                        | CfgBinaryOp::Lt
                        | CfgBinaryOp::Le
                        | CfgBinaryOp::Gt
                        | CfgBinaryOp::Ge
                        | CfgBinaryOp::And
                        | CfgBinaryOp::Or
                ) => {}
            CfgValueKind::Unary { op, .. }
                if matches!(
                    op,
                    CfgUnaryOp::Not
                        | CfgUnaryOp::Floor
                        | CfgUnaryOp::Ceil
                        | CfgUnaryOp::FreezeDerivative
                ) => {}
            kind @ (CfgValueKind::Unary { .. }
            | CfgValueKind::Binary { .. }
            | CfgValueKind::SumProductsDiv { .. }) => pending.extend(kind.operands()),
            // Constants, parameters, the temperature and integer arithmetic.
            _ => {}
        }
    }
    nodes
}

/// The code computing `outputs` of `function`, pruned to them.
fn lower(function: &CfgFunction, outputs: &[ValueId]) -> Option<Vec<Instruction>> {
    let (function, outputs) = crate::canonical_ir::cfg_opt::prune_to_outputs(function, outputs);
    crate::codegen::cfg_bytecode::lower_pure_cfg(&function, &outputs)
}

/// Whether a row's charge reaches the `ddt` operands `operands` through a
/// guard or a weight that moves with bias, in `function`, which computes the
/// row charges `charges`.
///
/// EKV 2.6 contributes `ddt(QD)` to the drain or to the source by `Mode`;
/// EKV3 weights `ddt(QD)` and `ddt(QS)` on one row by its `d_gt_s` and
/// `s_gt_d`. Across a step that changes such a choice, a site's own history
/// carries one row's charge into another's current, and only the row's
/// history is right. Where every site lands on the same rows with the same
/// weights at every point (guards and weights fixed once the temperature is),
/// the companion is linear in the charge, so each site's own history already
/// integrates exactly its share of each row's.
///
/// Each operand reads here as a constant, so what is left of a charge's class
/// is its guards' and its weights'. A merge takes the class of the conditions
/// that chose its argument.
fn routes_by_bias(function: &CfgFunction, charges: &[ValueId], operands: &[ValueId]) -> bool {
    use crate::canonical_ir::cfg::is_leaf_kind;
    use crate::canonical_ir::schedule::{InvalidationClass, schedule};

    let schedule = schedule(function);
    let fixed = schedule.value_classes(function, &[]);
    // Each block parameter's incoming arguments, and the class of the
    // conditions under which each block is entered by each of its edges.
    let mut incoming: HashMap<ValueId, Vec<ValueId>> = HashMap::new();
    let mut entered = vec![InvalidationClass::Model; function.blocks.len()];
    for block in &function.blocks {
        let guard = schedule.blocks[usize::from(block.id)];
        let (edges, guard) = match &block.terminator {
            CfgTerminator::Jump { target, args } => (vec![(*target, args)], guard),
            CfgTerminator::Branch {
                condition,
                then_target,
                then_args,
                else_target,
                else_args,
            } => (
                vec![(*then_target, then_args), (*else_target, else_args)],
                guard.max(schedule.values[usize::from(*condition)]),
            ),
            _ => continue,
        };
        for (target, args) in edges {
            let entry = &mut entered[usize::from(target)];
            *entry = (*entry).max(guard);
            for (parameter, argument) in function.block(target).params.iter().zip(args) {
                incoming.entry(*parameter).or_default().push(*argument);
            }
        }
    }
    let owner: HashMap<ValueId, usize> = function
        .blocks
        .iter()
        .flat_map(|block| {
            block
                .params
                .iter()
                .map(move |parameter| (*parameter, usize::from(block.id)))
        })
        .collect();
    let operands: HashSet<ValueId> = operands.iter().copied().collect();
    let mut classes: Vec<InvalidationClass> = function
        .values
        .iter()
        .map(|value| {
            if !operands.contains(&value.id)
                && !matches!(value.kind, CfgValueKind::BlockParameter)
                && is_leaf_kind(&value.kind)
            {
                fixed[usize::from(value.id)]
            } else {
                InvalidationClass::Model
            }
        })
        .collect();
    loop {
        let mut changed = false;
        for value in &function.values {
            let index = usize::from(value.id);
            if operands.contains(&value.id) {
                continue;
            }
            let (mut class, reads) = match value.kind {
                CfgValueKind::BlockParameter => {
                    let arguments = incoming.get(&value.id).cloned().unwrap_or_default();
                    // A merge every edge passes the same value holds that
                    // value whichever edge was taken.
                    let chosen = arguments.windows(2).any(|pair| pair[0] != pair[1]);
                    let guard = if chosen {
                        owner
                            .get(&value.id)
                            .map_or(InvalidationClass::Newton, |&block| entered[block])
                    } else {
                        InvalidationClass::Model
                    };
                    (classes[index].max(guard), arguments)
                }
                ref kind if is_leaf_kind(kind) => continue,
                ref kind => (classes[index], kind.operands()),
            };
            for read in reads {
                class = class.max(classes[usize::from(read)]);
            }
            if classes[index] != class {
                classes[index] = class;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    charges
        .iter()
        .any(|charge| classes[usize::from(*charge)] > InvalidationClass::Temperature)
}

/// A value a row charge may hold: a constant, a parameter, a node potential,
/// the temperature, or arithmetic and selection over those.
fn pure_leaf_or_operation(kind: &CfgValueKind) -> bool {
    matches!(
        kind,
        CfgValueKind::RealConstant(_)
            | CfgValueKind::BooleanConstant(_)
            | CfgValueKind::IntegerConstant(_)
            | CfgValueKind::BlockParameter
            | CfgValueKind::ParameterGiven(_)
            | CfgValueKind::PortConnected(_)
            | CfgValueKind::Temperature
            | CfgValueKind::ThermalVoltage
            | CfgValueKind::ThermalVoltagePerKelvin
            | CfgValueKind::Multiplicity
            | CfgValueKind::NodePotential(_)
            | CfgValueKind::Unary { .. }
            | CfgValueKind::Binary { .. }
            | CfgValueKind::SumProductsDiv { .. }
            | CfgValueKind::Select { .. }
            | CfgValueKind::IntegerArithmetic { .. }
            | CfgValueKind::IntegerBitwise { .. }
            | CfgValueKind::IntegerBitwiseNot { .. }
    )
}
