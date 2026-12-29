//! The Contributors view: what each quantity the trials drew does to each
//! specification measured over them.
//!
//! A column per specification, the failing ones first and the chosen one
//! first of all, every row ordered by its share of the chosen one's
//! variance. Under Devices and parts, a row per instance holding its
//! quantities' shares together, which opens to them: the shortest run of
//! instances that holds 95 % of what the instances explain shows, and the
//! rest wait under one row that opens to them. Under Process, the quantities
//! drawn once for the whole circuit.
//!
//! The shares come from one fit over the set's trials, which takes about a
//! second at ten thousand trials of two thousand quantities. It is worked out
//! in the background the first time the view shows the set, while the view
//! states how far it has got, and kept with the run, so a frame only reads
//! it.

pub(super) mod inspect;
#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use rspice_app_services::workbench::results_job::{JobOutcome, JobState, JobStop, ResultsJob};
use rspice_results::monte_carlo_draws::contributions::{
    FitMethod, QuantityContribution, TrialContributions, trial_contributions,
};
use rspice_results::monte_carlo_draws::{
    DrawnQuantity, MonteCarloDraws, QuantityOwner, VariationKind,
};
use rspice_results::number_format::grouped_count;

use super::model::{Campaign, Digest, sheet_columns};
use super::*;
use crate::state::ContributionsCache;
use crate::ui::widgets::table::{
    CELL_PAD, Group, Sort, SortDirection, TABLE_EDGE_INSET, TableState, TextRun,
    fitted_plain_width, fitted_standard_width, fitted_wrapping_width,
};

/// The share of what the instances explain together that the shortest run
/// of them shown holds; the rest wait under one row.
const HELD: f64 = 0.95;
/// A specification column's least width: its meter, and beside it the
/// widest share.
const SPECIFICATION_W: f32 = 150.0;
/// The steps a fit reports its progress in.
const STEPS: u64 = 1000;
/// How soon a frame looks again while the fit is worked out.
const LOOK_AGAIN: std::time::Duration = std::time::Duration::from_millis(100);
/// The progress line's bar, with its share beside it.
const PROGRESS_W: f32 = 200.0;

/// Why a set of trials has no contributors to show.
const NO_RECORD: &str = "No named parameter draws were recorded. Set a part tolerance or a statistical parameter and run Monte Carlo.";

/// What the Contributors view keeps between frames.
#[derive(Debug, Clone, Default)]
pub(crate) struct ContributorsState {
    /// The table's selection, sort and sideways scroll.
    table: TableState,
    /// The specification the reader chose by its head, by its measurement.
    specification: Option<String>,
    /// The row the reader chose, which the inspector states.
    chosen: Option<Contributor>,
    /// The owners whose rows are open, by their keys.
    open: BTreeSet<String>,
    /// Whether the row of the instances past the shortest run is open.
    rest_open: bool,
    /// The fit being worked out, under the key of what it is worked out
    /// from.
    job: Option<(u64, ResultsJob<Arc<TrialContributions>>)>,
    /// Why the fit under a key could not be worked out.
    failed: Option<(u64, String)>,
    /// What the view showed last, which the inspector and the file state.
    shown: Option<Arc<Shown>>,
}

/// Two states are one while they show the same: what they show compares by
/// identity, not value by value.
impl PartialEq for ContributorsState {
    fn eq(&self, other: &Self) -> bool {
        self.table == other.table
            && self.specification == other.specification
            && self.chosen == other.chosen
            && self.open == other.open
            && self.rest_open == other.rest_open
            && self.job == other.job
            && self.failed == other.failed
            && match (&self.shown, &other.shown) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
    }
}

impl ContributorsState {
    /// Whether the view shows contributors, which its file states.
    pub(crate) fn ready(&self) -> bool {
        self.shown.is_some()
    }

