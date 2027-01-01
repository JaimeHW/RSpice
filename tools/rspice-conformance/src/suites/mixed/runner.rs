//! `run`: every selected cell in a child process, compared and classified,
//! then held against (or recorded into) `outcomes.tsv`. Also `capture`, the
//! maintenance command that (re)captures checked-in oracle references.
//!
//! Cells run concurrently, at most `--jobs` children at a time, slowest
//! first. Reports and records are assembled in declared order whatever the
//! completion order, so `outcomes.tsv` and the summary do not depend on N.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::case::{CaseResult, Observation};
use super::classify::{CaseEnd, Classification, QuantityOutcome, QuantityVerdict, classify};
use super::compare::{Expected, Tolerance, Verdict, compare, lattice, ratio};
use super::design::{Design, Quantity, analysis_kind, discover, integrity};
use super::measure::{MeasureError, Measured, evaluate, onto_axis, statistic};
use super::outcomes::{self, Drift, Row};
use super::{Outcome, Route, analytic, events, oracle, probes};
use crate::suites::perturb::{self, Perturbation};

pub(super) mod live;
mod refusals;
pub use live::run_live_case;

/// What `run` was asked to do.
#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// Design ids (`C1`) or slugs; empty means every design and probe.
    pub designs: Vec<String>,
    pub variant: Option<String>,
    pub analysis: Option<String>,
    pub record: bool,
    pub extended: bool,
    /// Verify each comparison or the precise expected refusal.
    pub strict: bool,
    /// Independently pinned `id:oracle` pairs for a single cell.
    pub expected_quantities: Vec<String>,
    /// An external producer with an explicitly requested route must also
    /// match the requested build and observation structure.
    pub verify_external: bool,
    /// An external producer replacing the `case` child (P4 routes).
    pub producer: Option<String>,
    /// Run the cells in the browser worker this directory serves (the
    /// application's `simulation-worker.js` beside the worker image's
    /// `pkg/`): the worker route.
    pub worker: Option<PathBuf>,
    /// This binary, for spawning `case` children.
    pub bin: PathBuf,
    /// Where children write their result files.
    pub work: PathBuf,
    /// The most cells running at once; 0 means [`default_jobs`].
    pub jobs: usize,
    /// Where each cell's last wall time on this machine is kept, to start the
    /// slowest cells first. A scheduling hint only; `None` keeps none.
    pub timings: Option<PathBuf>,
    /// Run only the designs of one shard, `(k, n)`: the k-th of n, counted
    /// from 1. `None` runs every selected design.
    pub shard: Option<(usize, usize)>,
}

impl RunOptions {
    /// The route these options run the cells on.
    pub fn route(&self) -> Route {
        if self.worker.is_some() {
            Route::Worker
        } else {
            Route::compiled()
        }
    }

    pub fn jobs(&self) -> usize {
        if self.jobs == 0 {
            default_jobs()
        } else {
            self.jobs
        }
    }
}

/// The default `--jobs`: one cell per hardware thread.
///
/// Every cell is compute-bound, and every cell but a family is one core: a
/// Monte Carlo cell runs its trials side by side, about one core per trial
/// (C4 ports mc-tran 9.8 cores and 0.50 GB, C2 xs mc-tran 8.0 cores and
/// 0.64 GB on the 28-thread box); every other cell is at most 72 MB. One cell
/// per thread keeps every core busy for the whole run, so the run takes its
/// total work over the cores, or its slowest cell, whichever is longer. While
/// a family runs, its trials share the cores with the other cells; the work
/// is the same either way, and slowest first starts the families early.
pub fn default_jobs() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

/// One classified cell.
#[derive(Debug, Clone)]
pub struct CellReport {
    pub design: String,
    pub row: Row,
    pub dispatch: String,
    pub elapsed_s: f64,
    /// Every quantity's own verdict, which a perturbed run reports: a cell
    /// fails on its worst quantity, and a looser one beside it would
    /// otherwise pass unseen.
    pub quantities: Vec<QuantityReport>,
}

/// One quantity's verdict within a cell.
#[derive(Debug, Clone, PartialEq)]
pub struct QuantityReport {
    /// `id (oracle)`.
    pub name: String,
    /// Whether it passed, when it compared numbers.
    pub passed: Option<bool>,
    pub detail: String,
    /// Its stated reason that the run's perturbation cannot move it
    /// (`insensitive`, or `insensitive_time` under a time stretch).
    pub insensitive: Option<String>,
}

/// One design's run.
#[derive(Debug, Clone)]
pub struct DesignReport {
    pub design: String,
    pub cells: Vec<CellReport>,
    pub drift: Vec<Drift>,
    pub findings: Vec<String>,
}

pub fn selected_designs(designs: &[String]) -> Result<Vec<Design>, String> {
    let mut selected = Vec::new();
    let mut matched = vec![false; designs.len()];
    let mut ids = BTreeSet::new();
    for dir in discover(&super::corpus_root())? {
        let design = Design::load(&dir)?;
        let mut include = designs.is_empty();
        for (name, found) in designs.iter().zip(&mut matched) {
            if name.eq_ignore_ascii_case(design.id()) || name.eq_ignore_ascii_case(&design.slug) {
                if *found {
                    return Err(format!("ambiguous design {name}"));
                }
                if include {
                    return Err(format!("design {} selected twice", design.id()));
                }
                include = true;
                *found = true;
            }
        }
        if include {
            if !ids.insert(design.id().to_ascii_lowercase()) {
                return Err(format!("duplicate design ID {}", design.id()));
            }
            selected.push(design);
        }
    }
    if let Some(index) = matched.iter().position(|found| !found) {
        return Err(format!("no design matches {:?}", designs[index]));
    }
    Ok(selected)
}

/// The cells of `design` this run selects, each with its budget: the declared
/// one times the run's route's [`Route::time_allowance_factor`].
fn selected_cells(options: &RunOptions, design: &Design) -> Vec<(String, String, u64)> {
    let factor = options.route().time_allowance_factor();
    design
        .cells()
        .into_iter()
        .filter_map(|(variant, analysis)| {
            if options
                .variant
                .as_ref()
                .is_some_and(|wanted| *wanted != variant)
                || options
                    .analysis
                    .as_ref()
                    .is_some_and(|wanted| *wanted != analysis)
            {
                return None;
            }
            let entry = design.analysis(&analysis).expect("declared");
            (!entry.extended || options.extended).then_some((
                variant,
                analysis,
                entry.timeout_s * factor,
            ))
        })
        .collect()
}

/// Which of `count` shards each design runs in, given each design's weight:
/// heaviest first, each to the shard holding the least weight so far (on a
/// tie, the one with fewer designs, then the first; equal weights keep
/// declared order). The run weighs a design by the declared budgets of the
/// cells it selects, so the corpus's long designs spread over the shards.
/// Every design lands in exactly one shard, whatever the corpus holds, and
/// the assignment depends only on the designs and their budgets.
fn shard_assignment(weights: &[u64], count: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..weights.len()).collect();
    order.sort_by(|&a, &b| weights[b].cmp(&weights[a]));
    // Each shard's weight so far and its number of designs, which spreads
    // designs that weigh nothing.
    let mut loads = vec![(0u64, 0usize); count.max(1)];
    let mut assignment = vec![0; weights.len()];
    for design in order {
        let shard = (0..loads.len())
            .min_by_key(|&shard| loads[shard])
            .expect("at least one shard");
        loads[shard].0 += weights[design];
        loads[shard].1 += 1;
        assignment[design] = shard;
    }
    assignment
}

fn check_quantities(
    design: &Design,
    variant: &str,
    analysis: &str,
    pinned: &[String],
) -> Result<(), String> {
    if refusals::expected(design.id(), variant, analysis).is_some() {
        return if pinned.is_empty() {
            Ok(())
        } else {
            Err("a refusal cannot satisfy --expect-quantity".into())
        };
    }
    let mut actual = BTreeSet::new();
    for q in design.quantities_for(variant, analysis) {
        if !actual.insert(format!("{}:{}", q.id, q.oracle)) {
            return Err(format!("duplicate quantity {}:{}", q.id, q.oracle));
        }
    }
    if actual.is_empty() {
        return Err("no quantities".into());
    }
    if !pinned.is_empty() {
        let expected: BTreeSet<_> = pinned.iter().cloned().collect();
        if expected.len() != pinned.len() {
            return Err("duplicate --expect-quantity entry".into());
        }
        if actual != expected {
            return Err(format!(
                "quantity mismatch, missing {:?}, unexpected {:?}",
                expected.difference(&actual).collect::<Vec<_>>(),
                actual.difference(&expected).collect::<Vec<_>>()
            ));
        }
    }
    Ok(())
}

/// Resolve every requested design and filter before sharding or touching
/// output files. Otherwise one matching design can hide a miss in another.
fn selection(options: &RunOptions) -> Result<Vec<Design>, String> {
    if options.strict
        && (options.record
            || options.producer.is_some()
            || perturb::active().is_some()
            || perturb::active_time().is_some())
    {
        return Err(
            "--strict requires an unperturbed live run without --record or --producer".into(),
        );
    }
    let single_strict_cell = options.strict
        && options.designs.len() == 1
        && options.variant.is_some()
        && options.analysis.is_some();
    if !options.expected_quantities.is_empty() && !single_strict_cell {
        return Err(
            "--expect-quantity requires --strict and one named design, variant and analysis".into(),
        );
    }
    let mut designs = Vec::new();
    let mut weights = Vec::new();
    for design in selected_designs(&options.designs)? {
        let cells = selected_cells(options, &design);
        if cells.is_empty() {
            if options.designs.is_empty() {
                continue;
            }
            return Err(format!(
                "{}: no cells match variant {:?}, analysis {:?}, extended={}",
                design.id(),
                options.variant,
                options.analysis,
                options.extended
            ));
        }
        let mut seen = BTreeSet::new();
        for (variant, analysis, _) in &cells {
            if options.strict {
                check_quantities(&design, variant, analysis, &options.expected_quantities)
                    .map_err(|error| format!("{} {variant} {analysis}: {error}", design.id()))?;
            }
            if !seen.insert((variant, analysis)) {
                return Err(format!(
                    "duplicate cell {} {variant} {analysis}",
                    design.id()
                ));
            }
        }
        weights.push(cells.iter().map(|cell| cell.2).sum());
        designs.push(design);
    }
    if designs.is_empty() {
        return Err(format!(
            "no cells match variant {:?}, analysis {:?}, extended={}",
            options.variant, options.analysis, options.extended
        ));
    }
    if let Some((shard, count)) = options.shard {
        if shard == 0 || shard > count || count > designs.len() {
            return Err(format!(
                "invalid or empty shard {shard}/{count} for {} selected designs",
                designs.len()
            ));
        }
        designs = designs
            .into_iter()
            .zip(shard_assignment(&weights, count))
            .filter(|(_, assigned)| assigned + 1 == shard)
            .map(|(design, _)| design)
            .collect();
    }
    Ok(designs)
}

/// One selected cell: its design (an index into the selection) and budget.
#[derive(Debug, Clone)]
struct Task {
    design: usize,
    variant: String,
    analysis: String,
    timeout_s: u64,
}

