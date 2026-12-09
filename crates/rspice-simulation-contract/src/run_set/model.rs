//! The typed run-set state: dimensions, their values, and how they compose.
//!
//! A run set is the plan's declaration of *what space is executed*. It is one
//! ordered list of enabled dimensions and a composition rule that turns them
//! into points. Every value carries a stable identity, so a point a run
//! records can be traced back to the declaration that produced it.
//!
//! The persisted vocabulary matches the Simulation Studio contract. Validation
//! additionally proves that every enabled kind has a concrete binding for the
//! current execution path, so a visible axis can never silently do nothing.

use serde::{Deserialize, Serialize};

use super::{
    MonteCarloSetup, OptimizationSetup, ReferencePoint, RunMode, RunSetComposition, RunSetCorner,
    RunSetDimension, RunSetDimensionKind, RunSetReceipt,
};

/// The complete run-set working state.
///
/// `revision` moves on every accepted mutation and is what a receipt reports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredRunSet", into = "StoredRunSet")]
pub struct RunSetState {
    /// Monotonic working revision.
    pub revision: u32,
    /// Next identity number handed to a new dimension or corner.
    pub sequence: u32,
    /// Ordered dimensions.
    pub dimensions: Vec<RunSetDimension>,
    /// Named corners, in the order they are shown.
    pub corners: Vec<RunSetCorner>,
    /// How they compose.
    pub composition: RunSetComposition,
    /// What Run does: sweep the space, or optimize.
    pub mode: RunMode,
    /// What an Optimization run searches and aims for.
    pub optimization: OptimizationSetup,
    /// What a Monte Carlo run samples and how.
    pub monte_carlo: MonteCarloSetup,
    /// Transaction receipts, oldest first. Session evidence: a receipt records
    /// what a user did in this sitting, not a property of the saved plan.
    pub receipts: Vec<RunSetReceipt>,
}

/// A run set as a project stores it: no receipts, and the corners' values
/// as written, read against their axes once the whole run set is held.
#[derive(Serialize, Deserialize)]
struct StoredRunSet {
    revision: u32,
    sequence: u32,
    dimensions: Vec<RunSetDimension>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    corners: Vec<RunSetCorner>,
    composition: RunSetComposition,
    #[serde(default, skip_serializing_if = "is_default_mode")]
    mode: RunMode,
    #[serde(default, skip_serializing_if = "OptimizationSetup::is_default")]
    optimization: OptimizationSetup,
    #[serde(default, skip_serializing_if = "MonteCarloSetup::is_default")]
    monte_carlo: MonteCarloSetup,
}

fn is_default_mode(mode: &RunMode) -> bool {
    *mode == RunMode::default()
}

impl From<StoredRunSet> for RunSetState {
    fn from(stored: StoredRunSet) -> Self {
        let mut state = Self {
            revision: stored.revision,
            sequence: stored.sequence,
            dimensions: stored.dimensions,
            corners: stored.corners,
            composition: stored.composition,
            mode: stored.mode,
            optimization: stored.optimization,
            monte_carlo: stored.monte_carlo,
            receipts: Vec::new(),
        };
        state.read_corners();
        state
    }
}

impl From<RunSetState> for StoredRunSet {
    fn from(state: RunSetState) -> Self {
        Self {
            revision: state.revision,
            sequence: state.sequence,
            dimensions: state.dimensions,
            corners: state.corners,
            composition: state.composition,
            mode: state.mode,
            optimization: state.optimization,
            monte_carlo: state.monte_carlo,
        }
    }
}

/// The declared space, as a step of the setup's history holds it. Receipts
/// are evidence of what happened and are deliberately outside it: undoing an
/// edit does not unmake the record that the edit was made.
#[derive(Debug, Clone, PartialEq)]
pub struct RunSetSnapshot {
    pub revision: u32,
    pub sequence: u32,
    pub dimensions: Vec<RunSetDimension>,
    pub corners: Vec<RunSetCorner>,
    pub composition: RunSetComposition,
    pub mode: RunMode,
    pub optimization: OptimizationSetup,
    pub monte_carlo: MonteCarloSetup,
}

