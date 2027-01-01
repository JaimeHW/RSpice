//! Run-set edits as transactions.
//!
//! Every command either takes effect completely or leaves the state exactly as
//! it was, and either way produces a receipt naming what was attempted, the
//! revisions it moved between, and a digest of that record. A blocked command
//! keeps the invalid input visible: nothing is silently corrected, and no task
//! matrix is created.

use super::validate::RunSetError;
use super::{
    RunSetComposition, RunSetCompositionMode, RunSetCorner, RunSetDimension, RunSetDimensionKind,
    RunSetState, RunSetTargets,
};

/// A command against a run set.
#[derive(Debug, Clone, PartialEq)]
pub enum RunSetAction {
    /// Declare a new dimension. Named parameter/source authorities may repeat
    /// their kind; singleton environment kinds may not.
    AddDimension(RunSetDimensionKind),
    /// Rename a dimension.
    Rename { id: String, name: String },
    /// Replace a dimension's values from one authored line per value.
    SetValues { id: String, text: String },
    /// Bind a dimension to what `text` names: a variable, a source, or the
    /// supply sources, as the dimension's kind takes.
    SetTarget { id: String, text: String },
    /// Enable or disable a dimension.
    SetEnabled { id: String, enabled: bool },
    /// Remove a dimension.
    RemoveDimension { id: String },
    /// Move a dimension one place earlier or later.
    MoveDimension { id: String, later: bool },
    /// Replace the composition rule.
    SetComposition(RunSetComposition),
    /// Remove one resolved point from the space, named by its point key.
    ExcludePoint { key: String },
    /// Restore one excluded point.
    IncludePoint { key: String },
    /// Add a switched-on corner named `name` that fixes no axis yet.
    AddCorner { name: String },
    /// Add a switched-on corner that holds `sample` and fixes no axis yet,
    /// named by the sample.
    AddTrialCorner {
        sample: Box<super::MonteCarloSample>,
    },
    /// Rename a corner.
    RenameCorner { id: String, name: String },
    /// Switch a corner on or off.
    SetCornerEnabled { id: String, enabled: bool },
    /// Give a corner the value `text` writes for the axis `dimension_id`, or
    /// clear its value there when `text` is blank.
    SetCornerValue {
        id: String,
        dimension_id: String,
        text: String,
    },
    /// Remove a corner.
    RemoveCorner { id: String },
    /// Choose what Run does.
    SetMode(super::RunMode),
    /// Change what an Optimization run searches or aims for.
    Optimization(super::OptimizationEdit),
    /// Change what a Monte Carlo run samples and how.
    MonteCarlo(super::MonteCarloEdit),
}