/// Run the selected cells and ratchet or record their outcomes.
///
/// Every selected cell of every selected design goes on one queue that
/// [`RunOptions::jobs`] workers drain, each running one cell (its `case`
/// child, then any O5 child or O3 replay) at a time. A design is ratcheted or
/// recorded as soon as its last cell finishes, from its cells in declared
/// order.
pub fn run(options: &RunOptions) -> Result<Vec<DesignReport>, String> {
    let designs = selection(options)?;
    fs::create_dir_all(&options.work).map_err(|error| error.to_string())?;
    let mut reports: Vec<Option<DesignReport>> = Vec::with_capacity(designs.len());
    let mut tasks = Vec::new();
    let mut pending = vec![0usize; designs.len()];
    for (index, design) in designs.iter().enumerate() {
        let mut findings = integrity(design);
        findings.retain(|finding| !finding.contains("outcomes.tsv"));
        if !findings.is_empty() {
            reports.push(Some(DesignReport {
                design: design.id().to_owned(),
                cells: Vec::new(),
                drift: Vec::new(),
                findings,
            }));
            continue;
        }
        reports.push(None);
        for (variant, analysis, timeout_s) in selected_cells(options, design) {
            pending[index] += 1;
            tasks.push(Task {
                design: index,
                variant,
                analysis,
                timeout_s,
            });
        }
    }
    let previous = options
        .timings
        .as_deref()
        .map(load_timings)
        .unwrap_or_default();
    let key = |task: &Task| {
        (
            designs[task.design].slug.clone(),
            task.variant.clone(),
            task.analysis.clone(),
        )
    };
    let order = slowest_first(&tasks, |task| previous.get(&key(task)).copied());
    let mut assembly = Assembly {
        pending,
        finished: vec![Vec::new(); designs.len()],
    };
    let mut measured = Vec::new();
    let outcome = execute(
        &tasks,
        &order,
        options.jobs(),
        |task| run_cell(options, &designs[task.design], task),
        |index, cell| {
            let design = tasks[index].design;
            measured.push((key(&tasks[index]), cell.elapsed_s));
            if let Some(cells) = assembly.complete(design, index, cell) {
                reports[design] = Some(finish(options, &designs[design], cells)?);
            }
            Ok(())
        },
    );
    if let Some(path) = &options.timings {
        store_timings(path, previous, measured);
    }
    outcome?;
    Ok(reports
        .into_iter()
        .map(|report| report.expect("every design finished"))
        .collect())
}

/// Finished cells, held per design until its last one is in.
struct Assembly {
    /// Cells still running or queued, per design.
    pending: Vec<usize>,
    /// Finished cells with their task index, in completion order.
    finished: Vec<Vec<(usize, CellReport)>>,
}

impl Assembly {
    /// Take one finished cell; when it is its design's last, release all of
    /// that design's cells in declared (task) order.
    fn complete(
        &mut self,
        design: usize,
        index: usize,
        cell: CellReport,
    ) -> Option<Vec<CellReport>> {
        self.finished[design].push((index, cell));
        self.pending[design] -= 1;
        if self.pending[design] > 0 {
            return None;
        }
        let mut cells = std::mem::take(&mut self.finished[design]);
        cells.sort_by_key(|(index, _)| *index);
        Some(cells.into_iter().map(|(_, cell)| cell).collect())
    }
}

/// Ratchet `cells` against the design's `outcomes.tsv`, or record them into
/// it under the table's lock.
fn finish(
    options: &RunOptions,
    design: &Design,
    cells: Vec<CellReport>,
) -> Result<DesignReport, String> {
    let path = design.dir.join("outcomes.tsv");
    let observed: Vec<Row> = cells.iter().map(|cell| cell.row.clone()).collect();
    let drift = if options.record {
        outcomes::record_locked(&path, &observed, &design.cells())?;
        Vec::new()
    } else {
        outcomes::ratchet(&outcomes::read_locked(&path)?, &observed)
    };
    let mut findings = Vec::new();
    if options.strict {
        for cell in &cells {
            let row = &cell.row;
            if refusals::expected(design.id(), &row.variant, &row.analysis).is_some() {
                if row.outcome != Outcome::Refused || !cell.quantities.is_empty() {
                    findings.push(format!(
                        "{} {} {}: expected a verified refusal, observed {} ({})",
                        row.variant, row.analysis, row.route, row.outcome, row.detail
                    ));
                }
                continue;
            }
            if row.outcome != Outcome::Pass {
                findings.push(format!(
                    "{} {} {}: expected pass, observed {}",
                    row.variant, row.analysis, row.route, row.outcome
                ));
            }
            // A missing or substituted comparison must be caught even
            // if the producer generated the same number of reports.
            let expected: Vec<_> = design
                .quantities_for(&row.variant, &row.analysis)
                .map(|q| format!("{} ({})", q.id, q.oracle))
                .collect();
            let compared: Vec<_> = cell.quantities.iter().map(|q| q.name.as_str()).collect();
            if expected != compared {
                findings.push(format!(
                    "{} {} {}: expected reports {expected:?}, got {compared:?}",
                    row.variant, row.analysis, row.route
                ));
            }
            for quantity in &cell.quantities {
                if quantity.passed != Some(true) {
                    findings.push(format!(
                        "{} {} {}: {} did not pass: {}",
                        row.variant, row.analysis, row.route, quantity.name, quantity.detail
                    ));
                }
            }
        }
    }
    Ok(DesignReport {
        design: design.id().to_owned(),
        cells,
        drift,
        findings,
    })
}

/// Run one cell, classify it, and print its line as soon as it is done.
fn run_cell(options: &RunOptions, design: &Design, task: &Task) -> CellReport {
    let (variant, analysis) = (task.variant.as_str(), task.analysis.as_str());
    let started = Instant::now();
    let budget = Duration::from_secs(task.timeout_s);
    let end = match missing_feature(design) {
        Some(feature) => CaseEnd::Completed(Box::new(
            CaseResult::new(options.route().token(), "none").failed(super::case::ErrorRecord {
                category: "harness".into(),
                code: Some("no-feature".into()),
                detail: format!("this build lacks rspice-core feature {feature}"),
                display: format!("no-feature: {feature}"),
                ..Default::default()
            }),
        )),
        None => run_child(options, design, variant, analysis, false, budget),
    };
    let (classification, dispatch, route, quantities) =
        evaluate_cell(options, design, variant, analysis, &end, budget);
    let detail = outcomes::normalize_paths(
        &classification.detail,
        &super::corpus_root().display().to_string(),
        &design.dir.display().to_string(),
    );
    let elapsed_s = started.elapsed().as_secs_f64();
    eprintln!(
        "mixed-corpus: {} {variant} {analysis} {route}: {} — {detail} ({elapsed_s:.1} s, {dispatch})",
        design.id(),
        classification.outcome,
    );
    CellReport {
        design: design.id().to_owned(),
        row: Row {
            variant: variant.to_owned(),
            analysis: analysis.to_owned(),
            route,
            outcome: classification.outcome,
            detail,
        },
        dispatch,
        elapsed_s,
        quantities,
    }
}

/// Run `work` on every task, `jobs` at a time, taking tasks in `order`, and
/// hand each result to `done` on this thread as it completes. An error from
/// `done` stops workers taking new tasks; the ones running finish first.
fn execute<T: Sync, R: Send>(
    tasks: &[T],
    order: &[usize],
    jobs: usize,
    work: impl Fn(&T) -> R + Sync,
    mut done: impl FnMut(usize, R) -> Result<(), String>,
) -> Result<(), String> {
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let (sender, receiver) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..jobs.max(1).min(order.len()) {
            let sender = sender.clone();
            let (next, stop, work) = (&next, &stop, &work);
            scope.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let Some(&index) = order.get(next.fetch_add(1, Ordering::Relaxed)) else {
                        break;
                    };
                    if sender.send((index, work(&tasks[index]))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);
        let mut outcome = Ok(());
        for (index, result) in receiver {
            if outcome.is_ok()
                && let Err(error) = done(index, result)
            {
                stop.store(true, Ordering::Relaxed);
                outcome = Err(error);
            }
        }
        outcome
    })
}

/// The order cells start in: by their last wall time on this machine,
/// slowest first, so the run is not left waiting on a slow cell that started
/// last. A cell with no recorded time goes ahead of the timed ones, largest
/// declared budget first, as the likeliest straggler. Ties keep the declared
/// order.
fn slowest_first(tasks: &[Task], previous: impl Fn(&Task) -> Option<f64>) -> Vec<usize> {
    let keys: Vec<(bool, f64)> = tasks
        .iter()
        .map(|task| match previous(task) {
            Some(seconds) => (false, seconds),
            None => (true, task.timeout_s as f64),
        })
        .collect();
    let mut order: Vec<usize> = (0..tasks.len()).collect();
    order.sort_by(|&a, &b| {
        keys[b]
            .0
            .cmp(&keys[a].0)
            .then(keys[b].1.total_cmp(&keys[a].1))
    });
    order
}

type TimingKey = (String, String, String);

/// `slug variant analysis seconds` per line; anything unreadable is ignored.
fn load_timings(path: &Path) -> HashMap<TimingKey, f64> {
    let text = fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let key = (
                fields.next()?.to_owned(),
                fields.next()?.to_owned(),
                fields.next()?.to_owned(),
            );
            let seconds: f64 = fields.next()?.parse().ok()?;
            seconds.is_finite().then_some((key, seconds))
        })
        .collect()
}

/// Merge this run's times over the previous ones and replace the file. A
/// concurrent runner's update may be lost; the file is only a hint.
fn store_timings(path: &Path, previous: HashMap<TimingKey, f64>, measured: Vec<(TimingKey, f64)>) {
    let merged: BTreeMap<TimingKey, f64> = previous.into_iter().chain(measured).collect();
    let mut text = String::new();
    for ((slug, variant, analysis), seconds) in merged {
        text.push_str(&format!("{slug}\t{variant}\t{analysis}\t{seconds:.3}\n"));
    }
    let staged = path.with_extension(format!("{}.tmp", std::process::id()));
    if fs::write(&staged, text).is_ok() && fs::rename(&staged, path).is_err() {
        let _ = fs::remove_file(&staged);
    }
}

/// The first `design.toml` feature this build did not compile, if any. Each
/// is checked with `cfg!` on the forwarded feature; an unknown name counts as
/// missing, so a typo cannot pass as present.
fn missing_feature(design: &Design) -> Option<String> {
    const COMPILED: [(&str, bool); 3] = [
        (
            "veriloga-model-juncap200",
            cfg!(feature = "veriloga-model-juncap200"),
        ),
        (
            "veriloga-model-diode-cmc",
            cfg!(feature = "veriloga-model-diode-cmc"),
        ),
        (
            "veriloga-builtins-noise",
            cfg!(feature = "veriloga-builtins-noise"),
        ),
    ];
    design
        .file
        .features
        .iter()
        .find(|feature| {
            !COMPILED
                .iter()
                .any(|(name, compiled)| *compiled && name == feature)
        })
        .cloned()
}

/// A cell's result file. Unique per cell, so concurrent children never share
/// one: design slugs are unique directory names, and `.` separates the
/// fields because no variant or analysis id contains one (their decks are
/// named `<variant>.<analysis>.cir`). Each runner process has its own `work`.
fn work_file(work: &Path, design: &Design, variant: &str, analysis: &str, o5: bool) -> PathBuf {
    work.join(format!(
        "{}.{variant}.{analysis}{}.json",
        design.slug,
        if o5 { ".o5" } else { "" }
    ))
}

