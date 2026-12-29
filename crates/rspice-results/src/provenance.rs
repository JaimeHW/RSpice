//! Exact retained identity of a prepared result and its attributed PVT point.

use std::collections::HashSet;

use rspice_vocabulary::product::{
    AnalysisInstanceId, ContentDigest, ModelSections, ObjectRevision,
};

/// Durable source domain for a prepared analysis identity.
///
/// Simulation-plan IDs are owned by the project's stable plan/tombstones.
/// Manual-deck IDs are deterministic projections of an imported source deck
/// and intentionally have no plan object. `LegacyUnclassified` is reserved
/// for truthful migration of result schemas that persisted an ID but not its
/// domain; current execution must never create it.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisResultSourceDomain {
    SimulationPlan,
    ManualDeck,
    #[default]
    LegacyUnclassified,
}

/// The exact PVT point one result was solved at.
///
/// Only a task the executor expanded to a single point can carry this record.
/// A task that runs once for a whole declared space, or against the deck's own
/// conditions, has no point to name, and the absence is the honest answer:
/// evidence that was never attributed to a point must not answer a question
/// asked about one.
///
/// `nominal` is decided where the run's points are prepared, not
/// reconstructed later from the triple, because "nominal" means the values
/// *this run's* test uses of what its run set varies and not a fixed
/// convention.
///
/// A run set that also sweeps a design variable or a source value solves
/// several points that share one choice of sections, supply and temperature; the swept
/// values are what tell those points apart, so the record keeps them too.
///
/// A point a named corner made keeps the name the run set gave it, which is
/// what every reader shows the point by; the coordinates stay beside it.
///
/// A Monte Carlo run's trial is a point of its own, drawn at the run's
/// conditions: the record keeps the trial, by its number and the run's seed,
/// which together reproduce it.
#[derive(Debug, Clone)]
pub struct AnalysisResultPvtPoint {
    /// The model sections the point read in place of the test's own choice,
    /// by name (`ss`, `ss, bjt_slow`): empty for the test's own choice.
    sections: String,
    /// The same sections file by file, where the run said which file each
    /// was read from: empty for the test's own choice, and for a point
    /// recorded by its words alone.
    sections_by_file: ModelSections,
    supply_voltage: Option<f64>,
    temperature_celsius: f64,
    corner_contract: Option<ContentDigest>,
    nominal: bool,
    /// Whether the nominal point only stands in for the test's own
    /// conditions, some of which its run set does not list.
    stands_in: bool,
    swept_values: Vec<AnalysisResultSweptValue>,
    corner: Option<String>,
    trial: Option<AnalysisResultTrial>,
}

/// The Monte Carlo trial a point drew: its number, from 1, and the run's
/// seed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisResultTrial {
    pub number: u64,
    pub seed: u64,
}

impl AnalysisResultTrial {
    /// The trial as a family member names it, the way every judge and
    /// reader of a Monte Carlo trial reads one: indexed from 0, as a family
    /// indexes its members, so trial 1 is member 0 and every reader numbers
    /// it 1.
    #[must_use]
    pub fn member(self) -> crate::family_measurements::FamilyMemberId {
        crate::family_measurements::FamilyMemberId::MonteCarloTrial {
            index: usize::try_from(self.number.saturating_sub(1)).unwrap_or(usize::MAX),
            seed: self.seed,
        }
    }
}

/// Between the name of the point a Monte Carlo trial was drawn at and the
/// trial's own.
const TRIAL_SEPARATOR: &str = " \u{b7} ";

/// How a Monte Carlo trial's point is named: `Trial 7`, or, drawn at a point
/// named `point`, that name and then the trial's, `SS_hot · Trial 7`.
#[must_use]
pub fn trial_point_name(point: &str, trial: u64) -> String {
    if point.is_empty() {
        format!("Trial {trial}")
    } else {
        format!("{point}{TRIAL_SEPARATOR}Trial {trial}")
    }
}

/// The kind of run-set axis a swept value was set by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisResultSweptAxis {
    /// A design variable, written into the point's deck as a `.param` card.
    Parameter,
    /// An independent source's value, written into the point's deck.
    Source,
}

