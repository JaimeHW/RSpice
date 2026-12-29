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

use super::RunSetState;
use super::nominal::NominalPoint;
use super::points::RunSetPoint;
pub use crate::analysis_run_at::AnalysisRunAt;

/// The point a [`AnalysisRunAt::NominalPoint`] instance runs at: the nominal
/// one of `points`. `None` where the run leaves that point out, because it is
/// switched off or a Monte Carlo run solves only its trials. That is a refusal
/// and not a reason to take another point, which would report a corner as the
/// nominal value.
#[must_use]
pub fn nominal_point_key(points: &[RunSetPoint<'_>], nominal: &NominalPoint) -> Option<String> {
    points
        .iter()
        .find(|point| nominal.is(point))
        .map(RunSetPoint::point_key)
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
    /// `dimension-003-value-1e-12+dimension-001-value-1.25e2` names a row under a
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
    nominal: &NominalPoint,
) -> Result<Vec<String>, ParticipationRefusal> {
    match run_at {
        AnalysisRunAt::AllPoints => Ok(points.iter().map(RunSetPoint::point_key).collect()),
        AnalysisRunAt::NominalPoint => nominal_point_key(points, nominal)
            .map(|key| vec![key])
            .ok_or_else(|| ParticipationRefusal {
                orphaned_keys: Vec::new(),
                message: "This analysis runs at the nominal point only, and this run leaves the \
                          nominal point out. Switch the nominal point on, or choose other points \
                          for the analysis."
                    .to_owned(),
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