impl RunSetAction {
    /// Stable command name recorded in the receipt.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::AddDimension(_) => "add-dimension",
            Self::Rename { .. } => "rename-dimension",
            Self::SetValues { .. } => "set-dimension-values",
            Self::SetTarget { .. } => "set-dimension-target",
            Self::SetEnabled { .. } => "set-dimension-enabled",
            Self::RemoveDimension { .. } => "remove-dimension",
            Self::MoveDimension { .. } => "move-dimension",
            Self::SetComposition(_) => "set-composition",
            Self::ExcludePoint { .. } => "exclude-point",
            Self::IncludePoint { .. } => "include-point",
            Self::AddCorner { .. } => "add-corner",
            Self::AddTrialCorner { .. } => "add-trial-corner",
            Self::RenameCorner { .. } => "rename-corner",
            Self::SetCornerEnabled { .. } => "set-corner-enabled",
            Self::SetCornerValue { .. } => "set-corner-value",
            Self::RemoveCorner { .. } => "remove-corner",
            Self::SetMode(_) => "set-run-mode",
            Self::Optimization(edit) => edit.name(),
            Self::MonteCarlo(edit) => edit.name(),
        }
    }

    /// The command as the session's log says it, in the words of the page:
    /// "Temperature: -40, 27, 125". Read against the run set `before` the
    /// command and `after` it, so an axis it removes is still named.
    ///
    /// The line is always one the plan keeps: a list of values too long for
    /// it is counted, from its first value to its last, and a name too long
    /// for it leaves the line unnamed.
    #[must_use]
    pub fn describe(&self, before: &RunSetState, after: &RunSetState) -> String {
        [true, false]
            .into_iter()
            .map(|listed| self.line(before, after, listed))
            .find(|line| fits(line))
            .unwrap_or_else(|| self.unnamed())
    }

    /// [`Self::describe`]'s line, with an axis's values each `listed` or
    /// counted.
    fn line(&self, before: &RunSetState, after: &RunSetState, listed: bool) -> String {
        let named = |state: &RunSetState, id: &str| {
            state
                .dimensions
                .iter()
                .find(|dimension| dimension.id == id)
                .map_or_else(|| id.to_owned(), |dimension| dimension.name.clone())
        };
        let corner = |state: &RunSetState, id: &str| {
            state
                .corner(id)
                .map_or_else(|| id.to_owned(), |corner| corner.name.clone())
        };
        match self {
            Self::AddDimension(_) => {
                let added = after
                    .dimensions
                    .iter()
                    .find(|dimension| before.dimensions.iter().all(|old| old.id != dimension.id))
                    .map_or_else(String::new, |dimension| dimension.name.clone());
                format!("Added axis {added}")
            }
            Self::Rename { id, name } => format!("Renamed axis {} to {name}", named(before, id)),
            Self::SetValues { id, .. } => {
                let values = after
                    .dimensions
                    .iter()
                    .find(|dimension| dimension.id == *id)
                    .map(|dimension| values_line(dimension, listed))
                    .unwrap_or_default();
                format!("{}: {values}", named(after, id))
            }
            Self::SetTarget { id, .. } => {
                let target = after
                    .dimensions
                    .iter()
                    .find(|dimension| dimension.id == *id)
                    .map(|dimension| dimension.target.names_text())
                    .unwrap_or_default();
                format!("{} varies {target}", named(after, id))
            }
            Self::SetEnabled { id, enabled } => format!(
                "Axis {} switched {}",
                named(after, id),
                if *enabled { "on" } else { "off" }
            ),
            Self::RemoveDimension { id } => format!("Removed axis {}", named(before, id)),
            Self::MoveDimension { id, later } => format!(
                "Moved axis {} {}",
                named(after, id),
                if *later { "later" } else { "earlier" }
            ),
            Self::SetComposition(composition) => match composition.mode {
                RunSetCompositionMode::Cartesian => "Axes combined every way".to_owned(),
                RunSetCompositionMode::Zipped => "Axes paired value by value".to_owned(),
            },
            Self::ExcludePoint { key } => {
                format!("Point {} switched off", super::point_key_label(after, key))
            }
            Self::IncludePoint { key } => {
                format!("Point {} switched on", super::point_key_label(after, key))
            }
            Self::AddCorner { name } => format!("Added corner {}", name.trim()),
            Self::AddTrialCorner { sample } => format!(
                "Added corner {}",
                after
                    .corners
                    .last()
                    .map_or_else(|| sample.name(), |corner| corner.name.clone())
            ),
            Self::RenameCorner { id, name } => {
                format!("Renamed corner {} to {}", corner(before, id), name.trim())
            }
            Self::SetCornerEnabled { id, enabled } => format!(
                "Corner {} switched {}",
                corner(after, id),
                if *enabled { "on" } else { "off" }
            ),
            Self::SetCornerValue {
                id, dimension_id, ..
            } => {
                let value = after
                    .corner(id)
                    .and_then(|corner| corner.value_for(dimension_id))
                    .map_or_else(|| "cleared".to_owned(), |value| value.lexical.clone());
                format!(
                    "{}: {} {value}",
                    corner(after, id),
                    named(after, dimension_id)
                )
            }
            Self::RemoveCorner { id } => format!("Removed corner {}", corner(before, id)),
            Self::SetMode(mode) => format!("Run mode: {}", mode.label()),
            Self::Optimization(edit) => edit.describe(),
            Self::MonteCarlo(edit) => edit.describe(),
        }
    }

    /// [`Self::describe`]'s line where the names it holds make it too long
    /// for the plan to keep.
    fn unnamed(&self) -> String {
        let switched = |on: bool| if on { "on" } else { "off" };
        match self {
            Self::AddDimension(_) => "Added an axis".to_owned(),
            Self::Rename { .. } => "Renamed an axis".to_owned(),
            Self::SetValues { .. } => "Set an axis's values".to_owned(),
            Self::SetTarget { .. } => "Changed what an axis varies".to_owned(),
            Self::SetEnabled { enabled, .. } => format!("Switched an axis {}", switched(*enabled)),
            Self::RemoveDimension { .. } => "Removed an axis".to_owned(),
            Self::MoveDimension { later, .. } => {
                format!("Moved an axis {}", if *later { "later" } else { "earlier" })
            }
            Self::SetComposition(composition) => match composition.mode {
                RunSetCompositionMode::Cartesian => "Axes combined every way".to_owned(),
                RunSetCompositionMode::Zipped => "Axes paired value by value".to_owned(),
            },
            Self::ExcludePoint { .. } => "Switched a point off".to_owned(),
            Self::IncludePoint { .. } => "Switched a point on".to_owned(),
            Self::AddCorner { .. } | Self::AddTrialCorner { .. } => "Added a corner".to_owned(),
            Self::RenameCorner { .. } => "Renamed a corner".to_owned(),
            Self::SetCornerEnabled { enabled, .. } => {
                format!("Switched a corner {}", switched(*enabled))
            }
            Self::SetCornerValue { .. } => "Set a corner's value".to_owned(),
            Self::RemoveCorner { .. } => "Removed a corner".to_owned(),
            Self::SetMode(mode) => format!("Run mode: {}", mode.label()),
            Self::Optimization(edit) => edit.describe(),
            Self::MonteCarlo(edit) => edit.describe(),
        }
    }

    /// What the command acts on.
    fn target(&self) -> String {
        match self {
            Self::AddDimension(kind) => kind.as_str().to_owned(),
            Self::Rename { id, .. }
            | Self::SetValues { id, .. }
            | Self::SetTarget { id, .. }
            | Self::SetEnabled { id, .. }
            | Self::RemoveDimension { id }
            | Self::MoveDimension { id, .. }
            | Self::RenameCorner { id, .. }
            | Self::SetCornerEnabled { id, .. }
            | Self::SetCornerValue { id, .. }
            | Self::RemoveCorner { id } => id.clone(),
            Self::AddCorner { name } => name.trim().to_owned(),
            Self::AddTrialCorner { sample } => sample.name(),
            Self::ExcludePoint { key } | Self::IncludePoint { key } => key.clone(),
            Self::SetComposition(composition) => composition.mode.as_str().to_owned(),
            Self::SetMode(mode) => mode.label().to_owned(),
            Self::Optimization(edit) => edit.goal_id().unwrap_or("optimization").to_owned(),
            Self::MonteCarlo(edit) => edit.parameter_id().unwrap_or("monte-carlo").to_owned(),
        }
    }
}