/// One design-variable or source value a point was solved at, as the run set
/// spelled it: `rload = 2k`.
///
/// Text, not a number, because the run set's value is what the deck was given
/// and may be an expression; a number parsed back from it would name a value
/// nobody wrote.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisResultSweptValue {
    pub axis: AnalysisResultSweptAxis,
    pub name: String,
    pub value: String,
}

impl AnalysisResultSweptValue {
    fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err(format!(
                "attributed PVT point names a swept value {:?} with no name",
                self.value
            ));
        }
        if self
            .name
            .chars()
            .chain(self.value.chars())
            .any(char::is_control)
        {
            return Err(format!(
                "attributed PVT point swept value {} = {:?} contains a control character",
                self.name, self.value
            ));
        }
        Ok(())
    }
}

/// Two points are the same point when every recorded quantity is bit-identical
/// and every swept value is the same text.
///
/// Bitwise rather than numeric, so equality is a true equivalence and the
/// record can be `Eq`. The constructor already refuses non-finite quantities,
/// so this never has to answer for a NaN it produced itself.
impl PartialEq for AnalysisResultPvtPoint {
    fn eq(&self, other: &Self) -> bool {
        self.sections == other.sections
            && self.sections_by_file == other.sections_by_file
            && self.supply_voltage.map(f64::to_bits) == other.supply_voltage.map(f64::to_bits)
            && self.temperature_celsius.to_bits() == other.temperature_celsius.to_bits()
            && self.corner_contract == other.corner_contract
            && self.nominal == other.nominal
            && self.stands_in == other.stands_in
            && self.swept_values == other.swept_values
            && self.corner == other.corner
            && self.trial == other.trial
    }
}

impl Eq for AnalysisResultPvtPoint {}

impl std::hash::Hash for AnalysisResultPvtPoint {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.sections.hash(state);
        self.supply_voltage.map(f64::to_bits).hash(state);
        self.temperature_celsius.to_bits().hash(state);
        self.swept_values.hash(state);
        self.corner.hash(state);
        self.trial.hash(state);
    }
}

impl AnalysisResultPvtPoint {
    /// Record one attributed point.
    ///
    /// The sections are stored under the names the model files give them,
    /// which is what every reader shows them by: empty for the sections the
    /// test chooses.
    pub fn new(
        sections: impl Into<String>,
        supply_voltage: Option<f64>,
        temperature_celsius: f64,
        corner_contract: Option<ContentDigest>,
        nominal: bool,
    ) -> Result<Self, String> {
        let sections = sections.into();
        if sections != sections.trim() {
            return Err(format!(
                "attributed PVT point sections {sections:?} have surrounding spaces"
            ));
        }
        if sections.chars().any(char::is_control) {
            return Err(format!(
                "attributed PVT point sections contain a control character: {sections:?}"
            ));
        }
        if !temperature_celsius.is_finite() {
            return Err("attributed PVT point temperature must be finite".to_owned());
        }
        if supply_voltage.is_some_and(|voltage| !voltage.is_finite()) {
            return Err("attributed PVT point supply voltage must be finite".to_owned());
        }
        Ok(Self {
            sections,
            sections_by_file: ModelSections::chosen(),
            supply_voltage,
            temperature_celsius,
            corner_contract,
            nominal,
            stands_in: false,
            swept_values: Vec::new(),
            corner: None,
            trial: None,
        })
    }

    /// Record whether this nominal point only stands in for the test's own
    /// conditions.
    #[must_use]
    pub const fn standing_in(mut self, stands_in: bool) -> Self {
        self.stands_in = stands_in;
        self
    }

    /// Whether this nominal point holds a value its test does not use, in
    /// place of the test's own that the run set does not list.
    #[must_use]
    pub const fn stands_in(&self) -> bool {
        self.stands_in
    }

    /// Whether this point is at the conditions the test runs at with no run
    /// set: the nominal point, where every value it holds is the test's own.
    #[must_use]
    pub const fn is_at_own_conditions(&self) -> bool {
        self.nominal && !self.stands_in
    }

    /// Record the Monte Carlo trial this point drew.
    #[must_use]
    pub const fn with_trial(mut self, trial: Option<AnalysisResultTrial>) -> Self {
        self.trial = trial;
        self
    }

    /// The Monte Carlo trial this point drew, where it drew one.
    #[must_use]
    pub const fn trial(&self) -> Option<AnalysisResultTrial> {
        self.trial
    }

