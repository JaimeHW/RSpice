//! The rows of a comparison by the signal or measurement they are of: one
//! line for each in the table, which unfolds to a line for each point.
//!
//! What a signal states over its points is added up as its points are
//! compared, one addition for each, and is never worked out again by a frame
//! that draws it. The lines the table shows are put in order when the rows,
//! the sort, the filter or a fold change, and only then.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};

use super::reference_rows::{ReferenceRow, RegressionVerdict, TargetKey, Values};
use super::*;
use crate::state::RegressionTargetKind;
use crate::ui::widgets::table::{RowKey, Sort, SortDirection, SortKey};

/// The table's columns, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Field {
    Name,
    Change,
    Share,
    Place,
    Tolerance,
    Result,
}

impl Field {
    pub(super) const ALL: [Self; 6] = [
        Self::Name,
        Self::Change,
        Self::Share,
        Self::Place,
        Self::Tolerance,
        Self::Result,
    ];

    pub(super) fn column(self) -> usize {
        self as usize
    }
}

/// How a signal, or one point of it, stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Standing {
    /// Outside its tolerance.
    Outside,
    /// Missing from one run, not readable, or a tolerance with no target.
    NotCompared,
    /// Still being compared.
    Pending,
    /// Compared, with no tolerance to judge by.
    NotJudged,
    Passed,
}

impl Standing {
    pub(super) fn of(row: &ReferenceRow) -> Self {
        match &row.verdict {
            Some(RegressionVerdict::Pass { .. }) => Self::Passed,
            Some(RegressionVerdict::Fail { .. }) => Self::Outside,
            Some(RegressionVerdict::NotConfigured) => Self::NotJudged,
            Some(RegressionVerdict::NotEvaluated(_)) => Self::NotCompared,
            None if row.pending() => Self::Pending,
            None => Self::NotCompared,
        }
    }
}

/// One signal or measurement over every point it was compared at.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Signal {
    pub(super) key: String,
    /// The analysis it is of, where another analysis has one of its name.
    pub(super) analysis: Option<String>,
    /// Its rows of the comparison, a point each: the nominal point's, then
    /// each corner's, sweep point's and trial's.
    pub(super) rows: Vec<usize>,
    /// The row of its largest change, among the points outside the tolerance
    /// when there are any.
    pub(super) worst: Option<usize>,
    /// How large the change is there, and whether it is outside the
    /// tolerance.
    change: f64,
    fails: bool,
    /// The span of the reference's values over every point, zero included.
    span: (f64, f64),
    differs: bool,
    pub(super) outside: usize,
    pub(super) passed: usize,
    pub(super) not_judged: usize,
    pub(super) not_compared: usize,
    pub(super) pending: usize,
}

impl Signal {
    fn new(key: String) -> Self {
        Self {
            key,
            analysis: None,
            rows: Vec::new(),
            worst: None,
            change: 0.0,
            fails: false,
            span: (0.0, 0.0),
            differs: false,
            outside: 0,
            passed: 0,
            not_judged: 0,
            not_compared: 0,
            pending: 0,
        }
    }

    /// Add what row `index` came to.
    fn add(&mut self, index: usize, row: &ReferenceRow) {
        let standing = Standing::of(row);
        *match standing {
            Standing::Outside => &mut self.outside,
            Standing::NotCompared => &mut self.not_compared,
            Standing::Pending => &mut self.pending,
            Standing::NotJudged => &mut self.not_judged,
            Standing::Passed => &mut self.passed,
        } += 1;
        self.differs |= row.differs() == Some(true);
        if let Some((low, high)) = row.reference_values() {
            self.span = (self.span.0.min(low), self.span.1.max(high));
        }
        if let Some(change) = row.change() {
            let fails = standing == Standing::Outside;
            let first = self.worst.is_none();
            if first || (fails, change) > (self.fails, self.change) {
                (self.worst, self.change, self.fails) = (Some(index), change, fails);
            }
        }
    }

    /// Whether it was compared at more than one point, so its line unfolds.
    pub(super) fn unfolds(&self) -> bool {
        self.rows.len() > 1
    }

