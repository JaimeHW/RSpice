//! Fail-closed validation of a run set, and the forecast it resolves to.
//!
//! Validation answers one question: may this space run exactly as declared? Every refusal carries a stable identity so the page can
//! point at the control that caused it, and so a refusal keeps its meaning when
//! its wording changes.

use std::collections::HashSet;

use super::{
    RunSetCompositionMode, RunSetDimensionKind, RunSetState, RunSetTargets, WrittenValues,
    read_value,
};
use crate::analysis_kind::AnalysisKind;

/// One refusal, identified by a stable code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSetError {
    /// Stable code, e.g. `RUNSET-ZIP-LENGTH`.
    pub id: &'static str,
    /// The dimension the refusal is about, when it is about one.
    pub dimension_id: Option<String>,
    /// The named corner the refusal is about, when it is about one.
    pub corner_id: Option<String>,
    /// What is wrong, in the words the user needs to fix it.
    pub message: String,
    /// The same refusal in a few words, for a line with room for no more:
    /// `paired rows don't match`. `None` where the message's first clause is
    /// short enough to say it.
    pub short: Option<&'static str>,
}

impl RunSetError {
    pub(super) fn global(id: &'static str, message: impl Into<String>) -> Self {
        Self {
            id,
            dimension_id: None,
            corner_id: None,
            message: message.into(),
            short: None,
        }
    }

    /// The same refusal, said in `words` where a line has room for no more.
    #[must_use]
    pub(super) fn in_short(mut self, words: &'static str) -> Self {
        self.short = Some(words);
        self
    }

    pub(super) fn about(id: &'static str, dimension_id: &str, message: impl Into<String>) -> Self {
        Self {
            dimension_id: Some(dimension_id.to_owned()),
            ..Self::global(id, message)
        }
    }

    /// A refusal about the named corner `corner_id`.
    pub(super) fn on_corner(id: &'static str, corner_id: &str, message: impl Into<String>) -> Self {
        Self {
            corner_id: Some(corner_id.to_owned()),
            ..Self::global(id, message)
        }
    }
}

/// An advisory that does not block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSetWarning {
    pub id: &'static str,
    pub message: String,
}

use super::{RunSetForecast, RunSetStatus};

/// The complete result of validating a run set.
#[derive(Debug, Clone, PartialEq)]
pub struct RunSetValidation {
    pub status: RunSetStatus,
    pub errors: Vec<RunSetError>,
    pub warnings: Vec<RunSetWarning>,
    pub forecast: RunSetForecast,
}

impl RunSetValidation {
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.status == RunSetStatus::Ready
    }

    pub fn push_global_error(&mut self, id: &'static str, message: impl Into<String>) {
        self.errors.push(RunSetError::global(id, message));
        self.status = RunSetStatus::Invalid;
    }
}

/// Validate the Run Set against the enabled analysis kinds, the exact queue
/// cardinality and the variables and sources of the active plan.
#[must_use]
pub fn validate_for_plan(
    state: &RunSetState,
    enabled_analysis_kinds: &[AnalysisKind],
    exact_task_count: Option<usize>,
    targets: &RunSetTargets,
) -> RunSetValidation {
    let mut validation = validate_with_task_count(
        state,
        enabled_analysis_kinds.len(),
        exact_task_count,
        targets,
    );
    if enabled_analysis_kinds.is_empty() {
        validation.push_global_error(
            "RUNSET-PLAN-EMPTY",
            "No analysis is switched on; switch one on to run.",
        );
    }
    validation
}

/// Validate `state` against a plan with `enabled_analysis_count` analyses.
///
/// The analysis count is a parameter rather than a field because it is owned by
/// the analysis plan; a run set that stored its own copy would report a task
/// count the plan had already contradicted.
#[must_use]
pub fn validate(state: &RunSetState, enabled_analysis_count: usize) -> RunSetValidation {
    validate_with_task_count(
        state,
        enabled_analysis_count,
        None,
        &RunSetTargets::unchecked(),
    )
}