impl Default for RunSetState {
    /// A new plan's run set: no axes, so it runs the plan's reference point.
    fn default() -> Self {
        Self {
            revision: 1,
            sequence: 1,
            dimensions: Vec::new(),
            corners: Vec::new(),
            composition: RunSetComposition::default(),
            mode: RunMode::default(),
            optimization: OptimizationSetup::default(),
            monte_carlo: MonteCarloSetup::default(),
            receipts: Vec::new(),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl RunSetState {
    /// The space many tests sweep: the `ss`, `tt` and `ff` sections of the
    /// model file `models`, a 0.9, 1.0 and 1.1 V supply and -40, 25 and
    /// 125 °C, switched on, and a load-capacitance axis over CLOAD, switched
    /// off.
    #[must_use]
    pub fn pvt_fixture() -> Self {
        Self {
            revision: 1,
            sequence: 5,
            dimensions: vec![
                {
                    let mut dimension = RunSetDimension::new(
                        "dimension-process",
                        RunSetDimensionKind::ModelSection,
                        &["ss", "tt", "ff"],
                    );
                    dimension.target = super::AxisTarget::ModelFile {
                        file: Some("models".to_owned()),
                    };
                    dimension.name = "models".to_owned();
                    dimension
                },
                RunSetDimension::new(
                    "dimension-supply",
                    RunSetDimensionKind::Supply,
                    &["0.9", "1.0", "1.1"],
                ),
                RunSetDimension::new(
                    "dimension-temperature",
                    RunSetDimensionKind::Temperature,
                    &["-40", "25", "125"],
                ),
                {
                    let mut dimension = RunSetDimension::new(
                        "dimension-cload",
                        RunSetDimensionKind::Parameter,
                        &["1p", "10p", "100p"],
                    );
                    dimension.name = "Load capacitance".to_owned();
                    dimension.target = super::AxisTarget::Variable {
                        name: Some("CLOAD".to_owned()),
                    };
                    dimension.enabled = false;
                    dimension
                },
            ],
            corners: Vec::new(),
            composition: RunSetComposition::default(),
            mode: RunMode::default(),
            optimization: OptimizationSetup::default(),
            monte_carlo: MonteCarloSetup::default(),
            receipts: Vec::new(),
        }
    }

    /// [`Self::pvt_fixture`] with every axis switched off.
    #[must_use]
    pub fn pvt_fixture_off() -> Self {
        let mut state = Self::pvt_fixture();
        for dimension in &mut state.dimensions {
            dimension.enabled = false;
        }
        state
    }
}

impl RunSetState {
    /// Dimensions that contribute to the space.
    pub fn enabled_dimensions(&self) -> impl Iterator<Item = &RunSetDimension> {
        self.dimensions.iter().filter(|dimension| dimension.enabled)
    }

    /// The rows a paired composition steps together, in the run set's
    /// order: every row switched on that has more than one value. A row of
    /// one value holds it at every point, so it pairs with nothing; a lone
    /// row of several has nothing to pair with, and a full grid pairs none.
    #[must_use]
    pub fn paired_rows(&self) -> Vec<&RunSetDimension> {
        if self.composition.mode != super::RunSetCompositionMode::Zipped {
            return Vec::new();
        }
        let rows = self
            .enabled_dimensions()
            .filter(|row| row.values().len() > 1)
            .collect::<Vec<_>>();
        if rows.len() > 1 { rows } else { Vec::new() }
    }

    /// Whether the run set runs its analyses at points of its own: an
    /// enabled axis, a switched-on corner, or Monte Carlo's trials, which
    /// need neither.
    #[must_use]
    pub fn spans_points(&self) -> bool {
        self.mode == super::RunMode::MonteCarlo
            || self.enabled_dimensions().next().is_some()
            || self.enabled_corners().next().is_some()
    }

    /// The sections the nominal point reads of the files the run set's rows
    /// name: each switched-on model file's row at its first value, the
    /// baseline its author ordered first. Empty where no row names a file,
    /// and every file then reads the test's own choice.
    #[must_use]
    pub fn nominal_sections(&self) -> rspice_vocabulary::product::ModelSections {
        let mut sections = rspice_vocabulary::product::ModelSections::chosen();
        for row in self.model_file_rows() {
            if let (Some(file), Some(first)) = (row.target.model_file(), row.values().first())
                && !first.sections.is_empty()
            {
                sections = sections.with(file, &first.sections);
            }
        }
        sections
    }

    /// Every section the run set's points read of each file its rows name:
    /// the nominal point's first, then each other value and corner's, each
    /// once. A design-time lookup of a name reads these, so a name only a
    /// row's section defines is found as the run finds it.
    #[must_use]
    pub fn sections_named(&self) -> rspice_vocabulary::product::ModelSections {
        let mut named = rspice_vocabulary::product::ModelSections::chosen();
        for row in self.model_file_rows() {
            let Some(file) = row.target.model_file() else {
                continue;
            };
            let mut read: Vec<String> = Vec::new();
            let corners = self
                .enabled_corners()
                .filter_map(|corner| corner.value_for(&row.id));
            for value in row.values().iter().chain(corners) {
                for section in &value.sections {
                    if !read.iter().any(|held| held.eq_ignore_ascii_case(section)) {
                        read.push(section.clone());
                    }
                }
            }
            if !read.is_empty() {
                named = named.with(file, &read);
            }
        }
        named
    }

    /// The switched-on rows that each name a model file.
    fn model_file_rows(&self) -> impl Iterator<Item = &RunSetDimension> {
        self.enabled_dimensions()
            .filter(|row| row.kind() == RunSetDimensionKind::ModelSection)
    }

    /// The enabled dimension of a kind, if the run set declares one.
    #[must_use]
    pub fn enabled_dimension_of(&self, kind: RunSetDimensionKind) -> Option<&RunSetDimension> {
        self.enabled_dimensions()
            .find(|dimension| dimension.kind() == kind)
    }

    /// Index of a dimension by identity.
    #[must_use]
    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.dimensions
            .iter()
            .position(|dimension| dimension.id == id)
    }

    /// A dimension by identity.
    #[must_use]
    pub fn dimension(&self, id: &str) -> Option<&RunSetDimension> {
        self.dimensions.iter().find(|dimension| dimension.id == id)
    }

    /// Kinds that may still be added.
    ///
    /// Parameter and source axes are repeatable because their authority names
    /// distinguish independent bindings. Singleton environment kinds remain
    /// unavailable once declared, even while their existing card is disabled.
    #[must_use]
    pub fn addable_kinds(&self) -> Vec<RunSetDimensionKind> {
        RunSetDimensionKind::ALL
            .into_iter()
            .filter(|kind| {
                kind.allows_multiple_authorities()
                    || !self
                        .dimensions
                        .iter()
                        .any(|dimension| dimension.kind() == *kind)
            })
            .collect()
    }

    /// The temperatures this plan's axis declares, whether or not the axis is
    /// enabled, or the reference temperature when it declares none.
    ///
    /// Deliberately not [`Self::enabled_dimension_of`]. Enabling an axis says
    /// "cross the whole plan by this"; it does not decide which temperatures
    /// the plan considers meaningful. A qualification programme names its
    /// temperatures once, and an analysis that inherits them wants that list
    /// even when the operator has chosen not to run every analysis across it.
    ///
    /// An axis whose values do not all parse yields `None` rather than a
    /// shortened list: silently dropping a value would run a narrower sweep
    /// than the one declared, and validation already names the bad value.
    #[must_use]
    pub fn declared_temperatures_celsius(&self, reference: ReferencePoint) -> Option<Vec<f64>> {
        let Some(dimension) = self
            .dimensions
            .iter()
            .find(|dimension| dimension.kind() == RunSetDimensionKind::Temperature)
            .filter(|dimension| !dimension.values.is_empty())
        else {
            return Some(vec![reference.temperature_celsius]);
        };
        dimension
            .values
            .iter()
            .map(|value| value.canonical)
            .collect::<Option<Vec<f64>>>()
    }

    /// How many points the declared space expands to.
    ///
    /// Derived from the same point-count rule the forecast uses, without
    /// allocating validation findings for callers that only need the size.
    #[must_use]
    pub fn point_count(&self) -> usize {
        super::forecast_point_count(self)
    }

    /// Capture the editable state, as a step of the setup's history holds it.
    #[must_use]
    pub fn snapshot(&self) -> RunSetSnapshot {
        RunSetSnapshot {
            revision: self.revision,
            sequence: self.sequence,
            dimensions: self.dimensions.clone(),
            corners: self.corners.clone(),
            composition: self.composition.clone(),
            mode: self.mode,
            optimization: self.optimization.clone(),
            monte_carlo: self.monte_carlo.clone(),
        }
    }

    /// Make the editable state `snapshot` again as a new revision: the
    /// receipt log is untouched, and the revision moves on past both, so a
    /// revision never names two different spaces.
    pub fn restore_snapshot(&mut self, snapshot: RunSetSnapshot) {
        self.revision = self.revision.max(snapshot.revision).saturating_add(1);
        self.sequence = snapshot.sequence;
        self.dimensions = snapshot.dimensions;
        self.corners = snapshot.corners;
        self.composition = snapshot.composition;
        self.mode = snapshot.mode;
        self.optimization = snapshot.optimization;
        self.monte_carlo = snapshot.monte_carlo;
    }
}
