//! Portable catalog transaction failures.

use std::fmt;

use rspice_vocabulary::product::SimulationPlanId;

use crate::plan_model::AnalysisPlanError;

use super::SimulationPlanNameError;

/// Atomic named-plan catalog operation failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimulationPlanCatalogError {
    InvalidName(String),
    DuplicateName(String),
    ActivePlanUnavailable,
    PlanNotFound(SimulationPlanId),
    PlanExecuting(SimulationPlanId),
    DuplicatePlanIdentity(SimulationPlanId),
    /// The project's only test cannot be deleted.
    LastPlan,
    /// A position past the end of the tests list.
    PositionOutOfRange(usize),
    InvalidModelBindings(String),
    InvalidSavePolicy(String),
    InvalidPlan(AnalysisPlanError),
    /// A shared variable that is not a valid variable: its name and why.
    InvalidSharedVariable {
        name: String,
        reason: String,
    },
    /// Two shared variables with one name, in any case.
    DuplicateSharedVariable(String),
    /// One shared variable listed twice.
    DuplicateSharedVariableIdentity,
}

impl fmt::Display for SimulationPlanCatalogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(reason) => formatter.write_str(reason),
            Self::DuplicateName(name) => {
                write!(formatter, "A test named '{name}' already exists.")
            }
            Self::ActivePlanUnavailable => formatter.write_str("The project has no open test."),
            Self::PlanNotFound(_) => formatter.write_str("That test is no longer in the project."),
            Self::PlanExecuting(_) => {
                formatter.write_str("The test is running; stop its run first.")
            }
            Self::DuplicatePlanIdentity(_) => {
                formatter.write_str("The project lists one test twice.")
            }
            Self::LastPlan => formatter.write_str(
                "A project keeps at least one test: add another before deleting this one.",
            ),
            Self::PositionOutOfRange(position) => write!(
                formatter,
                "The tests list has no place {}.",
                position.saturating_add(1)
            ),
            Self::InvalidModelBindings(error) => formatter.write_str(error),
            Self::InvalidSavePolicy(error) => formatter.write_str(error),
            Self::InvalidPlan(error) => error.fmt(formatter),
            Self::InvalidSharedVariable { name, reason } => {
                write!(
                    formatter,
                    "The shared variable {name} cannot be kept: {reason}."
                )
            }
            Self::DuplicateSharedVariable(name) => {
                write!(formatter, "A shared variable named {name} already exists.")
            }
            Self::DuplicateSharedVariableIdentity => {
                formatter.write_str("The project lists one shared variable twice.")
            }
        }
    }
}

impl std::error::Error for SimulationPlanCatalogError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidPlan(error) => Some(error),
            _ => None,
        }
    }
}

impl From<SimulationPlanNameError> for SimulationPlanCatalogError {
    fn from(error: SimulationPlanNameError) -> Self {
        Self::InvalidName(error.to_string())
    }
}

impl From<AnalysisPlanError> for SimulationPlanCatalogError {
    fn from(error: AnalysisPlanError) -> Self {
        Self::InvalidPlan(error)
    }
}
