//! Which declared points one analysis instance is executed at.
//!
//! The run set declares the space; a plan's analyses do not all have to cross
//! all of it. A transient that only has to hold at the reference condition
//! costs one solve, not one per corner — and until participation existed, the
//! page forecast, the point table and the dispatched queue all priced every
//! analysis at the full matrix.
//!
//! Participation is a property of the instance, and this module is its one
//! resolver. Everything that has to agree about it — the page forecast, the
//! point table, the specification advisory and the expansion that mints the
//! tasks — resolves through [`participating_point_keys`], so a disagreement
//! between the number an operator budgets against and the queue a dispatch
//! authorizes is not expressible.
//!
//! Points are named by [`RunSetPoint::point_key`] rather than by position. A
//! position moves when an axis gains a value; an identity does not, and a
//! selection has to survive an edit that did not touch the points it names.

use std::collections::HashSet;

use super::ReferencePoint;
use super::points::RunSetPoint;
use super::{RunSetDimensionKind, RunSetState};
pub use crate::analysis_run_at::AnalysisRunAt;

/// The point a [`AnalysisRunAt::NominalPoint`] instance runs at.
///
/// Two axes carry a reference the plan already owns — the process section and
/// the temperature — and the point is the first resolved one that sits on both.
/// Every other axis kind states no reference at all: a supply, parameter or
/// source axis is a list of values its author ordered, and the first of them is
/// the only baseline the declaration offers. So those axes are answered by
/// their own first declared value, which is what "the centre of the run set"
/// means for a space that declares no centre.
///
/// `None` when the declared space contains no such point — a temperature axis
/// of `-40, 85` against a reference of 27, say. That is a refusal rather than a
/// fallback: running such an instance at whichever point came first would
/// attribute a nominal claim to a corner. A named corner's point is never the
/// nominal one, even where it sits on the reference: the swept values hold
/// the nominal point, and a corner is named for being a corner.
#[must_use]
pub fn nominal_point_key(points: &[RunSetPoint<'_>], reference: ReferencePoint) -> Option<String> {
    points
        .iter()
        .filter(|point| point.corner.is_none() && point.trial.is_none())
        .find(|point| point_is_reference(point, reference))
        .map(RunSetPoint::point_key)
}

/// Whether every coordinate of `point` sits on its axis's reference value.
fn point_is_reference(point: &RunSetPoint<'_>, reference: ReferencePoint) -> bool {
    point
        .coordinates
        .iter()
        .all(|(dimension, value)| match dimension.kind() {
            RunSetDimensionKind::ProcessSection => value
                .lexical
                .trim()
                .eq_ignore_ascii_case(reference.process.short_name()),
            RunSetDimensionKind::Temperature => value
                .canonical
                .is_some_and(|canonical| canonical == reference.temperature_celsius),
            // No other axis kind declares a reference, so its first authored
            // value is the baseline. The coordinate borrows the axis it came
            // from, so that first value is here rather than looked up.
            _ => dimension
                .values
                .first()
                .is_some_and(|first| first.id == value.id),
        })
}

/// Why a participation cannot be resolved against the declared space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParticipationRefusal {
    /// The point identities the selection names that the space no longer has.
    /// Empty when the refusal is not an orphaning.
    pub orphaned_keys: Vec<String>,
    pub message: String,
}

impl ParticipationRefusal {
    /// The refusal a selection earns by naming points the declared space no
    /// longer contains.
    ///
    /// `named` is how each orphaned point is spelled in the sentence. One
    /// sentence, two spellings of its list: the resolver is handed a list of
    /// points rather than the declaration they were composed from, so all it
    /// can print is the value identities the selection stores. A caller that
    /// holds the run set re-spells them through [`Self::named_in`].
    fn orphaned(orphaned_keys: Vec<String>, named: &[String]) -> Self {
        Self {
            message: format!(
                "This analysis is scoped to {} point{} the declared space no longer contains: {}. \
                 Re-open its point selection, or restore the axis values those points were \
                 composed from.",
                orphaned_keys.len(),
                if orphaned_keys.len() == 1 { "" } else { "s" },
                named.join(", "),
            ),
            orphaned_keys,
        }
    }

