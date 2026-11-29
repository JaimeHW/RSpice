//! Persisted names for the simulation-plan catalog.

mod error;
mod record;

pub use error::SimulationPlanCatalogError;
pub use record::{SimulationPlanImportDocument, StoredSimulationPlan, validate_model_binding_list};

use std::fmt;

use rspice_vocabulary::product::{AnalysisInstanceId, ObjectRevision, SimulationPlanId};
use serde::{Deserialize, Deserializer, Serialize};

/// A new project's plan, until its owner names it. It was
/// "Lab characterization", a name nobody chose, carried into the plan
/// chip, the plan manager and every run in the history.
const DEFAULT_PLAN_NAME: &str = "Default plan";
pub(crate) const MAX_PLAN_NAME_CHARACTERS: usize = 96;

/// Failure to normalize a user-visible simulation-plan name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimulationPlanNameError {
    Empty,
    TooLong,
    ControlCharacter,
}

impl fmt::Display for SimulationPlanNameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("Name the test."),
            Self::TooLong => write!(
                formatter,
                "A test name holds at most {MAX_PLAN_NAME_CHARACTERS} characters."
            ),
            Self::ControlCharacter => {
                formatter.write_str("A test name cannot hold control characters.")
            }
        }
    }
}

impl std::error::Error for SimulationPlanNameError {}

/// Validated, user-visible simulation-plan name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct SimulationPlanName(String);

impl SimulationPlanName {
    /// Validate and normalize a user-entered plan name.
    pub fn new(value: impl Into<String>) -> Result<Self, SimulationPlanNameError> {
        let value = value.into();
        let normalized = value.trim();
        if normalized.is_empty() {
            return Err(SimulationPlanNameError::Empty);
        }
        if normalized.chars().count() > MAX_PLAN_NAME_CHARACTERS {
            return Err(SimulationPlanNameError::TooLong);
        }
        if normalized.chars().any(char::is_control) {
            return Err(SimulationPlanNameError::ControlCharacter);
        }
        Ok(Self(normalized.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Case-insensitive key used by the project catalog's uniqueness check.
    #[must_use]
    pub fn uniqueness_key(&self) -> String {
        self.0.to_lowercase()
    }
}

impl Default for SimulationPlanName {
    fn default() -> Self {
        Self(DEFAULT_PLAN_NAME.to_owned())
    }
}

impl fmt::Display for SimulationPlanName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SimulationPlanName {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// A test taken out of the catalog, held whole so it can be put back where
/// it stood.
#[derive(Debug, Clone)]
pub struct RemovedSimulationPlan {
    /// Where it stood in the tests list, counted from the first.
    pub position: usize,
    /// It was the open test.
    pub was_active: bool,
    pub plan: StoredSimulationPlan,
}

/// Committed clone identity mapping used by adjacent project-owned payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimulationPlanCloneOutcome {
    pub source_plan_id: SimulationPlanId,
    pub source_revision: ObjectRevision,
    pub cloned_plan_id: SimulationPlanId,
    pub analysis_identity_map: Vec<(AnalysisInstanceId, AnalysisInstanceId)>,
}