    /// Record the name the run set gave this point, where a named corner
    /// made it: the corner's name, then the coordinates that tell it from
    /// the corner's other points (`SS_hot`, `SS_hot · -40 °C`).
    pub fn with_corner(mut self, corner: Option<String>) -> Result<Self, String> {
        if let Some(name) = &corner {
            if name.trim().is_empty() {
                return Err("attributed PVT point names a corner with no name".to_owned());
            }
            if name.chars().any(char::is_control) {
                return Err(format!(
                    "attributed PVT point corner {name:?} contains a control character"
                ));
            }
        }
        self.corner = corner;
        Ok(self)
    }

    /// The name the run set gave this point, where a named corner made it.
    #[must_use]
    pub fn corner(&self) -> Option<&str> {
        self.corner.as_deref()
    }

    /// The name of the point this point's Monte Carlo trial was drawn at,
    /// without the trial's own: `SS_hot` for `SS_hot · Trial 7`, and none for
    /// a trial drawn at a point with no name. A point that drew no trial is
    /// named by its corner.
    #[must_use]
    pub fn drawn_at(&self) -> Option<&str> {
        let corner = self.corner.as_deref()?;
        let Some(trial) = self.trial else {
            return Some(corner);
        };
        let own = trial_point_name("", trial.number);
        match corner.strip_suffix(own.as_str()) {
            Some("") => None,
            Some(rest) => Some(rest.strip_suffix(TRIAL_SEPARATOR).unwrap_or(corner)),
            None => Some(corner),
        }
    }

    /// Record the design-variable and source values this point was solved at,
    /// in the order the run set declares them. Every value must be named.
    pub fn with_swept_values(
        mut self,
        swept_values: Vec<AnalysisResultSweptValue>,
    ) -> Result<Self, String> {
        for value in &swept_values {
            value.validate()?;
        }
        self.swept_values = swept_values;
        Ok(self)
    }

    /// The model sections the point read in place of the test's own
    /// choice, by name: empty for the test's own choice.
    #[must_use]
    pub fn sections(&self) -> &str {
        &self.sections
    }

    /// The point as reading `sections`, file by file: the record keeps each
    /// file's sections and states them in their words.
    #[must_use]
    pub fn reading(mut self, sections: ModelSections) -> Self {
        self.sections = sections.words();
        self.sections_by_file = sections;
        self
    }

    /// The sections the point read, file by file: empty for the test's own
    /// choice, and for a point recorded by its words alone.
    #[must_use]
    pub const fn sections_by_file(&self) -> &ModelSections {
        &self.sections_by_file
    }

    /// The design-variable and source values this point was solved at, in the
    /// run set's declaration order. Empty for a point that swept neither.
    #[must_use]
    pub fn swept_values(&self) -> &[AnalysisResultSweptValue] {
        &self.swept_values
    }

    /// The supply this point was solved at. `None` means the run declared no
    /// supply axis, so the deck's own supply stood.
    #[must_use]
    pub const fn supply_voltage(&self) -> Option<f64> {
        self.supply_voltage
    }

    #[must_use]
    pub const fn temperature_celsius(&self) -> f64 {
        self.temperature_celsius
    }

    /// Digest of the corner contract that bound this point's model sections.
    /// A temperature-only axis has no contract to name.
    #[must_use]
    pub const fn corner_contract(&self) -> Option<ContentDigest> {
        self.corner_contract
    }

    /// Whether this point is the run's nominal one, which one point at most
    /// of a run set is.
    #[must_use]
    pub const fn is_nominal(&self) -> bool {
        self.nominal
    }

    /// The point spelled the way a results table names it: by its corner
    /// where a named corner made it, otherwise by its coordinates.
    #[must_use]
    pub fn label(&self) -> String {
        if let Some(corner) = &self.corner {
            return corner.clone();
        }
        let mut words = Vec::new();
        if !self.sections.is_empty() {
            words.push(self.sections.clone());
        }
        if let Some(voltage) = self.supply_voltage {
            words.push(format!("{voltage} V"));
        }
        words.push(format!("{} \u{00b0}C", self.temperature_celsius));
        words.join(" \u{00b7} ")
    }

