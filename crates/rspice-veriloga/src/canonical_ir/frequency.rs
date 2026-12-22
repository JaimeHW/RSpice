//! Frequency coefficients of an already differentiated analog CFG.
//!
//! Primal values are held at the operating point. The derivative graph is a
//! polynomial in the two integration multipliers, D and I. Keeping its real
//! coefficients in the original blocks preserves branches and loop-carried
//! tangents, and lets the ordinary optimizer share their arithmetic with the
//! transient Jacobian. A frequency sweep only substitutes D = jω, I = 1/jω;
//! it neither repeats the primal body nor touches operator histories.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::cfg::{CfgBinaryOp, CfgFunction, CfgInstruction, CfgValue, CfgValueKind, CfgValueType};
use super::{ExprId, ValueId};

/// The operator sites whose primal reads the output an evaluation's periodic
/// frame supplies, each with its index among the frame's sites, so noise
/// sampled over a periodic orbit sees the orbit's value there. A site no map
/// holds, and every site with no frame, reads its DC value.
#[derive(Clone, Copy)]
pub(crate) struct SuppliedOutputs<'a> {
    pub(crate) ddt: &'a HashMap<ExprId, usize>,
    pub(crate) idt: &'a HashMap<ExprId, usize>,
    pub(crate) idtmod: &'a HashMap<ExprId, usize>,
}

/// Freeze noise metadata and routing gains at their DC primal values, retaining
/// input validation. Existing value IDs stay valid; no transient history is read.
///
/// `supplied` gives the sites a periodic frame may supply. With `None` every
/// `ddt`, `idt` and `idtmod` primal stays the operator itself, for a backend
/// whose operators read the frame and the DC value on their own; only their
/// derivatives freeze.
pub(crate) fn freeze_noise_primal(
    function: &mut CfgFunction,
    supplied: Option<SuppliedOutputs<'_>>,
) {
    if !function.values.iter().any(|value| {
        matches!(
            value.kind,
            CfgValueKind::Ddt { .. }
                | CfgValueKind::DdtDerivative { .. }
                | CfgValueKind::Idt { .. }
                | CfgValueKind::IdtMod { .. }
                | CfgValueKind::IntegralDerivative { .. }
                | CfgValueKind::IdtScale
        )
    }) {
        return;
    }
    if let Some(supplied) = supplied {
        supply_circular_integrals(function, supplied.idtmod);
    }
    let circular_initials = function
        .values
        .iter()
        .filter_map(|value| {
            if let CfgValueKind::IdtMod { ic, .. } = value.kind {
                Some((value.id, ic))
            } else {
                None
            }
        })
        .collect::<BTreeMap<_, _>>();
    let zero = ValueId::from(function.values.len());
    function.values.push(CfgValue {
        id: zero,
        value_type: CfgValueType::Real,
        kind: CfgValueKind::RealConstant(0.0),
    });
    function.blocks[usize::from(function.entry)]
        .instructions
        .insert(0, CfgInstruction { result: zero });
    let derivative_shapes = function
        .values
        .iter()
        .filter_map(|value| {
            matches!(value.kind, CfgValueKind::DdtDerivative { .. })
                .then(|| value.value_type.shape())
                .flatten()
        })
        .collect::<BTreeSet<_>>();
    let mut zeros = BTreeMap::new();
    for shape in derivative_shapes {
        let id = ValueId::from(function.values.len());
        function.values.push(CfgValue {
            id,
            value_type: CfgValueType::Lanes(shape),
            kind: CfgValueKind::LaneSplat(0.0),
        });
        function.blocks[usize::from(function.entry)]
            .instructions
            .insert(0, CfgInstruction { result: id });
        zeros.insert(shape, id);
    }
    let mut validation = BTreeMap::new();
    for index in 0..function.values.len() {
        let value = &function.values[index];
        if let CfgValueKind::DdtDerivative { primal, .. } = value.kind
            && let Some(shape) = value.value_type.shape()
        {
            let mut instructions = Vec::new();
            let factor = validation_factor(function, primal, &mut instructions);
            function.values[index].kind = CfgValueKind::LaneScalar {
                op: CfgBinaryOp::Mul,
                input: zeros[&shape],
                scalar: factor,
            };
            validation.insert(ValueId::from(index), instructions);
        }
    }
    for block in &mut function.blocks {
        block.instructions = block
            .instructions
            .iter()
            .flat_map(|instruction| {
                let mut before = validation.remove(&instruction.result).unwrap_or_default();
                before.push(instruction.clone());
                before
            })
            .collect();
    }
    for value in &mut function.values {
        value.kind = match value.kind {
            CfgValueKind::Ddt { .. } | CfgValueKind::Idt { .. } | CfgValueKind::IdtMod { .. }
                if supplied.is_none() =>
            {
                continue;
            }
            CfgValueKind::Ddt { operator, input } => {
                match supplied.and_then(|supplied| supplied.ddt.get(&operator)) {
                    Some(&site) => CfgValueKind::PeriodicSiteOutput {
                        site: carried_site(site),
                        input,
                        fallback: zero,
                    },
                    None => CfgValueKind::Binary {
                        op: CfgBinaryOp::CheckedValue,
                        left: input,
                        right: zero,
                    },
                }
            }
            CfgValueKind::Idt {
                operator,
                input,
                ic,
            } => match supplied.and_then(|supplied| supplied.idt.get(&operator)) {
                Some(&site) => CfgValueKind::PeriodicSiteOutput {
                    site: carried_site(site),
                    input,
                    fallback: ic,
                },
                None => CfgValueKind::Binary {
                    op: CfgBinaryOp::CheckedValue,
                    left: input,
                    right: ic,
                },
            },
            CfgValueKind::IdtMod {
                input,
                ic,
                modulus,
                offset,
                ..
            } => CfgValueKind::IdtModInitial {
                input,
                ic,
                modulus,
                offset,
            },
            CfgValueKind::IdtScale => CfgValueKind::RealConstant(0.0),
            CfgValueKind::DdtDerivative { primal, .. } => CfgValueKind::Binary {
                op: CfgBinaryOp::CheckedValue,
                left: primal,
                right: value.value_type.shape().map_or(zero, |shape| zeros[&shape]),
            },
            CfgValueKind::IntegralDerivative {
                primal,
                ic_derivative,
                wrap: None,
                ..
            } => CfgValueKind::Binary {
                op: CfgBinaryOp::CheckedValue,
                left: primal,
                right: ic_derivative,
            },
            CfgValueKind::IntegralDerivative {
                primal,
                ic_derivative,
                wrap: Some((modulus, offset, modulus_derivative)),
                ..
            } => {
                let Some(&ic) = circular_initials.get(&primal) else {
                    continue;
                };
                CfgValueKind::IdtModBranchDerivative {
                    primal,
                    ic,
                    modulus,
                    offset,
                    integral_derivative: ic_derivative,
                    modulus_derivative,
                }
            }
            _ => continue,
        };
    }
}

