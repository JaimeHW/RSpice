//! Persisted run-set dimensions, authored values, and composition.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

mod budgeting;
mod corner_projection;
mod corners;
mod machine;
mod model;
mod monte_carlo;
mod nominal;
mod optimization;
mod participation;
mod points;
mod state_contracts;
mod target;
#[cfg(test)]
mod tests;
mod transaction;
mod validate;
mod values;

pub use budgeting::{format_bytes, parse_bytes};
pub use corners::RunSetCorner;
pub use machine::RunSetMachine;
pub use model::{RunSetSnapshot, RunSetState};
pub use monte_carlo::{
    MonteCarloEdit, MonteCarloSample, MonteCarloSetup, SamplingMethod, StatisticalDistribution,
    StatisticalParameter, Variation, VariesIn, campaign_differences,
};
pub use nominal::{NominalPoint, OwnValue, OwnValues};
pub use optimization::{
    GoalKind, OptimizationEdit, OptimizationGoal, OptimizationMethod, OptimizationSetup, RunMode,
};
pub use participation::{nominal_point_key, participating_point_keys};
pub(crate) use points::rekeyed_point;
pub use points::{
    RunSetPoint, compose, point_at, point_key_label, point_of_key, resolve, resolve_space,
    retained, trial_label,
};
pub use target::{
    AxisTarget, ModelFileTarget, PRINCIPAL_VALUE, PartSweep, PartTarget, RunSetTargets,
    part_sweeps, quantities_of,
};
pub use transaction::{RunSetAction, RunSetTransaction, dispatch, dispatch_for_plan};
pub use validate::{
    RunSetError, RunSetValidation, RunSetWarning, forecast_point_count, space_refusal, validate,
    validate_for_plan, validate_with_task_count,
};
pub use values::{
    RangeSpacing, VALUES_SYNTAX, WrittenValues, read_point, read_sections, read_value, typed_step,
    typed_value,
};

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
    /// One numeric parameter of one part of the drawing, in one copy of the
    /// cell that holds it. The drawing keeps its value; the run sets it.
    InstanceParameter,
    /// The sections one model file is read at, named as the file names
    /// them: `typical`, `ff`, `ss`.
    ModelSection,
    /// Supply voltage applied to the design's DC sources.
    Supply,
    /// Ambient and model-evaluation temperature, in °C.
    Temperature,
}

impl RunSetDimensionKind {
    /// Every kind, in the order the add menu offers them.
    pub const ALL: [Self; 6] = [
        Self::Parameter,
        Self::Source,
        Self::InstanceParameter,
        Self::Temperature,
        Self::ModelSection,
        Self::Supply,
    ];

    /// Stable lexical name, matching the run-set contract vocabulary.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Parameter => "parameter",
            Self::Source => "source",
            Self::InstanceParameter => "instance-parameter",
            Self::ModelSection => "model-section",
            Self::Supply => "supply",
            Self::Temperature => "temperature",
        }
    }

    /// The value type a dimension of this kind carries. The kind decides it:
    /// a model section is a name the file gives, the rest are numbers.
    #[must_use]
    pub fn value_type(self) -> RunSetValueType {
        match self {
            Self::ModelSection => RunSetValueType::Reference,
            Self::Parameter
            | Self::Source
            | Self::InstanceParameter
            | Self::Supply
            | Self::Temperature => RunSetValueType::Quantity,
        }
    }

    /// Canonical storage unit, or `None` when the values carry no unit.
    #[must_use]
    pub fn unit(self) -> Option<&'static str> {
        match self {
            Self::ModelSection | Self::Parameter | Self::Source | Self::InstanceParameter => None,
            Self::Supply => Some("V"),
            Self::Temperature => Some("°C"),
        }
    }

    /// Whether multiple dimensions of this kind may coexist when each owns a
    /// distinct engine authority.
    ///
    /// A point can bind any number of named design variables, independent
    /// sources, part parameters and model files, each once. Supply and
    /// temperature remain singleton physical environments.
    #[must_use]
    pub const fn allows_multiple_authorities(self) -> bool {
        matches!(
            self,
            Self::Parameter | Self::Source | Self::InstanceParameter | Self::ModelSection
        )
    }

    #[must_use]
    pub fn default_name(self) -> &'static str {
        match self {
            Self::Parameter => "Design parameter",
            Self::Source => "Source value",
            Self::InstanceParameter => "Part value",
            Self::ModelSection => "Model section",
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
    /// A name a model file gives one of its sections.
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

/// One point of one axis.
///
/// `lexical` names the point as its axis writes it: a listed value exactly as
/// typed, so one that does not read stays visible and the point it blocks can
/// be named, or a range's point in SI form. `canonical` is the number the run
/// reads, absent when a listed value does not read. A model file's row reads
/// to names, never to a number: `sections` holds the sections the value
/// names, as written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSetValue {
    /// Stable identity, unique across the whole run set.
    pub id: String,
    /// The point as its axis writes it.
    pub lexical: String,
    /// The number the run reads, in the axis's unit.
    pub canonical: Option<f64>,
    /// The sections the run reads, on a model file's row; empty on every
    /// other row, and where the value does not read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<String>,
}

