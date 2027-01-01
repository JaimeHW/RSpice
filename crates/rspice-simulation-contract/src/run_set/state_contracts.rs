//! Persisted run-set forecast and nominal reference.

/// What the composed space costs, exactly.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RunSetForecast {
    /// Points the space resolves to.
    pub point_count: usize,
    /// Enabled analysis instances, each contributing one task per point.
    pub enabled_analysis_count: usize,
    /// The tasks the points make across the enabled analyses.
    pub task_count: usize,
}

/// Whether the run set can run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunSetStatus {
    /// The declaration is executable exactly as written.
    Ready,
    /// At least one refusal stands.
    Invalid,
}

impl RunSetStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Invalid => "invalid",
        }
    }
}

/// The plan's nominal point.
///
/// A dimension the run set does not declare still has to resolve to something
/// the executor can run; it resolves to this, so an undeclared axis means "the
/// plan's reference value" rather than a constant this module invented. It is
/// the same point the workbench chrome selects and the solver's `TEMP` option
/// carries — `ReferencePvtPoint` is this type, not a copy of it. The model
/// sections it reads are the ones the test chooses on its Models card.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferencePoint {
    pub temperature_celsius: f64,
}

impl ReferencePoint {
    /// The nominal point at `temperature_celsius`, or why nothing is
    /// simulated there.
    pub fn at(temperature_celsius: f64) -> Result<Self, String> {
        if !temperature_celsius.is_finite() {
            return Err("Reference temperature must be finite".to_owned());
        }
        if temperature_celsius <= -273.15 {
            return Err("Reference temperature must be above absolute zero".to_owned());
        }
        Ok(Self {
            temperature_celsius,
        })
    }
}

impl Default for ReferencePoint {
    fn default() -> Self {
        Self {
            temperature_celsius: 27.0,
        }
    }
}
