//! What the plan refuses, and what it reports about itself.
//!
//! Two diagnostic vocabularies, kept together and kept apart from the plan.
//! [`AnalysisPlanIssue`] is a *finding*: a deterministic statement about a plan
//! that already exists, produced by validation and serialized into a project so
//! a reload reports what the save reported. [`AnalysisPlanError`] is a
//! *refusal*: a command the plan declined, leaving the receiver unchanged.
//!
//! Neither reads a field of the plan. They are the words the plan speaks, and
//! separating them from the machinery that speaks them is what keeps a file
//! that owns identity, dependency edges and lifecycle transactions from also
//! owning four hundred lines of formatting.

use std::fmt;

use rspice_vocabulary::product::{AnalysisInstanceId, RevisionError};
use serde::{Deserialize, Serialize};

use crate::analysis_kind::AnalysisKind;
use crate::analysis_lifecycle::AnalysisLifecycleState;
use crate::numeric_override::NumericOverrideOption;

/// Deterministic validation diagnostic for a plan or supplied migration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum AnalysisPlanIssue {
    NoEnabledInstances,
    DuplicateInstanceId {
        id: AnalysisInstanceId,
    },
    DuplicateTombstoneId {
        id: AnalysisInstanceId,
    },
    ReusedTombstonedId {
        id: AnalysisInstanceId,
    },
    KindDraftMismatch {
        id: AnalysisInstanceId,
        expected: AnalysisKind,
        actual: AnalysisKind,
    },
    InvalidInstanceRevision {
        id: AnalysisInstanceId,
    },
    InvalidInstanceName {
        id: AnalysisInstanceId,
    },
    DuplicateInstanceName {
        id: AnalysisInstanceId,
        name: String,
    },
    InvalidLifecycle {
        id: AnalysisInstanceId,
        state: AnalysisLifecycleState,
        enabled: bool,
    },
    MissingPrerequisite {
        dependent: AnalysisInstanceId,
        prerequisite: AnalysisKind,
    },
    UnexpectedDependencyRole {
        dependent: AnalysisInstanceId,
        prerequisite: AnalysisKind,
    },
    DuplicateDependencyRole {
        dependent: AnalysisInstanceId,
        prerequisite: AnalysisKind,
    },
    SelfDependency {
        dependent: AnalysisInstanceId,
    },
    DanglingDependency {
        dependent: AnalysisInstanceId,
        target: AnalysisInstanceId,
    },
    WrongDependencyKind {
        dependent: AnalysisInstanceId,
        prerequisite: AnalysisKind,
        target: AnalysisInstanceId,
        actual: AnalysisKind,
    },
    DisabledDependency {
        dependent: AnalysisInstanceId,
        target: AnalysisInstanceId,
    },
    DependencyNotEarlier {
        dependent: AnalysisInstanceId,
        target: AnalysisInstanceId,
    },
    /// A periodic small-signal analysis bound to a periodic solve a deck would
    /// not hand it: its card takes the nearest solve above it of the family it
    /// names, and `nearer` is that one.
    NearerCarrier {
        dependent: AnalysisInstanceId,
        target: AnalysisInstanceId,
        nearer: AnalysisInstanceId,
    },
    IncompatibleDependencyConfiguration {
        dependent: AnalysisInstanceId,
        prerequisite: AnalysisKind,
        target: AnalysisInstanceId,
        detail: String,
    },
    DependencyCycle {
        members: Vec<AnalysisInstanceId>,
    },
    InvalidTombstoneRevision {
        id: AnalysisInstanceId,
    },
}

impl AnalysisPlanIssue {
    /// Whether this finding is about the plan's *shape* rather than about what
    /// it has been configured to do. Visible to the plan because that is what
    /// separates a diagnostic a save must refuse from one a page may show.
    pub const fn is_structural(&self) -> bool {
        !matches!(
            self,
            Self::NoEnabledInstances
                | Self::MissingPrerequisite { .. }
                | Self::NearerCarrier { .. }
                | Self::IncompatibleDependencyConfiguration { .. }
        )
    }
}

