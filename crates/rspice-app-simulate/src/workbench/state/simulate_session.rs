//! What the Simulate and Verify workspaces keep for the session and for
//! themselves alone: the verification review's working state and the Jobs
//! manager's view.
//!
//! None of it is evidence or project configuration. Of what is here, the
//! session keeps only the regression baseline and how Corners is arranged;
//! everything else is rebuilt on reopen.

use super::*;

/// The Simulate field that has the keyboard, and what committing it would
/// write. Kept between frames because a field commits when it lets go, and
/// Run, Check or a switch of page, test or workspace can arrive while it has
/// not: they commit it first, from here.
#[derive(Debug, Clone)]
pub struct OpenDraft {
    /// The field: its widget, and the label its row states.
    pub field: OpenField,
    pub edit: DraftEdit,
    /// Why the text does not read. The field keeps it, outlined with this,
    /// until it is retyped, and nothing that commits it first can start.
    pub refusal: Option<String>,
    /// The field takes the keyboard back the next time it draws: it holds
    /// text that does not read, and Run, Check or Enter came to it.
    pub refocus: bool,
}

/// One text field, as its form drew it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenField {
    pub id: egui::Id,
    pub label: String,
}

/// What committing an open field writes.
#[derive(Debug, Clone)]
pub enum DraftEdit {
    /// An analysis's own fields, as its form holds them with one typed into.
    Analysis {
        instance: crate::product::AnalysisInstanceId,
        draft: Box<crate::simulation::plan::AnalysisDraft>,
    },
    /// One of an analysis's option fields, as typed.
    AnalysisOption {
        instance: crate::product::AnalysisInstanceId,
        option: crate::simulation::plan::NumericOverrideOption,
        text: String,
    },
}

impl DraftEdit {
    /// The analysis whose form holds the field.
    #[must_use]
    pub const fn instance(&self) -> crate::product::AnalysisInstanceId {
        match self {
            Self::Analysis { instance, .. } | Self::AnalysisOption { instance, .. } => *instance,
        }
    }
}

/// The receipt of comparing a run against its reference: kept with the
/// Reference view's comparison and quoted by its CI export. The runs and
/// their datasets remain the evidence it describes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegressionComparisonReceipt {
    pub plan_id: crate::product::SimulationPlanId,
    pub plan_revision: crate::product::ObjectRevision,
    pub tolerance_digest: crate::product::ContentDigest,
    pub baseline_run: crate::product::RunId,
    pub candidate_run: crate::product::RunId,
    pub baseline_dataset: crate::product::DatasetId,
    pub candidate_dataset: crate::product::DatasetId,
    pub baseline_content_digest: crate::product::ContentDigest,
    pub candidate_content_digest: crate::product::ContentDigest,
    pub baseline_authority_digest: crate::product::ContentDigest,
    pub candidate_authority_digest: crate::product::ContentDigest,
    pub aligned_checks: usize,
    pub aligned_waveforms: usize,
    pub changed_checks: usize,
    #[serde(default)]
    pub passed_checks: usize,
    #[serde(default)]
    pub failed_checks: usize,
    #[serde(default)]
    pub passed_waveforms: usize,
    #[serde(default)]
    pub failed_waveforms: usize,
    #[serde(default)]
    pub unconfigured_targets: usize,
    #[serde(default)]
    pub unevaluated_targets: usize,
}

/// The Reference view's tolerance cell open for entry.
#[derive(Debug, Clone, PartialEq)]
pub struct ReferenceToleranceDraft {
    /// The target whose tolerance is being entered.
    pub target: crate::state::RegressionTargetSelector,
    /// What the reader has typed.
    pub text: String,
    /// What the cell said when it opened: entering it unchanged changes
    /// nothing.
    pub seed: String,
    /// Set until the cell first paints, so the field takes the keyboard once.
    pub focus: bool,
}

/// The three ways Monte Carlo shows a run: each specification's yield, each
/// trial's values, or what each quantity the trials drew does to each
/// specification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MonteCarloView {
    #[default]
    Yield,
    Trials,
    Contributors,
}

/// How the Monte Carlo inspector draws a specification's trials: binned,
/// against a normal's quantiles, or against another specification's values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MonteCarloPicture {
    #[default]
    Histogram,
    Quantile,
    Scatter,
}

/// What the inspector's Against trial count plot follows as the trials add
/// up: the yield, the mean or the standard deviation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MonteCarloTrend {
    #[default]
    Yield,
    Mean,
    StdDev,
}

/// The specification the reader drew another against, picked from the
/// Moves with list of `of`, both by measurement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonteCarloPartner {
    pub of: String,
    pub with: String,
}

/// The trials a histogram bar holds, which the Trials view lists alone: the
/// specification and point the bar was drawn for, the values it spans and
/// the trials, by their place in the campaign.
#[derive(Debug, Clone, PartialEq)]
pub struct MonteCarloPick {
    pub measurement: String,
    pub point: Option<usize>,
    pub low: f64,
    pub high: f64,
    pub trials: Vec<usize>,
}