    /// The fit of `inputs` against the specifications' `values`, from the
    /// `cache` of run `run` where it was worked out before; else the job
    /// working it out, started when none is.
    fn fit(
        &mut self,
        (cache, run): (&ContributionsCache, u64),
        inputs: &Arc<Inputs>,
        values: impl FnOnce() -> Vec<Vec<Option<f64>>>,
    ) -> Fit {
        if let Some(found) = cache.get(inputs.set, inputs.stamp) {
            if let Some((_, job)) = self.job.take() {
                job.cancel();
            }
            return Fit::Ready(found);
        }
        let key = {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            (run, inputs.set, inputs.stamp).hash(&mut hasher);
            hasher.finish()
        };
        if let Some((failed, why)) = &self.failed
            && *failed == key
        {
            return Fit::Failed(why.clone());
        }
        if let Some((working, job)) = &self.job
            && *working == key
        {
            let state = job.state();
            if let JobState::Running { .. } = state {
                return Fit::Working(state.fraction());
            }
            let outcome = job.take_outcome();
            self.job = None;
            match outcome {
                Some(JobOutcome::Done(found)) => {
                    cache.keep(inputs.set, inputs.stamp, Arc::clone(&found));
                    return Fit::Ready(found);
                }
                Some(JobOutcome::Failed(why)) => {
                    self.failed = Some((key, why.clone()));
                    return Fit::Failed(why);
                }
                // Stopped from elsewhere: worked out again.
                Some(JobOutcome::Cancelled) | None => {}
            }
        }
        if let Some((_, job)) = self.job.take() {
            job.cancel();
        }
        self.job = Some((key, start(Arc::clone(inputs), values())));
        Fit::Working(None)
    }
}

/// How far the fit of a set of trials has got.
#[derive(Debug)]
enum Fit {
    Ready(Arc<TrialContributions>),
    /// Worked out in the background: the share done, once known.
    Working(Option<f32>),
    Failed(String),
}

/// Work out the fit of `inputs` against `values` in the background.
fn start(
    inputs: Arc<Inputs>,
    values: Vec<Vec<Option<f64>>>,
) -> ResultsJob<Arc<TrialContributions>> {
    ResultsJob::start("monte-carlo-contributors", move |job| {
        job.step("Fitting", STEPS);
        let rows = inputs
            .draws
            .iter()
            .map(|(record, row)| (record, *row))
            .collect::<Vec<_>>();
        let found = trial_contributions(&rows, &values, &mut |done| {
            job.done((done.clamp(0.0, 1.0) * STEPS as f64) as u64);
            !job.cancelled()
        });
        found.map(Arc::new).ok_or(JobStop::Cancelled)
    })
}

/// A row of the table the reader chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Contributor {
    /// A quantity, by its key.
    Quantity(String),
    /// An instance or a model card, by its key.
    Owner(String),
}

/// What a set of trials gives the fit: the trials that kept a record of
/// what they drew, each one's record and its row there, and the
/// specifications measured over them.
#[derive(Debug)]
pub(super) struct Inputs {
    /// The specifications, by their place in the sheet, in the sheet's
    /// order.
    pub(super) rows: Vec<usize>,
    /// How many trials ran at the point.
    pub(super) at_point: usize,
    /// The trials that kept a record, by their place in the campaign.
    pub(super) trials: Vec<usize>,
    /// Each one's record and its row in it.
    pub(super) draws: Vec<(MonteCarloDraws, usize)>,
    /// The set of trials, and what was measured over them: the run keeps
    /// the fit under both.
    pub(super) set: u64,
    pub(super) stamp: u64,
}

impl Inputs {
    /// The trials of `campaign` at `point` that kept a record among
    /// `analyses`, and the specifications of `sheet` measured over them.
    pub(super) fn of(
        analyses: &[crate::state::AnalysisResult],
        sheet: &Sheet,
        campaign: &Campaign,
        point: Option<usize>,
    ) -> Self {
        let at = campaign.trials_at(point);
        let mut trials = Vec::new();
        let mut draws = Vec::new();
        for &trial in &at {
            let (analysis, number) = campaign.trials[trial];
            let Some(record) = analyses
                .get(analysis)
                .and_then(|analysis| analysis.monte_carlo_draws.as_ref())
            else {
                continue;
            };
            // A trial run on its own holds its one row; a deck's trials are
            // numbered as the record numbers its rows, most often in order.
            let row = if record.trials().len() == 1 {
                Some(0)
            } else {
                number.and_then(|number| {
                    (record.trials().get(number) == Some(&number))
                        .then_some(number)
                        .or_else(|| record.row_of(number))
                })
            };
            if let Some(row) = row {
                trials.push(trial);
                draws.push((record.clone(), row));
            }
        }
        let mut set = std::collections::hash_map::DefaultHasher::new();
        for trial in &trials {
            campaign.trials[*trial].hash(&mut set);
        }
        let mut stamp = std::collections::hash_map::DefaultHasher::new();
        for &row in &campaign.rows {
            sheet.rows[row].measurement.hash(&mut stamp);
            for &trial in &trials {
                value(sheet, row, trial).map(f64::to_bits).hash(&mut stamp);
            }
        }
        Self {
            rows: campaign.rows.clone(),
            at_point: at.len(),
            trials,
            draws,
            set: set.finish(),
            stamp: stamp.finish(),
        }
    }