/// Validate with an exact plan-aware queue cardinality.
///
/// Most analyses contribute one queue task per Run Set point, so callers can
/// use [`validate`]. Temperature and Corner declarations additionally create
/// their point solves and one family-assembly task when the global space is
/// reference-only. The Simulation Studio computes that exact count from the
/// enabled drafts and supplies it here so the forecast describes the queue
/// the run will make. An axis naming a variable or a
/// source `targets` does not hold is refused on that axis.
#[must_use]
pub fn validate_with_task_count(
    state: &RunSetState,
    enabled_analysis_count: usize,
    exact_task_count: Option<usize>,
    targets: &RunSetTargets,
) -> RunSetValidation {
    #[cfg(any(test, feature = "derivation-test-observation"))]
    crate::cost_probe::record(crate::cost_probe::Derivation::RunSetValidation);
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    let mut seen_dimension_ids: Vec<&str> = Vec::new();
    // A set, not a list: a range as long as the machine holds is checked
    // in one pass rather than every value against every other.
    let mut seen_value_ids: HashSet<&str> = HashSet::new();
    let mut seen_kinds: Vec<RunSetDimensionKind> = Vec::new();
    let mut parameter_authorities: Vec<(&str, String)> = Vec::new();
    let mut source_authorities: Vec<(&str, String)> = Vec::new();
    let mut part_authorities: Vec<(&str, String, String)> = Vec::new();
    let mut supply_authorities: Vec<(&str, Vec<String>)> = Vec::new();
    let mut file_authorities: Vec<(&str, String)> = Vec::new();

    for dimension in &state.dimensions {
        if dimension.id.trim().is_empty() || seen_dimension_ids.contains(&dimension.id.as_str()) {
            errors.push(RunSetError::about(
                "RUNSET-DIMENSION-ID",
                &dimension.id,
                "This test's saved corners and sweeps are damaged: two sweeps share one name.",
            ));
        }
        seen_dimension_ids.push(&dimension.id);

        for value in &dimension.values {
            let first_seen = seen_value_ids.insert(value.id.as_str());
            if value.id.trim().is_empty() || !first_seen {
                errors.push(RunSetError::about(
                    "RUNSET-VALUE-ID",
                    &dimension.id,
                    "This test's saved corners and sweeps are damaged: two values share one name.",
                ));
            }
        }

        if !dimension.enabled {
            continue;
        }

        if !dimension.kind().allows_multiple_authorities() && seen_kinds.contains(&dimension.kind())
        {
            errors.push(RunSetError::about(
                "RUNSET-DIMENSION-KIND",
                &dimension.id,
                format!(
                    "The engine binds one {} per point, so only one {} dimension may be enabled.",
                    dimension.kind().as_str(),
                    dimension.kind().as_str()
                ),
            ));
        }
        seen_kinds.push(dimension.kind());

        if let Some(reason) = dimension.target.standing(targets) {
            errors.push(RunSetError::about(
                "RUNSET-TARGET",
                &dimension.id,
                format!("{}: {reason}", dimension.name),
            ));
        } else {
            let id = dimension.id.as_str();
            if let Some(name) = dimension.target.variable() {
                parameter_authorities.push((id, name.to_owned()));
            }
            if let Some(name) = dimension.target.source() {
                source_authorities.push((id, name.to_owned()));
            }
            if let Some((part, parameter)) = dimension.target.instance_parameter() {
                part_authorities.push((id, part.to_string(), parameter.to_owned()));
            }
            if dimension.kind() == RunSetDimensionKind::Supply {
                supply_authorities.push((id, dimension.target.supply_sources().to_vec()));
            }
            if let Some(file) = dimension.target.model_file() {
                file_authorities.push((id, file.to_owned()));
                // Each value names sections the file declares.
                if let Some(reason) = dimension
                    .values
                    .iter()
                    .filter(|value| value.reads())
                    .find_map(|value| targets.sections_of(file, &value.sections).err())
                {
                    errors.push(RunSetError::about(
                        "RUNSET-VALUE-SOURCE",
                        &dimension.id,
                        format!("{}: {reason}", dimension.name),
                    ));
                }
            }
        }
        // A unit written on the values agrees with what the target carries:
        // checked again here because the axis can be bound to another
        // target, or the variable labelled again, after the values were.
        if let Some((quantity, takes)) = targets.takes(&dimension.target)
            && let Some(reason) = dimension.written().disagreement(quantity, &takes)
        {
            errors.push(RunSetError::about(
                "RUNSET-VALUE-UNIT",
                &dimension.id,
                format!("{}: {reason}", dimension.name),
            ));
        }
        if let Some(reason) = dimension.written().repeat(dimension.kind()) {
            errors.push(RunSetError::about(
                "RUNSET-VALUE-REPEAT",
                &dimension.id,
                format!("{}: {reason}", dimension.name),
            ));
        }
        if dimension.values.is_empty() {
            errors.push(RunSetError::about(
                "RUNSET-EMPTY-DIMENSION",
                &dimension.id,
                "Enabled dimensions require at least one typed value.",
            ));
        }

        let invalid: Vec<&str> = dimension
            .values
            .iter()
            .filter(|value| {
                !value.reads()
                    || value.follows_test() && dimension.kind() != RunSetDimensionKind::ModelSection
            })
            .map(|value| value.lexical.as_str())
            .collect();
        if !invalid.is_empty() {
            let detail = invalid.join(", ");
            let message = match dimension.kind() {
                RunSetDimensionKind::ModelSection => format!("{detail} names no section."),
                RunSetDimensionKind::Supply => {
                    format!("{detail} is not a positive supply voltage.")
                }
                RunSetDimensionKind::Temperature => {
                    format!("{detail} is not a temperature above absolute zero.")
                }
                RunSetDimensionKind::Parameter
                | RunSetDimensionKind::Source
                | RunSetDimensionKind::InstanceParameter => {
                    format!("{detail} is not a finite SPICE quantity.")
                }
            };
            errors.push(RunSetError::about(
                "RUNSET-VALUE-SOURCE",
                &dimension.id,
                format!("{message} Correct it before running."),
            ));
        }
    }

    for (index, (dimension_id, authority)) in parameter_authorities.iter().enumerate() {
        if parameter_authorities[..index]
            .iter()
            .any(|(_, existing)| existing.eq_ignore_ascii_case(authority))
        {
            errors.push(RunSetError::about(
                "RUNSET-AUTHORITY-COLLISION",
                dimension_id,
                format!("More than one enabled axis sets the variable {authority}; keep one."),
            ));
        }
    }
    for (index, (dimension_id, file)) in file_authorities.iter().enumerate() {
        if file_authorities[..index]
            .iter()
            .any(|(_, existing)| existing.eq_ignore_ascii_case(file))
        {
            errors.push(RunSetError::about(
                "RUNSET-AUTHORITY-COLLISION",
                dimension_id,
                format!("More than one enabled row sets the sections of {file}; keep one."),
            ));
        }
    }
    for (index, (dimension_id, part, parameter)) in part_authorities.iter().enumerate() {
        if part_authorities[..index]
            .iter()
            .any(|(_, other, other_parameter)| {
                other.eq_ignore_ascii_case(part) && other_parameter.eq_ignore_ascii_case(parameter)
            })
        {
            errors.push(RunSetError::about(
                "RUNSET-AUTHORITY-COLLISION",
                dimension_id,
                format!("More than one enabled axis sets {part} {parameter}; keep one."),
            ));
        }
    }
    // A part's row on a source's own value sets that source too.
    for (dimension_id, part, _) in part_authorities
        .iter()
        .filter(|(_, _, parameter)| sets_own_value(parameter))
    {
        // Only a source at the top of the deck has a row of its own.
        let part = part.strip_prefix('/').unwrap_or(part);
        let set_by_source = source_authorities
            .iter()
            .find(|(_, source)| source.eq_ignore_ascii_case(part))
            .map(|(id, _)| *id);
        let set_by_supply = || {
            supply_authorities
                .iter()
                .find(|(_, sources)| {
                    sources
                        .iter()
                        .any(|source| source.eq_ignore_ascii_case(part))
                })
                .map(|(id, _)| *id)
        };
        if let Some(other) = set_by_source.or_else(set_by_supply) {
            errors.push(source_set_twice(state, dimension_id, part, other));
        }
    }
    for (index, (dimension_id, authority)) in source_authorities.iter().enumerate() {
        if source_authorities[..index]
            .iter()
            .any(|(_, existing)| existing.eq_ignore_ascii_case(authority))
        {
            errors.push(RunSetError::about(
                "RUNSET-AUTHORITY-COLLISION",
                dimension_id,
                format!("More than one enabled axis sets the source {authority}; keep one."),
            ));
        }
        if let Some((supply_id, _)) = supply_authorities.iter().find(|(_, sources)| {
            sources
                .iter()
                .any(|source| source.eq_ignore_ascii_case(authority))
        }) {
            errors.push(source_set_twice(state, dimension_id, authority, supply_id));
        }
    }

    corner_errors(state, targets, &mut errors);

    // Paired rows step together and a shorter one is not repeated to fill
    // the gap, so each row shorter than the longest it is paired with is
    // refused at that row, naming the row it must match.
    let paired = state.paired_rows();
    if let Some(longest) = paired
        .iter()
        .min_by_key(|row| std::cmp::Reverse(row.values().len()))
    {
        let most = longest.values().len();
        for row in paired.iter().filter(|row| row.values().len() < most) {
            errors.push(
                RunSetError::about(
                    "RUNSET-ZIP-LENGTH",
                    &row.id,
                    format!(
                        "{} values, but {} is paired with {}, which has {most}. Paired rows \
                         step together, so give both the same number of values.",
                        row.values().len(),
                        row.name,
                        longest.name
                    ),
                )
                .in_short("paired rows don't match"),
            );
        }
    }

    let composed_count = space_point_count(state);

    let excluded = classify_exclusions(state);
    // A warning, not a refusal: widening or retyping an axis legitimately
    // strands an exclusion, and blocking the whole space until a key that
    // names nothing is hunted down would punish the edit rather than the
    // mistake. The exclusion is kept and named, so restoring the values it
    // was placed on restores it.
    let (widened, gone): (Vec<&String>, Vec<&String>) = excluded
        .unknown
        .iter()
        .partition(|key| super::points::has_fewer_axes(state, key));
    let named = |keys: &[&String]| {
        let mut named: Vec<String> = keys
            .iter()
            .take(NAMED_EXCLUSIONS)
            .map(|key| super::point_key_label(state, key))
            .collect();
        if keys.len() > NAMED_EXCLUSIONS {
            named.push(format!("and {} more", keys.len() - NAMED_EXCLUSIONS));
        }
        named.join("; ")
    };
    if !gone.is_empty() {
        let named = named(&gone);
        warnings.push(RunSetWarning {
            id: "RUNSET-EXCLUSION-UNKNOWN",
            message: match gone.len() {
                1 => format!(
                    "One point that was cleared is no longer in the table: {named}. It is \
                     cleared again if its values return."
                ),
                count => format!(
                    "{count} points that were cleared are no longer in the table: {named}. They \
                     are cleared again if their values return."
                ),
            },
        });
    }
    if !widened.is_empty() {
        let named = named(&widened);
        warnings.push(RunSetWarning {
            id: "RUNSET-EXCLUSION-WIDENED",
            message: match widened.len() {
                1 => format!(
                    "One point was cleared when the table had fewer rows, and its points are on \
                     again: {named}."
                ),
                count => format!(
                    "{count} points were cleared when the table had fewer rows, and their points \
                     are on again: {named}."
                ),
            },
        });
    }

    let point_count = deterministic_point_count(state, &excluded);
    if point_count == 0 {
        errors.push(RunSetError::global(
            "RUNSET-ALL-POINTS-EXCLUDED",
            format!(
                "Every one of the {composed_count} points is excluded, so nothing would run. \
                 Restore at least one point or widen a row."
            ),
        ));
    }

    let analyses = enabled_analysis_count;
    let task_count = exact_task_count.or_else(|| point_count.checked_mul(analyses));
    if task_count.is_none() {
        errors.push(RunSetError::global(
            "RUNSET-CARDINALITY-OVERFLOW",
            "Exact task cardinality exceeds safe deterministic representation.",
        ));
    }
    let task_count = task_count.unwrap_or(usize::MAX);

    // The tasks the run makes, reckoned from the axes as written and held
    // against the machine before a single point is expanded.
    let tasks_made = exact_task_count.map_or_else(
        || reckoned_point_count(state, &excluded) * analyses as f64,
        |count| count as f64,
    );
    if let Some(refusal) =
        targets
            .machine
            .refusal("These rows and corners make", tasks_made, "tasks")
    {
        errors.push(RunSetError::global(
            "RUNSET-MACHINE",
            format!("{refusal} Take out rows or corners, or switch analyses off."),
        ));
    }

    RunSetValidation {
        status: if errors.is_empty() {
            RunSetStatus::Ready
        } else {
            RunSetStatus::Invalid
        },
        errors,
        warnings,
        forecast: RunSetForecast {
            point_count,
            enabled_analysis_count: analyses,
            task_count,
        },
    }
}