/// The longest line the plan keeps as the description of a change to it.
const PLAN_LINE_CHARACTERS: usize = 512;

/// Whether the plan keeps `line` as a change's description: one line, no
/// longer than it holds.
fn fits(line: &str) -> bool {
    line.chars().count() <= PLAN_LINE_CHARACTERS && !line.contains(['\r', '\n'])
}

/// An axis's values as one line of the log: each value as written where they
/// are `listed`, and otherwise a list counted, from its first value to its
/// last. A range reads as written either way.
fn values_line(dimension: &RunSetDimension, listed: bool) -> String {
    match dimension.written() {
        super::WrittenValues::List { values } if !listed && !values.is_empty() => format!(
            "{} values, {} to {}",
            values.len(),
            values[0],
            values[values.len() - 1]
        ),
        _ => dimension.values_text().replace('\n', ", "),
    }
}

use super::{RunSetReceipt, RunSetReceiptStatus};

/// What a dispatch produced.
#[derive(Debug, Clone)]
pub struct RunSetTransaction {
    pub receipt: RunSetReceipt,
    /// Why the command was refused, in the words the user needs to fix it.
    pub refusal: Option<RunSetError>,
}

impl RunSetTransaction {
    #[must_use]
    pub fn was_adopted(&self) -> bool {
        self.receipt.status == RunSetReceiptStatus::Completed
    }
}