    pub(super) fn standing(&self) -> Standing {
        [
            (self.outside, Standing::Outside),
            (self.pending, Standing::Pending),
            (self.not_compared, Standing::NotCompared),
            (self.passed, Standing::Passed),
        ]
        .into_iter()
        .find_map(|(count, standing)| (count > 0).then_some(standing))
        .unwrap_or(Standing::NotJudged)
    }

    /// `change` as a share of the span of the reference's values, zero
    /// included, so a level that never moves has one too; `None` where the
    /// reference is zero throughout and the change is not.
    pub(super) fn share(&self, change: f64) -> Option<f64> {
        let span = self.span.1 - self.span.0;
        if span > 0.0 {
            Some(change / span)
        } else {
            (change == 0.0).then_some(0.0)
        }
    }

    /// The share of its largest change.
    pub(super) fn worst_share(&self) -> Option<f64> {
        self.worst.and_then(|_| self.share(self.change))
    }

    /// The row that states what the signal's line does, and that its plot is
    /// of: the one of its largest change, or its first.
    pub(super) fn stated_row(&self) -> usize {
        self.worst.unwrap_or(self.rows[0])
    }
}

/// How a comparison stands, in signals and measurements.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ReferenceTally {
    /// The two runs hold different values.
    pub(crate) differ: usize,
    pub(crate) passed: usize,
    /// Outside the tolerance.
    pub(crate) outside: usize,
    /// Compared, with no tolerance to judge by.
    pub(crate) no_tolerance: usize,
    /// Missing from one run, not readable, or a tolerance with no target.
    pub(crate) not_compared: usize,
    /// Still being compared.
    pub(crate) pending: usize,
}

impl ReferenceTally {
    fn count(&mut self, signal: &Signal, by: isize) {
        let count = match signal.standing() {
            Standing::Outside => &mut self.outside,
            Standing::NotCompared => &mut self.not_compared,
            Standing::Pending => &mut self.pending,
            Standing::NotJudged => &mut self.no_tolerance,
            Standing::Passed => &mut self.passed,
        };
        *count = count.saturating_add_signed(by);
        if signal.differs {
            self.differ = self.differ.saturating_add_signed(by);
        }
    }

    pub(crate) const fn total(self) -> usize {
        self.passed + self.outside + self.no_tolerance + self.not_compared + self.pending
    }

    /// Whether a tolerance was met and nothing else is open: none is broken,
    /// and nothing is missing or still being compared.
    pub(crate) const fn holds(self) -> bool {
        self.passed > 0 && self.outside + self.not_compared + self.pending == 0
    }

    /// "1 differs" or "5 differ".
    pub(crate) fn differ_words(self) -> String {
        let verb = if self.differ == 1 {
            "differs"
        } else {
            "differ"
        };
        format!("{} {verb}", self.differ)
    }

    /// The tally in words: "1 outside tolerance · 5 differ · 2 without a
    /// tolerance · 1 could not be compared".
    pub(crate) fn words(self) -> String {
        let mut parts = Vec::new();
        if self.outside > 0 {
            parts.push(format!("{} outside tolerance", self.outside));
        }
        parts.push(self.differ_words());
        for (count, words) in [
            (self.no_tolerance, "without a tolerance"),
            (self.not_compared, "could not be compared"),
            (self.pending, "being compared"),
        ] {
            if count > 0 {
                parts.push(format!("{count} {words}"));
            }
        }
        parts.join(" \u{b7} ")
    }

    /// What the comparison came to, over things called `noun` ("signal"):
    /// "1 of 6 signals outside tolerance", "All 6 signals within tolerance",
    /// "4 of 6 signals within tolerance · 2 not judged".
    pub(super) fn verdict(self, noun: &str) -> String {
        let total = self.total();
        let nouns = if total == 1 {
            noun.to_owned()
        } else {
            format!("{noun}s")
        };
        let mut parts = Vec::new();
        if self.outside > 0 {
            parts.push(format!(
                "{} of {total} {nouns} outside tolerance",
                self.outside
            ));
        } else if self.passed == total {
            parts.push(match total {
                1 => format!("The {noun} is within tolerance"),
                2 => format!("Both {nouns} within tolerance"),
                _ => format!("All {total} {nouns} within tolerance"),
            });
        } else if self.passed > 0 {
            parts.push(format!(
                "{} of {total} {nouns} within tolerance",
                self.passed
            ));
            if self.no_tolerance > 0 {
                parts.push(format!("{} not judged", self.no_tolerance));
            }
        } else if self.no_tolerance > 0 {
            parts.push(format!(
                "{} {nouns} compared, none judged",
                self.no_tolerance
            ));
        }
        if self.not_compared > 0 {
            parts.push(format!("{} not compared", self.not_compared));
        }
        if self.pending > 0 {
            parts.push(format!("{} being compared", self.pending));
        }
        parts.join(" \u{b7} ")
    }
}

