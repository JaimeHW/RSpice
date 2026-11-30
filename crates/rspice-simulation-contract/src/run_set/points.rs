//! Deterministic materialization of the declared points.
//!
//! The resolved point list is the same expansion the executor performs, derived
//! from the same declaration, so the table a user checks the composition
//! against and the matrix the engine runs cannot disagree. It is produced only
//! from a run set that validates: an unresolvable declaration yields no points
//! rather than a partial list that would read as a shorter run.
//!
//! The points are the named corners' first, corner by corner in the order
//! they are shown, then the swept combinations. How a corner combines with
//! the swept axes is stated in [`super::corners`].

use super::{RunSetCompositionMode, RunSetCorner, RunSetDimension, RunSetState, RunSetValue};

/// One executable point: the value each enabled dimension contributes.
#[derive(Debug, Clone, PartialEq)]
pub struct RunSetPoint<'a> {
    /// One entry per enabled dimension, in declaration order.
    pub coordinates: Vec<(&'a RunSetDimension, &'a RunSetValue)>,
    /// The named corner that made the point; `None` for a swept combination.
    pub corner: Option<&'a RunSetCorner>,
    /// The Monte Carlo trial the point draws, numbered from 1; `None` for a
    /// point of the declared space and for a Monte Carlo run's nominal point.
    pub trial: Option<u64>,
}

/// Separator between the value identities a point key is built from. Value
/// identities never contain it, so a key splits back into exactly the parts it
/// was joined from.
const POINT_KEY_SEPARATOR: &str = "+";

/// Between one coordinate of a point's name and the next.
const COORDINATE_SEPARATOR: &str = " \u{b7} ";

/// How one coordinate of a point is spelled wherever a point is named.
///
/// The authored text, carrying the axis's unit when the text does not already.
fn coordinate_label(dimension: &RunSetDimension, value: &RunSetValue) -> String {
    match dimension.unit() {
        Some(unit) if !value.lexical.ends_with(unit) => format!("{} {unit}", value.lexical),
        _ => value.lexical.clone(),
    }
}

/// Whether a corner point is told apart from the corner's other points by
/// its coordinate on `dimension`: an axis the corner leaves to a sweep of
/// more than one value.
fn names_corner_point(corner: &RunSetCorner, dimension: &RunSetDimension) -> bool {
    corner.value_for(&dimension.id).is_none() && dimension.values.len() > 1
}

/// The point `key` names, spelled the way the point table spells it.
///
/// A point key is value identities, which is what a refusal about a point used
/// to print: `dimension-cload-value-001+dimension-temp-value-000` names a row
/// the operator is looking at under an entirely different name, and gives them
/// nothing to act on. This is that key read back as the row's own `Point` text.
///
/// Every dimension is searched, enabled or not, because the edit that dropped
/// the point is usually the one that disabled the axis it came from, and those
/// values are still declared. A coordinate whose value is genuinely gone keeps
/// its identity, which is all that is left of it to say. Coordinates are
/// ordered by declaration, like the table's, rather than by the sorted identity
/// order the key stores them in. A corner's point is named by the corner
/// first, as [`RunSetPoint::label`] names it.
#[must_use]
pub fn point_key_label(state: &RunSetState, key: &str) -> String {
    if key.is_empty() {
        return String::new();
    }
    if state.mode == super::RunMode::MonteCarlo
        && let Some(trial) = key.strip_prefix("trial-").and_then(|n| n.parse().ok())
    {
        return trial_label(trial);
    }
    let parts: Vec<&str> = key.split(POINT_KEY_SEPARATOR).collect();
    let corner = state
        .corners
        .iter()
        .find(|corner| parts.contains(&corner.id.as_str()));
    let mut coordinates: Vec<(usize, String)> = parts
        .iter()
        .filter(|id| corner.is_none_or(|corner| corner.id != **id))
        .filter_map(|id| {
            let found = state
                .dimensions
                .iter()
                .enumerate()
                .find_map(|(position, dimension)| {
                    dimension
                        .values
                        .iter()
                        .find(|value| value.id == *id)
                        .map(|value| (position, dimension, value))
                });
            match found {
                Some((_, dimension, _))
                    if corner.is_some_and(|corner| !names_corner_point(corner, dimension)) =>
                {
                    None
                }
                Some((position, dimension, value)) => {
                    Some((position, coordinate_label(dimension, value)))
                }
                None => Some((usize::MAX, (*id).to_owned())),
            }
        })
        .collect();
    coordinates.sort_by_key(|(position, _)| *position);
    corner
        .map(|corner| corner.name.clone())
        .into_iter()
        .chain(coordinates.into_iter().map(|(_, text)| text))
        .collect::<Vec<_>>()
        .join(COORDINATE_SEPARATOR)
}

