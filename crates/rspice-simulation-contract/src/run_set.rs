//! Persisted run-set dimensions, authored values, budgets, and composition.

use serde::{Deserialize, Serialize};

mod budgeting;
mod corner_projection;
mod model;
mod participation;
mod points;
mod state_contracts;
mod target;
#[cfg(test)]
mod tests;
mod transaction;
mod validate;
mod values;

pub use budgeting::{format_bytes, format_duration_ms, modelled_cost_ms, parse_bytes};
pub use model::{RunSetSnapshot, RunSetState};
pub use participation::{nominal_point_key, participating_point_keys};
pub use points::{RunSetPoint, compose, point_key_label, resolve, retained};
pub use target::{AxisTarget, RunSetTargets};
pub use transaction::{RunSetAction, RunSetTransaction, dispatch, dispatch_for_plan};
pub use validate::{
    RunSetError, RunSetValidation, RunSetWarning, forecast_point_count, validate,
    validate_for_plan, validate_with_task_count,
};
pub use values::{RangeSpacing, VALUES_SYNTAX, WrittenValues, read_value};

pub use state_contracts::{
    ReferencePoint, RunSetForecast, RunSetReceipt, RunSetReceiptStatus, RunSetStatus,
};

/// What a dimension varies, and therefore how it reaches the engine. The
/// dimension's [`AxisTarget`] names what it binds to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunSetDimensionKind {
    /// One of the test's variables.
    Parameter,
    /// One independent source's value.
    Source,
    /// The process section the model files are read at: `tt`, `ss`, `ff`,
    /// `sf`, `fs`.
    ProcessSection,
    /// Supply voltage applied to the design's DC sources.
    Supply,
    /// Ambient and model-evaluation temperature, in °C.
    Temperature,
}

impl RunSetDimensionKind {
    /// Every kind, in the order the add menu offers them.
    pub const ALL: [Self; 5] = [
        Self::Parameter,
        Self::Source,
        Self::Temperature,
        Self::ProcessSection,
        Self::Supply,
    ];

    /// Stable lexical name, matching the run-set contract vocabulary.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Parameter => "parameter",
            Self::Source => "source",
            Self::ProcessSection => "process-section",
            Self::Supply => "supply",
            Self::Temperature => "temperature",
        }
    }

    /// The value type a dimension of this kind carries. The kind decides it:
    /// a process section is a reference into a library, the rest are
    /// numbers.
    #[must_use]
    pub fn value_type(self) -> RunSetValueType {
        match self {
            Self::ProcessSection => RunSetValueType::Reference,
            Self::Parameter | Self::Source | Self::Supply | Self::Temperature => {
                RunSetValueType::Quantity
            }
        }
    }

    /// Canonical storage unit, or `None` when the values carry no unit.
    #[must_use]
    pub fn unit(self) -> Option<&'static str> {
        match self {
            Self::ProcessSection | Self::Parameter | Self::Source => None,
            Self::Supply => Some("V"),
            Self::Temperature => Some("°C"),
        }
    }

    /// Whether multiple dimensions of this kind may coexist when each owns a
    /// distinct engine authority.
    ///
    /// A point can bind any number of named design variables and independent
    /// sources. Process, supply, and temperature remain singleton physical
    /// environments.
    #[must_use]
    pub const fn allows_multiple_authorities(self) -> bool {
        matches!(self, Self::Parameter | Self::Source)
    }

    #[must_use]
    pub fn default_name(self) -> &'static str {
        match self {
            Self::Parameter => "Design parameter",
            Self::Source => "Source value",
            Self::ProcessSection => "Process section",
            Self::Supply => "Supply voltage",
            Self::Temperature => "Temperature",
        }
    }
}

/// The type every value of a dimension is parsed as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunSetValueType {
    /// A number in the dimension's canonical unit.
    Quantity,
    /// A name resolved against a library.
    Reference,
}

impl RunSetValueType {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quantity => "quantity",
            Self::Reference => "reference",
        }
    }
}