/// Every signal and measurement of a comparison.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Signals {
    pub(super) list: Vec<Signal>,
    /// The signal each row is of, by its place in the list.
    of_row: Vec<usize>,
    /// How many of its signal's rows before each row are of a point of the
    /// same name, or of none as it is: a run that solved an analysis twice at
    /// one point has two rows there, which this tells apart.
    repeats: Vec<u32>,
    tally: ReferenceTally,
}

impl Signals {
    /// The signals `rows` are of, in the order the rows name them.
    pub(super) fn of(rows: &[ReferenceRow]) -> Self {
        /// What tells the signal of one row from another's: what it compares,
        /// or, for an analysis one run lacks, that analysis.
        #[derive(PartialEq, Eq, Hash)]
        enum Identity<'a> {
            Target(TargetKey<'a>),
            Analysis(&'a str),
        }
        let mut signals = Self::default();
        let mut known = HashMap::new();
        for row in rows {
            let identity = match &row.target {
                Some(target) => Identity::Target(TargetKey::of(target)),
                None => Identity::Analysis(&row.name),
            };
            let signal = *known.entry(identity).or_insert_with(|| {
                signals.list.push(Signal::new(signal_key(row)));
                signals.list.len() - 1
            });
            signals.of_row.push(signal);
        }
        for (index, (row, signal)) in rows.iter().zip(&signals.of_row).enumerate() {
            let signal = &mut signals.list[*signal];
            signal.rows.push(index);
            signal.add(index, row);
        }
        signals.repeats = vec![0; rows.len()];
        let mut seen = HashMap::<Option<&str>, u32>::new();
        for signal in signals.list.iter().filter(|signal| signal.unfolds()) {
            seen.clear();
            for row in &signal.rows {
                let before = seen.entry(rows[*row].point_name()).or_default();
                signals.repeats[*row] = *before;
                *before += 1;
            }
        }
        for signal in &signals.list {
            signals.tally.count(signal, 1);
        }
        signals
    }

    /// Name the analysis of each signal another analysis has one of the same
    /// name as, `analysis` giving what an analysis is called.
    pub(super) fn tell_apart(
        &mut self,
        rows: &[ReferenceRow],
        analysis: impl Fn(crate::product::AnalysisInstanceId) -> Option<String>,
    ) {
        let mut named = HashMap::<&str, usize>::new();
        for signal in &self.list {
            *named.entry(&rows[signal.rows[0]].name).or_default() += 1;
        }
        for signal in &mut self.list {
            let row = &rows[signal.rows[0]];
            if named[&*row.name] > 1
                && let Some(target) = &row.target
            {
                signal.analysis = analysis(target.source_instance_id);
            }
        }
    }

    /// Take in what the `answered` rows came to, each of which was pending.
    pub(super) fn take(&mut self, rows: &[ReferenceRow], answered: &[usize]) {
        for index in answered {
            let signal = &mut self.list[self.of_row[*index]];
            self.tally.count(signal, -1);
            signal.pending -= 1;
            signal.add(*index, &rows[*index]);
            self.tally.count(signal, 1);
        }
    }

    pub(super) const fn tally(&self) -> ReferenceTally {
        self.tally
    }

    /// What the things compared are called: measurements, where there is no
    /// signal among them.
    pub(super) fn noun(rows: &[ReferenceRow]) -> &'static str {
        let measured = |row: &ReferenceRow| {
            row.target
                .as_ref()
                .is_some_and(|target| target.kind == RegressionTargetKind::Measurement)
        };
        if !rows.is_empty() && rows.iter().all(measured) {
            "measurement"
        } else {
            "signal"
        }
    }
}