impl RunSetPoint<'_> {
    /// The point's name: each coordinate's authored value, joined. A
    /// corner's point is named by the corner, followed by the coordinates
    /// that tell it from the corner's other points.
    ///
    /// The lexical form is used rather than the canonical number because that
    /// is what the user declared and what the point table shows; a name built
    /// from the parsed value would drift from the row it labels.
    #[must_use]
    pub fn label(&self) -> String {
        if let Some(trial) = self.trial {
            return trial_label(trial);
        }
        let coordinates = self
            .coordinates
            .iter()
            .filter(|(dimension, _)| {
                self.corner
                    .is_none_or(|corner| names_corner_point(corner, dimension))
            })
            .map(|(dimension, value)| coordinate_label(dimension, value));
        self.corner
            .map(|corner| corner.name.clone())
            .into_iter()
            .chain(coordinates)
            .collect::<Vec<_>>()
            .join(COORDINATE_SEPARATOR)
    }

    /// The point's stable identity: its coordinates' value identities, sorted
    /// and joined. A corner's point is identified by the corner and the
    /// values of the axes it leaves to the sweep.
    ///
    /// Identities rather than authored text, because a value that is retyped
    /// keeps its identity and an exclusion has to stay attached to the point it
    /// was placed on. Sorted rather than in declaration order, because moving a
    /// dimension reorders every point's coordinates without changing which
    /// combinations exist, and a key that changed there would silently release
    /// every exclusion.
    #[must_use]
    pub fn point_key(&self) -> String {
        if let Some(trial) = self.trial {
            return format!("trial-{trial}");
        }
        let mut ids: Vec<&str> = self
            .coordinates
            .iter()
            .filter(|(dimension, _)| {
                self.corner
                    .is_none_or(|corner| corner.value_for(&dimension.id).is_none())
            })
            .map(|(_, value)| value.id.as_str())
            .chain(self.corner.map(|corner| corner.id.as_str()))
            .collect();
        ids.sort_unstable();
        ids.join(POINT_KEY_SEPARATOR)
    }
}

/// Whether the declared space still contains the point `key` names.
///
/// Decided from the key itself rather than by expanding the space: a key is one
/// value identity per enabled dimension, and value identities are unique across
/// the run set, so membership is a lookup per coordinate. A space of a million
/// points is therefore checked in the size of its declaration. A corner's key
/// also names the corner, and holds one value for each axis it leaves blank.
#[must_use]
pub(super) fn contains_point_key(state: &RunSetState, key: &str) -> bool {
    let dimensions: Vec<&RunSetDimension> = expandable_dimensions(state);
    let mut ids: Vec<&str> = if key.is_empty() {
        Vec::new()
    } else {
        key.split(POINT_KEY_SEPARATOR).collect()
    };
    let axes = match state
        .enabled_corners()
        .find(|corner| ids.contains(&corner.id.as_str()))
    {
        Some(corner) => {
            ids.retain(|id| *id != corner.id);
            left_blank(corner, &dimensions)
        }
        None => dimensions,
    };
    holds(&axes, &ids, state.composition.mode)
}