    /// Each specification's value in each trial the fit reads, in the
    /// fit's order.
    pub(super) fn values(&self, sheet: &Sheet) -> Vec<Vec<Option<f64>>> {
        self.rows
            .iter()
            .map(|row| {
                self.trials
                    .iter()
                    .map(|trial| value(sheet, *row, *trial))
                    .collect()
            })
            .collect()
    }
}

/// Specification `row`'s value in trial `trial` of its campaign.
pub(super) fn value(sheet: &Sheet, row: usize, trial: usize) -> Option<f64> {
    sheet
        .rows
        .get(row)?
        .statistics
        .as_ref()?
        .trials
        .get(trial)?
        .value
}

/// What the view shows: the fit, what it was worked out from, and the order
/// of its specifications.
#[derive(Debug)]
pub(super) struct Shown {
    /// The sheet's revision it reads.
    pub(super) revision: u64,
    pub(super) inputs: Arc<Inputs>,
    pub(super) found: Arc<TrialContributions>,
    /// The specifications, by their place in the fit, those the most trials
    /// fail first.
    pub(super) order: Vec<usize>,
}

impl Shown {
    /// The specification chosen, by its place in the fit: the one measuring
    /// `chosen`, else the one the most trials fail.
    pub(super) fn specification(&self, sheet: &Sheet, chosen: Option<&str>) -> usize {
        chosen
            .and_then(|measurement| {
                self.inputs.rows.iter().position(|row| {
                    sheet
                        .rows
                        .get(*row)
                        .is_some_and(|row| row.measurement == measurement)
                })
            })
            .or_else(|| self.order.first().copied())
            .unwrap_or(0)
    }

    /// The columns, by their places in the fit: the chosen specification,
    /// then the rest in their order.
    pub(super) fn columns(&self, specification: usize) -> Vec<usize> {
        std::iter::once(specification)
            .chain(self.order.iter().copied().filter(|at| *at != specification))
            .filter(|at| *at < self.found.specifications.len())
            .collect()
    }

    /// The most quantities hold of specification `specification` together:
    /// what a joint fit explains, else the whole. Each share is held at zero
    /// on its own, so a sum over many could pass it.
    pub(super) fn explained(&self, specification: usize) -> f64 {
        match self
            .found
            .specifications
            .get(specification)
            .map(|fit| fit.method)
        {
            Some(FitMethod::Joint { r_squared, .. }) => r_squared.clamp(0.0, 1.0),
            _ => 1.0,
        }
    }

    /// The quantity `key` names, by its place in the fit.
    pub(super) fn quantity(&self, key: &str) -> Option<usize> {
        self.found
            .quantities
            .iter()
            .position(|quantity| quantity_key(quantity) == key)
    }

    /// What quantity `quantity` does to specification `specification`.
    pub(super) fn contribution(
        &self,
        specification: usize,
        quantity: usize,
    ) -> Option<QuantityContribution> {
        self.found
            .specifications
            .get(specification)?
            .quantities
            .get(quantity)
            .copied()
            .flatten()
    }
}

/// The specification the reader chose for Contributors, by its measurement:
/// by its head, else in Yield or Trials.
pub(super) fn chosen_measurement(session: &VerificationSessionState) -> Option<&str> {
    session
        .monte_carlo_contributors
        .specification
        .as_deref()
        .or(match session.monte_carlo_chosen.as_ref() {
            Some(MonteCarloChoice::Specification { measurement, .. }) => Some(measurement),
            _ => None,
        })
}

/// Whether a quantity is drawn once for the whole circuit rather than per
/// instance.
pub(super) fn is_process(quantity: &DrawnQuantity) -> bool {
    quantity.kind == VariationKind::Process || quantity.owner == QuantityOwner::Global
}

/// An owner's identity among the table's: its kind and its name, whose case
/// a deck ignores.
pub(super) fn owner_key(owner: &QuantityOwner) -> String {
    match owner {
        QuantityOwner::Global => "circuit".to_owned(),
        QuantityOwner::Instance(name) => format!("instance {}", name.to_ascii_uppercase()),
        QuantityOwner::Model(name) => format!("model {}", name.to_ascii_uppercase()),
    }
}

/// A quantity's identity among the table's.
pub(super) fn quantity_key(quantity: &DrawnQuantity) -> String {
    format!(
        "{} {}",
        owner_key(&quantity.owner),
        quantity.parameter.to_ascii_uppercase()
    )
}

/// The parameter a quantity varies: `BF` for the spread a model card writes
/// as `BF=100 DEV=5%`, which a run records as `BF DEV`. Its kind says which
/// of the two spreads it is.
pub(super) fn parameter_name(quantity: &DrawnQuantity) -> &str {
    let recorded = quantity.parameter.as_str();
    recorded
        .strip_suffix(" DEV")
        .or_else(|| recorded.strip_suffix(" LOT"))
        .unwrap_or(recorded)
}

