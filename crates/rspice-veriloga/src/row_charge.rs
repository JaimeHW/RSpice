//! The contribution charges a runtime Verilog-A model's transient integrates.
//!
//! ngspice integrates an OSDI device's reactive residual per equation row:
//! the history, the companion current and the truncation error are each
//! row's, whichever `ddt` carried which part of its charge, and a generated
//! model does the same (`per_site_derivative_operators`). Xyce's Verilog-A
//! backend puts `c·q` into the charge vector for `c·ddt(q)`, so a coefficient
//! that switches across a step moves the charge, not only its rate. A
//! runtime model's residual programs stay as compiled. Each `ddt` site whose
//! charge is integrated here keeps an accepted history of zero
//! (`pinned_slots`), so it evaluates to `a0·q` and its contribution holds
//! `a0·Q` of the charge `Q` the contribution carries. The device keeps each
//! contribution's charge in a state lane of its own after the model's,
//! publishes it as a candidate at every evaluation a `ddt` publishes one, and
//! adds the history half of the charge's companion to the contribution's
//! value, so every reader of that value, the load's right-hand side among
//! them, sees the integrated current. A row's charge is the signed sum of the
//! charges landing on it, and the companion is linear in the charge, so the
//! rows integrate their summed charges. Acceptance, rejection, checkpoints
//! and the operating point's promotion treat each lane as they treat a
//! site's; the truncation walk reads each row's sum of them.
//!
//! The charges are read off the canonical body. Only a body whose row
//! charges are pure functions of the parameters, the node potentials and
//! the temperature qualifies: their value then needs no state of the
//! instance's, and an evaluation of the canonical body at the solution the
//! residual programs saw reproduces the charge they differentiated. A model
//! whose row charge reads anything else, or puts a charge on a branch
//! unknown's row, keeps every site's own history, as it did before.
//!
//! A plan is made only for a model that routes a charge by bias (see
//! [`routes_by_bias`]): elsewhere each site's own history already integrates
//! its share of every row's charge, and a plan would add an evaluation of the
//! canonical body per accepted point for nothing.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::canonical_ir::cfg::{CfgFunction, CfgTerminator, CfgValueKind};
use crate::canonical_ir::{CanonicalIrArtifact, CfgModel, ExprId, ValueId};
use crate::codegen::{CompiledModel, StampIndex};
use crate::vm::VmContext;

#[cfg(all(test, feature = "native"))]
thread_local! {
    /// How many times this thread interpreted a plan's charges.
    static INTERPRETED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times this thread has interpreted a plan's charges: the count a
/// compiled route must leave where it found it.
#[cfg(all(test, feature = "native"))]
pub(crate) fn interpreted_evaluations() -> usize {
    INTERPRETED.with(std::cell::Cell::get)
}

/// Which contributions of a runtime model integrate their charge, and how
/// to read each one's charge off an evaluation's inputs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RowChargePlan {
    /// The canonical body sliced to the charges.
    function: CfgFunction,
    /// Each integrating contribution's charge, a value of `function`.
    charges: Vec<ValueId>,
    /// The stamp program of each entry of `charges`.
    programs: Vec<usize>,
    /// Each row's charges, terminals then internal nodes in model order: an
    /// index into `charges` with its sign on the row.
    rows: Vec<Vec<(usize, f64)>>,
    /// The `ddt` state slots whose charge the contributions integrate.
    pinned_slots: Vec<usize>,
    /// Canonical node count: terminals, then internal nodes.
    node_count: usize,
}

impl RowChargePlan {
    /// The plan for `model`, or `None` where its rows cannot integrate
    /// their charges (see the module documentation).
    /// `carried` are the sites harmonic balance carries, reading a
    /// coefficient that routes a charge as fixed.
    pub(crate) fn build(
        model: &CompiledModel,
        artifact: &CanonicalIrArtifact,
        carried: &[ExprId],
    ) -> Option<Self> {
        use crate::canonical_ir::charge;

        crate::canonical_compat::validate_canonical_artifact_identity_for_model(model, artifact)
            .ok()?;
        let mut cfg = CfgModel::from_hir_with_observations(&artifact.hir, &artifact.mir).ok()?;
        if cfg.residuals.len() != model.stamp_programs.len()
            || cfg.observation_roots.len() != artifact.hir.variables.len()
        {
            return None;
        }
        let readbacks: Vec<ValueId> = charge::reported_variables(artifact)
            .into_iter()
            .map(|index| cfg.observation_roots[index])
            .collect();
        let held = charge::per_site_derivative_operators(artifact, &cfg, carried, &readbacks)?;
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
        let residuals = cfg.residuals.clone();
        let recovered = charge::row_charges_holding(&mut cfg.function, &residuals, &held)?;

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

        let cfg_charges = charges;
        let (function, charges) =
            crate::canonical_ir::cfg_opt::prune_to_outputs(&cfg.function, &cfg_charges);
        let pure = function.values.iter().all(|value| match value.kind {
            CfgValueKind::Parameter(parameter) => model
                .parameters
                .get(usize::from(parameter))
                .is_some_and(|parameter| !parameter.is_array),
            ref kind => pure_leaf_or_operation(kind),
        });
        if !pure {
            return None;
        }
        let watched: Vec<ValueId> = cfg_charges.iter().chain(&operands).copied().collect();
        let (routing, watched) =
            crate::canonical_ir::cfg_opt::prune_to_outputs(&cfg.function, &watched);
        let (routed_charges, routed_operands) = watched.split_at(cfg_charges.len());
        if !routes_by_bias(&routing, routed_charges, routed_operands) {
            return None;
        }

        let hir = &artifact.hir;
        let layout = crate::canonical_ir::state::CanonicalStateLayout::from_hir(hir);
        let mut pinned_slots = integrated
            .into_iter()
            .map(|operator| {
                let site = layout.site(hir.executed_correspondence.executed(operator)?)?;
                (site.kind == crate::canonical_ir::state::CanonicalStateOperator::Ddt)
                    .then_some(site.slot as usize)
            })
            .collect::<Option<Vec<usize>>>()?;
        pinned_slots.sort_unstable();
        pinned_slots.dedup();

        Some(Self {
            function,
            charges,
            programs,
            rows: rows.into_values().collect(),
            pinned_slots,
            node_count: artifact.mir.nodes.len(),
        })
    }