/// Whether `ids` is one value of every axis of `axes`, combined as `mode`
/// combines them.
fn holds(axes: &[&RunSetDimension], ids: &[&str], mode: RunSetCompositionMode) -> bool {
    if ids.len() != axes.len() {
        return false;
    }
    // Where each coordinate sits on its axis: one coordinate per axis.
    let mut positions: Vec<(usize, usize)> = Vec::with_capacity(axes.len());
    for dimension in axes {
        let mut found = ids
            .iter()
            .filter_map(|id| dimension.values.iter().position(|value| value.id == *id));
        let (Some(position), None) = (found.next(), found.next()) else {
            return false;
        };
        positions.push((dimension.values.len(), position));
    }
    // A paired space holds only the points whose coordinates share one
    // position on every axis of more than one value.
    if mode == RunSetCompositionMode::Zipped {
        let mut paired = positions
            .iter()
            .filter(|(length, _)| *length != 1)
            .map(|(_, position)| *position);
        let first = paired.next();
        return paired.all(|position| Some(position) == first);
    }
    true
}

/// The dimensions an expansion draws coordinates from.
fn expandable_dimensions(state: &RunSetState) -> Vec<&RunSetDimension> {
    state
        .enabled_dimensions()
        .filter(|dimension| !dimension.values.is_empty())
        .collect()
}

/// The axes of `dimensions` that `corner` leaves to the sweep.
fn left_blank<'a>(
    corner: &RunSetCorner,
    dimensions: &[&'a RunSetDimension],
) -> Vec<&'a RunSetDimension> {
    dimensions
        .iter()
        .filter(|dimension| corner.value_for(&dimension.id).is_none())
        .copied()
        .collect()
}

/// Expand the enabled dimensions into the points the run executes.
///
/// Returns `None` when the declaration cannot be expanded exactly: a zipped
/// composition with unequal non-scalar lengths, or a value that does not parse.
/// Both are refusals `validate` already reports, and both must produce no list
/// rather than a guess.
///
/// The points switched off are subtracted here, in either mode, so every
/// caller — the point table, the forecast and the corner configuration — sees
/// the same shorter list. Nothing else in the module removes points.
#[must_use]
pub fn resolve(state: &RunSetState) -> Option<Vec<RunSetPoint<'_>>> {
    retained(state, &compose(state)?)
}

/// The points of an already-composed space that the run executes.
///
/// [`resolve`] is [`compose`] followed by this. They are separate because a
/// surface that needs both lists — the Run Set page draws the composed space
/// and prices the retained one — would otherwise compose it twice, and
/// composing is the expensive half: its cost is the size of the space, not the
/// size of the declaration.
///
/// The subtraction lives here and nowhere else, so the point table, the
/// forecast and the corner configuration all see the same shorter list.
#[must_use]
pub fn retained<'a>(
    state: &RunSetState,
    composed: &[RunSetPoint<'a>],
) -> Option<Vec<RunSetPoint<'a>>> {
    let mut points = composed.to_vec();
    if state.composition.filters() && state.mode != super::RunMode::MonteCarlo {
        points.retain(|point| {
            !state
                .composition
                .excluded_points
                .contains(&point.point_key())
        });
    }
    Some(points)
}