/// A quantity's name standing alone: `X1.M1 · vth0`, or `vth0` for one of
/// the circuit's own.
pub(super) fn quantity_title(quantity: &DrawnQuantity) -> String {
    let parameter = parameter_name(quantity);
    match quantity.owner.name() {
        Some(owner) => format!("{owner} \u{00b7} {parameter}"),
        None => parameter.to_owned(),
    }
}

/// What a row says of how a quantity varies, muted after its name.
fn kind_word(quantity: &DrawnQuantity) -> &'static str {
    match quantity.kind {
        VariationKind::Process => "global",
        VariationKind::Mismatch => "mismatch",
        VariationKind::Tolerance => "tolerance",
    }
}

/// How a quantity varies, as the inspector and the file name it.
pub(super) fn kind_name(kind: VariationKind) -> &'static str {
    match kind {
        VariationKind::Process => "Process",
        VariationKind::Mismatch => "Mismatch",
        VariationKind::Tolerance => "Tolerance",
    }
}

/// Parameters of BSIM cards the device table does not hold, whose unit
/// their name states.
const CARD_UNITS: [(&str, &str); 12] = [
    ("VTH0", "V"),
    ("DELVTO", "V"),
    ("DVTH0", "V"),
    ("TOX", "m"),
    ("TOXE", "m"),
    ("TOXP", "m"),
    ("TOXM", "m"),
    ("XL", "m"),
    ("XW", "m"),
    ("LINT", "m"),
    ("WINT", "m"),
    ("RSH", "\u{03a9}"),
];

/// The unit a quantity's draws are stated in: `%` for one drawn as a
/// fraction of its card's value; else the unit its name has wherever the
/// device table or a BSIM card names it, or, for an element's value, its
/// element's; else none.
pub(super) fn draw_unit(quantity: &DrawnQuantity) -> &'static str {
    if quantity.relative {
        return "%";
    }
    let parameter = parameter_name(quantity);
    if parameter.eq_ignore_ascii_case("value") {
        let element = match &quantity.owner {
            QuantityOwner::Instance(path) => path.rsplit(['.', '/']).next().unwrap_or(path),
            QuantityOwner::Global | QuantityOwner::Model(_) => "",
        };
        return match element
            .chars()
            .next()
            .map(|letter| letter.to_ascii_uppercase())
        {
            Some('R') => "\u{03a9}",
            Some('C') => "F",
            Some('L') => "H",
            Some('V') => "V",
            Some('I') => "A",
            _ => "",
        };
    }
    if let Some((_, unit)) = CARD_UNITS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(parameter))
    {
        return unit;
    }
    let mut units = rspice_core::library::DEVICE_MODEL_DEFAULTS
        .iter()
        .flat_map(|device| device.parameters)
        .filter(|row| row.name.eq_ignore_ascii_case(parameter))
        .map(|row| row.unit)
        .filter(|unit| !unit.is_empty());
    match units.next() {
        Some(unit) if units.all(|other| other == unit) => unit,
        _ => "",
    }
}

/// One line of the table.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Line {
    /// An instance or a model card: its key, its name, its quantities by
    /// their place in the fit, the largest share first, and whether it
    /// stands under the row of the rest.
    Owner {
        key: String,
        name: String,
        quantities: Vec<usize>,
        nested: bool,
        open: bool,
    },
    /// One of an owner's quantities; `more` while another of them follows.
    Quantity {
        quantity: usize,
        nested: bool,
        more: bool,
    },
    /// The instances past the shortest run that holds 95 %: how many, and
    /// their quantities.
    Rest {
        owners: usize,
        quantities: Vec<usize>,
        open: bool,
    },
    /// A quantity drawn once for the whole circuit.
    Process { quantity: usize },
}

/// The table's lines, and how many instances and process quantities its
/// bands hold.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Layout {
    pub(super) lines: Vec<Line>,
    pub(super) owners: usize,
    pub(super) process: usize,
}