    /// The point's values as a run's progress and task list spell them:
    /// `ss, 0.9 V, 125 °C`, then each value it sweeps, `rload = 2k`.
    #[must_use]
    pub fn words(&self) -> String {
        let mut words = Vec::new();
        if !self.sections.is_empty() {
            words.push(self.sections.clone());
        }
        if let Some(volts) = self.supply_voltage {
            words.push(format!("{volts} V"));
        }
        words.push(format!("{} \u{b0}C", self.temperature_celsius));
        words.extend(
            self.swept_values
                .iter()
                .map(|swept| format!("{} = {}", swept.name, swept.value)),
        );
        words.join(", ")
    }
}

/// The transient state a small-signal result was linearized around, for a
/// card that names one with `ACTIMES=` or `CHECKPOINT=`.
///
/// `parent` is the `.TRAN` analysis whose trajectory holds the state, and is
/// always one of the result's dependencies; `time_s` is the state's time in
/// seconds. A result linearized at the operating point carries none.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisResultTransientState {
    pub parent: AnalysisInstanceId,
    pub time_s: f64,
}

/// Bitwise, like [`AnalysisResultPvtPoint`], so the record is `Eq`; attaching
/// it refuses a non-finite time.
impl PartialEq for AnalysisResultTransientState {
    fn eq(&self, other: &Self) -> bool {
        self.parent == other.parent && self.time_s.to_bits() == other.time_s.to_bits()
    }
}

impl Eq for AnalysisResultTransientState {}

impl AnalysisResultTransientState {
    /// A result linearized around this state titled the way every route
    /// names it: its analysis's own title, then the state's time,
    /// `AC at 1.2 ms`.
    #[must_use]
    pub fn titled(&self, title: &str) -> String {
        format!(
            "{title} at {}",
            crate::number_format::fmt_si_significant(self.time_s, "s", 4)
        )
    }
}

/// The member of a Monte Carlo study or `.STEP` sweep a result is: the one
/// its task was lowered to solve, or the run an imported file states (an
/// LTspice `stepped` rawfile holds every run of a sweep).
///
/// A study or sweep runs as one task per member, and each keeps its full
/// result; this is what says which member a result is, so the members of one
/// run, solved or imported, read back as one family and are named one way.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "member", rename_all = "snake_case", deny_unknown_fields)]
pub enum AnalysisResultFamilyMember {
    /// The trial of the deck's `.MC` study at `index`, which counts from 0 as
    /// the card's `START` does.
    MonteCarloTrial { index: usize },
    /// Point `index` of the `.STEP` sweep, in sweep order from 0, with the
    /// value each swept axis takes there.
    StepPoint {
        index: usize,
        coordinate: Vec<AnalysisResultStepCoordinate>,
    },
}

/// The value one swept axis takes at a `.STEP` point: `r=2k`, `R1=2kΩ`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisResultStepCoordinate {
    pub name: String,
    pub value: f64,
    /// The unit the swept thing is measured in where it names one: ohms
    /// for a resistor's value, degrees Celsius for the temperature. Empty
    /// for a parameter, whose unit the deck never states.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unit: String,
}

impl AnalysisResultStepCoordinate {
    /// The coordinate spelled as the netlist states it: `r=2k`, `R1=2kΩ`,
    /// `temp=27 °C`.
    #[must_use]
    pub fn label(&self) -> String {
        format!(
            "{}={}",
            self.name,
            crate::number_format::spice_coordinate(self.value, &self.unit)
        )
    }
}

/// Bitwise, like [`AnalysisResultPvtPoint`], so the record is `Eq`; attaching
/// it refuses a non-finite coordinate.
impl PartialEq for AnalysisResultFamilyMember {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::MonteCarloTrial { index: left }, Self::MonteCarloTrial { index: right }) => {
                left == right
            }
            (
                Self::StepPoint {
                    index: left,
                    coordinate: left_coordinate,
                },
                Self::StepPoint {
                    index: right,
                    coordinate: right_coordinate,
                },
            ) => {
                left == right
                    && left_coordinate.len() == right_coordinate.len()
                    && left_coordinate
                        .iter()
                        .zip(right_coordinate)
                        .all(|(a, b)| a.name == b.name && a.value.to_bits() == b.value.to_bits())
            }
            _ => false,
        }
    }
}

impl Eq for AnalysisResultFamilyMember {}

