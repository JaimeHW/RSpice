//! The record a transient load leaves of a generated model's charges.
//!
//! See [`rspice_veriloga_runtime::ChargeBalance`] for what it is kept for. The
//! load computes every charge and its derivatives for the matrix; the record
//! copies them, so no value is computed for it.

use std::collections::{BTreeSet, HashMap};

use crate::canonical_ir::{CfgFunction, CfgValueKind, ExprId};

/// Where each derivative a load computes of a charge goes in the record.
#[derive(Debug, Default)]
pub(super) struct KeptCharges {
    /// The history slot and the unknown of each place, ascending by slot. The
    /// unknown past the last is the limiter's displacement.
    pub(super) places: Vec<(usize, usize)>,
    /// The places of the sites that keep a history of their own, which come
    /// first, by operator and derivative lane.
    pub(super) sites: HashMap<ExprId, HashMap<u32, usize>>,
    /// How many places those are.
    pub(super) site_places: usize,
}

impl KeptCharges {
    /// The places of the `ddt` sites in `slots`, as `function` differentiates
    /// them, then those of `rows`.
    pub(super) fn plan(
        function: &CfgFunction,
        slots: &HashMap<ExprId, usize>,
        rows: impl Iterator<Item = (usize, usize)>,
    ) -> Self {
        let mut kept = Self::default();
        let mut sites: Vec<(usize, ExprId)> =
            slots.iter().map(|(&site, &slot)| (slot, site)).collect();
        sites.sort_unstable();
        for (slot, site) in sites {
            let Some(lanes) = operand_lanes(function, site) else {
                continue;
            };
            let places = lanes
                .into_iter()
                .map(|lane| {
                    kept.places.push((slot, lane as usize));
                    (lane, kept.places.len() - 1)
                })
                .collect();
            kept.sites.insert(site, places);
        }
        kept.site_places = kept.places.len();
        kept.places.extend(rows);
        kept
    }
}

/// The lanes `function` differentiates the operand of the `ddt` at `site`
/// along, or `None` where it takes no derivative or more than the first: a
/// `ddx` of a `ddt` takes one more action of the same site, and its own
/// derivatives another, not to be told apart where they are recorded.
fn operand_lanes(function: &CfgFunction, site: ExprId) -> Option<BTreeSet<u32>> {
    let mut lanes = BTreeSet::new();
    let (mut values, mut actions) = (0_usize, 0_usize);
    for (index, value) in function.values.iter().enumerate() {
        match &value.kind {
            CfgValueKind::Ddt { operator, .. } if *operator == site => values += 1,
            CfgValueKind::DdtDerivative { operator, .. } if *operator == site => {
                actions += 1;
                lanes.extend(function.lanes_of(index.into())?);
            }
            _ => {}
        }
    }
    (actions > 0 && actions <= values).then_some(lanes)
}