/// Whether a part's `parameter` is the value its drawing shows, which for a
/// source is what a source row or a supply row sets.
fn sets_own_value(parameter: &str) -> bool {
    parameter.eq_ignore_ascii_case(super::target::PRINCIPAL_VALUE)
        || parameter.eq_ignore_ascii_case("dc")
}

/// The refusal of the row `dimension_id`, which sets a `source` the row
/// `other` sets already.
fn source_set_twice(
    state: &RunSetState,
    dimension_id: &str,
    source: &str,
    other: &str,
) -> RunSetError {
    RunSetError::about(
        "RUNSET-AUTHORITY-COLLISION",
        dimension_id,
        format!(
            "The source {source} is also set by the axis {}; one point cannot give a source two \
             values.",
            state
                .dimension(other)
                .map_or(other, |axis| axis.name.as_str())
        ),
    )
}

/// What stops the corners from running, each refusal about its corner and
/// naming it: a name missing, not one line, or held by an earlier corner;
/// and, on a switched-on corner, a value given to an axis the run set no
/// longer has, or one its switched-on axis does not read. A switched-off
/// corner makes no point, so only its name is checked; a value on a
/// switched-off axis does nothing until the axis is switched on, and is
/// checked then.
fn corner_errors(state: &RunSetState, targets: &RunSetTargets, errors: &mut Vec<RunSetError>) {
    let mut seen_ids: HashSet<&str> = HashSet::new();
    for (index, corner) in state.corners.iter().enumerate() {
        let refuse = |id, message: String| RunSetError::on_corner(id, &corner.id, message);
        let name = corner.name.trim();
        if corner.id.trim().is_empty() || !seen_ids.insert(corner.id.as_str()) {
            errors.push(refuse(
                "RUNSET-CORNER-ID",
                format!(
                    "{} is listed twice; remove it and add it again.",
                    if name.is_empty() { "A corner" } else { name }
                ),
            ));
        }
        if name.is_empty() {
            errors.push(refuse(
                "RUNSET-CORNER-NAME",
                "A corner has no name; give it one.".to_owned(),
            ));
        } else if name.chars().any(char::is_control) {
            errors.push(refuse(
                "RUNSET-CORNER-NAME",
                format!(
                    "The corner {} has a name of more than one line; write it on one.",
                    name.escape_debug()
                ),
            ));
        } else if state.corners[..index]
            .iter()
            .any(|earlier| earlier.is_named(name))
        {
            errors.push(refuse(
                "RUNSET-CORNER-NAME",
                format!("Two corners are named {name}; give each its own name."),
            ));
        }
        if !corner.enabled {
            continue;
        }
        for (axis_id, value) in corner.values() {
            let Some(dimension) = state.dimension(axis_id) else {
                errors.push(refuse(
                    "RUNSET-CORNER-AXIS",
                    format!(
                        "{name} gives {} to a row that is gone; clear that value.",
                        value.lexical
                    ),
                ));
                continue;
            };
            if !dimension.enabled {
                continue;
            }
            let reason = if dimension.kind() == RunSetDimensionKind::ModelSection {
                if value.sections.is_empty() {
                    Some(format!("{} names no section.", value.lexical))
                } else {
                    dimension
                        .target
                        .model_file()
                        .and_then(|file| targets.sections_of(file, &value.sections).err())
                }
            } else {
                read_value(&value.lexical, dimension.kind()).err()
            };
            let reason = reason.or_else(|| {
                let (quantity, takes) = targets.takes(&dimension.target)?;
                WrittenValues::List {
                    values: vec![value.lexical.clone()],
                }
                .disagreement(quantity, &takes)
            });
            if let Some(reason) = reason {
                errors.push(refuse(
                    "RUNSET-CORNER-VALUE",
                    format!("{name}: {}: {reason}", dimension.name),
                ));
            }
        }
    }
}