/// How the enabled dimensions become points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunSetCompositionMode {
    /// Every combination; the point count is the product of the value counts.
    #[default]
    Cartesian,
    /// Index-aligned pairing. Non-scalar dimensions must share one length —
    /// implicit cycling is prohibited, because a run set that quietly repeated
    /// a value would report a point count the run could not justify.
    Zipped,
}

impl RunSetCompositionMode {
    pub const ALL: [Self; 2] = [Self::Cartesian, Self::Zipped];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cartesian => "cartesian",
            Self::Zipped => "zipped",
        }
    }

    /// Glyph drawn between adjacent axis cards.
    #[must_use]
    pub fn operator(self) -> &'static str {
        match self {
            Self::Cartesian => "×",
            Self::Zipped => "⇅",
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Cartesian => "Cartesian · every combination",
            Self::Zipped => "Zipped · index-aligned",
        }
    }
}

/// What happens to the rest of the run when one value does not parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InvalidValuePolicy {
    /// Retain the invalid value with its identity and block only the points it
    /// participates in.
    #[default]
    PreserveAndBlockAffectedPoints,
    /// Refuse the whole run set until the value is corrected.
    BlockEntireRunSet,
}

impl InvalidValuePolicy {
    pub const ALL: [Self; 2] = [
        Self::PreserveAndBlockAffectedPoints,
        Self::BlockEntireRunSet,
    ];
}

/// One point of one axis.
///
/// `lexical` names the point as its axis writes it: a listed value exactly as
/// typed, so one that does not read stays visible and the point it blocks can
/// be named, or a range's point in SI form. `canonical` is the number the run
/// reads, absent when a listed value does not read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSetValue {
    /// Stable identity, unique across the whole run set.
    pub id: String,
    /// The point as its axis writes it.
    pub lexical: String,
    /// The number the run reads, in the axis's unit.
    pub canonical: Option<f64>,
}

/// The five process sections, in the order the corner executor declares them.
pub const PROCESS_SECTIONS: [&str; 5] = ["TT", "SS", "FF", "SF", "FS"];

/// Index of a process section name, case-insensitively.
#[must_use]
pub fn process_section_index(name: &str) -> Option<usize> {
    PROCESS_SECTIONS
        .iter()
        .position(|section| section.eq_ignore_ascii_case(name.trim()))
}

/// One axis of the run space.
///
/// The values are kept as they were written, a list or a range, and the
/// points the run reads are expanded from them whenever they change. The
/// points are read for the axis's kind, which an axis keeps for its life.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredDimension", into = "StoredDimension")]
pub struct RunSetDimension {
    /// Stable identity, unique within the run set.
    pub id: String,
    /// Display name, editable.
    pub name: String,
    /// What this dimension varies.
    pub target: AxisTarget,
    /// The values as they were written.
    written: WrittenValues,
    /// The points `written` expands to, in order.
    values: Vec<RunSetValue>,
    /// What an unparseable value does to the run.
    pub invalid_value_policy: InvalidValuePolicy,
    /// Whether this dimension contributes to the space.
    pub enabled: bool,
}

/// An axis as a project stores it: its values as written, never the points
/// they expand to.
#[derive(Serialize, Deserialize)]
struct StoredDimension {
    id: String,
    name: String,
    target: AxisTarget,
    values: WrittenValues,
    invalid_value_policy: InvalidValuePolicy,
    enabled: bool,
}

impl From<StoredDimension> for RunSetDimension {
    fn from(stored: StoredDimension) -> Self {
        let mut dimension = Self {
            id: stored.id,
            name: stored.name,
            target: stored.target,
            written: stored.values,
            values: Vec::new(),
            invalid_value_policy: stored.invalid_value_policy,
            enabled: stored.enabled,
        };
        dimension.expand();
        dimension
    }
}

impl From<RunSetDimension> for StoredDimension {
    fn from(dimension: RunSetDimension) -> Self {
        Self {
            id: dimension.id,
            name: dimension.name,
            target: dimension.target,
            values: dimension.written,
            invalid_value_policy: dimension.invalid_value_policy,
            enabled: dimension.enabled,
        }
    }
}