/// Spawn the case child (or the external producer) and wait for its result.
fn run_child(
    options: &RunOptions,
    design: &Design,
    variant: &str,
    analysis: &str,
    o5: bool,
    budget: Duration,
) -> CaseEnd {
    let out = work_file(&options.work, design, variant, analysis, o5);
    // Reusing --cases for an offline comparison must not leave a previous
    // live receipt next to the imported JSON.
    for path in [&out, &out.with_extension("receipt")] {
        if let Err(error) = fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return CaseEnd::Crash(format!("cannot remove stale {}: {error}", path.display()));
        }
    }
    let ticket = if options.strict {
        let request = super::dispatch::CaseRequest {
            design,
            variant,
            analysis,
            o5,
            budget,
            worker: options.worker.as_deref().filter(|_| !o5),
        };
        match live::Ticket::new(&request, &out, options.shard) {
            Ok(ticket) => Some(ticket),
            Err(error) => return CaseEnd::Crash(format!("cannot prepare live request: {error}")),
        }
    } else {
        None
    };
    let mut command = match (&options.producer, o5) {
        (Some(producer), false) => {
            let mut words = producer.split_whitespace();
            let Some(program) = words.next() else {
                return CaseEnd::Crash("empty producer command".into());
            };
            let mut command = Command::new(program);
            command.args(words);
            command
        }
        _ => {
            let mut command = Command::new(&options.bin);
            command.arg("case");
            // The held-digital O5 reference stays this build's.
            if let (Some(worker), false) = (&options.worker, o5) {
                command.arg("--worker").arg(worker);
            }
            command
        }
    };
    let (output, stdout) = if let Some(ticket) = &ticket {
        command.arg("--live");
        match ticket.channel() {
            Ok(stdout) => (&ticket.output, stdout),
            Err(error) => return CaseEnd::Crash(format!("cannot prepare live receipt: {error}")),
        }
    } else {
        (&out, Stdio::null())
    };
    command
        .arg(&design.dir)
        .arg(variant)
        .arg(analysis)
        .arg(output)
        .arg("--budget-s")
        .arg(budget.as_secs().to_string());
    if o5 {
        command.arg("--o5");
    }
    let mut child = match command
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return CaseEnd::Crash(format!("spawn: {error}")),
    };
    // Release the parent's copy of the receipt writer before opening the
    // completed file or publishing it under --cases on Windows.
    drop(command);
    let stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut stderr) = stderr {
            let _ = std::io::Read::read_to_string(&mut stderr, &mut text);
        }
        text
    });
    let hard = budget + Duration::from_secs(60);
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() > hard => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => break None,
        }
    };
    let stderr = reader.join().unwrap_or_default();
    let Some(status) = status else {
        return CaseEnd::Timeout(hard.as_secs_f64());
    };
    if !status.success() && (options.strict || options.verify_external) {
        let tail: String = stderr.lines().rev().take(6).collect::<Vec<_>>().join(" | ");
        return CaseEnd::Crash(format!("{status}, stderr: {tail}"));
    }
    let result = match &ticket {
        Some(ticket) => ticket.read(),
        None => CaseResult::read(&out),
    };
    match result {
        Ok(result) => {
            if options.strict || options.verify_external {
                // Match the runner that launched this job. The O5 reference
                // always uses the local executable, even on a worker route.
                static REVISION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
                let revision = REVISION.get_or_init(super::case::rspice_rev);
                let route = if o5 {
                    Route::compiled()
                } else {
                    options.route()
                };
                if let Err(error) =
                    validate_result(&result, route, revision, design, variant, analysis, o5)
                {
                    return CaseEnd::Crash(format!("invalid producer result: {error}"));
                }
            }
            if let Some(ticket) = ticket
                && let Err(error) = ticket.publish(&out)
            {
                return CaseEnd::Crash(format!("cannot publish live case: {error}"));
            }
            if result
                .error
                .as_ref()
                .is_some_and(|error| error.category == "timeout")
            {
                return CaseEnd::Timeout(budget.as_secs_f64());
            }
            CaseEnd::Completed(Box::new(result))
        }
        Err(error) => {
            let tail: String = stderr.lines().rev().take(6).collect::<Vec<_>>().join(" | ");
            CaseEnd::Crash(format!("{status}; {error}; stderr: {tail}"))
        }
    }
}

fn observation_kind(kind: &str) -> &str {
    match kind {
        "tran" | "trnoise" | "pss" => "tran",
        "mc-tran" => "mc",
        "step-tran" => "step",
        "pnoise" => "noise",
        "pac" => "ac",
        other => other,
    }
}

/// The observation a cell's quantities read: the result of its own card.
pub fn primary_observation<'a>(result: &'a CaseResult, analysis: &str) -> Option<&'a Observation> {
    let wanted = observation_kind(analysis_kind(analysis).unwrap_or(analysis));
    result
        .results
        .iter()
        .rev()
        .find(|observation| observation.kind == wanted)
        .or_else(|| result.results.last())
}

fn requires_verilog_host(design: &Design, variant: &str, analysis: &str, o5: bool) -> bool {
    let kind = observation_kind(analysis_kind(analysis).unwrap_or(analysis));
    !o5 && matches!(kind, "tran" | "mc" | "step" | "ckpt")
        && refusals::expected(design.id(), variant, analysis).is_none()
        && design.file.variants.iter().any(|v| {
            v.name == variant
                && v.families
                    .iter()
                    .any(|f| matches!(f.as_str(), "vams-digital" | "sv-rnm"))
        })
}

/// Strict checks run before any quantity can pick a plausible-looking
/// observation from the wrong analysis or a partially written trace.
fn validate_result(
    result: &CaseResult,
    route: Route,
    revision: &str,
    design: &Design,
    variant: &str,
    analysis: &str,
    o5: bool,
) -> Result<(), String> {
    let actual = Route::from_token(&result.route)
        .ok_or_else(|| format!("unknown result route {:?}", result.route))?;
    if actual != route {
        return Err(format!("expected route {route}, got {actual}"));
    }
    if revision == "unknown" || result.rspice_rev != revision {
        return Err(format!(
            "expected revision {revision}, got {}",
            result.rspice_rev
        ));
    }
    if result.outcome != "completed" {
        return Ok(()); // Existing classifier diagnoses failures and refusals.
    }
    if result.error.is_some() || result.dispatch != "simulation" {
        return Err("completed case without successful simulation dispatch".into());
    }
    if let Some(failure) = super::classify::route_failure(route, result) {
        return Err(failure.detail);
    }
    let kind = analysis_kind(analysis).unwrap_or(analysis);
    let wanted = observation_kind(kind);
    let mut expected = vec![wanted];
    if matches!(kind, "pss" | "pac" | "pnoise") {
        let mut stages = vec![
            ("DC Operating Point", "op"),
            ("PSS", "tran"),
            ("PSS Spectrum", "ac"),
        ];
        match kind {
            "pac" => stages.push(("PAC", "ac")),
            "pnoise" => stages.push(("PNoise", "noise")),
            _ => {}
        }
        let actual: Vec<_> = result
            .results
            .iter()
            .map(|o| (o.label.as_str(), o.kind.as_str()))
            .collect();
        if actual != stages {
            return Err(format!(
                "expected periodic stages {stages:?}, got {actual:?}"
            ));
        }
        expected.extend(["op", "ac"]);
    }
    if (!o5 && super::design::at_transient_state(analysis)) || matches!(kind, "pac" | "pnoise") {
        expected.push("tran");
    }
    let mut got: Vec<_> = result.results.iter().map(|obs| obs.kind.as_str()).collect();
    expected.sort_unstable();
    got.sort_unstable();
    if expected != got {
        return Err(format!("expected observations {expected:?}, got {got:?}"));
    }
    // A run with digital HDL may legitimately use no analog runtime. Test the
    // digital host separately, without treating it as proof of JIT dispatch.
    if requires_verilog_host(design, variant, analysis, o5)
        && !result.backends.as_ref().is_some_and(|b| {
            b.digital
                .contains(&rspice_core::backends::DigitalBackend::VerilogHost)
        })
    {
        return Err("missing digital Verilog host".into());
    }
    for obs in &result.results {
        validate_series(obs)?;
        if kind == "tran" {
            let finish = design
                .analysis(analysis)
                .and_then(|entry| entry.hdl_finish.as_ref())
                .filter(|finish| finish.variants.iter().any(|v| v == variant));
            validate_transient_window(&design.deck_path(variant, analysis), obs, finish)?;
        }
    }
    Ok(())
}

fn validate_series(obs: &Observation) -> Result<(), String> {
    let time_axis = matches!(obs.kind.as_str(), "tran" | "ckpt");
    if obs.axis.iter().any(|t| !t.is_finite())
        || (time_axis && (obs.axis.is_empty() || obs.axis.windows(2).any(|w| w[0] > w[1])))
    {
        return Err(format!("invalid {} axis", obs.kind));
    }
    if time_axis || matches!(obs.kind.as_str(), "dc" | "ac" | "noise") {
        for (name, len) in obs
            .real
            .iter()
            .map(|(n, v)| (n, v.len()))
            .chain(obs.complex.iter().map(|(n, v)| (n, v.len())))
        {
            if len != obs.axis.len() {
                return Err(format!(
                    "{name}: {len} samples for {} coordinates",
                    obs.axis.len()
                ));
            }
        }
    }
    for (name, trace) in &obs.events {
        // Distinct changes within a single time slot are legal.
        if trace.windows(2).any(|w| w[0].0 > w[1].0)
            || trace.iter().any(|(t, v)| {
                !t.is_finite()
                    || !(matches!(v.as_str(), "0" | "1" | "x" | "z")
                        || v.parse::<f64>().is_ok_and(f64::is_finite))
            })
        {
            return Err(format!("{name}: invalid event trace"));
        }
    }
    for trial in &obs.trials {
        validate_series(trial)?;
    }
    Ok(())
}

/// The corpus uses literal .tran boundaries. Adaptive stepping between them
/// is unconstrained. A shifted trace cannot define its own comparison window.
fn validate_transient_window(
    deck: &Path,
    obs: &Observation,
    finish: Option<&super::design::HdlFinish>,
) -> Result<(), String> {
    use rspice_core::netlist::lexer::parse_spice_value_complete;
    let source = fs::read_to_string(deck).map_err(|e| e.to_string())?;
    let (_, card) = super::design::deck_cards(&source)
        .into_iter()
        .find(|(word, _)| word == ".tran")
        .ok_or("missing .tran card")?;
    let mut args = card.split_whitespace().skip(2);
    let end = parse_spice_value_complete(args.next().ok_or("missing .tran stop")?)
        .map_err(|_| "invalid .tran stop")?;
    let start = match args.next() {
        Some(value) if !value.eq_ignore_ascii_case("uic") => {
            parse_spice_value_complete(value).map_err(|_| "invalid .tran start")?
        }
        _ => 0.0,
    };
    let axis = &obs.axis;
    let end = if let Some(finish) = finish {
        if !(finish.time_s > start && finish.time_s <= end) {
            return Err("expected HDL finish outside .tran window".into());
        }
        if let Some(rise) = &finish.rise {
            let net = &rise.net;
            let trace = obs
                .events
                .get(net)
                .ok_or_else(|| format!("missing finish net {net}"))?;
            let count = trace
                .windows(2)
                .filter(|w| w[0].1 == "0" && w[1].1 == "1")
                .count();
            let at_rise = matches!(trace.as_slice(), [.., (_, low), (t, high)]
            if low == "0" && high == "1"
                && (*t - finish.time_s).abs() <= finish.time_s * 32.0 * f64::EPSILON);
            if count != rise.count || !at_rise {
                return Err(format!(
                    "{net}: expected finish at rise {} at {} s",
                    rise.count, finish.time_s
                ));
            }
        }
        finish.time_s
    } else {
        end
    };
    let tolerance = end.abs() * 32.0 * f64::EPSILON;
    if axis.first().is_none_or(|t| (t - start).abs() > tolerance)
        || axis.last().is_none_or(|t| (t - end).abs() > tolerance)
    {
        return Err(format!(
            "expected transient window {start}..{end}, got {:?}..{:?}",
            axis.first(),
            axis.last()
        ));
    }
    Ok(())
}