/// How many of the exclusions that name no point the warning about them
/// spells before it counts the rest.
const NAMED_EXCLUSIONS: usize = 4;

/// How the declared exclusions stand against the current space.
#[derive(Default)]
struct ExclusionStanding {
    /// Exclusions that name a point the space contains, and so shorten it.
    applied: usize,
    /// How many of those name a point a corner holding a trial makes.
    applied_held: usize,
    /// Exclusions that name no point of the current space.
    unknown: Vec<String>,
}

/// How many values each enabled axis contributes. A scalar axis counts as one.
fn axis_lengths(state: &RunSetState) -> Vec<usize> {
    state
        .enabled_dimensions()
        .map(|dimension| dimension.values.len().max(1))
        .collect()
}

/// How many values each enabled axis `corner` leaves blank contributes to
/// the corner's points.
fn corner_lengths(state: &RunSetState, corner: &super::RunSetCorner) -> Vec<usize> {
    state
        .enabled_dimensions()
        .filter(|dimension| corner.value_for(&dimension.id).is_none())
        .map(|dimension| dimension.values.len().max(1))
        .collect()
}

/// How many combinations axes of `lengths` make under `mode`.
fn combined_count(lengths: &[usize], mode: RunSetCompositionMode) -> usize {
    if lengths.is_empty() {
        1
    } else if mode == RunSetCompositionMode::Zipped {
        lengths.iter().copied().max().unwrap_or(1)
    } else {
        lengths
            .iter()
            .try_fold(1usize, |total, length| total.checked_mul(*length))
            .unwrap_or(usize::MAX)
    }
}