/// Apply `action` to `state`, where an axis may name any variable or source.
///
/// A mutation is applied to a clone and adopted only if it succeeds, so a
/// refused command cannot leave a half-applied edit behind.
pub fn dispatch(state: &mut RunSetState, action: RunSetAction) -> RunSetTransaction {
    dispatch_for_plan(state, action, &RunSetTargets::unchecked())
}

/// Apply `action` to `state`, where an axis may name only the variables and
/// sources in `targets`.
pub fn dispatch_for_plan(
    state: &mut RunSetState,
    action: RunSetAction,
    targets: &RunSetTargets,
) -> RunSetTransaction {
    let before_revision = state.revision;
    let mut next = state.clone();
    let mut refusal: Option<RunSetError> = None;

    match &action {
        RunSetAction::AddDimension(kind) => {
            if !kind.allows_multiple_authorities()
                && next
                    .dimensions
                    .iter()
                    .any(|dimension| dimension.kind() == *kind)
            {
                refusal = Some(missing(
                    "RUNSET-DIMENSION-KIND",
                    format!(
                        "There is a {} row already.",
                        kind.default_name().to_lowercase()
                    ),
                ));
            } else {
                let id = format!("dimension-{:03}", next.sequence);
                next.sequence += 1;
                next.dimensions
                    .push(RunSetDimension::new(id, *kind, &default_values(*kind)));
            }
        }
        RunSetAction::Rename { id, name } => {
            refusal = with_dimension(&mut next, id, |dimension| {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    return Some(missing(
                        "RUNSET-DIMENSION-ID",
                        "A dimension name cannot be empty.",
                    ));
                }
                dimension.name = trimmed.to_owned();
                None
            });
        }
        RunSetAction::SetValues { id, text } => {
            refusal = with_dimension(&mut next, id, |dimension| {
                dimension.set_values_for(text, targets).err().map(|reason| {
                    RunSetError::about(
                        "RUNSET-VALUE-SOURCE",
                        &dimension.id,
                        format!("{}: {reason}", dimension.name),
                    )
                })
            });
        }
        RunSetAction::SetTarget { id, text } => {
            refusal = with_dimension(&mut next, id, |dimension| {
                match dimension.target.parse(text, targets) {
                    Ok(target) => {
                        // A model file's row given its first file steps every
                        // section the file declares.
                        let first = dimension.target.model_file().is_none()
                            && dimension.written().follows_test(dimension.kind());
                        let sections = target
                            .model_file()
                            .filter(|_| first)
                            .and_then(|file| targets.model_file_named(file).ok())
                            .map(|file| file.sections)
                            .filter(|sections| !sections.is_empty());
                        dimension.target = target;
                        if let Some(sections) = sections
                            && let Err(reason) =
                                dimension.set_values_for(&sections.join("\n"), targets)
                        {
                            return Some(RunSetError::about(
                                "RUNSET-VALUE-SOURCE",
                                &dimension.id,
                                format!("{}: {reason}", dimension.name),
                            ));
                        }
                        None
                    }
                    Err(reason) => Some(RunSetError::about(
                        "RUNSET-TARGET",
                        &dimension.id,
                        format!("{}: {reason}", dimension.name),
                    )),
                }
            });
        }
        RunSetAction::SetEnabled { id, enabled } => {
            refusal = with_dimension(&mut next, id, |dimension| {
                dimension.enabled = *enabled;
                None
            });
        }
        RunSetAction::RemoveDimension { id } => match next.index_of(id) {
            Some(index) => {
                next.dimensions.remove(index);
                // A corner fixes only the axes the run set has: its value on
                // the axis goes with it, so the corner is not left giving a
                // value to nothing.
                for corner in &mut next.corners {
                    corner.forget_axis(id);
                }
                // Nor can a point with a value of the axis come back.
                next.composition
                    .excluded_points
                    .retain(|key| !super::points::key_names(key, id));
            }
            None => refusal = Some(dimension_missing(id)),
        },
        RunSetAction::MoveDimension { id, later } => match next.index_of(id) {
            Some(index) => {
                let target = if *later {
                    index + 1
                } else {
                    index.wrapping_sub(1)
                };
                if target >= next.dimensions.len() {
                    refusal = Some(missing(
                        "RUNSET-ORDER",
                        "The dimension is already at the end of the declared order.",
                    ));
                } else {
                    next.dimensions.swap(index, target);
                }
            }
            None => refusal = Some(dimension_missing(id)),
        },
        RunSetAction::SetComposition(composition) => next.composition = composition.clone(),
        RunSetAction::ExcludePoint { key } => {
            if !super::points::contains_point_key(&next, key) {
                refusal = Some(exclusion_unknown(
                    key,
                    "does not name a point of the declared space",
                ));
            } else if !next.composition.excluded_points.insert(key.clone()) {
                refusal = Some(exclusion_unknown(key, "is already excluded"));
            }
        }
        RunSetAction::IncludePoint { key } => {
            if !next.composition.excluded_points.remove(key) {
                refusal = Some(exclusion_unknown(key, "is not excluded"));
            }
        }
        RunSetAction::AddCorner { name } => {
            if let Some(reason) = super::corners::name_refusal(&next, name, None) {
                refusal = Some(missing("RUNSET-CORNER-NAME", reason));
            } else {
                let id = format!("corner-{:03}", next.sequence);
                next.sequence += 1;
                next.corners.push(RunSetCorner::new(id, name.trim()));
            }
        }
        RunSetAction::AddTrialCorner { sample } => {
            let id = format!("corner-{:03}", next.sequence);
            next.sequence += 1;
            let name = super::corners::sample_corner_name(&next, sample);
            let mut corner = RunSetCorner::new(id, name);
            corner.sample = Some(sample.as_ref().clone());
            next.corners.push(corner);
        }
        RunSetAction::RenameCorner { id, name } => {
            match super::corners::name_refusal(&next, name, Some(id)) {
                Some(reason) => {
                    refusal = Some(RunSetError::on_corner("RUNSET-CORNER-NAME", id, reason));
                }
                None => {
                    refusal = with_corner(&mut next, id, |corner| {
                        name.trim().clone_into(&mut corner.name);
                        None
                    });
                }
            }
        }
        RunSetAction::SetCornerEnabled { id, enabled } => {
            refusal = with_corner(&mut next, id, |corner| {
                corner.enabled = *enabled;
                None
            });
        }
        RunSetAction::SetCornerValue {
            id,
            dimension_id,
            text,
        } => {
            let dimension = next.dimension(dimension_id).cloned();
            refusal = with_corner(&mut next, id, |corner| match dimension {
                Some(dimension) => {
                    corner
                        .set_value(&dimension, text, targets)
                        .err()
                        .map(|reason| {
                            RunSetError::on_corner(
                                "RUNSET-CORNER-VALUE",
                                &corner.id,
                                format!("{}: {}: {reason}", corner.name, dimension.name),
                            )
                        })
                }
                // A value on an axis the run set no longer has can still be
                // cleared, and nothing else.
                None if text.trim().is_empty() => {
                    corner.forget_axis(dimension_id);
                    None
                }
                None => Some(dimension_missing(dimension_id)),
            });
        }
        RunSetAction::RemoveCorner { id } => {
            match next.corners.iter().position(|corner| corner.id == *id) {
                Some(index) => {
                    next.corners.remove(index);
                    next.composition
                        .excluded_points
                        .retain(|key| !super::points::key_names(key, id));
                }
                None => refusal = Some(corner_missing(id)),
            }
        }
        RunSetAction::SetMode(mode) => next.mode = *mode,
        RunSetAction::Optimization(edit) => {
            let sequence = &mut next.sequence;
            let id = || {
                let id = format!("goal-{:03}", *sequence);
                *sequence += 1;
                id
            };
            if let Err(reason) = edit.apply(&mut next.optimization, id) {
                refusal = Some(missing("RUNSET-OPTIMIZATION", reason));
            }
        }
        RunSetAction::MonteCarlo(edit) => {
            let sequence = &mut next.sequence;
            let id = || {
                let id = format!("statistic-{:03}", *sequence);
                *sequence += 1;
                id
            };
            if let Err(reason) = edit.apply(&mut next.monte_carlo, id) {
                refusal = Some(missing("RUNSET-MONTE-CARLO", reason));
            }
        }
    }

    let error_ids: Vec<&'static str> = refusal.iter().map(|error| error.id).collect();
    if refusal.is_none() {
        next.revision += 1;
    }

    let receipt = RunSetReceipt {
        sequence: state.receipts.len() + 1,
        action: action.name(),
        target_id: action.target(),
        before_revision,
        after_revision: if refusal.is_none() {
            next.revision
        } else {
            before_revision
        },
        status: if refusal.is_some() {
            RunSetReceiptStatus::Blocked
        } else {
            RunSetReceiptStatus::Completed
        },
        error_ids,
        digest: String::new(),
    };
    let receipt = RunSetReceipt {
        digest: digest(&receipt),
        ..receipt
    };

    if refusal.is_none() {
        *state = next;
    }
    state.receipts.push(receipt.clone());

    RunSetTransaction { receipt, refusal }
}

