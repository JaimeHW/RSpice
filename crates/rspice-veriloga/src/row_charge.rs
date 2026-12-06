//! The row charges a runtime Verilog-A model's transient integrates.
//!
//! ngspice integrates an OSDI device's reactive residual per equation row:
//! the history, the companion current and the truncation error are each
//! row's, whichever `ddt` carried which part of its charge, and a generated
//! model does the same (`per_site_derivative_operators`). A runtime model's
//! residual programs stay as compiled. Each `ddt` site whose charge a row
//! integrates keeps an accepted history of zero (`pinned_slots`), so it
//! evaluates to `a0·q` and its contribution holds `a0·Q` of the charge `Q`
//! it puts on each of its rows. The device keeps each row's charge in a
//! state lane of its own after the model's, publishes it as a candidate at
//! every evaluation a `ddt` publishes one, and adds the history half of the
//! row's companion to the row; acceptance, rejection, checkpoints, the
//! operating point's promotion and the truncation walk treat the lane as
//! they treat a site's.
//!
//! The charges are read off the canonical body. Only a body whose row
//! charges are pure functions of the parameters, the node potentials and
//! the temperature qualifies: their value then needs no state of the
//! instance's, and an evaluation of the canonical body at the solution the
//! residual programs saw reproduces the charge they differentiated. A model
//! whose row charge reads anything else, or puts a charge on a branch
//! unknown's row, keeps every site's own history, as it did before.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::canonical_ir::cfg::{CfgFunction, CfgValueKind};
use crate::canonical_ir::cfg_eval::{self, CfgEvalInputs};
use crate::canonical_ir::{CanonicalIrArtifact, CfgModel, ExprId, ValueId};
use crate::codegen::{CompiledModel, StampIndex};
use crate::vm::{VmContext, VmError};

/// Which rows of a runtime model integrate their summed charge, and how to
/// read each one's charge off an evaluation's inputs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RowChargePlan {
    /// The canonical body sliced to the charges.
    function: CfgFunction,
    /// Each stamp program's charge on its rows, a value of `function`.
    charges: Vec<ValueId>,
    /// The rows, terminals then internal nodes in model order.
    rows: Vec<RowCharge>,
    /// The `ddt` state slots whose charge the rows integrate.
    pinned_slots: Vec<usize>,
    /// Canonical node count: terminals, then internal nodes.
    node_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RowCharge {
    /// Unified node index: a terminal, or `terminals + internal`.
    node: usize,
    /// Each charge landing on the row, as an index into
    /// [`RowChargePlan::charges`], with its sign there.
    terms: Vec<(usize, f64)>,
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
        let residuals = cfg.residuals.clone();
        let recovered = charge::row_charges_holding(&mut cfg.function, &residuals, &held)?;

        let mut charges: Vec<ValueId> = Vec::new();
        let mut rows: BTreeMap<usize, Vec<(usize, f64)>> = BTreeMap::new();
        for (stamp, charge) in model.stamp_programs.iter().zip(&recovered) {
            let Some(charge) = *charge else {
                continue;
            };
            if stamp.branch_ordinal.is_some() || stamp.indirect {
                return None;
            }
            let term = charges.len();
            charges.push(charge);
            for location in &stamp.stamp_locations {
                let node = match location.row {
                    StampIndex::Terminal(terminal) => terminal,
                    StampIndex::Internal(internal) => model.num_terminals + internal,
                    StampIndex::Ground => continue,
                    StampIndex::Branch(_) => return None,
                };
                // A current contribution leaves its positive node, whose
                // right-hand side takes the negated equivalent source.
                rows.entry(node).or_default().push((term, -location.sign));
            }
        }
        if rows.is_empty() {
            return None;
        }

        let (function, charges) =
            crate::canonical_ir::cfg_opt::prune_to_outputs(&cfg.function, &charges);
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
            rows: rows
                .into_iter()
                .map(|(node, terms)| RowCharge { node, terms })
                .collect(),
            pinned_slots,
            node_count: artifact.mir.nodes.len(),
        })
    }

    /// How many rows integrate a charge.
    pub(crate) fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Each row's unified node index.
    pub(crate) fn row_nodes(&self) -> impl Iterator<Item = usize> + '_ {
        self.rows.iter().map(|row| row.node)
    }

    /// The `ddt` slots whose own history stays zero.
    pub(crate) fn pinned_slots(&self) -> &[usize] {
        &self.pinned_slots
    }

    /// The node potentials of the point `context` holds, terminals first,
    /// into `out`: what a row charge reads of the solution.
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

    /// Each row's charge at `node_potentials` (see [`Self::node_potentials`])
    /// with the parameters and temperature `context` holds, into `out`.
    pub(crate) fn evaluate(
        &self,
        context: &VmContext,
        node_potentials: &[f64],
        out: &mut Vec<f64>,
    ) -> Result<(), VmError> {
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
        let charges = self
            .charges
            .iter()
            .map(|&charge| {
                snapshot.value(charge).ok_or_else(|| {
                    VmError::InvalidNumericResult(format!("row charge {charge} has no value"))
                })
            })
            .collect::<Result<Vec<f64>, VmError>>()?;
        out.clear();
        out.extend(self.rows.iter().map(|row| {
            row.terms
                .iter()
                .map(|&(term, sign)| sign * charges[term])
                .sum::<f64>()
        }));
        Ok(())
    }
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