/// The lines of `found` against specification `specification`, those of
/// the owners `open` names open, and of the rest when `rest_open`.
pub(super) fn layout(
    found: &TrialContributions,
    specification: usize,
    open: &BTreeSet<String>,
    rest_open: bool,
) -> Layout {
    let fit = found.specifications.get(specification);
    // A quantity that cannot move the specification stands under one with
    // no share of it.
    let share = |quantity: usize| {
        fit.and_then(|fit| fit.quantities.get(quantity).copied().flatten())
            .map_or(-1.0, |contribution| contribution.share)
    };
    let mut owners: Vec<(String, String, Vec<usize>)> = Vec::new();
    let mut places: HashMap<String, usize> = HashMap::new();
    let mut process = Vec::new();
    for (index, quantity) in found.quantities.iter().enumerate() {
        if is_process(quantity) {
            process.push(index);
            continue;
        }
        let key = owner_key(&quantity.owner);
        if let Some(&at) = places.get(&key) {
            owners[at].2.push(index);
        } else {
            places.insert(key.clone(), owners.len());
            let name = quantity.owner.name().unwrap_or_default().to_owned();
            owners.push((key, name, vec![index]));
        }
    }
    let largest = |left: f64, right: f64| right.total_cmp(&left);
    for (_, _, quantities) in &mut owners {
        quantities.sort_by(|left, right| largest(share(*left), share(*right)));
    }
    let held = |quantities: &[usize]| {
        quantities
            .iter()
            .map(|quantity| share(*quantity).max(0.0))
            .sum::<f64>()
    };
    owners.sort_by(|left, right| {
        largest(held(&left.2), held(&right.2)).then_with(|| left.1.cmp(&right.1))
    });
    process.sort_by(|left, right| largest(share(*left), share(*right)));
    let shares = owners
        .iter()
        .map(|(_, _, quantities)| held(quantities))
        .collect::<Vec<_>>();
    // One instance past the run shows itself rather than a row for it.
    let shown = Some(shortest_run(&shares))
        .filter(|shown| owners.len() - shown >= 2)
        .unwrap_or(owners.len());
    let mut lines = Vec::new();
    let owner_lines = |lines: &mut Vec<Line>, owner: &(String, String, Vec<usize>), nested| {
        let (key, name, quantities) = owner;
        let opened = open.contains(key);
        lines.push(Line::Owner {
            key: key.clone(),
            name: name.clone(),
            quantities: quantities.clone(),
            nested,
            open: opened,
        });
        if opened {
            lines.extend(
                quantities
                    .iter()
                    .enumerate()
                    .map(|(at, quantity)| Line::Quantity {
                        quantity: *quantity,
                        nested,
                        more: at + 1 < quantities.len(),
                    }),
            );
        }
    };
    for owner in &owners[..shown] {
        owner_lines(&mut lines, owner, false);
    }
    if shown < owners.len() {
        let rest = &owners[shown..];
        lines.push(Line::Rest {
            owners: rest.len(),
            quantities: rest
                .iter()
                .flat_map(|(_, _, quantities)| quantities.iter().copied())
                .collect(),
            open: rest_open,
        });
        if rest_open {
            for owner in rest {
                owner_lines(&mut lines, owner, true);
            }
        }
    }
    lines.extend(process.iter().map(|quantity| Line::Process {
        quantity: *quantity,
    }));
    Layout {
        lines,
        owners: owners.len(),
        process: process.len(),
    }
}

/// How many of `shares`, largest first, the shortest run that holds 95 % of
/// their sum takes.
pub(super) fn shortest_run(shares: &[f64]) -> usize {
    let total = shares.iter().sum::<f64>();
    let mut held = 0.0;
    for (index, share) in shares.iter().enumerate() {
        if held >= HELD * total {
            return index;
        }
        held += share;
    }
    shares.len()
}

impl Line {
    /// The row's key, which the selection follows.
    fn key(&self, found: &TrialContributions) -> RowKey {
        RowKey::Text(match self {
            Self::Owner { key, .. } => key.clone(),
            Self::Quantity { quantity, .. } | Self::Process { quantity } => {
                quantity_key(&found.quantities[*quantity])
            }
            Self::Rest { .. } => "rest".to_owned(),
        })
    }

    /// What the row names, for the inspector.
    fn contributor(&self, found: &TrialContributions) -> Option<Contributor> {
        match self {
            Self::Owner { key, .. } => Some(Contributor::Owner(key.clone())),
            Self::Quantity { quantity, .. } | Self::Process { quantity } => Some(
                Contributor::Quantity(quantity_key(&found.quantities[*quantity])),
            ),
            Self::Rest { .. } => None,
        }
    }