/// What the line of the signal `row` is of is known by when the rows change.
fn signal_key(row: &ReferenceRow) -> String {
    row.target.as_ref().map_or_else(
        || format!("analysis {}", row.name),
        |target| {
            format!(
                "{} {:?} {} {} {}",
                match target.kind {
                    RegressionTargetKind::Measurement => "measurement",
                    RegressionTargetKind::Waveform => "waveform",
                },
                target.source_domain,
                target.source_instance_id,
                target.name,
                target.occurrence
            )
        },
    )
}

/// One line of the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Line {
    /// A signal, by its place in the list.
    Signal(usize),
    /// One point of a signal, by its row.
    Point { signal: usize, row: usize },
}

impl Line {
    pub(super) const fn signal(self) -> usize {
        match self {
            Self::Signal(signal) | Self::Point { signal, .. } => signal,
        }
    }

    /// What the line is known by when the rows change; `None` where the
    /// comparison has no such line.
    pub(super) fn key(self, signals: &Signals, rows: &[ReferenceRow]) -> Option<RowKey> {
        let signal = signals.list.get(self.signal())?;
        match self {
            Self::Signal(_) => Some(RowKey::Text(signal.key.clone())),
            Self::Point { row, .. } => Some(point_key(
                signal,
                rows.get(row)?,
                *signals.repeats.get(row)?,
            )),
        }
    }

    /// The row of the comparison that states what the line does.
    pub(super) fn row(self, signals: &Signals) -> usize {
        match self {
            Self::Signal(signal) => signals.list[signal].stated_row(),
            Self::Point { row, .. } => row,
        }
    }
}

/// The lines the table shows, in order, and what they were made for.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Lines {
    made_for: Option<(u64, Option<Sort>, bool, BTreeSet<String>)>,
    pub(super) list: Vec<Line>,
    pub(super) keys: Vec<RowKey>,
    /// Raised each time they are made again.
    pub(super) revision: u64,
}

impl Lines {
    /// Make the lines again if the rows (their `revision`), the sort, the
    /// filter or a fold changed since they were made.
    pub(super) fn arrange(
        &mut self,
        (rows, signals, revision): (&[ReferenceRow], &Signals, u64),
        sort: Option<Sort>,
        outside_only: bool,
        open: &BTreeSet<String>,
    ) {
        if self
            .made_for
            .as_ref()
            .is_some_and(|(made, by, only, unfolded)| {
                (*made, *by, *only) == (revision, sort, outside_only) && unfolded == open
            })
        {
            return;
        }
        self.made_for = Some((revision, sort, outside_only, open.clone()));
        self.revision += 1;
        self.list.clear();
        self.keys.clear();
        let list = &signals.list;
        let mut shown = (0..list.len())
            .filter(|signal| !outside_only || list[*signal].outside > 0)
            .map(|signal| (signal_order(rows, &list[signal], sort), signal))
            .collect::<Vec<_>>();
        let direction = sort.map_or(SortDirection::Ascending, |sort| sort.direction);
        // Stable: signals that sort alike keep the order the run lists them in.
        shown.sort_by(|left, right| left.0.compare(&right.0, direction));
        for (_, index) in shown {
            let signal = &list[index];
            self.list.push(Line::Signal(index));
            if !signal.unfolds() || !open.contains(&signal.key) {
                continue;
            }
            let mut points = signal
                .rows
                .iter()
                .enumerate()
                .map(|(place, row)| (place, *row, Standing::of(&rows[*row])))
                .filter(|(_, _, standing)| !outside_only || *standing == Standing::Outside)
                .map(|(place, row, standing)| {
                    (point_order((place, standing), &rows[row], sort), row)
                })
                .collect::<Vec<_>>();
            points.sort_by(|left, right| left.0.compare(&right.0, direction));
            self.list.extend(
                points
                    .into_iter()
                    .map(|(_, row)| Line::Point { signal: index, row }),
            );
        }
        self.keys
            .extend(self.list.iter().filter_map(|line| line.key(signals, rows)));
    }
}

/// What the line of a signal's point is known by when the rows change: the
/// point's name, and its number among the rows of that name past the first.
fn point_key(signal: &Signal, point: &ReferenceRow, repeat: u32) -> RowKey {
    let name = point.point_name().unwrap_or_default();
    RowKey::Text(if repeat == 0 {
        format!("{} @ {name}", signal.key)
    } else {
        format!("{} @ {name} #{repeat}", signal.key)
    })
}