impl fmt::Display for AnalysisPlanIssue {
    /// The finding as a sentence that names no analysis: a reader of a load
    /// error or a refused command sees what is wrong and what to change.
    /// [`crate::plan_dependency::issue_sentence`] names the analyses where
    /// the plan is at hand, and the developer log keeps the finding's exact
    /// shape through its `Debug` form.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        use crate::plan_dependency::prerequisite_need;
        match self {
            Self::NoEnabledInstances => formatter.write_str("Switch on at least one analysis."),
            Self::DuplicateInstanceId { .. } => {
                formatter.write_str("An analysis appears more than once in the saved test.")
            }
            Self::DuplicateTombstoneId { .. } => {
                formatter.write_str("A removed analysis appears more than once in the saved test.")
            }
            Self::ReusedTombstonedId { .. } => formatter.write_str(
                "An analysis in the saved test was removed earlier and cannot come back.",
            ),
            Self::KindDraftMismatch {
                expected, actual, ..
            } => write!(
                formatter,
                "An analysis in the saved test is marked {} but holds {} settings.",
                expected.label(),
                actual.label()
            ),
            Self::InvalidInstanceRevision { .. } | Self::InvalidLifecycle { .. } => {
                formatter.write_str("An analysis in the saved test is damaged.")
            }
            Self::InvalidInstanceName { .. } => {
                formatter.write_str("An analysis has a name RSpice cannot use; rename it.")
            }
            Self::DuplicateInstanceName { name, .. } => {
                write!(formatter, "Two analyses are called \"{name}\"; rename one.")
            }
            Self::MissingPrerequisite { prerequisite, .. } => write!(
                formatter,
                "An analysis needs {} before it.",
                prerequisite_need(*prerequisite)
            ),
            Self::UnexpectedDependencyRole { prerequisite, .. } => write!(
                formatter,
                "An analysis uses a {} it cannot use; choose what it uses again.",
                prerequisite.label()
            ),
            Self::DuplicateDependencyRole { prerequisite, .. } => write!(
                formatter,
                "An analysis uses two {} analyses; choose what it uses again.",
                prerequisite.label()
            ),
            Self::SelfDependency { .. } => {
                formatter.write_str("An analysis uses itself; choose what it uses again.")
            }
            Self::DanglingDependency { .. } => formatter.write_str(
                "An analysis uses one that is no longer in this test; choose what it uses again.",
            ),
            Self::WrongDependencyKind {
                prerequisite,
                actual,
                ..
            } => write!(
                formatter,
                "An analysis that needs {} uses a {}; choose what it uses again.",
                prerequisite_need(*prerequisite),
                actual.label()
            ),
            Self::DisabledDependency { .. } => {
                formatter.write_str("An analysis uses one that is switched off; switch it on.")
            }
            Self::DependencyNotEarlier { .. } => formatter
                .write_str("An analysis uses one that runs after it; move that one up the list."),
            Self::NearerCarrier { .. } => formatter.write_str(
                "An analysis uses a periodic steady state, but another one is nearer above it; \
                 use the nearer one or move it below.",
            ),
            Self::IncompatibleDependencyConfiguration {
                prerequisite,
                detail,
                ..
            } => write!(
                formatter,
                "An analysis cannot use its {}: {detail}.",
                prerequisite.label()
            ),
            Self::DependencyCycle { .. } => formatter
                .write_str("Analyses in this test wait on each other; choose what they use again."),
            Self::InvalidTombstoneRevision { .. } => {
                formatter.write_str("This test's saved analysis list is damaged.")
            }
        }
    }
}

/// Atomic plan-command failure. The receiver is unchanged for every error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnalysisPlanError {
    InstanceNotFound(AnalysisInstanceId),
    DuplicateIdentity(AnalysisInstanceId),
    RetiredIdentity(AnalysisInstanceId),
    DraftKindMismatch {
        expected: AnalysisKind,
        actual: AnalysisKind,
    },
    InvalidInstanceRevision {
        id: AnalysisInstanceId,
    },
    EmptyInstanceName,
    InstanceNameAlreadyDefault,
    InstanceNameTooLong {
        limit: usize,
    },
    InstanceNameNotSingleLine,
    InstanceNameTaken {
        name: String,
        holder: AnalysisInstanceId,
    },
    PositionOutOfBounds {
        position: usize,
        length: usize,
    },
    InstanceExecuting(AnalysisInstanceId),
    UnexpectedDependencyRole {
        dependent: AnalysisInstanceId,
        prerequisite: AnalysisKind,
    },
    SelfDependency {
        dependent: AnalysisInstanceId,
    },
    DependencyTargetMissing {
        dependent: AnalysisInstanceId,
        target: AnalysisInstanceId,
    },
    DependencyTargetWrongKind {
        dependent: AnalysisInstanceId,
        target: AnalysisInstanceId,
        expected: AnalysisKind,
        actual: AnalysisKind,
    },
    DependencyTargetDisabled {
        dependent: AnalysisInstanceId,
        target: AnalysisInstanceId,
    },
    DependencyTargetNotEarlier {
        dependent: AnalysisInstanceId,
        target: AnalysisInstanceId,
    },
    DependencyConfigurationInvalid {
        dependent: AnalysisInstanceId,
        prerequisite: AnalysisKind,
        detail: String,
    },
    ReferencedBy {
        target: AnalysisInstanceId,
        dependents: Vec<AnalysisInstanceId>,
    },
    NumericOverrideNotApplicable {
        id: AnalysisInstanceId,
        kind: AnalysisKind,
        option: NumericOverrideOption,
        reason: &'static str,
    },
    RunSetParticipationInvalid {
        id: AnalysisInstanceId,
        kind: AnalysisKind,
        reason: String,
    },
    InvalidConfigurationChangeDetail,
    Revision(RevisionError),
    InvalidPlan(Vec<AnalysisPlanIssue>),
}