impl RunSetValue {
    /// Whether the value reads: to a number, to the sections it names, or to
    /// the test's own choice of them.
    #[must_use]
    pub fn reads(&self) -> bool {
        self.canonical.is_some() || !self.sections.is_empty() || self.follows_test()
    }

    /// Whether the point reads the sections the test chooses: the one value
    /// of a model file's row that is left empty.
    #[must_use]
    pub fn follows_test(&self) -> bool {
        self.lexical.is_empty() && self.canonical.is_none()
    }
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
    /// none and keep the values held, where nothing says what the machine
    /// holding them has.
    pub fn set_values(&mut self, text: &str) -> Result<(), String> {
        self.set_values_for(text, &RunSetTargets::unchecked())
    }

    /// [`Self::set_values`] for a run set whose axes may name `targets`, on
    /// the machine they state: a unit written on a value must be the
    /// quantity the axis's target carries, and values that make more points
    /// than that machine holds are refused with the count they make, before
    /// a single point is held.
    pub fn set_values_for(&mut self, text: &str, targets: &RunSetTargets) -> Result<(), String> {
        let written = WrittenValues::parse(text, self.kind())?;
        if let Some((quantity, takes)) = targets.takes(&self.target)
            && let Some(refusal) = written.disagreement(quantity, &takes)
        {
            return Err(refusal);
        }
        let count = written.count(self.kind())?;
        if let Some(refusal) = targets
            .machine
            .refusal("These values make", count, "points")
        {
            return Err(format!(
                "{refusal} Widen the spacing, or write fewer values."
            ));
        }
        self.written = written;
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
        let mut held: HashMap<String, usize> = HashMap::new();
        self.values = self
            .written
            .expand(kind)
            .unwrap_or_default()
            .into_iter()
            .map(|(lexical, canonical)| {
                let sections = read_sections(&lexical, kind);
                let mut id = value_id(&self.id, canonical, &sections);
                let times = held.entry(id.clone()).or_default();
                *times += 1;
                if *times > 1 {
                    id.push_str(&format!("{OCCURRENCE}{times}"));
                }
                RunSetValue {
                    id,
                    lexical,
                    canonical,
                    sections,
                }
            })
            .collect();
    }
}

/// Between an axis's identity and what tells its values apart.
const VALUE: &str = "-value-";
/// Before the count of a value its axis lists again, and between the sections
/// of a value that names several: neither can be part of a number or of a
/// section's name.
const OCCURRENCE: char = ';';
const SECTION: &str = ",";

/// The identity of a value of the axis `dimension_id`: the number the run
/// reads for it, or the sections it names, never its place in the list. So a
/// point keeps its conditions when a value is written before it, `1k` and
/// `1000` are one value, and a value taken out and written again is the one
/// it was. A number is held to the twelve digits a range's points carry, so a
/// value listed and the same value reached by a step are one.
fn value_id(dimension_id: &str, canonical: Option<f64>, sections: &[String]) -> String {
    let read = match canonical {
        Some(number) => {
            let number = values::tidy(number);
            // `-0` and `0` are one value.
            format!("{:e}", if number == 0.0 { 0.0 } else { number })
        }
        None => {
            let mut names: Vec<String> = sections
                .iter()
                .map(|name| name.to_ascii_lowercase())
                .collect();
            names.sort_unstable();
            names.dedup();
            names.join(SECTION)
        }
    };
    format!("{dimension_id}{VALUE}{read}")
}

/// The axis the value identity `id` belongs to, and what the value read as,
/// spelled as a person writes it; `None` where `id` is no value's.
fn read_value_id(id: &str) -> Option<(&str, String)> {
    let (dimension, read) = id.rsplit_once(VALUE)?;
    let read = read.split(OCCURRENCE).next().unwrap_or(read);
    let text = read.parse().map_or_else(
        |_| read.replace(SECTION, " + "),
        crate::options::format_si_value,
    );
    Some((dimension, text))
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