fn with_dimension(
    state: &mut RunSetState,
    id: &str,
    edit: impl FnOnce(&mut RunSetDimension) -> Option<RunSetError>,
) -> Option<RunSetError> {
    match state.index_of(id) {
        Some(index) => edit(&mut state.dimensions[index]),
        None => Some(dimension_missing(id)),
    }
}

fn dimension_missing(id: &str) -> RunSetError {
    RunSetError::about(
        "RUNSET-DIMENSION-MISSING",
        id,
        format!("Dimension {id} does not exist."),
    )
}

/// A refusal about one exclusion, naming it by the identity it was given.
fn exclusion_unknown(key: &str, reason: &str) -> RunSetError {
    RunSetError::global("RUNSET-EXCLUSION-UNKNOWN", format!("Point {key} {reason}."))
}

fn missing(id: &'static str, message: impl Into<String>) -> RunSetError {
    RunSetError::global(id, message)
}

/// The refusal an edit of a corner the run set no longer has earns.
fn corner_missing(id: &str) -> RunSetError {
    RunSetError::on_corner("RUNSET-CORNER-MISSING", id, "That corner no longer exists.")
}

/// Apply `edit` to the corner `id`, or refuse because it is gone.
fn with_corner(
    state: &mut RunSetState,
    id: &str,
    edit: impl FnOnce(&mut RunSetCorner) -> Option<RunSetError>,
) -> Option<RunSetError> {
    match state.corners.iter_mut().find(|corner| corner.id == id) {
        Some(corner) => edit(corner),
        None => Some(corner_missing(id)),
    }
}

/// The values a newly declared dimension starts with.
///
/// A dimension with no values is refused, so adding one must produce something
/// executable rather than an immediately invalid axis. A model file's row
/// starts with none: naming its file gives it the file's sections.
fn default_values(kind: RunSetDimensionKind) -> Vec<&'static str> {
    match kind {
        RunSetDimensionKind::Parameter => vec!["1"],
        RunSetDimensionKind::Source => vec!["0"],
        RunSetDimensionKind::InstanceParameter => vec!["1"],
        RunSetDimensionKind::ModelSection => Vec::new(),
        RunSetDimensionKind::Supply => vec!["0.9", "1.0", "1.1"],
        RunSetDimensionKind::Temperature => vec!["-40", "25", "125"],
    }
}

/// FNV-1a/64 over the receipt's own fields.
fn digest(receipt: &RunSetReceipt) -> String {
    let record = format!(
        "{}|{}|{}|{}|{}|{}|{}",
        receipt.sequence,
        receipt.action,
        receipt.target_id,
        receipt.before_revision,
        receipt.after_revision,
        receipt.status.as_str(),
        receipt.error_ids.join(",")
    );
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in record.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("fnv1a64-{hash:016x}")
}