impl fmt::Display for AnalysisPlanError {
    /// The refusal as a sentence that says what to change and names no
    /// analysis by an internal key: the reader acted on the analysis it is
    /// about. The developer log keeps the exact refusal through `Debug`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        use crate::plan_dependency::prerequisite_need;
        match self {
            Self::InstanceNotFound(_) => {
                formatter.write_str("That analysis is no longer in this test.")
            }
            Self::DuplicateIdentity(_) => {
                formatter.write_str("That analysis is already in this test.")
            }
            Self::RetiredIdentity(_) => formatter.write_str(
                "That analysis was removed from this test and cannot come back; add a new one.",
            ),
            Self::DraftKindMismatch { expected, actual } => write!(
                formatter,
                "This {} analysis cannot take {} settings.",
                expected.label(),
                actual.label()
            ),
            Self::InvalidInstanceRevision { .. } => formatter.write_str(
                "That analysis is damaged in the saved test; remove it and add it again.",
            ),
            Self::EmptyInstanceName => {
                formatter.write_str("An analysis name cannot be empty or only whitespace.")
            }
            Self::InstanceNameAlreadyDefault => formatter
                .write_str("This analysis has no name of its own; it already shows its kind."),
            Self::InstanceNameTooLong { limit } => write!(
                formatter,
                "An analysis name cannot exceed {limit} characters."
            ),
            Self::InstanceNameNotSingleLine => {
                formatter.write_str("An analysis name must be a single line.")
            }
            Self::InstanceNameTaken { name, .. } => write!(
                formatter,
                "Another analysis is already called \"{name}\"; choose another name."
            ),
            Self::PositionOutOfBounds { position, length } => write!(
                formatter,
                "Position {} is outside this {length}-analysis test.",
                position.saturating_add(1)
            ),
            Self::InstanceExecuting(_) => {
                formatter.write_str("That analysis is running; stop the run before changing it.")
            }
            Self::UnexpectedDependencyRole { prerequisite, .. } => write!(
                formatter,
                "That analysis cannot use a {}.",
                prerequisite.label()
            ),
            Self::SelfDependency { .. } => formatter.write_str("An analysis cannot use itself."),
            Self::DependencyTargetMissing { .. } => formatter.write_str(
                "The analysis it uses is no longer in this test; choose what it uses again.",
            ),
            Self::DependencyTargetWrongKind {
                expected, actual, ..
            } => write!(
                formatter,
                "It needs {}, but the analysis chosen is a {}.",
                prerequisite_need(*expected),
                actual.label()
            ),
            Self::DependencyTargetDisabled { .. } => formatter
                .write_str("The analysis it uses is switched off; switch that analysis on first."),
            Self::DependencyTargetNotEarlier { .. } => formatter
                .write_str("The analysis it uses runs after it; move that analysis up the list."),
            Self::DependencyConfigurationInvalid {
                prerequisite,
                detail,
                ..
            } => write!(
                formatter,
                "It cannot use its {}: {detail}.",
                prerequisite.label()
            ),
            Self::ReferencedBy { dependents, .. } => {
                if dependents.len() == 1 {
                    formatter
                        .write_str("Another analysis uses this one; remove that analysis first.")
                } else {
                    write!(
                        formatter,
                        "{} other analyses use this one; remove them first.",
                        dependents.len()
                    )
                }
            }
            Self::NumericOverrideNotApplicable {
                kind,
                option,
                reason,
                ..
            } => write!(
                formatter,
                "{} cannot take {}: {reason}.",
                kind.label(),
                option.key()
            ),
            Self::RunSetParticipationInvalid { kind, reason, .. } => write!(
                formatter,
                "{} cannot run at those points: {reason}",
                kind.label()
            ),
            Self::InvalidConfigurationChangeDetail => {
                formatter.write_str("That change cannot be described in one line of the log.")
            }
            Self::Revision(_) => formatter.write_str("This test cannot take another change."),
            Self::InvalidPlan(issues) => {
                let Some(first) = issues.first() else {
                    return formatter.write_str("That change would leave this test unable to run.");
                };
                write!(formatter, "{first}")?;
                if issues.len() > 1 {
                    write!(
                        formatter,
                        " The test has {} more problem{}.",
                        issues.len() - 1,
                        if issues.len() == 2 { "" } else { "s" }
                    )?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for AnalysisPlanError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Revision(error) => Some(error),
            _ => None,
        }
    }
}

impl From<RevisionError> for AnalysisPlanError {
    fn from(error: RevisionError) -> Self {
        Self::Revision(error)
    }
}