fn evaluate_cell(
    options: &RunOptions,
    design: &Design,
    variant: &str,
    analysis: &str,
    end: &CaseEnd,
    budget: Duration,
) -> (Classification, String, Route, Vec<QuantityReport>) {
    let kind = analysis_kind(analysis).unwrap_or(analysis);
    let instances = deck_instances(&design.deck_path(variant, analysis));
    let (dispatch, route) = match end {
        CaseEnd::Completed(result) => (
            result.dispatch.clone(),
            Route::from_token(&result.route).unwrap_or(options.route()),
        ),
        _ => ("none".to_owned(), options.route()),
    };
    if let CaseEnd::Completed(result) = end
        && let Some(failure) = super::classify::route_failure(route, result)
    {
        return (failure, dispatch, route, Vec::new());
    }
    if let Some(expected) = refusals::expected(design.id(), variant, analysis) {
        let mut status = classify(end, kind, &instances, &[]);
        if let CaseEnd::Completed(result) = end {
            // Check structured fields before reducing the observation to
            // a human-readable row. In particular a PSS failure and a
            // PNOISE failure describe different executions of the same deck.
            if status.outcome == Outcome::Refused {
                if let Err(detail) = expected.check(result) {
                    status = Classification {
                        outcome: Outcome::Wrong,
                        detail,
                    };
                }
            } else if result.outcome == "completed" {
                status = Classification {
                    outcome: Outcome::Wrong,
                    detail: format!("expected {expected:?}, but simulation completed"),
                };
            }
        }
        return (status, dispatch, route, Vec::new());
    }
    let stretch = perturb::active_time();
    let mut verdicts = Vec::new();
    let mut reports = Vec::new();
    if let CaseEnd::Completed(result) = end
        && result.outcome == "completed"
        && let Some(observation) = primary_observation(result, analysis)
    {
        // Under a time stretch the quantities measure the stretched result;
        // the oracle side, a closed form and O3's replay read the raw one.
        let stretched = stretch.map(|stretch| {
            let deck = design.deck_path(variant, analysis);
            stretched_in_time(observation, stretch, &deck_time_measures(&deck))
        });
        let measured = stretched.as_ref().unwrap_or(observation);
        let mut o5_cache: Option<Result<Observation, String>> = None;
        for quantity in design.quantities_for(variant, analysis) {
            let outcome = evaluate_quantity(
                options,
                design,
                quantity,
                variant,
                analysis,
                (observation, measured),
                budget,
                &mut o5_cache,
            );
            let (passed, detail) = match &outcome {
                QuantityOutcome::Compared(verdict) => (Some(verdict.pass), verdict.detail.clone()),
                QuantityOutcome::OracleAbsent(why)
                | QuantityOutcome::Missing(why)
                | QuantityOutcome::Unmeasurable(why)
                | QuantityOutcome::OracleError(why) => (None, why.clone()),
            };
            reports.push(QuantityReport {
                name: format!("{} ({})", quantity.id, quantity.oracle),
                passed,
                detail,
                insensitive: if stretch.is_some() {
                    quantity.insensitive_time.clone()
                } else {
                    quantity.insensitive.clone()
                },
            });
            verdicts.push(QuantityVerdict {
                quantity: quantity.id.clone(),
                oracle: quantity.oracle.clone(),
                outcome,
            });
        }
    }
    (
        classify(end, kind, &instances, &verdicts),
        dispatch,
        route,
        reports,
    )
}

/// The `.MEASURE` results of `deck` (and what it includes) that are times.
fn deck_time_measures(deck: &Path) -> BTreeSet<String> {
    let Ok(source) = fs::read_to_string(deck) else {
        return BTreeSet::new();
    };
    let directory = deck.parent().unwrap_or(Path::new("."));
    let expanded = rspice_core::netlist::IncludeProcessor::new(directory)
        .expand_content(&source, deck)
        .unwrap_or(source);
    super::design::time_measures(&expanded)
}

/// `observation` with every time coordinate stretched by `stretch`: a
/// transient's (or checkpointed run's) axis, event times, HDL record times,
/// assertion starts and the `.MEASURE` results `time_measures` names, in
/// every trial too.
pub fn stretched_in_time(
    observation: &Observation,
    stretch: Perturbation,
    time_measures: &BTreeSet<String>,
) -> Observation {
    let mut moved = observation.clone();
    stretch_in_place(&mut moved, stretch, time_measures);
    moved
}

fn stretch_in_place(
    observation: &mut Observation,
    stretch: Perturbation,
    time_measures: &BTreeSet<String>,
) {
    if matches!(observation.kind.as_str(), "tran" | "ckpt") {
        for time in &mut observation.axis {
            *time = stretch.real(*time);
        }
    }
    for trace in observation.events.values_mut() {
        for (time, _) in trace.iter_mut() {
            *time = stretch.real(*time);
        }
    }
    for record in &mut observation.hdl_checks {
        record.at = stretch.real(record.at);
    }
    for report in observation.assertions.values_mut() {
        for start in &mut report.starts {
            *start = stretch.real(*start);
        }
    }
    for (name, record) in &mut observation.measures {
        if time_measures.contains(name) {
            record.value = record.value.map(|value| stretch.real(value));
        }
    }
    for trial in &mut observation.trials {
        stretch_in_place(trial, stretch, time_measures);
    }
}

/// Element names (lower case) of a deck and everything it includes.
fn deck_instances(deck: &Path) -> Vec<String> {
    let Ok(source) = fs::read_to_string(deck) else {
        return Vec::new();
    };
    let directory = deck.parent().unwrap_or(Path::new("."));
    let expanded = rspice_core::netlist::IncludeProcessor::new(directory)
        .expand_content(&source, deck)
        .unwrap_or(source);
    let mut names = BTreeSet::new();
    for line in expanded.lines().skip(1) {
        let trimmed = line.trim();
        let Some(first) = trimmed.chars().next() else {
            continue;
        };
        if matches!(first, '.' | '*' | '+' | '$' | ';') {
            continue;
        }
        if let Some(name) = trimmed.split_whitespace().next() {
            names.insert(name.to_ascii_lowercase());
        }
    }
    names.into_iter().collect()
}

#[allow(clippy::too_many_arguments)]
fn evaluate_quantity(
    options: &RunOptions,
    design: &Design,
    quantity: &Quantity,
    variant: &str,
    analysis: &str,
    (rspice, measured): (&Observation, &Observation),
    budget: Duration,
    o5_cache: &mut Option<Result<Observation, String>>,
) -> QuantityOutcome {
    let tolerance = Tolerance::of(quantity);
    let kind = quantity.measure.kind.as_str();
    // Probe assertions read the observation directly.
    if kind == "assert" {
        return match probes::assert(quantity, measured) {
            Ok(verdict) => QuantityOutcome::Compared(verdict),
            Err(error) if error.starts_with("absent") => QuantityOutcome::Missing(error),
            Err(error) => QuantityOutcome::Unmeasurable(error),
        };
    }
    // A resumed run is compared with the uninterrupted one in the same result.
    if kind == "identical" {
        return identical_quantity(quantity, variant, (rspice, measured), tolerance);
    }
    // A captured reference names signals as its own deck does: one variant's
    // reference may serve another (C1's `xs` O1 tables serve `vams`), so the
    // oracle side is measured with the reference's variant spellings.
    let oracle_variant = quantity
        .reference
        .as_ref()
        .and_then(|reference| reference.for_variant(variant))
        .and_then(|reference| {
            let name = Path::new(&reference).file_name()?.to_str()?.to_owned();
            let token = name.split('.').next()?.to_owned();
            design
                .file
                .variants
                .iter()
                .any(|declared| declared.name == token)
                .then_some(token)
        })
        .unwrap_or_else(|| variant.to_owned());
    // The oracle's observation, when the oracle is a producer.
    let oracle_observation = match quantity.oracle.as_str() {
        "O6" | "O7" => None,
        "O5" => {
            let cached = o5_cache.get_or_insert_with(|| {
                match run_child(options, design, variant, analysis, true, budget) {
                    CaseEnd::Completed(result) if result.outcome == "completed" => {
                        primary_observation(&result, analysis)
                            .cloned()
                            .ok_or_else(|| "O5 run produced no observation".to_owned())
                    }
                    CaseEnd::Completed(result) => Err(format!(
                        "O5 run failed: {}",
                        result.error.map(|error| error.display).unwrap_or_default()
                    )),
                    CaseEnd::Crash(why) => Err(format!("O5 run crashed: {why}")),
                    CaseEnd::Timeout(seconds) => Err(format!("O5 run timed out after {seconds} s")),
                }
            });
            match cached {
                Ok(observation) => Some(observation.clone()),
                Err(error) => return QuantityOutcome::OracleError(error.clone()),
            }
        }
        "O3" => match o3_observation(design, quantity, variant, rspice) {
            Ok(observation) => Some(observation),
            Err(outcome) => return outcome,
        },
        _ => {
            let Some(reference) = quantity
                .reference
                .as_ref()
                .and_then(|reference| reference.for_variant(variant))
            else {
                return QuantityOutcome::OracleError("no reference named".into());
            };
            match oracle::load_reference(&design.dir, &reference) {
                Ok(Some(oracle::LoadedReference::Observed(observation))) => Some(*observation),
                Ok(Some(oracle::LoadedReference::Refused(reason))) => {
                    return QuantityOutcome::OracleAbsent(format!(
                        "{reference}: oracle refused: {reason}"
                    ));
                }
                Ok(None) => {
                    let why = format!("{reference} not captured");
                    return if quantity.oracle == "O2" && !oracle::oracles_required() {
                        QuantityOutcome::OracleAbsent(why)
                    } else if quantity.oracle == "O2" {
                        QuantityOutcome::OracleError(why)
                    } else {
                        QuantityOutcome::OracleAbsent(why)
                    };
                }
                Err(error) => return QuantityOutcome::OracleError(error),
            }
        }
    };
    match kind {
        "stat" => stat_quantity(
            quantity,
            variant,
            &oracle_variant,
            measured,
            oracle_observation.as_ref(),
        ),
        "per_trial" => per_trial_quantity(quantity, variant, (rspice, measured), tolerance),
        _ => {
            let on_axis = closed_form_on_axis(quantity, rspice);
            let quantity = on_axis.as_ref().unwrap_or(quantity);
            let actual = match evaluate(&quantity.measure, variant, measured) {
                Ok(actual) => actual,
                Err(error) => return measure_failure(error),
            };
            if let (Some(lattice_spec), Measured::Events(traces)) =
                (&quantity.measure.lattice, &actual)
            {
                let verdict = lattice(
                    traces,
                    lattice_spec.t0,
                    lattice_spec.period,
                    tolerance.edge_abs,
                );
                if !verdict.pass || oracle_observation.is_none() {
                    return QuantityOutcome::Compared(verdict);
                }
            }
            let expected = match &oracle_observation {
                Some(observation) => {
                    let measure = quantity.measure.on_oracle_side();
                    match evaluate(&measure, &oracle_variant, observation) {
                        Ok(measured) => Expected::Measured(measured),
                        Err(error) => {
                            return QuantityOutcome::OracleError(format!("oracle side: {error}"));
                        }
                    }
                }
                None if quantity.oracle == "O7" => Expected::Structural,
                None => match analytic_expectation(quantity, variant, rspice, None) {
                    Ok(expected) => expected,
                    Err(error) => return QuantityOutcome::OracleError(error),
                },
            };
            QuantityOutcome::Compared(if kind == "pz-h" {
                let band = deck_ac_band(&design.deck_path(variant, analysis));
                super::compare::root_response(&actual, &expected, band, tolerance)
            } else {
                compare(&actual, &expected, tolerance)
            })
        }
    }
}