/// What a line sorts by.
enum Order {
    /// The page's own order: what is outside its tolerance first, then the
    /// largest change first.
    Own {
        fails: bool,
        size: Option<f64>,
    },
    By(SortKey),
}

impl Order {
    fn compare(&self, other: &Self, direction: SortDirection) -> Ordering {
        match (self, other) {
            (
                Self::Own { fails, size },
                Self::Own {
                    fails: theirs,
                    size: other,
                },
            ) => theirs.cmp(fails).then_with(|| match (size, other) {
                (Some(size), Some(other)) => other.total_cmp(size),
                (size, other) => other.is_some().cmp(&size.is_some()),
            }),
            (Self::By(key), Self::By(other)) => key.order(other, direction),
            (Self::Own { .. }, Self::By(_)) | (Self::By(_), Self::Own { .. }) => Ordering::Equal,
        }
    }
}

fn number(value: Option<f64>) -> SortKey {
    value.map_or(SortKey::Missing, SortKey::Number)
}

/// The X of a waveform's largest change, where there is one.
pub(super) fn change_at(row: &ReferenceRow) -> Option<f64> {
    Some(row.found()?.envelope.largest?.x)
}

/// What the line of `signal` sorts by under `sort`.
fn signal_order(rows: &[ReferenceRow], signal: &Signal, sort: Option<Sort>) -> Order {
    let field = sort.and_then(|sort| Field::ALL.get(sort.column).copied());
    let first = &rows[signal.rows[0]];
    Order::By(match field {
        None => {
            return Order::Own {
                fails: signal.outside > 0,
                size: signal.worst_share(),
            };
        }
        Some(Field::Name) => SortKey::Text(first.name.clone()),
        Some(Field::Change) => number(signal.worst.map(|_| signal.change)),
        Some(Field::Share) => number(signal.worst_share()),
        // A signal of several points by the point of its change, which is
        // where it stands in the run; one of a single point by its X.
        Some(Field::Place) if signal.unfolds() => number(
            signal
                .worst
                .and_then(|worst| signal.rows.iter().position(|row| *row == worst))
                .map(|place| place as f64),
        ),
        Some(Field::Place) => number(change_at(first)),
        Some(Field::Tolerance) => first.rule.as_ref().map_or(SortKey::Missing, |rule| {
            SortKey::Text(format_tolerance_rule(rule))
        }),
        // An ascending sort puts the worst first.
        Some(Field::Result) => SortKey::Status(severity(signal.standing())),
    })
}

/// What the line of one point of a signal sorts by under `sort`: `place` is
/// where it stands among the signal's points.
fn point_order(
    (place, standing): (usize, Standing),
    row: &ReferenceRow,
    sort: Option<Sort>,
) -> Order {
    let field = sort.and_then(|sort| Field::ALL.get(sort.column).copied());
    Order::By(match field {
        None => {
            return Order::Own {
                fails: standing == Standing::Outside,
                size: row.change(),
            };
        }
        Some(Field::Name | Field::Tolerance) => SortKey::Number(place as f64),
        // Every point of a signal is a share of the same span.
        Some(Field::Change | Field::Share) => number(row.change()),
        Some(Field::Place) => number(change_at(row)),
        Some(Field::Result) => SortKey::Status(severity(standing)),
    })
}

/// How bad `standing` is: the higher, the worse.
const fn severity(standing: Standing) -> u8 {
    match standing {
        Standing::Outside => 4,
        Standing::NotCompared => 3,
        Standing::Pending => 2,
        Standing::NotJudged => 1,
        Standing::Passed => 0,
    }
}

/// The kinds of missing among the rows of `signal`: each reason a point of it
/// was not compared, and at how many.
pub(super) fn missing_kinds(rows: &[ReferenceRow], signal: &Signal) -> Vec<(String, usize)> {
    let mut kinds = Vec::<(String, usize)>::new();
    for row in signal.rows.iter().map(|row| &rows[*row]) {
        let why = match (&row.values, &row.verdict) {
            (Values::Gap { detail, .. }, _)
            | (_, Some(RegressionVerdict::NotEvaluated(detail))) => detail,
            _ => continue,
        };
        match kinds.iter_mut().find(|(known, _)| known == why) {
            Some((_, count)) => *count += 1,
            None => kinds.push((why.clone(), 1)),
        }
    }
    kinds.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    kinds
}
