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
//!
//! A Monte Carlo run draws its trials at every point of that space, as ADE
//! runs a Monte Carlo over the enabled corners: first each point at its own
//! conditions, where the run runs the nominal first, then trial 1 at every
//! point, trial 2 at every point, and so on. Each trial is drawn by its
//! number alone, so it draws the same values at every point, and the run can
//! stop between trials with every point holding the same trials. A space
//! that declares nothing is the one nominal point, so a run set with no
//! corner and no axis draws its trials there.
//!
//! A point made by a corner that holds a trial of an earlier run is fixed in
//! a Monte Carlo run: its draws are that trial's, never the run's, so the run
//! solves it once, with the points it runs at their own conditions, and
//! draws none of its own trials there.

use std::collections::{BTreeSet, HashMap};

use super::{
    MonteCarloSample, RunSetCompositionMode, RunSetCorner, RunSetDimension, RunSetState,
    RunSetValue,
};

/// One executable point: the value each enabled dimension contributes.
#[derive(Debug, Clone, PartialEq)]
pub struct RunSetPoint<'a> {
    /// One entry per enabled dimension, in declaration order.
    pub coordinates: Vec<(&'a RunSetDimension, &'a RunSetValue)>,
    /// The named corner that made the point; `None` for a swept combination.
    pub corner: Option<&'a RunSetCorner>,
    /// The Monte Carlo trial the point draws, numbered from 1; `None` for a
    /// point of a sweep, and for a point a Monte Carlo run solves at its own
    /// conditions.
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
    if value.follows_test() {
        return format!("{} as the test chooses", dimension.name);
    }
    with_unit(dimension, &value.lexical)
}

/// `text` with the axis's unit, where it does not carry it already.
fn with_unit(dimension: &RunSetDimension, text: &str) -> String {
    match dimension.unit() {
        Some(unit) if !text.ends_with(unit) => format!("{text} {unit}"),
        _ => text.to_owned(),
    }
}