/// [`combined_count`] as a number however large it is.
fn reckoned_count(lengths: &[usize], mode: RunSetCompositionMode) -> f64 {
    if lengths.is_empty() {
        1.0
    } else if mode == RunSetCompositionMode::Zipped {
        lengths.iter().copied().max().unwrap_or(1) as f64
    } else {
        lengths.iter().map(|length| *length as f64).product()
    }
}

/// How many points the declared space composes to, before any exclusion:
/// the swept combinations and every switched-on corner's points.
///
/// A product, not a walk: the size of a matrix follows from the lengths of its
/// axes, and a zipped composition pairs them instead, so its size is the
/// longest. Nothing here expands anything.
fn space_point_count(state: &RunSetState) -> usize {
    let mode = state.composition.mode;
    state
        .enabled_corners()
        .map(|corner| combined_count(&corner_lengths(state, corner), mode))
        .try_fold(
            combined_count(&axis_lengths(state), mode),
            |total, count| total.checked_add(count),
        )
        .unwrap_or(usize::MAX)
}

/// How many points of the declared space the switched-on corners that hold
/// a trial make, before any exclusion.
fn held_point_count(state: &RunSetState) -> usize {
    let mode = state.composition.mode;
    state
        .enabled_corners()
        .filter(|corner| corner.sample.is_some())
        .map(|corner| combined_count(&corner_lengths(state, corner), mode))
        .try_fold(0usize, |total, count| total.checked_add(count))
        .unwrap_or(usize::MAX)
}