/// The composed space before any exclusion is applied.
///
/// The point table draws from this rather than from [`resolve`], because a row
/// a user can put back has to still be a row. Nothing that decides what runs
/// may read it.
#[must_use]
pub fn compose(state: &RunSetState) -> Option<Vec<RunSetPoint<'_>>> {
    #[cfg(any(test, feature = "derivation-test-observation"))]
    crate::cost_probe::record(crate::cost_probe::Derivation::SpaceExpansion);
    if state.mode == super::RunMode::MonteCarlo {
        return monte_carlo_points(state);
    }
    let dimensions: Vec<&RunSetDimension> = expandable_dimensions(state);
    let corners: Vec<&RunSetCorner> = state.enabled_corners().collect();
    let unread = |value: &RunSetValue| value.canonical.is_none();
    if dimensions
        .iter()
        .any(|dimension| dimension.values.iter().any(unread))
        || corners.iter().any(|corner| {
            dimensions
                .iter()
                .any(|dimension| corner.value_for(&dimension.id).is_some_and(unread))
        })
    {
        return None;
    }

    let mode = state.composition.mode;
    let mut points = Vec::new();
    for corner in corners {
        for combination in combinations(&left_blank(corner, &dimensions), mode)? {
            // The combination holds the blank axes in declaration order, so
            // each blank axis takes the next of its values.
            let mut swept = combination.into_iter();
            let coordinates = dimensions
                .iter()
                .map(|dimension| match corner.value_for(&dimension.id) {
                    Some(value) => Some((*dimension, value)),
                    None => swept.next(),
                })
                .collect::<Option<Vec<_>>>()?;
            points.try_reserve(1).ok()?;
            points.push(RunSetPoint {
                coordinates,
                corner: Some(corner),
                trial: None,
            });
        }
    }
    let swept = combinations(&dimensions, mode)?;
    points.try_reserve_exact(swept.len()).ok()?;
    points.extend(swept.into_iter().map(|coordinates| RunSetPoint {
        coordinates,
        corner: None,
        trial: None,
    }));
    Some(points)
}

/// A Monte Carlo run's points: the nominal point first where the setup runs
/// it, then one point per trial, in trial order. The declared axes and
/// corners do not take part.
fn monte_carlo_points(state: &RunSetState) -> Option<Vec<RunSetPoint<'_>>> {
    let setup = &state.monte_carlo;
    let mut points = Vec::new();
    points
        .try_reserve_exact(setup.trials as usize + usize::from(setup.nominal_first))
        .ok()?;
    if setup.nominal_first {
        points.push(RunSetPoint {
            coordinates: Vec::new(),
            corner: None,
            trial: None,
        });
    }
    points.extend(setup.trial_numbers().map(|trial| RunSetPoint {
        coordinates: Vec::new(),
        corner: None,
        trial: Some(trial),
    }));
    Some(points)
}

/// How a trial is named wherever its point is: "Trial 7".
#[must_use]
pub fn trial_label(trial: u64) -> String {
    format!("Trial {trial}")
}

/// One coordinate of each of `dimensions`.
type Combination<'a> = Vec<(&'a RunSetDimension, &'a RunSetValue)>;

/// Every combination of `dimensions`' values that `mode` makes, each in
/// declaration order; one empty combination when there are no dimensions.
fn combinations<'a>(
    dimensions: &[&'a RunSetDimension],
    mode: RunSetCompositionMode,
) -> Option<Vec<Combination<'a>>> {
    match mode {
        // Each dimension is folded in after the ones declared before it, so
        // the first enabled dimension varies slowest and the last fastest.
        RunSetCompositionMode::Cartesian => {
            let mut combinations: Vec<Combination<'a>> = vec![Vec::new()];
            for dimension in dimensions {
                // A surface asks the machine before it expands a space
                // ([`super::space_refusal`]); a space no machine holds at
                // all does not expand rather than ending the program.
                let mut next = Vec::new();
                next.try_reserve_exact(combinations.len().checked_mul(dimension.values.len())?)
                    .ok()?;
                for combination in &combinations {
                    for value in &dimension.values {
                        let mut coordinates = combination.clone();
                        coordinates.push((*dimension, value));
                        next.push(coordinates);
                    }
                }
                combinations = next;
            }
            Some(combinations)
        }
        RunSetCompositionMode::Zipped => {
            let mut lengths: Vec<usize> = dimensions
                .iter()
                .map(|dimension| dimension.values.len())
                .filter(|length| *length != 1)
                .collect();
            lengths.sort_unstable();
            lengths.dedup();
            if lengths.len() > 1 {
                return None;
            }
            let length = lengths.first().copied().unwrap_or(1);
            Some(
                (0..length)
                    .map(|index| {
                        dimensions
                            .iter()
                            .map(|dimension| {
                                let value = if dimension.values.len() == 1 {
                                    &dimension.values[0]
                                } else {
                                    &dimension.values[index]
                                };
                                (*dimension, value)
                            })
                            .collect()
                    })
                    .collect(),
            )
        }
    }
}