/// The coordinate the value identity `id` names and the place of its axis,
/// where no axis lists the value any more: the value as it read, with the
/// unit of its axis, or alone where the axis is gone too.
fn gone_label(state: &RunSetState, id: &str) -> (usize, String) {
    let Some((axis, text)) = super::read_value_id(id) else {
        return (usize::MAX, id.to_owned());
    };
    match state.index_of(axis) {
        Some(position) => (position, with_unit(&state.dimensions[position], &text)),
        None => (usize::MAX, text),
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
/// to print: `dimension-003-value-1e-12+dimension-001-value-1.25e2` names a row
/// the operator is looking at under an entirely different name, and gives them
/// nothing to act on. This is that key read back as the row's own `Point` text.
///
/// Every dimension is searched, enabled or not, because the edit that dropped
/// the point is usually the one that disabled the axis it came from, and those
/// values are still declared. A coordinate whose value is gone is spelled from
/// its identity, which holds the number or the sections it read. Coordinates are
/// ordered by declaration, like the table's, rather than by the sorted identity
/// order the key stores them in. A corner's point is named by the corner
/// first, as [`RunSetPoint::label`] names it.
#[must_use]
pub fn point_key_label(state: &RunSetState, key: &str) -> String {
    if key.is_empty() {
        return String::new();
    }
    if state.mode == super::RunMode::MonteCarlo
        && let Some((space, trial)) = trial_of_key(key)
    {
        return rspice_results::provenance::trial_point_name(&point_key_label(state, space), trial);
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
                None => Some(gone_label(state, id)),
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

/// The key `key` with each row and corner it is made of going by what
/// `goes_by` says of its identity: what the point's key would be in a run set
/// that numbers its rows and corners so.
pub(crate) fn rekeyed_point<'a>(key: &'a str, goes_by: impl Fn(&'a str) -> &'a str) -> String {
    let mut parts = key
        .split(POINT_KEY_SEPARATOR)
        .map(|part| {
            let axis = part
                .rsplit_once(super::VALUE)
                .map_or(part, |(axis, _)| axis);
            format!("{}{}", goes_by(axis), &part[axis.len()..])
        })
        .collect::<Vec<_>>();
    parts.sort_unstable();
    parts.join(POINT_KEY_SEPARATOR)
}

/// The point of the declared space a Monte Carlo trial's key names, and the
/// trial: `trial-7` is trial 7 at the nominal point, `<point>+trial-7` trial 7
/// at that point.
fn trial_of_key(key: &str) -> Option<(&str, u64)> {
    let (space, last) = key.rsplit_once(POINT_KEY_SEPARATOR).unwrap_or(("", key));
    let trial = last.strip_prefix(TRIAL_KEY_PREFIX)?.parse().ok()?;
    Some((space, trial))
}

/// What a trial's part of a point key starts with: `trial-7`.
const TRIAL_KEY_PREFIX: &str = "trial-";

impl<'a> RunSetPoint<'a> {
    /// The trial of an earlier run the point draws, where a corner that
    /// holds one made it.
    #[must_use]
    pub fn held_sample(&self) -> Option<&'a MonteCarloSample> {
        self.corner.and_then(|corner| corner.sample.as_ref())
    }

    /// The point's name: each coordinate's authored value, joined. A
    /// corner's point is named by the corner, followed by the coordinates
    /// that tell it from the corner's other points. A Monte Carlo trial is
    /// named by its point and then the trial, `SS_hot · Trial 7`, or by the
    /// trial alone at the nominal point.
    ///
    /// The lexical form is used rather than the canonical number because that
    /// is what the user declared and what the point table shows; a name built
    /// from the parsed value would drift from the row it labels.
    #[must_use]
    pub fn label(&self) -> String {
        match self.trial {
            Some(trial) => rspice_results::provenance::trial_point_name(&self.space_label(), trial),
            None => self.space_label(),
        }
    }

    /// The name of the point of the declared space this point is.
    fn space_label(&self) -> String {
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
    /// values of the axes it leaves to the sweep. A Monte Carlo trial's is
    /// its point's and then the trial, `<point>+trial-7`.
    ///
    /// Identities rather than authored text, because `1k` retyped as `1000`
    /// keeps its identity and an exclusion has to stay attached to the point it
    /// was placed on. Sorted rather than in declaration order, because moving a
    /// dimension reorders every point's coordinates without changing which
    /// combinations exist, and a key that changed there would silently release
    /// every exclusion.
    #[must_use]
    pub fn point_key(&self) -> String {
        let space = self.space_key();
        match self.trial {
            Some(trial) if space.is_empty() => format!("{TRIAL_KEY_PREFIX}{trial}"),
            Some(trial) => format!("{space}{POINT_KEY_SEPARATOR}{TRIAL_KEY_PREFIX}{trial}"),
            None => space,
        }
    }

    /// The identity of the point of the declared space this point is: its
    /// own, or a Monte Carlo trial's point's. A point switched off, and a
    /// point an analysis is scoped to, are named by it, so in a Monte Carlo
    /// run they take every trial drawn there with them.
    #[must_use]
    pub fn space_key(&self) -> String {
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

/// Whether the point `key` names has a value of the axis `id`, or is made by
/// the corner `id`.
pub(super) fn key_names(key: &str, id: &str) -> bool {
    key.split(POINT_KEY_SEPARATOR).any(|part| {
        part == id || super::read_value_id(part).is_some_and(|(dimension, _)| dimension == id)
    })
}

/// The axes a point is told apart by, which for a corner's point are those the
/// corner leaves blank, and the value identities `key` holds.
fn parts_of_key<'a, 'k>(
    state: &'a RunSetState,
    key: &'k str,
) -> (Vec<&'a RunSetDimension>, Vec<&'k str>) {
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
    (axes, ids)
}

/// The points of a declared space by their keys, which every value and corner
/// is indexed for once, so each of many keys is a few lookups.
///
/// A key is decided from itself rather than by expanding the space: it is one
/// value identity per enabled dimension, and value identities are unique across
/// the run set, so membership is a lookup per coordinate. A space of a million
/// points is therefore indexed in the size of its declaration. A corner's key
/// also names the corner, and holds one value for each axis it leaves blank.
#[derive(Debug)]
pub struct PointKeys<'a> {
    /// The points switched off.
    excluded: &'a BTreeSet<String>,
    /// Whether the axes of more than one value step together.
    paired: bool,
    /// How many values each axis has.
    lengths: Vec<usize>,
    /// Each value's axis, by its place in `lengths`, and its place on it.
    values: HashMap<&'a str, (usize, usize)>,
    corners: HashMap<&'a str, CornerAxes>,
}

/// What a corner leaves of the axes to the sweep.
#[derive(Debug)]
struct CornerAxes {
    /// Whether it leaves each axis blank.
    blank: Vec<bool>,
    holds_trial: bool,
}

impl<'a> PointKeys<'a> {
    pub(super) fn of(state: &'a RunSetState) -> Self {
        let dimensions = expandable_dimensions(state);
        let mut values = HashMap::new();
        for (axis, dimension) in dimensions.iter().enumerate() {
            for (place, value) in dimension.values.iter().enumerate() {
                values.entry(value.id.as_str()).or_insert((axis, place));
            }
        }
        let corners = state
            .enabled_corners()
            .map(|corner| {
                let axes = CornerAxes {
                    blank: dimensions
                        .iter()
                        .map(|dimension| corner.value_for(&dimension.id).is_none())
                        .collect(),
                    holds_trial: corner.sample.is_some(),
                };
                (corner.id.as_str(), axes)
            })
            .collect();
        Self {
            excluded: &state.composition.excluded_points,
            paired: state.composition.mode == RunSetCompositionMode::Zipped,
            lengths: dimensions
                .iter()
                .map(|dimension| dimension.values.len())
                .collect(),
            values,
            corners,
        }
    }

    /// The keys of `state`'s points, or `None` where it declares none exactly,
    /// as [`resolve_space`] resolves to none: a value does not read, or paired
    /// rows have different numbers of values.
    #[must_use]
    pub fn declared(state: &'a RunSetState) -> Option<Self> {
        let dimensions = expandable_dimensions(state);
        let pairs = state.composition.mode != RunSetCompositionMode::Zipped
            || paired_length(&dimensions).is_some();
        (pairs && every_value_reads(state, &dimensions)).then(|| Self::of(state))
    }

    /// Whether the run reaches the point `key` names: the space has it, and it
    /// is not switched off.
    #[must_use]
    pub fn runs(&self, key: &str) -> bool {
        self.contains(key) && !self.excluded.contains(key)
    }

    /// Whether the declared space has the point `key` names, switched off or
    /// not.
    pub(super) fn contains(&self, key: &str) -> bool {
        let mut corner: Option<&CornerAxes> = None;
        let mut places: Vec<Option<usize>> = vec![None; self.lengths.len()];
        // The nominal point of a space with no axis has an empty key.
        for id in key.split(POINT_KEY_SEPARATOR).filter(|_| !key.is_empty()) {
            let twice = match (self.corners.get(id), self.values.get(id)) {
                (Some(named), _) => corner.replace(named).is_some(),
                (None, Some((axis, place))) => places[*axis].replace(*place).is_some(),
                (None, None) => return false,
            };
            if twice {
                return false;
            }
        }
        // One value of every axis left to the sweep, and of no other.
        let swept = |axis: usize| corner.is_none_or(|corner| corner.blank[axis]);
        if (0..places.len()).any(|axis| places[axis].is_some() != swept(axis)) {
            return false;
        }
        // A paired space holds only the points whose coordinates share one
        // position on every axis of more than one value.
        let mut paired = places
            .iter()
            .zip(&self.lengths)
            .filter(|(_, length)| self.paired && **length != 1)
            .filter_map(|(place, _)| *place);
        let first = paired.next();
        paired.all(|place| Some(place) == first)
    }

    /// Whether the point `key` names is made by a switched-on corner that
    /// holds a trial.
    pub(super) fn holds_trial(&self, key: &str) -> bool {
        key.split(POINT_KEY_SEPARATOR)
            .filter_map(|id| self.corners.get(id))
            .any(|corner| corner.holds_trial)
    }
}

/// Whether the point `key` names was told apart by fewer axes than the space
/// has now: its values are all listed still, and it has none on some axis
/// that was added or switched on since.
pub(super) fn has_fewer_axes(state: &RunSetState, key: &str) -> bool {
    let (axes, ids) = parts_of_key(state, key);
    let listed = |id: &&str| {
        axes.iter()
            .any(|axis| axis.values.iter().any(|value| value.id == **id))
    };
    ids.iter().all(listed) && axes.iter().any(|axis| !key_names(key, &axis.id))
}

/// The point `key` names, with the corner that makes it and a value for each
/// axis its key holds one of, in declaration order; `None` where the declared
/// space has no such point.
#[must_use]
pub fn point_of_key<'a>(state: &'a RunSetState, key: &str) -> Option<RunSetPoint<'a>> {
    if !PointKeys::of(state).contains(key) {
        return None;
    }
    let ids: Vec<&str> = key.split(POINT_KEY_SEPARATOR).collect();
    let coordinates = expandable_dimensions(state)
        .into_iter()
        .filter_map(|dimension| {
            let value = dimension
                .values
                .iter()
                .find(|value| ids.contains(&value.id.as_str()))?;
            Some((dimension, value))
        })
        .collect();
    Some(RunSetPoint {
        coordinates,
        corner: state
            .enabled_corners()
            .find(|corner| ids.contains(&corner.id.as_str())),
        trial: None,
    })
}

/// The point the corner named `corner` makes, or a swept point where that is
/// `None`, at `values`: one for each axis that is switched on and that the
/// corner leaves to the sweep, in declaration order, each written any way the
/// axis reads. Refused where the declared space has no such point.
pub fn point_at<'a>(
    state: &'a RunSetState,
    corner: Option<&str>,
    values: &[&str],
) -> Result<RunSetPoint<'a>, String> {
    let corner = corner
        .map(|name| {
            state
                .enabled_corners()
                .find(|corner| corner.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| format!("no corner {name} is switched on."))
        })
        .transpose()?;
    let mut axes = expandable_dimensions(state);
    if let Some(corner) = corner {
        axes = left_blank(corner, &axes);
    }
    // A model file's row left to the test has the one value, with no words.
    let follows = |dimension: &RunSetDimension| dimension.written.follows_test(dimension.kind());
    let taken = axes.iter().filter(|row| !follows(row)).count();
    if values.len() != taken {
        return Err(format!(
            "it gives {} values where the rows that are swept take {taken}.",
            values.len(),
        ));
    }
    let mut given = values.iter();
    let coordinates = axes
        .into_iter()
        .map(|dimension| {
            let text = if follows(dimension) {
                ""
            } else {
                given.next().copied().unwrap_or_default()
            };
            let kind = dimension.kind();
            let id = super::value_id(
                &dimension.id,
                super::read_value(text, kind).ok(),
                &super::read_sections(text, kind),
            );
            let value = dimension.values.iter().find(|value| value.id == id);
            value
                .map(|value| (dimension, value))
                .ok_or_else(|| format!("the row {} does not list {text}.", dimension.name))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let point = RunSetPoint {
        coordinates,
        corner,
        trial: None,
    };
    if PointKeys::of(state).contains(&point.space_key()) {
        Ok(point)
    } else {
        Err("the paired rows do not make this point.".to_owned())
    }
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
    if state.composition.filters() {
        points.retain(|point| {
            !state
                .composition
                .excluded_points
                .contains(&point.space_key())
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
    let space = compose_space(state)?;
    if state.mode == super::RunMode::MonteCarlo {
        return monte_carlo_points(state, &space);
    }
    Some(space)
}

/// The points of the declared space the run reaches, whatever it does at
/// them: a sweep solves exactly these, and a Monte Carlo run draws its
/// trials at each of them.
#[must_use]
pub fn resolve_space(state: &RunSetState) -> Option<Vec<RunSetPoint<'_>>> {
    retained(state, &compose_space(state)?)
}

/// The declared space before any exclusion: the named corners' points, then
/// the swept combinations.
fn compose_space(state: &RunSetState) -> Option<Vec<RunSetPoint<'_>>> {
    let dimensions: Vec<&RunSetDimension> = expandable_dimensions(state);
    if !every_value_reads(state, &dimensions) {
        return None;
    }

    let mode = state.composition.mode;
    let mut points = Vec::new();
    for corner in state.enabled_corners() {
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

/// A Monte Carlo run's points over the declared space `space`: each point
/// at its own conditions first, where the setup runs the nominal first, then
/// every trial in trial order, each at every point in the space's order.
///
/// A point that holds a trial of an earlier run is fixed: it is solved once,
/// with the points run at their own conditions whether or not the run runs
/// the nominal first, and draws none of the run's trials.
fn monte_carlo_points<'a>(
    state: &RunSetState,
    space: &[RunSetPoint<'a>],
) -> Option<Vec<RunSetPoint<'a>>> {
    let setup = &state.monte_carlo;
    let fixed: Vec<&RunSetPoint<'a>> = space
        .iter()
        .filter(|point| setup.nominal_first || point.held_sample().is_some())
        .collect();
    let drawn: Vec<&RunSetPoint<'a>> = space
        .iter()
        .filter(|point| point.held_sample().is_none())
        .collect();
    let count = drawn
        .len()
        .checked_mul(setup.trials as usize)?
        .checked_add(fixed.len())?;
    let mut points = Vec::new();
    points.try_reserve_exact(count).ok()?;
    points.extend(fixed.into_iter().cloned());
    for trial in setup.trial_numbers() {
        points.extend(drawn.iter().map(|point| RunSetPoint {
            trial: Some(trial),
            ..(*point).clone()
        }));
    }
    Some(points)
}

/// How a trial is named wherever its point is: "Trial 7".
#[must_use]
pub fn trial_label(trial: u64) -> String {
    rspice_results::provenance::trial_point_name("", trial)
}

/// Whether every value of `dimensions` reads, and every value a switched-on
/// corner gives one of them.
fn every_value_reads(state: &RunSetState, dimensions: &[&RunSetDimension]) -> bool {
    dimensions.iter().all(|dimension| {
        dimension.values.iter().all(RunSetValue::reads)
            && state
                .enabled_corners()
                .filter_map(|corner| corner.value_for(&dimension.id))
                .all(RunSetValue::reads)
    })
}

/// How many points `dimensions` make when they step together: the length
/// their axes of other than one value share, or `None` where they differ.
fn paired_length(dimensions: &[&RunSetDimension]) -> Option<usize> {
    let mut lengths = dimensions
        .iter()
        .map(|dimension| dimension.values.len())
        .filter(|length| *length != 1);
    let first = lengths.next().unwrap_or(1);
    lengths.all(|length| length == first).then_some(first)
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
            let length = paired_length(dimensions)?;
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