impl RunSetDimension {
    /// A dimension of `kind` listing `values` as they are written; one that
    /// does not read is kept, and blocks the points it is in.
    #[must_use]
    pub fn new(id: impl Into<String>, kind: RunSetDimensionKind, values: &[&str]) -> Self {
        let mut dimension = Self {
            id: id.into(),
            name: kind.default_name().to_owned(),
            target: AxisTarget::unbound(kind),
            written: WrittenValues::List {
                values: values.iter().map(|value| value.trim().to_owned()).collect(),
            },
            values: Vec::new(),
            invalid_value_policy: InvalidValuePolicy::default(),
            enabled: true,
        };
        dimension.expand();
        dimension
    }

    /// What this dimension varies.
    #[must_use]
    pub const fn kind(&self) -> RunSetDimensionKind {
        self.target.kind()
    }

    /// The dimension's canonical unit.
    #[must_use]
    pub fn unit(&self) -> Option<&'static str> {
        self.kind().unit()
    }

    /// The points the run reads, in order.
    #[must_use]
    pub fn values(&self) -> &[RunSetValue] {
        &self.values
    }

    /// The values as they were written.
    #[must_use]
    pub const fn written(&self) -> &WrittenValues {
        &self.written
    }

    /// Replace the values with those `text` writes, or say why it writes
    /// none and keep the values held.
    pub fn set_values(&mut self, text: &str) -> Result<(), String> {
        self.written = WrittenValues::parse(text, self.kind())?;
        self.expand();
        Ok(())
    }

    /// Give the dimension the identity `id`, and its points the identities
    /// that follow from it.
    pub fn set_id(&mut self, id: impl Into<String>) {
        self.id = id.into();
        self.expand();
    }

    /// The values in the form the field shows them, as they were written.
    #[must_use]
    pub fn values_text(&self) -> String {
        self.written.text()
    }

    /// Values that parsed, in order.
    #[must_use]
    pub fn canonical_values(&self) -> Vec<f64> {
        self.values
            .iter()
            .filter_map(|value| value.canonical)
            .collect()
    }

    /// Expand `written` into the points the run reads. A stored range that
    /// no longer expands leaves the axis with no points, which the run set's
    /// validation names.
    fn expand(&mut self) {
        let kind = self.kind();
        self.values = self
            .written
            .expand(kind)
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .map(|(index, (lexical, canonical))| RunSetValue {
                id: value_id(&self.id, index),
                lexical,
                canonical,
            })
            .collect();
    }
}

/// Deterministic value identity: `<dimension>-value-001`.
#[must_use]
pub fn value_id(dimension_id: &str, index: usize) -> String {
    format!("{dimension_id}-value-{:03}", index + 1)
}

/// Limits a preview is checked against before anything is dispatched.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RunSetBudgets {
    /// Maximum tasks the composed space may expand to.
    pub maximum_tasks: usize,
    /// Modelled solve cost of one task, in milliseconds.
    pub cost_per_point_ms: u64,
    /// Modelled stored bytes of one task.
    pub bytes_per_point: u64,
}

impl Default for RunSetBudgets {
    fn default() -> Self {
        Self {
            maximum_tasks: 1_000_000,
            cost_per_point_ms: 250,
            bytes_per_point: 4 * 1024 * 1024,
        }
    }
}

/// The composition rule and the points switched off.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RunSetComposition {
    pub mode: RunSetCompositionMode,
    /// Points switched off, which the run leaves out in either mode.
    ///
    /// A set rather than a list: switching a point off twice is the same
    /// space, and the ordered form makes the declaration byte-identical
    /// however the switches were pressed. Each entry is a
    /// `RunSetPoint::point_key`, which is built from value identities rather
    /// than authored text. An entry that names no point of the current space
    /// is kept and applies again if that point returns.
    #[serde(default)]
    pub excluded_points: std::collections::BTreeSet<String>,
}

impl RunSetComposition {
    /// The composition with a different rule and the same points switched
    /// off.
    #[must_use]
    pub fn with_mode(&self, mode: RunSetCompositionMode) -> Self {
        Self {
            mode,
            excluded_points: self.excluded_points.clone(),
        }
    }

    /// Whether any point is switched off.
    #[must_use]
    pub fn filters(&self) -> bool {
        !self.excluded_points.is_empty()
    }
}