    /// The same refusal with every orphaned point named the way the point table
    /// names it.
    ///
    /// A point key is value identities:
    /// `dimension-cload-value-001+dimension-temp-value-000` names a row under a
    /// name the operator has never seen, on a message whose whole purpose is to
    /// tell them which points to go and look at. This is reachable from a
    /// project document that names undeclared values, which is what a
    /// hand-edited or truncated document leaves behind.
    ///
    /// Applied by every caller that holds the declaration — the studio's
    /// participation report and the prepared expansion — so the two say the
    /// same thing about the same selection.
    #[must_use]
    pub fn named_in(self, state: &RunSetState) -> Self {
        if self.orphaned_keys.is_empty() {
            return self;
        }
        let named: Vec<String> = self
            .orphaned_keys
            .iter()
            .map(|key| super::point_key_label(state, key))
            .collect();
        Self::orphaned(self.orphaned_keys, &named)
    }
}

/// The points of `points` that an instance with this participation visits.
///
/// The order is the declared order, so a caller that indexes back into `points`
/// gets the positions the point table shows. Both the forecast and the
/// expansion call this and nothing else, which is what makes the number the
/// operator budgets against the queue the dispatch authorizes.
pub fn participating_point_keys(
    run_at: &AnalysisRunAt,
    points: &[RunSetPoint<'_>],
    reference: ReferencePoint,
) -> Result<Vec<String>, ParticipationRefusal> {
    match run_at {
        AnalysisRunAt::AllPoints => Ok(points.iter().map(RunSetPoint::point_key).collect()),
        AnalysisRunAt::NominalPoint => nominal_point_key(points, reference)
            .map(|key| vec![key])
            .ok_or_else(|| ParticipationRefusal {
                orphaned_keys: Vec::new(),
                message: format!(
                    "This analysis runs at the nominal point only, but the declared space contains \
                     no point on the run's reference condition ({} · {} °C). Widen its \
                     participation, or move an axis onto the reference.",
                    reference.process.short_name(),
                    reference.temperature_celsius,
                ),
            }),
        AnalysisRunAt::SelectedPoints(selected) => {
            // The one way a selection resolves to nothing is by naming nothing.
            // [`AnalysisRunAt::validate`] refuses that, but it runs on the
            // `set_run_at` command path only: `run_at` is deserialized straight
            // off a project document under `#[serde(default)]`, with no
            // structural check behind it, so a hand-edited or truncated document
            // still presents one here. Once the selection names at least one
            // point and none of them is orphaned, every name matches a declared
            // point by construction and the resolved list cannot be empty —
            // which is why the check is stated here, on the condition a reader
            // can act on, rather than on the empty result.
            if selected.is_empty() {
                return Err(ParticipationRefusal {
                    orphaned_keys: Vec::new(),
                    message: "This analysis runs at chosen points, but none is chosen. Choose at \
                              least one point, or switch the analysis off."
                        .to_owned(),
                });
            }
            // A selection names points of the declared space, so in a Monte
            // Carlo run it takes every trial drawn at them.
            let declared: HashSet<String> = points.iter().map(RunSetPoint::space_key).collect();
            let orphaned_keys: Vec<String> = selected
                .iter()
                .filter(|key| !declared.contains(*key))
                .cloned()
                .collect();
            if !orphaned_keys.is_empty() {
                let named = orphaned_keys.clone();
                return Err(ParticipationRefusal::orphaned(orphaned_keys, &named));
            }
            let chosen: HashSet<&String> = selected.iter().collect();
            Ok(points
                .iter()
                .filter(|point| chosen.contains(&point.space_key()))
                .map(RunSetPoint::point_key)
                .collect())
        }
    }
}