/// Why `machine` cannot hold the points `state` declares, reckoned from its
/// axes before any point is expanded, or `None` when it can: a surface that
/// expands the space asks first.
#[must_use]
pub fn space_refusal(state: &RunSetState, machine: &super::RunSetMachine) -> Option<String> {
    machine.refusal(
        "These rows and corners make",
        reckoned_point_count(state, &classify_exclusions(state)),
        "points",
    )
}

/// How many points the run solves over `space` points of the declared
/// space, `held` of them made by corners that hold a trial: each point once
/// in a sweep. A Monte Carlo run solves each point once per trial, and once
/// more at its own conditions where it runs the nominal first; a point that
/// holds a trial is fixed, and solved once.
fn solve_count(state: &RunSetState, space: usize, held: usize) -> usize {
    if state.mode != super::RunMode::MonteCarlo {
        return space;
    }
    let setup = &state.monte_carlo;
    let fixed = if setup.nominal_first { space } else { held };
    space
        .saturating_sub(held)
        .checked_mul(setup.trials as usize)
        .and_then(|drawn| drawn.checked_add(fixed))
        .unwrap_or(usize::MAX)
}

/// [`solve_count`] as a number however large it is.
fn reckoned_solve_count(state: &RunSetState, space: f64, held: f64) -> f64 {
    if state.mode != super::RunMode::MonteCarlo {
        return space;
    }
    let setup = &state.monte_carlo;
    let fixed = if setup.nominal_first { space } else { held };
    (space - held).max(0.0) * f64::from(setup.trials) + fixed
}