/// The frequency range, in rad/s, of `deck`'s `.ac` card (its last two
/// values, start and stop), if it has one.
fn deck_ac_band(deck: &Path) -> Option<[f64; 2]> {
    let source = std::fs::read_to_string(deck).ok()?;
    let (_, card) = super::design::deck_cards(&source)
        .into_iter()
        .find(|(name, _)| name == ".ac")?;
    let mut values = card
        .split_whitespace()
        .rev()
        .filter_map(|word| rspice_core::netlist::lexer::parse_spice_value_complete(word).ok());
    let stop = values.next()?;
    let start = values.next()?;
    (start > 0.0 && stop > start)
        .then_some([std::f64::consts::TAU * start, std::f64::consts::TAU * stop])
}

/// `quantity` with its points moved onto the frequencies RSpice solved, for an
/// ac or noise quantity compared against a closed form (O6); see
/// [`onto_axis`]. `None` for any other quantity, or when every point already
/// is one of those frequencies.
fn closed_form_on_axis(quantity: &Quantity, rspice: &Observation) -> Option<Quantity> {
    if quantity.oracle != "O6" || !matches!(quantity.measure.kind.as_str(), "ac" | "noise") {
        return None;
    }
    let points = quantity.measure.points.as_ref()?;
    let moved = onto_axis(&rspice.axis, points);
    (moved != *points).then(|| {
        let mut quantity = quantity.clone();
        quantity.measure.points = Some(moved);
        quantity
    })
}

fn measure_failure(error: MeasureError) -> QuantityOutcome {
    match error {
        MeasureError::Missing(what) => QuantityOutcome::Missing(what),
        MeasureError::Invalid(what) => QuantityOutcome::Unmeasurable(what),
    }
}

fn analytic_expectation(
    quantity: &Quantity,
    variant: &str,
    rspice: &Observation,
    trial: Option<usize>,
) -> Result<Expected, String> {
    let name = quantity
        .expect
        .as_deref()
        .ok_or("O6 quantity without expect")?;
    let function = analytic::lookup(name).ok_or_else(|| format!("{name} is not registered"))?;
    function(&analytic::Context {
        quantity,
        variant,
        rspice,
        trial,
    })
}

/// A statistic over samples of the inner measure, or over trials.
fn stat_quantity(
    quantity: &Quantity,
    rspice_variant: &str,
    oracle_variant: &str,
    rspice: &Observation,
    oracle_observation: Option<&Observation>,
) -> QuantityOutcome {
    let Some(inner) = &quantity.of else {
        return QuantityOutcome::OracleError("stat without of".into());
    };
    let name = quantity.stat.as_deref().unwrap_or("mean");
    let over_trials = quantity.over.as_deref() == Some("trials");
    let sample = |observation: &Observation, variant: &str| -> Result<Vec<f64>, MeasureError> {
        if over_trials {
            observation
                .trials
                .iter()
                .map(|trial| match evaluate(inner, variant, trial)? {
                    Measured::Values(values) => values
                        .first()
                        .copied()
                        .ok_or(MeasureError::Invalid("empty trial value".into())),
                    _ => Err(MeasureError::Invalid("trial measure is not scalar".into())),
                })
                .collect()
        } else {
            match evaluate(inner, variant, observation)? {
                Measured::Values(values) => Ok(values),
                _ => Err(MeasureError::Invalid("stat needs scalar samples".into())),
            }
        }
    };
    let samples = match sample(rspice, rspice_variant) {
        Ok(samples) => samples,
        Err(error) => return measure_failure(error),
    };
    if let Some(expected) = quantity.trials
        && over_trials
        && samples.len() != expected
    {
        return QuantityOutcome::Compared(Verdict {
            pass: false,
            severity: f64::INFINITY,
            detail: format!("{} trials, expected {expected}", samples.len()),
        });
    }
    let value = match statistic(name, &samples) {
        Ok(value) => value,
        Err(error) => return measure_failure(error),
    };
    if let Some(interval) = quantity.interval {
        let mut verdict = compare(
            &Measured::Values(vec![value]),
            &Expected::Interval(interval),
            Tolerance::default(),
        );
        verdict.detail = format!("{name} over {} samples: {}", samples.len(), verdict.detail);
        return QuantityOutcome::Compared(verdict);
    }
    let (Some(bounds), Some(observation)) = (quantity.ratio, oracle_observation) else {
        return QuantityOutcome::OracleError(
            "stat needs an interval, or a ratio and an oracle".into(),
        );
    };
    let expected = match sample(observation, oracle_variant)
        .map_err(|error| error.to_string())
        .and_then(|samples| statistic(name, &samples).map_err(|error| error.to_string()))
    {
        Ok(expected) => expected,
        Err(error) => return QuantityOutcome::OracleError(format!("oracle side: {error}")),
    };
    QuantityOutcome::Compared(ratio(value, expected, bounds))
}

/// `identical` (ckpt): every resumed run, held in the case's trials, against
/// the uninterrupted run that is the case's own observation. Under a time
/// stretch only the resumed runs (from `measured`) are stretched.
fn identical_quantity(
    quantity: &Quantity,
    variant: &str,
    (rspice, measured): (&Observation, &Observation),
    tolerance: Tolerance,
) -> QuantityOutcome {
    if let Some(expected) = quantity.trials
        && measured.trials.len() != expected
    {
        return QuantityOutcome::Compared(Verdict {
            pass: false,
            severity: f64::INFINITY,
            detail: format!(
                "{} resumed runs, expected {expected}",
                measured.trials.len()
            ),
        });
    }
    if measured.trials.is_empty() {
        return QuantityOutcome::Missing("no resumed run".into());
    }
    let measure = &quantity.measure;
    let signals: Vec<String> = measure
        .signals
        .clone()
        .or_else(|| {
            measure
                .signal
                .as_ref()
                .and_then(|signal| signal.for_variant(variant))
                .map(|signal| vec![signal])
        })
        .unwrap_or_default()
        .iter()
        .map(|name| super::case::canonical_signal(name))
        .collect();
    let nets: Vec<String> = measure
        .nets
        .as_ref()
        .and_then(|nets| nets.for_variant(variant))
        .unwrap_or_default()
        .iter()
        .map(|net| net.to_ascii_lowercase())
        .collect();
    let window = measure
        .window
        .map_or((f64::NEG_INFINITY, f64::INFINITY), |[start, stop]| {
            (start, stop)
        });
    let mut worst: Option<Verdict> = None;
    for trial in &measured.trials {
        let mut verdict =
            super::compare::identical(rspice, trial, &signals, &nets, window, tolerance);
        verdict.detail = format!("{}: {}", trial.label, verdict.detail);
        if worst
            .as_ref()
            .is_none_or(|worst| verdict.severity > worst.severity)
        {
            worst = Some(verdict);
        }
    }
    QuantityOutcome::Compared(worst.expect("at least one resumed run"))
}

/// The inner measure per trial against the O6 expectation for that trial,
/// measured on `measured`'s trial and expected from `rspice`'s.
fn per_trial_quantity(
    quantity: &Quantity,
    variant: &str,
    (rspice, measured): (&Observation, &Observation),
    tolerance: Tolerance,
) -> QuantityOutcome {
    let Some(inner) = &quantity.of else {
        return QuantityOutcome::OracleError("per_trial without of".into());
    };
    if let Some(expected) = quantity.trials
        && measured.trials.len() != expected
    {
        return QuantityOutcome::Compared(Verdict {
            pass: false,
            severity: f64::INFINITY,
            detail: format!("{} trials, expected {expected}", measured.trials.len()),
        });
    }
    if measured.trials.is_empty() {
        return QuantityOutcome::Missing("no trials".into());
    }
    let mut worst: Option<Verdict> = None;
    for (index, (trial, raw)) in measured.trials.iter().zip(&rspice.trials).enumerate() {
        let actual = match evaluate(inner, variant, trial) {
            Ok(actual) => actual,
            Err(error) => return measure_failure(error),
        };
        let expected = match analytic_expectation(quantity, variant, raw, Some(index)) {
            Ok(expected) => expected,
            Err(error) => return QuantityOutcome::OracleError(error),
        };
        let mut verdict = compare(&actual, &expected, tolerance);
        verdict.detail = format!("trial {index}: {}", verdict.detail);
        if worst
            .as_ref()
            .is_none_or(|worst| verdict.severity > worst.severity)
        {
            worst = Some(verdict);
        }
    }
    QuantityOutcome::Compared(worst.expect("at least one trial"))
}

/// O3: replay RSpice's boundary inputs into Icarus and read the outputs back.
fn o3_observation(
    design: &Design,
    quantity: &Quantity,
    variant: &str,
    rspice: &Observation,
) -> Result<Observation, QuantityOutcome> {
    let tools = match oracle::icarus::discover() {
        Ok(tools) => tools,
        Err(absent) if oracle::oracles_required() => {
            return Err(QuantityOutcome::OracleError(absent.to_string()));
        }
        Err(absent) => return Err(QuantityOutcome::OracleAbsent(absent.to_string())),
    };
    let template_dir = design.o3_dir(variant);
    let template = fs::read_to_string(template_dir.join("tb.v"))
        .map_err(|error| QuantityOutcome::OracleError(format!("O3 template: {error}")))?;
    let inputs: Vec<String> = oracle::icarus::template_directive(&template, "rspice-o3-inputs")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect();
    let sources: Vec<String> = oracle::icarus::template_directive(&template, "rspice-o3-sources")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let tick = oracle::icarus::template_directive(&template, "rspice-o3-timescale")
        .and_then(|scale| match scale.as_str() {
            "1ps" => Some(1e-12),
            "1ns" => Some(1e-9),
            "1fs" => Some(1e-15),
            _ => None,
        })
        .unwrap_or(1e-12);
    let mut replay = BTreeMap::new();
    for net in &inputs {
        let trace = rspice.events.get(net).ok_or_else(|| {
            QuantityOutcome::Missing(format!("O3 input net {net} absent from the RSpice trace"))
        })?;
        replay.insert(net.clone(), trace.clone());
    }
    let testbench = oracle::icarus::render_testbench(&template, &replay, tick)
        .map_err(QuantityOutcome::OracleError)?;
    let vcd = oracle::icarus::run(&tools, &template_dir, &testbench, &sources, 600_000)
        .map_err(QuantityOutcome::OracleError)?;
    let traces = events::parse_vcd(&vcd).map_err(QuantityOutcome::OracleError)?;
    let _ = quantity;
    Ok(Observation {
        kind: "tran".into(),
        events: traces,
        ..Default::default()
    })
}

