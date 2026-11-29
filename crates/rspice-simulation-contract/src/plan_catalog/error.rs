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
    ActivePlanCannotBeArchived(SimulationPlanId),
    PlanArchived(SimulationPlanId),
    PlanAlreadyArchived(SimulationPlanId),
    PlanNotArchived(SimulationPlanId),
    InvalidLineage(SimulationPlanId),
    DuplicatePlanIdentity(SimulationPlanId),
    /// The project's only test cannot be deleted.
    LastPlan,
    /// A position past the end of the tests list.
    PositionOutOfRange(usize),
    InvalidModelBindings(String),
    InvalidSavePolicy(String),
    InvalidPlan(AnalysisPlanError),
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
            Self::ActivePlanCannotBeArchived(id) => write!(
                formatter,
                "Active simulation plan {id} cannot be archived; activate another plan first."
            ),
            Self::PlanArchived(id) => write!(
                formatter,
                "Simulation plan {id} is archived and must be restored before activation."
            ),
            Self::PlanAlreadyArchived(id) => {
                write!(formatter, "Simulation plan {id} is already archived.")
            }
            Self::PlanNotArchived(id) => {
                write!(formatter, "Simulation plan {id} is not archived.")
            }
            Self::InvalidLineage(id) => write!(
                formatter,
                "Simulation plan {id} has incomplete clone-lineage metadata."
            ),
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