/// [`deterministic_point_count`] as a number however large it is, for what a
/// machine is asked to hold: a count past what a `usize` holds is still a
/// count.
fn reckoned_point_count(state: &RunSetState, excluded: &ExclusionStanding) -> f64 {
    let mode = state.composition.mode;
    let held = state
        .enabled_corners()
        .filter(|corner| corner.sample.is_some())
        .map(|corner| reckoned_count(&corner_lengths(state, corner), mode))
        .sum::<f64>();
    let composed = reckoned_count(&axis_lengths(state), mode)
        + state
            .enabled_corners()
            .map(|corner| reckoned_count(&corner_lengths(state, corner), mode))
            .sum::<f64>();
    reckoned_solve_count(
        state,
        (composed - excluded.applied as f64).max(0.0),
        (held - excluded.applied_held as f64).max(0.0),
    )
}

/// The points the run resolves to: the points of the space less those
/// switched off, each as many times as the run solves it.
#[must_use]
fn deterministic_point_count(state: &RunSetState, excluded: &ExclusionStanding) -> usize {
    solve_count(
        state,
        space_point_count(state).saturating_sub(excluded.applied),
        held_point_count(state).saturating_sub(excluded.applied_held),
    )
}

/// The point count the forecast reports — the number an unnarrowed analysis is
/// priced at — without the findings around it.
///
/// The studio's workload projection needs exactly this, and reading it through
/// a whole validation would allocate and throw away a second set of errors and
/// warnings on every frame. Deriving it here keeps the number the page prices
/// with and the number the page validates against the same one.
#[must_use]
pub fn forecast_point_count(state: &RunSetState) -> usize {
    deterministic_point_count(state, &classify_exclusions(state))
}

/// Sort the points switched off into the ones that remove a point of the
/// current space and the ones that no longer name one.
fn classify_exclusions(state: &RunSetState) -> ExclusionStanding {
    let mut standing = ExclusionStanding::default();
    if state.composition.excluded_points.is_empty() {
        return standing;
    }
    let space = super::PointKeys::of(state);
    for key in &state.composition.excluded_points {
        if space.contains(key) {
            standing.applied += 1;
            standing.applied_held += usize::from(space.holds_trial(key));
        } else {
            standing.unknown.push(key.clone());
        }
    }
    standing
}