// ---------------------------------------------------------------------------
// capture
// ---------------------------------------------------------------------------

/// What `capture` did for one reference.
#[derive(Debug, Clone)]
pub struct CaptureReport {
    pub reference: String,
    pub status: String,
}

/// (Re)capture every reference of `oracle` in the selected designs, `jobs`
/// at a time where [`captures_in_parallel`] allows. Without `update`, a
/// reference must reproduce byte for byte. Reports keep the declared order.
pub fn capture(
    designs: &[String],
    oracle_id: &str,
    update: bool,
    jobs: usize,
) -> Result<Vec<CaptureReport>, String> {
    let designs = selected_designs(designs)?;
    let mut work: Vec<(usize, String)> = Vec::new();
    for (index, design) in designs.iter().enumerate() {
        let mut references: BTreeSet<String> = BTreeSet::new();
        for quantity in &design.tolerance.quantities {
            if quantity.oracle != oracle_id {
                continue;
            }
            if let Some(reference) = &quantity.reference {
                for variant in &quantity.variants {
                    if let Some(path) = reference.for_variant(variant) {
                        references.insert(path);
                    }
                }
            }
        }
        work.extend(references.into_iter().map(|reference| (index, reference)));
    }
    let jobs = if captures_in_parallel(oracle_id) {
        jobs
    } else {
        1
    };
    let order: Vec<usize> = (0..work.len()).collect();
    let mut statuses: Vec<Option<String>> = vec![None; work.len()];
    execute(
        &work,
        &order,
        jobs,
        |(design, reference)| match capture_one(&designs[*design], reference, oracle_id, update) {
            Ok(status) => status,
            Err(error) => format!("FAILED: {error}"),
        },
        |index, status| {
            statuses[index] = Some(status);
            Ok(())
        },
    )?;
    Ok(work
        .iter()
        .zip(statuses)
        .map(|((design, reference), status)| CaptureReport {
            reference: format!("{}/{reference}", designs[*design].slug),
            status: status.expect("every reference ran"),
        })
        .collect())
}

/// Whether one oracle's captures may run side by side. ngspice (O1, O5-O1),
/// Xyce (O4, O5-O4) and QSPICE (O8) write their tables and logs into a fresh
/// temporary directory per run, and what they leave beside the deck is named
/// per run (ngspice's control deck) or per deck (Xyce's `.NOISE` side file),
/// and every reference has its own deck. O2 is serial: every reference of one variant
/// builds the same `oracle/<v>.o2/` Verilog image in place and deletes it
/// after its run, so two captures of one variant would race on it.
pub fn captures_in_parallel(oracle_id: &str) -> bool {
    matches!(oracle_id, "O1" | "O5-O1" | "O4" | "O5-O4" | "O8")
}

fn capture_one(
    design: &Design,
    reference: &str,
    oracle_id: &str,
    update: bool,
) -> Result<String, String> {
    let path = design.dir.join(reference);
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("bad reference path")?;
    let deck = oracle::deck_for_reference(&design.dir, name)?;
    let stem = name.trim_end_matches(".out");
    let mut parts = stem.splitn(3, '.');
    let _variant = parts.next();
    let analysis = parts
        .next()
        .ok_or("reference name lacks an analysis")?
        .to_owned();
    let deck_source =
        fs::read_to_string(&deck).map_err(|error| format!("{}: {error}", deck.display()))?;
    // An oracle run is bounded by its analysis's case budget (at least
    // 10 min), or by the deck's own `* rspice-capture-timeout: <s>` where the
    // oracle is slower than RSpice (a transistor-level replay).
    let timeout = Duration::from_secs(
        match oracle::ngspice::directive(&deck_source, "rspice-capture-timeout") {
            Some(seconds) => seconds
                .parse::<u64>()
                .map_err(|_| format!("rspice-capture-timeout: {seconds} is not seconds"))?,
            None => design
                .analysis(&analysis)
                .map(|entry| entry.timeout_s.max(600))
                .unwrap_or(1800),
        },
    );
    let fingerprint = oracle::deck_fingerprint(&deck)?;
    let mut refused = None;
    let c5_pz = design.id() == "C5" && name == oracle::ngspice::C5_PZ && oracle_id == "O5-O1";
    let (producer, executable, version, sections, vcd) = match oracle_id {
        "O5-O1" if c5_pz => {
            let executable = oracle::ngspice::discover().map_err(|absent| absent.to_string())?;
            let version = oracle::ngspice::version(&executable)?;
            let sections = oracle::ngspice::c5_pz(&executable, &design.dir)?;
            (
                oracle::Producer::Ngspice,
                executable,
                version,
                sections,
                None,
            )
        }
        "O1" | "O5-O1" => {
            let executable = oracle::ngspice::discover().map_err(|absent| absent.to_string())?;
            let version = oracle::ngspice::version(&executable)?;
            let run = oracle::ngspice::run(&executable, &deck, timeout)?;
            refused = oracle::ngspice::refusal(&analysis, &run.log);
            let sections = if refused.is_some() {
                BTreeMap::new()
            } else {
                oracle::ngspice::sections(&analysis, &run.plots)?
            };
            (
                oracle::Producer::Ngspice,
                executable,
                version,
                sections,
                run.vcd,
            )
        }
        "O4" | "O5-O4" => {
            let executable = oracle::xyce::discover().map_err(|absent| absent.to_string())?;
            let version = oracle::xyce::version(&executable).unwrap_or_else(|_| "Xyce 7.10".into());
            let prn = oracle::xyce::run(&executable, &deck, timeout)?;
            let deck_source = fs::read_to_string(&deck).map_err(|error| error.to_string())?;
            let sections = oracle::xyce::sections(&analysis, &prn, &deck_source)?;
            (oracle::Producer::Xyce, executable, version, sections, None)
        }
        "O8" => {
            let executable = oracle::qspice::discover().map_err(|absent| absent.to_string())?;
            let run = oracle::qspice::run(&executable, &deck, timeout)?;
            if let Some(line) = oracle::qspice::refusal(&run.log) {
                return Err(format!("QSPICE does not take the deck whole: {line}"));
            }
            let version = oracle::qspice::version(&run.raw)?;
            let sections = oracle::qspice::sections(&analysis, &run.raw)?;
            (
                oracle::Producer::Qspice,
                executable,
                version,
                sections,
                None,
            )
        }
        "O2" => {
            let tools = oracle::cosim::discover().map_err(|absent| absent.to_string())?;
            let version = oracle::ngspice::version(&tools.ngspice)?;
            let run = oracle::cosim::run(&tools, &deck, timeout)?;
            let sections = oracle::ngspice::sections(&analysis, &run.plots)?;
            (
                oracle::Producer::Cosim,
                tools.ngspice.clone(),
                version,
                sections,
                run.vcd,
            )
        }
        other => return Err(format!("oracle {other} is not captured")),
    };
    // A transient table is kept to MAX_TRANSIENT_ROWS by uniform index,
    // except the spans the deck asks to keep whole (`* rspice-full-rows:`).
    let spans = oracle::full_row_spans(&deck_source)?;
    let mut sections = sections;
    for table in sections.values_mut() {
        if table.axis_name == "time" {
            oracle::decimate_keeping(table, oracle::MAX_TRANSIENT_ROWS, &spans);
        }
    }
    let mut header = vec![
        format!(
            "{}: {version}",
            match producer {
                oracle::Producer::Xyce => "xyce",
                oracle::Producer::Qspice => "qspice",
                _ => "ngspice",
            }
        ),
        format!(
            "executable-sha256: {}",
            oracle::executable_sha256(&executable)?
        ),
        oracle::binding_line(&fingerprint)
            .trim_start_matches("# ")
            .to_owned(),
    ];
    if c5_pz {
        oracle::ngspice::check_c5_roots(&sections)?;
        header.push(oracle::ngspice::c5_method());
    }
    match &refused {
        Some(reason) => header.push(format!("{}{reason}", oracle::REFUSED_PREFIX)),
        None => oracle::validate(&sections)?,
    }
    let text = oracle::render(producer, &header, &sections);
    let events_path = path.with_file_name(name.replace(".out", ".events.tsv"));
    let events_text = vcd
        .map(|vcd| -> Result<String, String> {
            let traces = events::parse_vcd(&vcd)?;
            Ok(events::write_events_tsv(&header, &traces))
        })
        .transpose()?;
    // A deck whose oracle cannot reproduce itself says so; its tables are then
    // verified by their header (same executable, same deck) and section
    // layout, not byte for byte.
    let stochastic = fs::read_to_string(&deck)
        .ok()
        .and_then(|source| oracle::ngspice::directive(&source, "rspice-stochastic"));
    let mut changed = Vec::new();
    for (target, content) in [(path.clone(), Some(text)), (events_path, events_text)] {
        let Some(content) = content else { continue };
        let existing = fs::read_to_string(&target).ok();
        if existing.as_deref() == Some(content.as_str()) {
            continue;
        }
        if !update
            && stochastic.is_some()
            && existing
                .as_deref()
                .is_some_and(|existing| same_layout(existing, &content))
        {
            continue;
        }
        if update {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            fs::write(&target, content).map_err(|error| error.to_string())?;
        }
        changed.push(
            target
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_owned(),
        );
    }
    Ok(match (changed.is_empty(), update, &stochastic) {
        (true, false, Some(why)) => {
            format!("same header and layout; values not byte-compared (stochastic: {why})")
        }
        (true, _, _) => "identical".into(),
        (false, true, _) => format!("written {}", changed.join(", ")),
        (false, false, _) => format!("DIFFERS {} (re-run with --update)", changed.join(", ")),
    })
}

/// Header lines, section labels, column headers and row counts agree.
fn same_layout(existing: &str, regenerated: &str) -> bool {
    let shape = |text: &str| -> Vec<String> {
        let mut shape = Vec::new();
        let mut rows = 0usize;
        for line in text.lines() {
            if line.starts_with('#') || line.starts_with("Index") {
                if rows > 0 {
                    shape.push(format!("rows {rows}"));
                    rows = 0;
                }
                shape.push(line.to_owned());
            } else {
                rows += 1;
            }
        }
        shape.push(format!("rows {rows}"));
        shape
    };
    shape(existing) == shape(regenerated)
}