/// Give each `idtmod` of `sites` the integral a periodic frame supplies in
/// place of its initial condition, so the site wraps the supplied integral as
/// it wraps the condition at the operating point.
fn supply_circular_integrals(function: &mut CfgFunction, sites: &HashMap<ExprId, usize>) {
    let mut supplied = BTreeMap::new();
    for index in 0..function.values.len() {
        let CfgValueKind::IdtMod {
            operator,
            input,
            ic: fallback,
            ..
        } = function.values[index].kind
        else {
            continue;
        };
        let Some(&site) = sites.get(&operator) else {
            continue;
        };
        let integral = ValueId::from(function.values.len());
        function.values.push(CfgValue {
            id: integral,
            value_type: CfgValueType::Real,
            kind: CfgValueKind::PeriodicSiteOutput {
                site: carried_site(site),
                input,
                fallback,
            },
        });
        if let CfgValueKind::IdtMod { ic, .. } = &mut function.values[index].kind {
            *ic = integral;
        }
        supplied.insert(ValueId::from(index), integral);
    }
    for block in &mut function.blocks {
        block.instructions = std::mem::take(&mut block.instructions)
            .into_iter()
            .flat_map(|instruction| {
                supplied
                    .remove(&instruction.result)
                    .map(|result| CfgInstruction { result })
                    .into_iter()
                    .chain(std::iter::once(instruction))
            })
            .collect();
    }
}

/// A site's index as the frame addresses it.
fn carried_site(site: usize) -> u32 {
    u32::try_from(site).expect("a model carries fewer than 2^32 operator sites")
}

/// Return one after evaluating a scalar dependency, suitable for multiplying
/// a packed coefficient without changing its lane shape or hiding a fault.
fn validation_factor(
    function: &mut CfgFunction,
    primal: ValueId,
    instructions: &mut Vec<CfgInstruction>,
) -> ValueId {
    let one = ValueId::from(function.values.len());
    function.values.push(CfgValue {
        id: one,
        value_type: CfgValueType::Real,
        kind: CfgValueKind::RealConstant(1.0),
    });
    instructions.push(CfgInstruction { result: one });
    let checked = ValueId::from(function.values.len());
    function.values.push(CfgValue {
        id: checked,
        value_type: CfgValueType::Real,
        kind: CfgValueKind::Binary {
            op: CfgBinaryOp::CheckedValue,
            left: primal,
            right: one,
        },
    });
    instructions.push(CfgInstruction { result: checked });
    checked
}

// Runtime evaluators only need primal freezing. Keep source-emission analysis
// out of their compilation while retaining its backend-neutral IR ownership.
#[cfg(feature = "rust-codegen")]
mod expansion;
#[cfg(feature = "rust-codegen")]
pub(crate) use expansion::{DynamicPower, FrequencyError, expand};