    /// How many contributions integrate a charge: one state lane each.
    pub(crate) fn lane_count(&self) -> usize {
        self.charges.len()
    }

    /// The canonical body sliced to the charges, which a compiled backend
    /// lowers once with the model to evaluate them.
    #[cfg_attr(not(any(feature = "native", feature = "wasm-jit")), allow(dead_code))]
    pub(crate) fn function(&self) -> &CfgFunction {
        &self.function
    }

    /// Each lane's charge, a value of [`Self::function`].
    #[cfg_attr(not(any(feature = "native", feature = "wasm-jit")), allow(dead_code))]
    pub(crate) fn charges(&self) -> &[ValueId] {
        &self.charges
    }

    /// The stamp program each lane's charge belongs to.
    pub(crate) fn programs(&self) -> &[usize] {
        &self.programs
    }

    /// Each row's lanes, with the sign each lane's charge has on the row.
    pub(crate) fn rows(&self) -> impl Iterator<Item = &[(usize, f64)]> + '_ {
        self.rows.iter().map(Vec::as_slice)
    }

    /// The `ddt` slots whose own history stays zero.
    pub(crate) fn pinned_slots(&self) -> &[usize] {
        &self.pinned_slots
    }

    /// The node potentials of the point `context` holds, terminals first,
    /// into `out`: what a contribution's charge reads of the solution.
    pub(crate) fn node_potentials(
        &self,
        context: &VmContext,
        terminals: usize,
        out: &mut Vec<f64>,
    ) {
        out.clear();
        out.extend((0..self.node_count).map(|node| {
            if node < terminals {
                context.voltages.get(node).copied().unwrap_or(0.0)
            } else {
                context
                    .internal_voltages
                    .get(node - terminals)
                    .copied()
                    .unwrap_or(0.0)
            }
        }));
    }

    /// Each lane's charge at `node_potentials` (see
    /// [`Self::node_potentials`]) with the parameters and temperature
    /// `context` holds, into `out`, by the canonical interpreter: the
    /// interpreter backend's route. A compiled backend evaluates the same
    /// function as the code it compiled with the model, and builds without
    /// this outside its tests.
    #[cfg(any(
        test,
        not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))
    ))]
    pub(crate) fn evaluate(
        &self,
        context: &VmContext,
        node_potentials: &[f64],
        out: &mut Vec<f64>,
    ) -> Result<(), crate::vm::VmError> {
        use crate::canonical_ir::cfg_eval::{self, CfgEvalInputs};
        use crate::vm::VmError;

        #[cfg(all(test, feature = "native"))]
        INTERPRETED.with(|count| count.set(count.get() + 1));
        let inputs = CfgEvalInputs {
            parameters: context.parameters.clone(),
            parameter_given: context
                .param_given
                .iter()
                .map(|given| *given != 0)
                .collect(),
            port_connected: context
                .port_connected
                .iter()
                .map(|connected| *connected != 0)
                .collect(),
            event_state: Vec::new(),
            node_potentials: node_potentials.to_vec(),
            branch_flows: Vec::new(),
            branch_unknown_flows: Vec::new(),
            temperature: context.temperature,
            thermal_voltage: context.vt(),
            multiplicity: context.multiplicity,
            time: context.time,
            analyses: HashSet::new(),
            simparams: Default::default(),
            ddt: 0.0,
            ddt_scale: 0.0,
            idt: 0.0,
            idt_scale: 0.0,
            integral_derivatives: Default::default(),
            event_controls: Default::default(),
            staged: Vec::new(),
        };
        let snapshot = cfg_eval::evaluate(&self.function, &inputs).map_err(|error| {
            VmError::InvalidNumericResult(format!("row charge evaluation failed: {error}"))
        })?;
        out.clear();
        for &charge in &self.charges {
            out.push(snapshot.value(charge).ok_or_else(|| {
                VmError::InvalidNumericResult(format!("row charge {charge} has no value"))
            })?);
        }
        Ok(())
    }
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