/// A compact per-route count for the plan ledger (`interp 9P 4R 1W 2U`).
pub fn ledger_counts(rows: &[Row]) -> String {
    let mut counts: BTreeMap<Route, HashMap<Outcome, usize>> = BTreeMap::new();
    for row in rows {
        *counts
            .entry(row.route)
            .or_default()
            .entry(row.outcome)
            .or_default() += 1;
    }
    counts
        .into_iter()
        .map(|(route, counts)| {
            let mut text = route.token().to_owned();
            for (outcome, letter) in [
                (Outcome::Pass, 'P'),
                (Outcome::Refused, 'R'),
                (Outcome::Fail, 'F'),
                (Outcome::Wrong, 'W'),
                (Outcome::Unverified, 'U'),
            ] {
                if let Some(count) = counts.get(&outcome) {
                    text.push_str(&format!(" {count}{letter}"));
                }
            }
            text
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod c8_faults;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_selection_must_execute_every_requested_design() {
        let options = RunOptions {
            designs: vec!["C8".into()],
            variant: Some("sv".into()),
            analysis: Some("tran".into()),
            ..Default::default()
        };
        let selected = selection(&options).unwrap();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].id(), "C8");
        let cells = selected_cells(&options, &selected[0]);
        assert_eq!(cells.len(), 1);
        assert_eq!((&*cells[0].0, &*cells[0].1), ("sv", "tran"));

        let mut missing = options.clone();
        missing.variant = Some("missing-sv".into());
        assert!(selection(&missing).unwrap_err().contains("missing-sv"));
        missing.designs.clear();
        assert!(selection(&missing).unwrap_err().contains("no cells"));
        for (name, reason) in [
            ("bogus", "no design matches"),
            ("c08-ladder", "selected twice"),
            ("C7", "C7: no cells"),
        ] {
            let mut partial = options.clone();
            partial.designs.push(name.into());
            assert!(selection(&partial).unwrap_err().contains(reason));
        }
        let mut empty_shard = options;
        empty_shard.shard = Some((2, 2));
        assert!(selection(&empty_shard).unwrap_err().contains("empty shard"));
    }

    #[test]
    fn strict_shards_cover_every_c7_and_c8_transient_reference_once() {
        // Pin the independent inventory, including the O3 twin of C7's proto.
        // Deriving it from tolerance.toml would silently bless a removed oracle.
        for shards in [1, 2] {
            let mut remaining = BTreeMap::from([
                (
                    "C7/flat",
                    "proto:O6 proto:O3 tr30:O6 tr70:O6 tf70:O6 tf30:O6 vol:O6",
                ),
                (
                    "C7/tasks",
                    "proto:O6 proto:O3 tr30:O6 tr70:O6 tf70:O6 tf30:O6 vol:O6",
                ),
                ("C7/set", "tr30:O6 tr70:O6 tf70:O6 tf30:O6 vol:O6"),
                (
                    "C7/xcard",
                    "tr30:O6 tr70:O6 tf70:O1 tf30:O1 vol:O6 vcont:O1",
                ),
                ("C7/cont", "vcont:O6 rx_before:O6 rx_cont:O6 rx_after:O6"),
                ("C8/tr", "ovs:O6 codes:O6 xab:O7"),
                ("C8/va", "ovs:O6 codes:O6 xab:O7"),
                ("C8/wr", "ovs:O6 codes:O6 xab:O7"),
                (
                    "C8/sv",
                    "ovs:O6 codes:O6 xab:O7 sv_clock:O6 sv_biquad:O6 sv_codes:O6 sv_plateaus:O6",
                ),
                ("C8/sh", "sh_start:O6 sh_slew:O6 sh_hold:O6"),
            ]);
            for index in 1..=shards {
                let options = RunOptions {
                    designs: vec!["C7".into(), "C8".into()],
                    analysis: Some("tran".into()),
                    strict: true,
                    shard: Some((index, shards)),
                    ..Default::default()
                };
                let part = selection(&options).unwrap();
                assert!(!part.is_empty());
                for design in part {
                    for (variant, analysis, _) in selected_cells(&options, &design) {
                        assert_eq!(analysis, "tran");
                        let cell = format!("{}/{variant}", design.id());
                        let ids = remaining
                            .remove(cell.as_str())
                            .unwrap_or_else(|| panic!("unexpected or repeated {cell:?}"));
                        let pinned = ids
                            .split_whitespace()
                            .map(str::to_owned)
                            .collect::<Vec<_>>();
                        check_quantities(&design, &variant, &analysis, &pinned).unwrap();
                    }
                }
            }
            assert!(remaining.is_empty(), "missing cells {remaining:?}");
        }
    }

    #[test]
    fn mixed_baseline_preserves_the_identity_of_every_required_and_dormant_comparison() {
        use sha2::{Digest, Sha256};

        // The independent inventory for the three routes is identical. Sort
        // before hashing so changing declaration order alone has no effect.
        fn pin(mut ids: Vec<String>, count: usize, sha256: &str) {
            assert_eq!(ids.len(), count);
            ids.sort_unstable();
            assert_eq!(format!("{:x}", Sha256::digest(ids.concat())), sha256);
        }
        let (mut cells, mut positive, mut dormant) = (Vec::new(), Vec::new(), Vec::new());
        // Standalone P06 probes exercise the harness outside this baseline.
        let baseline: Vec<_> = (1..=12).map(|n| format!("C{n}")).collect();
        for design in selected_designs(&baseline).unwrap() {
            for (v, a) in design.cells() {
                let id = format!("{}/{v}/{a}", design.id());
                let negative = refusals::expected(design.id(), &v, &a).is_some();
                let host = requires_verilog_host(&design, &v, &a, false);
                cells.push(format!(
                    "{id}\t{}\t{}\n",
                    u8::from(negative),
                    u8::from(host)
                ));
                check_quantities(&design, &v, &a, &[]).unwrap();
                let list = if negative {
                    &mut dormant
                } else {
                    &mut positive
                };
                for q in design.quantities_for(&v, &a) {
                    list.push(format!("{id}\t{}:{}\n", q.id, q.oracle));
                }
            }
        }
        pin(
            cells,
            149,
            "b146c8a6f9b84e162d2ecaf5685b48f2516e43cf1d27d46a3ac8760ec066c2db",
        );
        pin(
            positive,
            513,
            "dfae4737fcde5e59489c610199d58ab1ac8fb055000b9f795f0979240a62f355",
        );
        pin(
            dormant,
            4,
            "170b8c0b979982b514a949eec1f9008b3f3f564083c083b37c79e1bd50d7c932",
        );
    }

    #[test]
    fn strict_quantity_inventory_is_exact_and_an_absent_reference_blocks_a_pass() {
        let mut design = selected_designs(&["C8".into()]).unwrap().remove(0);
        let mut pinned: Vec<_> = design
            .quantities_for("sv", "tran")
            .map(|q| format!("{}:{}", q.id, q.oracle))
            .collect();
        let check = |d: &Design, p: &[String]| check_quantities(d, "sv", "tran", p);
        check(&design, &pinned).unwrap();
        assert!(
            check(&design, &pinned[1..])
                .unwrap_err()
                .contains("unexpected")
        );
        design.tolerance.quantities.retain(|q| q.id != "codes");
        assert!(check(&design, &pinned).unwrap_err().contains("codes:O6"));
        pinned.push(pinned[0].clone());
        assert!(check(&design, &pinned).unwrap_err().contains("duplicate"));

        let cell = CellReport {
            design: "C8".into(),
            row: Row {
                variant: "sv".into(),
                analysis: "tran".into(),
                route: Route::Interp,
                outcome: Outcome::Pass,
                detail: "pending 1".into(),
            },
            dispatch: "simulation".into(),
            elapsed_s: 0.,
            quantities: vec![QuantityReport {
                name: "example (O3)".into(),
                passed: None,
                detail: "missing Icarus".into(),
                insensitive: None,
            }],
        };
        let normal = finish(&RunOptions::default(), &design, vec![cell.clone()]).unwrap();
        assert!(normal.findings.is_empty());
        let strict = RunOptions {
            strict: true,
            ..Default::default()
        };
        let report = finish(&strict, &design, vec![cell]).unwrap();
        assert!(report.findings.iter().any(|s| s.contains("missing Icarus")));
        assert!(
            report
                .findings
                .iter()
                .any(|s| s.contains("expected reports"))
        );
    }

    #[test]
    fn timed_finish_does_not_shorten_neighbors_or_accept_a_missing_last_read() {
        let design = selected_designs(&["C12".into()]).unwrap().remove(0);
        let analysis = design.analysis("tran").unwrap();
        let mut obs = Observation {
            axis: vec![0.0, 1.6e-3],
            ..Default::default()
        };
        let check = |variant: &str, obs: &Observation| {
            let finish = analysis
                .hdl_finish
                .as_ref()
                .filter(|finish| finish.variants.iter().any(|v| v == variant));
            validate_transient_window(&design.deck_path(variant, "tran"), obs, finish)
        };
        for variant in ["full", "fail", "oomr"] {
            check(variant, &obs).unwrap();
        }
        assert!(check("unrolled", &obs).is_err());
        obs.axis[1] = 1.5e-3;
        assert!(check("full", &obs).is_err());
        obs.axis[1] = 1.65e-3;
        check("unrolled", &obs).unwrap();
        assert!(check("fail", &obs).is_err());
    }

    #[test]
    fn strict_sar_finish_requires_the_final_conversion_and_exact_stop() {
        use rspice_core::backends::{DigitalBackend, ExecutionBackends};
        let design = selected_designs(&["C4".into()]).unwrap().remove(0);
        let mut control = CaseResult::new("interp", "simulation");
        control.rspice_rev = "candidate".into();
        control.backends = Some(ExecutionBackends {
            digital: vec![DigitalBackend::VerilogHost],
            ..Default::default()
        });
        let trace = (0..32)
            .flat_map(|k| {
                [
                    (k as f64 * 1e-6, "0".into()),
                    ((k as f64 + 0.95) * 1e-6, "1".into()),
                ]
            })
            .collect();
        control.results.push(Observation {
            kind: "tran".into(),
            axis: vec![0.0, 31.95e-6],
            events: BTreeMap::from([("eoc".into(), trace)]),
            ..Default::default()
        });
        let check = |r: &CaseResult, variant| {
            validate_result(
                r,
                Route::Interp,
                "candidate",
                &design,
                variant,
                "tran",
                false,
            )
        };
        for variant in ["full", "split"] {
            check(&control, variant).unwrap();
        }
        assert!(check(&control, "ports").is_err());
        let mut wrong = control.clone();
        wrong.results[0].axis[1] = 32e-6;
        check(&wrong, "ports").unwrap();
        assert!(check(&wrong, "full").is_err());
        wrong.results[0].axis[1] = 30.95e-6;
        assert!(check(&wrong, "split").is_err());
        let mut wrong = control.clone();
        wrong.results[0].events.get_mut("eoc").unwrap()[63].0 -= 1e-12;
        assert!(check(&wrong, "full").is_err());
        control.results[0]
            .events
            .get_mut("eoc")
            .unwrap()
            .drain(0..2);
        assert!(check(&control, "full").is_err());
    }

    #[test]
    fn strict_handoff_rejects_each_corrupted_c8_record_before_measurement() {
        use rspice_core::backends::{DigitalBackend, ExecutionBackends};
        let design = selected_designs(&["C8".into()]).unwrap().remove(0);
        let mut control = CaseResult::new("interp", "simulation");
        control.rspice_rev = "candidate".into();
        control.backends = Some(ExecutionBackends {
            digital: vec![DigitalBackend::VerilogHost],
            ..Default::default()
        });
        control.results.push(Observation {
            kind: "tran".into(),
            axis: vec![0., 1e-6, 2e-6, 700e-6],
            real: BTreeMap::from([("v(out)".into(), vec![0.; 4])]),
            // A same-tick pulse is legal, even if the settled value is zero.
            events: BTreeMap::from([("clk".into(), vec![(1e-6, "1".into()), (1e-6, "0".into())])]),
            ..Default::default()
        });
        let check = |r: &CaseResult| {
            validate_result(r, Route::Interp, "candidate", &design, "sv", "tran", false)
        };
        check(&control).unwrap();
        let reject = |edit: fn(&mut CaseResult), reason: &str| {
            let mut changed = control.clone();
            edit(&mut changed);
            let error = check(&changed).unwrap_err();
            assert!(error.contains(reason), "{error} should mention {reason}");
        };
        reject(|r| r.route = "unknown".into(), "unknown result route");
        reject(|r| r.route = "native".into(), "expected route");
        reject(|r| r.backends = None, "no backend");
        reject(
            |r| r.backends.as_mut().unwrap().digital.clear(),
            "digital Verilog host",
        );
        reject(|r| r.rspice_rev = "old".into(), "expected revision");
        reject(|r| r.results[0].kind = "ac".into(), "expected observations");
        reject(
            |r| r.results.push(r.results[0].clone()),
            "expected observations",
        );
        reject(|r| r.results[0].axis.swap(1, 2), "invalid tran axis");
        reject(
            |r| r.results[0].axis.iter_mut().for_each(|t| *t += 5e-6),
            "transient window",
        );
        reject(|r| r.results[0].axis[3] = f64::NAN, "invalid tran axis");
        reject(
            |r| r.results[0].real.get_mut("v(out)").unwrap().truncate(3),
            "3 samples",
        );
    }

    #[test]
    fn a_pole_zero_deck_lends_the_response_its_ac_range() {
        let dir = std::env::temp_dir().join(format!("rspice_ac_band_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let with_ac = dir.join("with.cir");
        std::fs::write(
            &with_ac,
            "* deck\nv1 in 0 ac 1\nr1 in 0 1k\n.ac dec 10 1 10meg\n.pz in 0 in 0 vol pz\n.end\n",
        )
        .unwrap();
        let without = dir.join("without.cir");
        std::fs::write(
            &without,
            "* deck\nv1 in 0 1\nr1 in 0 1k\n.pz in 0 in 0 vol pz\n.end\n",
        )
        .unwrap();
        let [start, stop] = deck_ac_band(&with_ac).expect("the .ac range");
        assert!((start - std::f64::consts::TAU).abs() < 1e-12, "{start}");
        assert!(
            (stop / (std::f64::consts::TAU * 1e7) - 1.0).abs() < 1e-12,
            "{stop}"
        );
        assert_eq!(deck_ac_band(&without), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn every_design_in_the_corpus_passes_its_integrity_checks() {
        let designs = selected_designs(&[]).expect("corpus loads");
        let mut findings = Vec::new();
        for design in &designs {
            findings.extend(integrity(design));
            let path = design.dir.join("outcomes.tsv");
            if !path.is_file() {
                findings.push(format!("{}: outcomes.tsv is missing", design.slug));
                continue;
            }
            match outcomes::read_locked(&path) {
                Ok(rows) => findings.extend(
                    outcomes::coverage(&rows, &design.cells())
                        .into_iter()
                        .map(|finding| format!("{}: {finding}", design.slug)),
                ),
                Err(error) => findings.push(format!("{}: {error}", design.slug)),
            }
        }
        assert!(
            findings.is_empty(),
            "corpus integrity:\n{}",
            findings.join("\n")
        );
    }

    #[test]
    fn every_cell_has_its_own_work_file() {
        let work = Path::new("work");
        let mut seen = BTreeSet::new();
        for design in selected_designs(&[]).expect("corpus loads") {
            for (variant, analysis) in design.cells() {
                assert!(
                    !variant.contains('.') && !analysis.contains('.'),
                    "{}: {variant} {analysis}",
                    design.slug
                );
                for o5 in [false, true] {
                    let path = work_file(work, &design, &variant, &analysis, o5);
                    assert!(seen.insert(path.clone()), "{} is shared", path.display());
                }
            }
        }
    }

    #[test]
    fn the_worker_route_gets_four_times_each_declared_budget() {
        assert_eq!(Route::Interp.time_allowance_factor(), 1);
        assert_eq!(Route::Native.time_allowance_factor(), 1);
        assert_eq!(Route::Worker.time_allowance_factor(), 4);
        let design = selected_designs(&["C6".to_owned()])
            .expect("corpus loads")
            .remove(0);
        let compiled = RunOptions {
            extended: true,
            ..RunOptions::default()
        };
        let worker = RunOptions {
            worker: Some(PathBuf::from("web")),
            ..compiled.clone()
        };
        let declared = selected_cells(&compiled, &design);
        let scaled = selected_cells(&worker, &design);
        assert!(!declared.is_empty());
        assert_eq!(declared.len(), scaled.len());
        for ((variant, analysis, budget), scaled) in declared.iter().zip(&scaled) {
            let entry = design.analysis(analysis).expect("declared");
            assert_eq!(*budget, entry.timeout_s, "{variant} {analysis}");
            assert_eq!(
                *scaled,
                (variant.clone(), analysis.clone(), 4 * entry.timeout_s)
            );
        }
    }

    fn task(design: usize, variant: &str, timeout_s: u64) -> Task {
        Task {
            design,
            variant: variant.to_owned(),
            analysis: "tran".to_owned(),
            timeout_s,
        }
    }

    #[test]
    fn untimed_cells_start_first_then_the_slowest() {
        let tasks = vec![
            task(0, "fast", 300),
            task(0, "new-small", 300),
            task(0, "slow", 300),
            task(1, "new-big", 1800),
            task(1, "tie-a", 300),
            task(1, "tie-b", 300),
        ];
        let previous = |task: &Task| match task.variant.as_str() {
            "fast" => Some(0.5),
            "slow" => Some(600.0),
            "tie-a" | "tie-b" => Some(10.0),
            _ => None,
        };
        let order: Vec<&str> = slowest_first(&tasks, previous)
            .into_iter()
            .map(|index| tasks[index].variant.as_str())
            .collect();
        assert_eq!(
            order,
            ["new-big", "new-small", "slow", "tie-a", "tie-b", "fast"]
        );
    }

    #[test]
    fn the_heaviest_designs_go_to_different_shards() {
        // Heaviest first, each to the lightest shard; equal weights keep
        // declared order, and a tie between shards goes to the first.
        assert_eq!(
            shard_assignment(&[100, 900, 300, 300, 50], 2),
            [1, 0, 1, 1, 1]
        );
        assert_eq!(
            shard_assignment(&[100, 900, 300, 300, 50], 3),
            [1, 0, 1, 2, 2]
        );
        assert_eq!(shard_assignment(&[7, 7], 1), [0, 0]);
        assert_eq!(shard_assignment(&[7], 4), [0]);
        assert_eq!(shard_assignment(&[5, 0, 0], 3), [0, 1, 2]);
    }

    #[test]
    fn every_design_runs_in_exactly_one_shard() {
        let options = RunOptions {
            extended: true,
            ..Default::default()
        };
        let designs = selected_designs(&[]).expect("corpus loads");
        let weights: Vec<u64> = designs
            .iter()
            .map(|design| {
                selected_cells(&options, design)
                    .iter()
                    .map(|cell| cell.2)
                    .sum()
            })
            .collect();
        for count in 1..=designs.len() + 1 {
            let assignment = shard_assignment(&weights, count);
            assert_eq!(assignment.len(), designs.len());
            assert!(assignment.iter().all(|&shard| shard < count), "{count}");
            if count <= designs.len() {
                for shard in 0..count {
                    assert!(assignment.contains(&shard), "{count} shards: {shard} empty");
                }
            }
        }
    }

    /// Run fake cells through the real queue and assembly at `jobs`; each
    /// design's rendered table, and the peak number running at once.
    fn assemble(tasks: &[Task], designs: usize, jobs: usize) -> (Vec<String>, usize) {
        let running = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let mut assembly = Assembly {
            pending: (0..designs)
                .map(|design| tasks.iter().filter(|task| task.design == design).count())
                .collect(),
            finished: vec![Vec::new(); designs],
        };
        let mut tables = vec![String::new(); designs];
        // Declared order, so the earliest cells, which run longest, finish last.
        let order: Vec<usize> = (0..tasks.len()).collect();
        execute(
            tasks,
            &order,
            jobs,
            |task| {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(task.timeout_s));
                running.fetch_sub(1, Ordering::SeqCst);
                CellReport {
                    design: format!("D{}", task.design),
                    row: Row {
                        variant: task.variant.clone(),
                        analysis: task.analysis.clone(),
                        route: Route::Interp,
                        outcome: Outcome::Pass,
                        detail: format!("{} ms", task.timeout_s),
                    },
                    dispatch: "simulation".into(),
                    elapsed_s: 0.0,
                    quantities: Vec::new(),
                }
            },
            |index, cell| {
                let design = tasks[index].design;
                if let Some(cells) = assembly.complete(design, index, cell) {
                    let rows: Vec<Row> = cells.into_iter().map(|cell| cell.row).collect();
                    tables[design] = outcomes::render(&rows);
                }
                Ok(())
            },
        )
        .unwrap();
        (tables, peak.load(Ordering::SeqCst))
    }

    #[test]
    fn reports_are_identical_for_any_job_count() {
        let tasks: Vec<Task> = (0..12)
            .map(|index| task(index % 3, &format!("v{index}"), 2 * (12 - index as u64)))
            .collect();
        let (serial, peak) = assemble(&tasks, 3, 1);
        assert_eq!(peak, 1);
        assert!(
            serial[0].contains("v0\ttran\tinterp\tpass\t24 ms\nv3\t"),
            "{}",
            serial[0]
        );
        for jobs in [2, 5, 16] {
            let (parallel, peak) = assemble(&tasks, 3, jobs);
            assert_eq!(parallel, serial, "jobs {jobs}");
            assert!(peak > 1 && peak <= jobs, "jobs {jobs}: peak {peak}");
        }
    }

    #[test]
    fn an_assembly_error_stops_the_queue() {
        let tasks: Vec<Task> = (0..20)
            .map(|index| task(0, &format!("v{index}"), 20))
            .collect();
        let order: Vec<usize> = (0..tasks.len()).collect();
        let started = AtomicUsize::new(0);
        let outcome = execute(
            &tasks,
            &order,
            2,
            |task| {
                started.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(task.timeout_s));
            },
            |_, ()| Err("lock timed out".to_owned()),
        );
        assert_eq!(outcome, Err("lock timed out".to_owned()));
        assert!(started.load(Ordering::SeqCst) <= 4, "{started:?}");
    }

    #[test]
    fn ledger_counts_group_by_route() {
        let row = |route, outcome| Row {
            variant: "v".into(),
            analysis: "a".into(),
            route,
            outcome,
            detail: String::new(),
        };
        let rows = vec![
            row(Route::Interp, Outcome::Pass),
            row(Route::Interp, Outcome::Pass),
            row(Route::Interp, Outcome::Refused),
            row(Route::Native, Outcome::Wrong),
        ];
        assert_eq!(ledger_counts(&rows), "interp 2P 1R; native 1W");
    }
}