    /// The Varied parameter cell.
    fn name_cell(&self, found: &TrialContributions) -> Cell {
        let level = |nested: bool| u8::from(nested);
        match self {
            Self::Owner {
                name,
                quantities,
                nested,
                open,
                ..
            } => Cell::runs(vec![
                TextRun::Value(name.clone()),
                TextRun::Muted(format!("  {}", quantities.len())),
            ])
            .indent(level(*nested))
            .twist(*open),
            Self::Quantity {
                quantity,
                nested,
                more,
            } => {
                let quantity = &found.quantities[*quantity];
                Cell::runs(vec![
                    TextRun::Value(parameter_name(quantity).to_owned()),
                    TextRun::Muted(format!("  {}", kind_word(quantity))),
                ])
                .indent(level(*nested))
                .hung(*more)
            }
            Self::Rest { owners, open, .. } => {
                Cell::text(format!("{owners} more devices and parts")).twist(*open)
            }
            Self::Process { quantity } => {
                let quantity = &found.quantities[*quantity];
                Cell::runs(vec![
                    TextRun::Value(quantity_title(quantity)),
                    TextRun::Muted(format!("  {}", kind_word(quantity))),
                ])
                .leaf()
            }
        }
    }

    /// The row's share of specification `specification`: its own, or its
    /// quantities' together; `None` where none of them can move it.
    fn share(&self, shown: &Shown, specification: usize) -> Option<f64> {
        let together = |quantities: &[usize]| {
            let shares = quantities
                .iter()
                .filter_map(|quantity| shown.contribution(specification, *quantity))
                .map(|contribution| contribution.share)
                .collect::<Vec<_>>();
            (!shares.is_empty()).then(|| {
                shares
                    .iter()
                    .sum::<f64>()
                    .min(shown.explained(specification))
            })
        };
        match self {
            Self::Owner { quantities, .. } | Self::Rest { quantities, .. } => together(quantities),
            Self::Quantity { quantity, .. } | Self::Process { quantity } => shown
                .contribution(specification, *quantity)
                .map(|contribution| contribution.share),
        }
    }
}

/// A share as its cell states it: a meter of it and its figure to one
/// place, so every meter of a column is one length; "—" where nothing it
/// holds can move the specification.
pub(super) fn share_cell(share: Option<f64>) -> Cell {
    let cell = match share {
        None => Cell::absent(),
        Some(share) => {
            let figure = format!("{:.1}", share * 100.0);
            Cell::progress(
                format!("{figure} %"),
                Some(share as f32),
                vec![TextRun::Value(figure), TextRun::Muted(" %".to_owned())],
            )
        }
    };
    // The page orders the rows: a head's click chooses its specification.
    cell.sort_by(SortKey::Number(0.0))
}

/// Draw the Contributors view of the trials of campaign `campaign` at
/// `point`.
pub(super) fn contributors_view(
    ui: &mut Ui,
    run: Option<&crate::state::SimulationRun>,
    (sheet, digest, revision): (&Sheet, &Digest, u64),
    (index, campaign, point): (usize, &Campaign, Option<usize>),
    session: &mut VerificationSessionState,
) {
    let Some(run) = run else {
        return;
    };
    let inputs = inputs(ui.ctx(), run, (sheet, revision), (index, campaign, point));
    if inputs.trials.is_empty() {
        session.monte_carlo_contributors.shown = None;
        let _ = empty_line(ui, NO_RECORD, None);
        return;
    }
    let fit = session
        .monte_carlo_contributors
        .fit((run.contributions(), run.id), &inputs, || {
            inputs.values(sheet)
        });
    let found = match fit {
        Fit::Ready(found) => found,
        Fit::Working(done) => {
            session.monte_carlo_contributors.shown = None;
            progress_line(ui, &inputs, done);
            ui.ctx().request_repaint_after(LOOK_AGAIN);
            return;
        }
        Fit::Failed(why) => {
            session.monte_carlo_contributors.shown = None;
            let _ = crate::ui::widgets::problem_line(
                ui,
                Problem::Failure,
                &format!("What each varied parameter does could not be found: {why}."),
            );
            return;
        }
    };
    let state = &mut session.monte_carlo_contributors;
    let current = state.shown.as_ref().is_some_and(|shown| {
        Arc::ptr_eq(&shown.found, &found)
            && Arc::ptr_eq(&shown.inputs, &inputs)
            && shown.revision == revision
    });
    if !current {
        let order = sheet_columns((sheet, digest), campaign, point, &[])
            .into_iter()
            .filter_map(|row| inputs.rows.iter().position(|fitted| *fitted == row))
            .collect();
        state.shown = Some(Arc::new(Shown {
            revision,
            inputs: Arc::clone(&inputs),
            found,
            order,
        }));
    }
    let Some(shown) = state.shown.clone() else {
        return;
    };
    let chosen = shown.specification(sheet, chosen_measurement(session));
    table(
        ui,
        sheet,
        &shown,
        chosen,
        &mut session.monte_carlo_contributors,
    );
}