impl AnalysisResultFamilyMember {
    /// The member's position in its family: the trial number or the point's
    /// place in the sweep.
    #[must_use]
    pub const fn index(&self) -> usize {
        match self {
            Self::MonteCarloTrial { index } | Self::StepPoint { index, .. } => *index,
        }
    }

    /// Whether `other` is a member of the same kind of family.
    #[must_use]
    pub const fn same_family_kind(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::MonteCarloTrial { .. }, Self::MonteCarloTrial { .. })
                | (Self::StepPoint { .. }, Self::StepPoint { .. })
        )
    }

    /// The member spelled the way a legend names it: `trial 3`, the third
    /// trial of the study ([`crate::family_measurements::trial_number`]), or the swept
    /// values as the netlist states them, `r=2k, c=10p`, as LTspice's `.step`
    /// legend and ADS's subtrace labels name a point. A point whose values
    /// no one stated is numbered from 1, `point 1`, as a results table
    /// numbers its points.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::MonteCarloTrial { index } => {
                format!("trial {}", crate::family_measurements::trial_number(*index))
            }
            Self::StepPoint { index, coordinate } if coordinate.is_empty() => {
                format!("point {}", index + 1)
            }
            Self::StepPoint { coordinate, .. } => coordinate
                .iter()
                .map(AnalysisResultStepCoordinate::label)
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    /// A result of this member titled the way every route names it, solved
    /// or imported: its analysis's own title, then the member,
    /// `Transient · r=2k`.
    #[must_use]
    pub fn titled(&self, title: &str) -> String {
        format!("{title} \u{00b7} {}", self.label())
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        if let Self::StepPoint { index, coordinate } = self {
            for axis in coordinate {
                if axis.name.trim().is_empty() || !axis.value.is_finite() {
                    return Err(format!(
                        "point {index} of a .STEP sweep names axis '{}' with value {}, which is \
                         not a named finite coordinate",
                        axis.name, axis.value
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Immutable identity of the prepared analysis task that produced a result.
///
/// A result created by the current execution pipeline always carries this
/// record. `AnalysisResult::provenance == None` is retained for imported data
/// and result history from formats that predate prepared-task identities; callers must never infer an identity from analysis kind or
/// display order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisResultProvenance {
    source_domain: AnalysisResultSourceDomain,
    source_instance_id: AnalysisInstanceId,
    authored_source_instance_id: AnalysisInstanceId,
    source_revision: ObjectRevision,
    prepared_snapshot_digest: ContentDigest,
    dependency_ids: Vec<AnalysisInstanceId>,
    /// The PVT point this result was solved at, when the task was expanded to
    /// exactly one. Never inferred: a task with no point keeps `None`.
    pvt_point: Option<AnalysisResultPvtPoint>,
    /// The transient state a small-signal result was linearized around.
    transient_state: Option<AnalysisResultTransientState>,
    /// The Monte Carlo trial or `.STEP` point this transient solved.
    family_member: Option<AnalysisResultFamilyMember>,
}

impl AnalysisResultProvenance {
    /// Build a complete, internally consistent prepared-task provenance
    /// record. Dependency order is retained exactly as it appeared in the
    /// frozen prepared snapshot.
    pub fn new(
        source_instance_id: AnalysisInstanceId,
        source_revision: ObjectRevision,
        prepared_snapshot_digest: ContentDigest,
        dependency_ids: Vec<AnalysisInstanceId>,
    ) -> Result<Self, String> {
        Self::new_with_source_domain(
            AnalysisResultSourceDomain::SimulationPlan,
            source_instance_id,
            source_revision,
            prepared_snapshot_digest,
            dependency_ids,
        )
    }

    pub fn new_with_source_domain(
        source_domain: AnalysisResultSourceDomain,
        source_instance_id: AnalysisInstanceId,
        source_revision: ObjectRevision,
        prepared_snapshot_digest: ContentDigest,
        dependency_ids: Vec<AnalysisInstanceId>,
    ) -> Result<Self, String> {
        Self::new_with_authored_source_domain(
            source_domain,
            source_instance_id,
            source_instance_id,
            source_revision,
            prepared_snapshot_digest,
            dependency_ids,
        )
    }

    pub fn new_with_authored_source_domain(
        source_domain: AnalysisResultSourceDomain,
        source_instance_id: AnalysisInstanceId,
        authored_source_instance_id: AnalysisInstanceId,
        source_revision: ObjectRevision,
        prepared_snapshot_digest: ContentDigest,
        dependency_ids: Vec<AnalysisInstanceId>,
    ) -> Result<Self, String> {
        let mut unique_dependencies = HashSet::with_capacity(dependency_ids.len());
        for dependency_id in &dependency_ids {
            if *dependency_id == source_instance_id {
                return Err(format!(
                    "analysis instance {source_instance_id} cannot depend on itself"
                ));
            }
            if !unique_dependencies.insert(*dependency_id) {
                return Err(format!(
                    "analysis instance {source_instance_id} repeats dependency {dependency_id}"
                ));
            }
        }

        Ok(Self {
            source_domain,
            source_instance_id,
            authored_source_instance_id,
            source_revision,
            prepared_snapshot_digest,
            dependency_ids,
            pvt_point: None,
            transient_state: None,
            family_member: None,
        })
    }

    /// Attach the transient state the producing task's small-signal card
    /// linearized around. The parent must be one of the task's dependencies
    /// and the time finite and not negative.
    pub fn with_transient_state(
        mut self,
        state: Option<AnalysisResultTransientState>,
    ) -> Result<Self, String> {
        if let Some(state) = state {
            if !self.dependency_ids.contains(&state.parent) {
                return Err(format!(
                    "analysis instance {} names transient {} as its state's parent, which is \
                     not one of its dependencies",
                    self.source_instance_id, state.parent
                ));
            }
            if !state.time_s.is_finite() || state.time_s < 0.0 {
                return Err(format!(
                    "analysis instance {} has transient state time {}, which is not a finite \
                     time at or after zero",
                    self.source_instance_id, state.time_s
                ));
            }
        }
        self.transient_state = state;
        Ok(self)
    }

    /// The transient state this result was linearized around, or `None`
    /// when it was linearized at the operating point.
    #[must_use]
    pub const fn transient_state(&self) -> Option<&AnalysisResultTransientState> {
        self.transient_state.as_ref()
    }

    /// Attach the Monte Carlo trial or `.STEP` point the producing transient
    /// task solved. A coordinate must be named and finite.
    pub fn with_family_member(
        mut self,
        member: Option<AnalysisResultFamilyMember>,
    ) -> Result<Self, String> {
        if let Some(member) = &member {
            member.validate()?;
        }
        self.family_member = member;
        Ok(self)
    }

    /// The trial or point this result solved, or `None` when the producing
    /// task solved the deck as it stands.
    #[must_use]
    pub const fn family_member(&self) -> Option<&AnalysisResultFamilyMember> {
        self.family_member.as_ref()
    }

    /// Attach the PVT point the producing task was expanded to.
    ///
    /// Separate from the constructor because attribution is not universal:
    /// most tasks run once for the whole space and must keep no point at all.
    #[must_use]
    pub fn with_pvt_point(mut self, point: Option<AnalysisResultPvtPoint>) -> Self {
        self.pvt_point = point;
        self
    }

    /// The PVT point this result was solved at, or `None` when the producing
    /// task was not point-specific.
    #[must_use]
    pub const fn pvt_point(&self) -> Option<&AnalysisResultPvtPoint> {
        self.pvt_point.as_ref()
    }

    #[must_use]
    pub const fn source_domain(&self) -> AnalysisResultSourceDomain {
        self.source_domain
    }

    #[must_use]
    pub const fn source_instance_id(&self) -> AnalysisInstanceId {
        self.source_instance_id
    }

    /// Stable plan identity that authored this result. It differs from the
    /// execution identity for deterministically expanded PVT points.
    #[must_use]
    pub const fn authored_source_instance_id(&self) -> AnalysisInstanceId {
        self.authored_source_instance_id
    }

    #[must_use]
    pub const fn source_revision(&self) -> ObjectRevision {
        self.source_revision
    }

    #[must_use]
    pub const fn prepared_snapshot_digest(&self) -> ContentDigest {
        self.prepared_snapshot_digest
    }

    #[must_use]
    pub fn dependency_ids(&self) -> &[AnalysisInstanceId] {
        &self.dependency_ids
    }
}