/// What the Monte Carlo inspector states: a specification, at the point its
/// row stands for when the trials ran at several, or one trial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonteCarloChoice {
    Specification {
        measurement: String,
        point: Option<usize>,
    },
    /// A trial, by the analysis that ran it and its number.
    Trial {
        analysis: usize,
        number: Option<usize>,
    },
}

/// The limit cell of the Monte Carlo table, open for entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YieldLimitDraft {
    /// The measurement whose limit is being entered.
    pub output: String,
    /// What the reader has typed: `≥ 40 dB`, `≤ 1.2 mA`, `10 … 20 dB`.
    pub text: String,
    /// What the cell said when it opened. Applying it unchanged changes
    /// nothing, so a limit spelled to four digits is never rounded by a click.
    pub seed: String,
    /// Set until the cell first paints, so the field takes the keyboard once.
    pub focus: bool,
}

/// Which cell of a Specifications row is open for entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecificationCell {
    Name,
    Limit,
}

/// One cell of the Specifications table, open for entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecificationCellDraft {
    /// The row's measurement, which names the specification within its plan.
    pub measurement: String,
    pub cell: SpecificationCell,
    /// What the reader has typed.
    pub text: String,
    /// What the cell said when it opened. Applying it unchanged changes
    /// nothing, so a limit spelled to four digits is never rounded by a click.
    pub seed: String,
    /// Set until the cell first paints, so the field takes the keyboard once.
    pub focus: bool,
}

/// What a Specifications menu offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecificationsMenuKind {
    /// The run's measurements no specification names, then a new one.
    Add,
    /// One row's actions, by the row's measurement.
    Row(String),
}

/// A menu the Specifications view has open, and where.
#[derive(Debug, Clone, PartialEq)]
pub struct SpecificationsMenu {
    pub kind: SpecificationsMenuKind,
    pub position: egui::Pos2,
}

/// The specification the Verify inspector is editing, as the reader has typed
/// it so far.
#[derive(Debug, Clone, Default)]
pub struct SpecificationInspectorDraft {
    /// The specification the draft was taken from.
    pub specification: Option<rspice_vocabulary::product::SpecificationId>,
    /// The plan revision it was taken at: a change from anywhere else takes a
    /// fresh draft rather than leaving stale words over a new definition.
    pub revision: Option<crate::product::ObjectRevision>,
    pub draft: crate::workbench::docks::inspector::verify::SpecDraft,
}