/// The inputs of the trials of campaign `index` at `point`, gathered once a
/// run and revision of the sheet.
fn inputs(
    ctx: &egui::Context,
    run: &crate::state::SimulationRun,
    (sheet, revision): (&Sheet, u64),
    (index, campaign, point): (usize, &Campaign, Option<usize>),
) -> Arc<Inputs> {
    let id = egui::Id::new((
        "verify.monte_carlo.contributors.inputs",
        run.id,
        revision,
        index,
        point,
    ));
    if let Some(kept) = ctx.data(|data| data.get_temp::<Arc<Inputs>>(id)) {
        return kept;
    }
    let gathered = Arc::new(Inputs::of(&run.analyses, sheet, campaign, point));
    ctx.data_mut(|data| data.insert_temp(id, Arc::clone(&gathered)));
    gathered
}

/// The line the view shows while the fit is worked out: what is being
/// found, and how far it has got.
fn progress_line(ui: &mut Ui, inputs: &Inputs, done: Option<f32>) {
    let specifications = match inputs.rows.len() {
        1 => "the specification".to_owned(),
        count => format!("the {count} specifications"),
    };
    let trials = match inputs.trials.len() {
        1 => "1 trial".to_owned(),
        count => format!("{} trials", grouped_count(count)),
    };
    let line = Cell::text(format!(
        "Finding each varied parameter's share of {specifications} over {trials}."
    ));
    let progress = match done {
        Some(done) => {
            let figure = format!("{:.0}", done * 100.0);
            Cell::progress(
                format!("{figure} %"),
                Some(done),
                vec![TextRun::Value(figure), TextRun::Muted(" %".to_owned())],
            )
        }
        None => Cell::progress("Starting", None, Vec::new()),
    };
    // The first column's words start on the table's inset, not a cell's pad.
    let columns = [
        Column::words(
            "",
            fitted_plain_width(ui, [&line]) + TABLE_EDGE_INSET - CELL_PAD,
        ),
        Column::words("", PROGRESS_W),
        Column::name("", 0.0),
    ];
    let _ = DataTable::new("verify.monte_carlo.contributors.progress", &columns, 1)
        .list()
        .plain_rows()
        .show(ui, |_| vec![line.clone(), progress.clone(), Cell::empty()]);
}

/// The Varied parameter column's width: room for every line it could show,
/// measured once a fit.
fn name_width(ui: &Ui, shown: &Shown) -> f32 {
    let id = egui::Id::new((
        "verify.monte_carlo.contributors.name_width",
        shown.inputs.set,
        shown.inputs.stamp,
    ));
    if let Some(width) = ui.ctx().data(|data| data.get_temp::<f32>(id)) {
        return width;
    }
    let found = &shown.found;
    let every = found
        .quantities
        .iter()
        .filter(|quantity| !is_process(quantity))
        .map(|quantity| owner_key(&quantity.owner))
        .collect::<BTreeSet<_>>();
    let all = layout(found, 0, &every, true).lines;
    let cells = all
        .iter()
        .map(|line| match line {
            // An owner may stand under the row of the rest.
            Line::Owner {
                key,
                name,
                quantities,
                open,
                ..
            } => Line::Owner {
                key: key.clone(),
                name: name.clone(),
                quantities: quantities.clone(),
                nested: true,
                open: *open,
            },
            Line::Quantity { quantity, more, .. } => Line::Quantity {
                quantity: *quantity,
                nested: true,
                more: *more,
            },
            line => line.clone(),
        })
        .map(|line| line.name_cell(found))
        .collect::<Vec<_>>();
    // The first column's words start on the table's inset, not a cell's pad.
    let width = fitted_standard_width(ui, "Varied parameter", &cells) + TABLE_EDGE_INSET - CELL_PAD;
    ui.ctx().data_mut(|data| data.insert_temp(id, width));
    width
}

/// Draw the table of `shown` against specification `specification`.
fn table(
    ui: &mut Ui,
    sheet: &Sheet,
    shown: &Shown,
    specification: usize,
    state: &mut ContributorsState,
) {
    let found = &shown.found;
    let order = shown.columns(specification);
    let layout = layout(found, specification, &state.open, state.rest_open);
    let keys = layout
        .lines
        .iter()
        .map(|line| line.key(found))
        .collect::<Vec<_>>();
    let widest = share_cell(Some(1.0));
    let mut columns = vec![Column::words("Varied parameter", name_width(ui, shown)).unsortable()];
    columns.extend(order.iter().map(|at| {
        let name = shown
            .inputs
            .rows
            .get(*at)
            .and_then(|row| sheet.rows.get(*row))
            .map_or("", |row| row.name.as_str());
        Column::number(
            name,
            fitted_wrapping_width(ui, name, [&widest]).max(SPECIFICATION_W),
        )
    }));
    columns.push(Column::name("", 0.0).unsortable());
    let first_process = layout.lines.len() - layout.process;
    let mut groups = Vec::new();
    if layout.owners > 0 {
        groups.push(Group::new("Devices and parts", 0).counting(layout.owners));
    }
    if layout.process > 0 {
        groups.push(Group::new("Process", first_process));
    }
    let revision = {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (
            shown.inputs.set,
            shown.inputs.stamp,
            &order,
            &state.open,
            state.rest_open,
        )
            .hash(&mut hasher);
        hasher.finish()
    };
    // The chosen specification's column, the first, is the one sorted,
    // largest share first; a click on another head chooses its own.
    let sorted = Some(Sort {
        column: 1,
        direction: SortDirection::Descending,
    });
    state.table.sort = sorted;
    let response = DataTable::new("verify.monte_carlo.contributors", &columns, keys.len())
        .state(&mut state.table)
        .keys(&keys)
        .groups(&groups)
        .freeze(1)
        .standard_rows()
        .wrap_heads()
        .revision(revision)
        .show(ui, |index| {
            let line = &layout.lines[index];
            let mut cells = vec![line.name_cell(found)];
            cells.extend(order.iter().map(|at| share_cell(line.share(shown, *at))));
            cells.push(Cell::empty());
            cells
        });
    if state.table.sort != sorted
        && let Some(sort) = state.table.sort
        && let Some(at) = sort.column.checked_sub(1).and_then(|at| order.get(at))
        && let Some(row) = shown
            .inputs
            .rows
            .get(*at)
            .and_then(|row| sheet.rows.get(*row))
    {
        state.specification = Some(row.measurement.clone());
    }
    state.table.sort = sorted;
    if let Some((row, open)) = response.expand {
        match layout.lines.get(row) {
            Some(Line::Owner { key, .. }) => {
                if open {
                    state.open.insert(key.clone());
                } else {
                    state.open.remove(key);
                }
            }
            Some(Line::Rest { .. }) => state.rest_open = open,
            _ => {}
        }
    }
    if response.selection_changed || response.clicked.is_some() {
        state.chosen = state
            .table
            .selection
            .as_ref()
            .and_then(|lead| layout.lines.get(lead.row))
            .and_then(|line| line.contributor(found));
    }
}

/// The Contributors view as a file: every quantity against every
/// specification, its share, correlation and slope at full precision, and a
/// last row of how each specification's shares were found.
pub(super) fn contributors_csv(sheet: &Sheet, state: &ContributorsState) -> Option<String> {
    use rspice_formats::table::escape_csv_field as field;
    let shown = state.shown.as_ref()?;
    let rows = shown
        .inputs
        .rows
        .iter()
        .map(|row| sheet.rows.get(*row))
        .collect::<Option<Vec<_>>>()?;
    let mut head = vec![
        field("Owner"),
        field("Varied parameter"),
        field("Kind"),
        field("Unit"),
    ];
    for row in &rows {
        head.push(field(&format!("{} share (%)", row.name)));
        head.push(field(&format!("{} correlation", row.name)));
        head.push(field(&if row.unit.is_empty() {
            format!("{} slope (per unit drawn)", row.name)
        } else {
            format!("{} slope ({} per unit drawn)", row.name, row.unit)
        }));
    }
    let mut lines = vec![head.join(",")];
    for (index, quantity) in shown.found.quantities.iter().enumerate() {
        let unit = if quantity.relative {
            "fraction"
        } else {
            draw_unit(quantity)
        };
        let mut fields = vec![
            field(quantity.owner.name().unwrap_or_default()),
            field(parameter_name(quantity)),
            field(kind_name(quantity.kind)),
            field(unit),
        ];
        for fit in &shown.found.specifications {
            match fit.quantities.get(index).copied().flatten() {
                Some(contribution) => fields.extend([
                    (contribution.share * 100.0).to_string(),
                    contribution.correlation.to_string(),
                    contribution.slope.to_string(),
                ]),
                None => fields.extend([String::new(), String::new(), String::new()]),
            }
        }
        lines.push(fields.join(","));
    }
    let mut method = vec![
        field("Method (fit, % explained, trials)"),
        String::new(),
        String::new(),
        String::new(),
    ];
    for fit in &shown.found.specifications {
        let (name, explained) = match fit.method {
            FitMethod::Joint { r_squared, .. } => {
                ("Joint linear fit", (r_squared * 100.0).to_string())
            }
            FitMethod::OneAtATime { .. } => ("One parameter at a time", String::new()),
        };
        method.extend([field(name), explained, fit.trials.to_string()]);
    }
    lines.push(method.join(","));
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    Some(text)
}