/// Two drafts are the same draft when they edit the same specification at the
/// same revision: the words in them are the reader's typing, not state a
/// comparison should read.
impl PartialEq for SpecificationInspectorDraft {
    fn eq(&self, other: &Self) -> bool {
        self.specification == other.specification && self.revision == other.revision
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VerificationSessionState {
    #[serde(default)]
    pub regression_baseline_run: Option<crate::product::RunId>,
    /// The Monte Carlo table's limit cell open for entry. Transient: a limit
    /// is the plan's only once it is applied.
    #[serde(skip)]
    pub yield_limit_draft: Option<YieldLimitDraft>,
    /// Why the last Verify action the reader took could not be carried out,
    /// stated under the toolbar until the next action. An action that worked
    /// leaves nothing here: its result is the page itself.
    #[serde(skip)]
    pub action_problem: Option<String>,
    /// The Specifications view's table: its selection, sort, scroll and
    /// filter. Review state only.
    #[serde(skip)]
    pub specifications_table: crate::ui::widgets::table::TableState,
    /// The Specifications cell open for entry. Transient: a name or a limit
    /// is the plan's only once it is applied.
    #[serde(skip)]
    pub specification_cell_draft: Option<SpecificationCellDraft>,
    /// The menu the Specifications view has open.
    #[serde(skip)]
    pub specifications_menu: Option<SpecificationsMenu>,
    /// The inspector's draft of the selected specification. Transient for
    /// the same reason as the cell draft.
    #[serde(skip)]
    pub specification_draft: Option<SpecificationInspectorDraft>,
    /// The Corners table's selected cell, sort and sideways scroll.
    #[serde(skip)]
    pub corners_table: crate::ui::widgets::table::TableState,
    /// Corners is transposed, as Transpose shows pressed: the points as rows
    /// and the specifications as columns. It opens with the specifications as
    /// rows and a column for each point, as ADE Assembler's Detail view shows
    /// corners.
    #[serde(default)]
    pub corners_by_point: bool,
    /// Corners hides the points with no failing cell; transposed, the
    /// specifications with none.
    #[serde(default)]
    pub corners_failing_only: bool,
    /// Monte Carlo shows its yield per specification, or its trials.
    #[serde(default)]
    pub monte_carlo_view: MonteCarloView,
    /// The Yield view's selected specification, sort and scroll.
    #[serde(skip)]
    pub monte_carlo_table: crate::ui::widgets::table::TableState,
    /// The Trials view's selected trial, sort, folds and scroll.
    #[serde(skip)]
    pub monte_carlo_trials_table: crate::ui::widgets::table::TableState,
    /// The point the Trials view shows the trials of, by its place in the
    /// run's points, when the trials ran at several.
    #[serde(skip)]
    pub monte_carlo_point: Option<usize>,
    /// The campaign the Trials view shows, by its place among the run's,
    /// when the specifications were judged over different trials.
    #[serde(skip)]
    pub monte_carlo_campaign: Option<usize>,
    /// The Trials view shows only the trials that fail a specification.
    #[serde(default)]
    pub monte_carlo_failing_only: bool,
    /// The specifications the Trials view hides, by measurement.
    #[serde(default)]
    pub monte_carlo_hidden: Vec<String>,
    /// What the Monte Carlo inspector states.
    #[serde(skip)]
    pub monte_carlo_chosen: Option<MonteCarloChoice>,
    /// How the inspector draws a specification's trials.
    #[serde(default)]
    pub monte_carlo_picture: MonteCarloPicture,
    /// What the inspector's Against trial count plot follows.
    #[serde(default)]
    pub monte_carlo_trend: MonteCarloTrend,
    /// The specification the chosen one is drawn against in Scatter.
    #[serde(skip)]
    pub monte_carlo_partner: Option<MonteCarloPartner>,
    /// The trial last chosen, by its campaign key, marked on every
    /// histogram of its values until another is chosen.
    #[serde(skip)]
    pub monte_carlo_marked: Option<(usize, Option<usize>)>,
    /// The histogram bar whose trials the Trials view lists alone.
    #[serde(skip)]
    pub monte_carlo_pick: Option<MonteCarloPick>,
    /// The Contributors view: its table, the specification and the row the
    /// reader chose, and the fit it is working out.
    #[serde(skip)]
    pub(crate) monte_carlo_contributors: crate::workbench::surfaces::verify::ContributorsState,
    /// The Checks view's table: its selection, sort and sideways scroll.
    #[serde(skip)]
    pub checks_table: crate::ui::widgets::table::TableState,
    /// The Checks view leaves out the checks that passed or only informed.
    #[serde(skip)]
    pub checks_violations_only: bool,
    /// The Checks view's rows in the order it shows them.
    #[serde(skip)]
    pub checks_rows: CheckRowOrder,
    /// The Checks view shows the plan's SOA limits in place of its rows.
    #[serde(skip)]
    pub checks_soa_limits: bool,
    /// The SOA limits as typed while one of their fields holds the keyboard,
    /// or as last refused.
    #[serde(skip)]
    pub checks_soa_draft: Option<SoaLimitsDraft>,
    /// The Reference view's table: its selection, sort and sideways scroll.
    #[serde(skip)]
    pub reference_table: crate::ui::widgets::table::TableState,
    /// The Reference view's tolerance cell open for entry. Transient: a
    /// tolerance is the plan's only once it is entered.
    #[serde(skip)]
    pub reference_edit: Option<ReferenceToleranceDraft>,
    /// The Reference view's comparison, built again only when the run read,
    /// its reference or the plan's tolerances change.
    #[serde(skip)]
    pub(crate) reference: crate::workbench::surfaces::verify::reference::ReferenceComparison,
    /// The selected waveform over its reference: the reader's zoom and
    /// cursors, and the curves as they were last worked out.
    #[serde(skip)]
    pub(crate) reference_plot: crate::workbench::surfaces::verify::reference_plot::ReferencePlot,
}

/// The plan's SOA limits as the Checks view holds them before they commit.
#[derive(Debug, Clone, PartialEq)]
pub struct SoaLimitsDraft {
    /// `None` checks nothing.
    pub limits: Option<rspice_simulation_contract::soa_draft::SoaDialogState>,
    /// Why these limits were refused; `None` while they are still typed.
    pub refusal: Option<String>,
    /// The field that had the keyboard when they were last drawn: they
    /// commit once it has gone elsewhere, to another field of theirs too.
    pub typing: Option<egui::Id>,
}

/// The Checks view's rows in the order it shows them: worst first, and only
/// the violations when the reader asked for them. Built again only when the
/// run's checks are rebuilt or the filter changes, so an idle frame orders
/// nothing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CheckRowOrder {
    /// The checks' revision and the filter the order was built for.
    pub basis: Option<(u64, bool)>,
    /// Each shown row's position in the run's checks.
    pub rows: Vec<usize>,
    /// Each shown row's key: what the check is, so a selection outlives the
    /// run's checks being read again.
    pub keys: Vec<crate::ui::widgets::table::RowKey>,
}
