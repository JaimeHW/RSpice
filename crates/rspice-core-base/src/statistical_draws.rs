//! What a Monte Carlo trial drew, recorded where each draw is made.
//!
//! A trial's statistical values come from three places: the Monte Carlo
//! driver's own parameter sampler, a deck's statistical functions (`agauss`,
//! `gauss`, `unif`, `aunif`, `mc`, two-argument `limit`) as the parser and
//! flattener evaluate them, and a native Spectre statistics block's process
//! and mismatch samplers. Each records the quantity it varied and the value it
//! drew into the recorder the run on this thread installed, so a trial's
//! record states what was drawn rather than what a netlist difference
//! suggests. A thread outside a recording run records nothing and pays one
//! thread-local read per draw.
//!
//! A quantity is named the way its author names it, by its owner: a global
//! (process) parameter, a model card's parameter, or one instance's own copy
//! (mismatch is drawn per instance, so `X1.M1 · vth0` and `X1.M2 · vth0` are
//! two quantities). One trial may build its circuit more than once, for an
//! analysis and its prerequisites; every build draws the same values, so a
//! quantity is recorded once, at its first draw.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::log_scope::{self, LogScope, LogScopeGuard};

/// Whether a quantity varies once for the whole circuit, once per instance,
/// or by a part's stated tolerance.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum DrawKind {
    Process,
    Mismatch,
    Tolerance,
}

/// The reserved deck parameter carrying a local part's tolerance multiplier.
/// Preserve the spelling of the occurrence path across SPICE's case folding
/// and keep punctuation out of the parameter grammar.
#[must_use]
pub fn part_tolerance_parameter(path: &str, part: u64) -> String {
    use std::fmt::Write;
    let mut name = format!("__RSPICE_TOLX_{part}_");
    for byte in path.bytes() {
        write!(name, "{byte:02X}").expect("writing a string");
    }
    name
}

/// The schematic placement encoded by a generated tolerance parameter.
#[must_use]
pub fn tolerance_owner(name: &str) -> Option<String> {
    let (part, path) = name.strip_prefix("__RSPICE_TOLX_")?.split_once('_')?;
    part.parse::<u64>().ok()?;
    if !path.is_ascii() || path.is_empty() || !path.len().is_multiple_of(2) {
        return None;
    }
    let bytes = (0..path.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&path[at..at + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    String::from_utf8(bytes).ok()
}

/// Whose quantity a draw varies.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum DrawOwner {
    /// A parameter of the whole circuit.
    Global,
    /// One device, part or subcircuit instance, by its hierarchical path.
    Instance(String),
    /// A model card, by its name.
    Model(String),
}

/// The distribution a quantity is drawn from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DrawDistribution {
    Gaussian,
    Uniform,
    Lognormal,
    /// Nominal plus or minus the spread, nothing between: a worst-case
    /// study, or a two-argument `limit`.
    TwoPoint,
    /// A density the deck draws itself with `.DISTRIBUTION`; the spread is
    /// the deviation it calls 1.
    Listed,
}

/// A quantity's spread in its own unit: a standard deviation, or the half
/// width of a range.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum DrawSpread {
    StandardDeviation(f64),
    HalfRange(f64),
}

impl DrawSpread {
    #[must_use]
    pub const fn value(self) -> f64 {
        match self {
            Self::StandardDeviation(value) | Self::HalfRange(value) => value,
        }
    }
}

/// One quantity a trial varied, as its author states it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VariedQuantity {
    /// What the author calls it: `vth0`, `rsh`, `dvthn`.
    pub parameter: String,
    pub owner: DrawOwner,
    pub kind: DrawKind,
    pub distribution: DrawDistribution,
    pub spread: DrawSpread,
    /// The spread as authored, in percent of the nominal, where the author
    /// stated it as a percentage.
    pub percent: Option<f64>,
    /// Whether the drawn value is a fraction of a model card's own value (a
    /// model card parameter varied by a percentage) rather than a value in
    /// the parameter's unit.
    pub relative: bool,
    /// The value the deterministic run uses.
    pub nominal: f64,
}

impl VariedQuantity {
    /// Give a generated multiplier its schematic identity in trial records
    /// and exports. Ordinary .TOLERANCE parameters keep their deck names.
    #[must_use]
    pub fn as_part_tolerance(mut self) -> Self {
        self.kind = DrawKind::Tolerance;
        if let Some(path) = tolerance_owner(&self.parameter) {
            self.owner = DrawOwner::Instance(path);
            self.parameter = "multiplier".to_owned();
        }
        self
    }

    /// Which quantity this is: its owner and parameter, whose names a deck
    /// matches without regard to case.
    #[must_use]
    pub fn key(&self) -> QuantityKey {
        let (tag, owner) = match &self.owner {
            DrawOwner::Global => (0, String::new()),
            DrawOwner::Instance(path) => (1, path.to_ascii_uppercase()),
            DrawOwner::Model(name) => (2, name.to_ascii_uppercase()),
        };
        QuantityKey(tag, owner, self.parameter.to_ascii_uppercase())
    }
}

/// A quantity's identity, for finding it among many.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct QuantityKey(u8, String, String);

/// One quantity and the value one trial drew for it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Draw {
    pub quantity: VariedQuantity,
    pub value: f64,
}

/// Everything one trial drew, in the order it first drew each quantity.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct TrialDraws {
    pub draws: Vec<Draw>,
    /// Draws of a deck's statistical functions made outside any definition
    /// that names what they vary, so they cannot be named here.
    pub unattributed: usize,
    #[serde(skip)]
    recorded: HashSet<QuantityKey>,
}

impl PartialEq for TrialDraws {
    fn eq(&self, other: &Self) -> bool {
        self.draws == other.draws && self.unattributed == other.unattributed
    }
}

impl TrialDraws {
    /// Record `draw`, unless the trial drew its quantity already.
    pub fn add(&mut self, draw: Draw) {
        if self.recorded.insert(draw.quantity.key()) {
            self.draws.push(draw);
        }
    }

    /// Take back what was recorded for `parameter` of `owner`, its second
    /// draw and the later ones included.
    fn remove(&mut self, owner: &DrawOwner, parameter: &str) {
        let Some(first) = self
            .draws
            .iter()
            .map(|draw| &draw.quantity)
            .find(|quantity| {
                quantity.owner == *owner && quantity.parameter.eq_ignore_ascii_case(parameter)
            })
        else {
            return;
        };
        let QuantityKey(tag, owner, parameter) = first.key();
        let mut name = parameter.clone();
        for number in 2.. {
            if !self.recorded.remove(&QuantityKey(tag, owner.clone(), name)) {
                break;
            }
            name = format!("{parameter} {number}");
        }
        self.draws
            .retain(|draw| self.recorded.contains(&draw.quantity.key()));
    }
}

/// What every trial of a Monte Carlo run drew: one row per trial, one column
/// per quantity any trial drew, in the order the quantities were first drawn.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MonteCarloDraws {
    pub quantities: Vec<VariedQuantity>,
    /// Each row's trial, numbered from zero as the run requested it.
    pub trials: Vec<usize>,
    /// One column per quantity, one value per row; NaN where that trial did
    /// not draw that quantity.
    pub columns: Vec<Vec<f64>>,
    /// The most draws one trial made that nothing named.
    pub unattributed: usize,
}

impl MonteCarloDraws {
    /// Gather each trial's draws, in trial order.
    #[must_use]
    pub fn from_trials(mut trials: Vec<(usize, TrialDraws)>) -> Self {
        trials.sort_by_key(|(trial, _)| *trial);
        let rows = trials.len();
        let mut gathered = Self {
            trials: trials.iter().map(|(trial, _)| *trial).collect(),
            ..Self::default()
        };
        let mut columns: HashMap<QuantityKey, usize> = HashMap::new();
        for (row, (_, drawn)) in trials.into_iter().enumerate() {
            gathered.unattributed = gathered.unattributed.max(drawn.unattributed);
            for draw in drawn.draws {
                let column = *columns.entry(draw.quantity.key()).or_insert_with(|| {
                    gathered.quantities.push(draw.quantity.clone());
                    gathered.columns.push(vec![f64::NAN; rows]);
                    gathered.columns.len() - 1
                });
                gathered.columns[column][row] = draw.value;
            }
        }
        gathered
    }

    /// What trial `trial` drew, quantity by quantity, where it drew.
    #[must_use]
    pub fn row(&self, trial: usize) -> Option<Vec<f64>> {
        let row = self.trials.iter().position(|&each| each == trial)?;
        Some(self.columns.iter().map(|column| column[row]).collect())
    }
}

/// Where one trial records what it drew.
///
/// Shared, because a trial may build its circuit on a thread it hands work
/// to, inside the trial's log scope.
#[derive(Debug, Clone, Default)]
pub struct DrawRecorder(Arc<Mutex<TrialDraws>>);

impl DrawRecorder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record on this thread, and on every thread it hands work to, until
    /// the guard is dropped. A recorder installed inside another's scope
    /// takes the draws until its guard drops.
    #[must_use]
    pub fn install(&self) -> LogScopeGuard {
        let scope = log_scope::capture().unwrap_or_else(|| LogScope::new(Arc::new(())));
        log_scope::enter(Some(scope.recording_draws(self.clone())))
    }

    /// Everything recorded so far.
    #[must_use]
    pub fn snapshot(&self) -> TrialDraws {
        self.lock().clone()
    }

    /// Record what a trial solved elsewhere drew, in its order.
    pub fn add(&self, drawn: TrialDraws) {
        let mut own = self.lock();
        own.unattributed += drawn.unattributed;
        for draw in drawn.draws {
            own.add(draw);
        }
    }

    /// Everything recorded so far, leaving the recorder empty.
    #[must_use]
    pub fn take(&self) -> TrialDraws {
        std::mem::take(&mut *self.lock())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TrialDraws> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl LogScope {
    /// The same run, recording what it draws in `recorder`, on this thread
    /// and on every thread it hands work to.
    #[must_use]
    pub fn recording_draws(mut self, recorder: DrawRecorder) -> Self {
        self.draws = Some(Arc::new(recorder));
        self
    }
}

fn with_recorder<R>(read: impl FnOnce(&DrawRecorder) -> R) -> Option<R> {
    log_scope::with_current(|scope| {
        scope
            .draws
            .as_ref()
            .and_then(|draws| draws.downcast_ref::<DrawRecorder>())
            .map(read)
    })
    .flatten()
}

/// Whether the run on this thread records its draws, so a draw site can
/// skip working out what it would record.
#[must_use]
pub fn is_recording() -> bool {
    with_recorder(|_| ()).is_some()
}

/// Record that the run on this thread drew `draw`, if the run records.
pub fn record(draw: impl FnOnce() -> Draw) {
    let _ = with_recorder(|recorder| recorder.lock().add(draw()));
}

/// Take back what the run on this thread recorded for `parameter` of `owner`,
/// as its definition is replaced or is about to be evaluated again.
pub fn forget(owner: &DrawOwner, parameter: &str) {
    let _ = with_recorder(|recorder| recorder.lock().remove(owner, parameter));
}

/// The definition a deck's statistical function is being evaluated for, and
/// the draws it has made so far.
struct Frame {
    owner: DrawOwner,
    parameter: String,
    kind: DrawKind,
    drawn: Vec<(String, DrawDistribution, DrawSpread, f64, f64)>,
}

thread_local! {
    static FRAMES: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
}

/// What names a deck's statistical draws while a definition is evaluated.
///
/// Its draws are recorded by [`DrawLabel::commit`], once the definition's
/// value stands; a guard dropped without it (an evaluation that failed and
/// will be retried) records nothing, unless it was made by [`label_kept`].
pub struct DrawLabel {
    depth: usize,
    /// Record the draws when the guard drops, however it drops.
    kept: bool,
    // The frame lives in thread-local state, so the guard stays on its thread.
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Name the statistical draws made until the label commits or drops: the
/// definition of `parameter` owned by `owner`. `None`, and nothing to do,
/// when the run on this thread does not record.
#[must_use]
pub fn label(owner: DrawOwner, parameter: &str, kind: DrawKind) -> Option<DrawLabel> {
    if !is_recording() {
        return None;
    }
    let depth = FRAMES
        .try_with(|frames| {
            let mut frames = frames.borrow_mut();
            frames.push(Frame {
                owner,
                parameter: parameter.to_owned(),
                kind,
                drawn: Vec::new(),
            });
            frames.len()
        })
        .ok()?;
    Some(DrawLabel {
        depth,
        kept: false,
        _thread_bound: std::marker::PhantomData,
    })
}

/// [`label`], recording its draws whenever it drops: for a definition with
/// many ways out, such as an element as the circuit is built, whose draws
/// stand on every one of them.
#[must_use]
pub fn label_kept(owner: DrawOwner, parameter: &str, kind: DrawKind) -> Option<DrawLabel> {
    let mut label = label(owner, parameter, kind)?;
    label.kept = true;
    Some(label)
}

impl DrawLabel {
    /// The definition's value stands: record what it drew. A parameter that
    /// drew more than once names its later draws `parameter 2`, `parameter 3`.
    pub fn commit(mut self) {
        self.kept = true;
    }

    fn record_frame(&self) {
        let frame = self.pop();
        let Some(frame) = frame else {
            return;
        };
        let mut seen: Vec<(String, usize)> = Vec::new();
        for (parameter, distribution, spread, nominal, value) in frame.drawn {
            let parameter = match seen
                .iter_mut()
                .find(|(name, _)| name.eq_ignore_ascii_case(&parameter))
            {
                Some((_, count)) => {
                    *count += 1;
                    format!("{parameter} {count}")
                }
                None => {
                    seen.push((parameter.clone(), 1));
                    parameter
                }
            };
            record(|| Draw {
                quantity: VariedQuantity {
                    parameter,
                    owner: frame.owner.clone(),
                    kind: frame.kind,
                    distribution,
                    spread,
                    percent: None,
                    relative: false,
                    nominal,
                },
                value,
            });
        }
    }

    fn pop(&self) -> Option<Frame> {
        FRAMES
            .try_with(|frames| {
                let mut frames = frames.borrow_mut();
                (frames.len() >= self.depth).then(|| {
                    frames.truncate(self.depth);
                    frames.pop()
                })?
            })
            .ok()
            .flatten()
    }
}

impl Drop for DrawLabel {
    fn drop(&mut self) {
        if self.kept {
            self.record_frame();
        } else {
            let _ = self.pop();
        }
    }
}

/// Name the draws the innermost [`label`] takes from here on `parameter`:
/// for a definition that sets several parameters, such as a model card.
pub fn relabel(parameter: &str) {
    let _ = FRAMES.try_with(|frames| {
        if let Some(frame) = frames.borrow_mut().last_mut() {
            parameter.clone_into(&mut frame.parameter);
        }
    });
}

/// Record one draw of a deck's statistical function: its distribution and
/// spread about `nominal`, and the value it returned. It belongs to the
/// innermost definition a [`label`] names; outside any, it is counted as a
/// draw nothing names.
pub fn record_function_draw(
    distribution: DrawDistribution,
    spread: DrawSpread,
    nominal: f64,
    value: f64,
) {
    if !is_recording() {
        return;
    }
    let labelled = FRAMES
        .try_with(|frames| {
            let mut frames = frames.borrow_mut();
            let frame = frames.last_mut()?;
            let parameter = frame.parameter.clone();
            frame
                .drawn
                .push((parameter, distribution, spread, nominal, value));
            Some(())
        })
        .ok()
        .flatten()
        .is_some();
    if !labelled {
        let _ = with_recorder(|recorder| recorder.lock().unattributed += 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quantity(parameter: &str, owner: DrawOwner) -> VariedQuantity {
        VariedQuantity {
            parameter: parameter.to_owned(),
            owner,
            kind: DrawKind::Mismatch,
            distribution: DrawDistribution::Gaussian,
            spread: DrawSpread::StandardDeviation(0.01),
            percent: None,
            relative: false,
            nominal: 0.4,
        }
    }

    #[test]
    fn a_trial_records_each_quantity_once_on_every_thread_it_hands_work_to() {
        let recorder = DrawRecorder::new();
        {
            let _trial = recorder.install();
            let scope = log_scope::capture();
            std::thread::scope(|threads| {
                threads.spawn(|| {
                    let _entered = log_scope::enter(scope);
                    record(|| Draw {
                        quantity: quantity("vth0", DrawOwner::Instance("X1.M1".into())),
                        value: 0.41,
                    });
                });
            });
            // A second build draws the same quantity again; the first stands.
            record(|| Draw {
                quantity: quantity("VTH0", DrawOwner::Instance("x1.m1".into())),
                value: 0.41,
            });
            record(|| Draw {
                quantity: quantity("vth0", DrawOwner::Instance("X1.M2".into())),
                value: 0.39,
            });
        }
        record(|| Draw {
            quantity: quantity("vth0", DrawOwner::Global),
            value: 1.0,
        });
        let drawn = recorder.take();
        assert_eq!(drawn.draws.len(), 2);
        assert_eq!(drawn.draws[0].value, 0.41);
        assert_eq!(
            drawn.draws[1].quantity.owner,
            DrawOwner::Instance("X1.M2".into())
        );
    }

    #[test]
    fn a_function_draw_takes_the_name_of_the_definition_that_stood() {
        let recorder = DrawRecorder::new();
        let _trial = recorder.install();
        let spread = DrawSpread::StandardDeviation(0.1);
        {
            // An evaluation that failed and will be retried records nothing.
            let _failed = label(DrawOwner::Global, "p", DrawKind::Process);
            record_function_draw(DrawDistribution::Gaussian, spread, 1.0, 1.2);
        }
        let stood = label(DrawOwner::Global, "p", DrawKind::Process).expect("recording");
        record_function_draw(DrawDistribution::Gaussian, spread, 1.0, 0.9);
        record_function_draw(
            DrawDistribution::Uniform,
            DrawSpread::HalfRange(0.2),
            2.0,
            2.1,
        );
        relabel("q");
        record_function_draw(
            DrawDistribution::Uniform,
            DrawSpread::HalfRange(0.2),
            2.0,
            1.9,
        );
        stood.commit();
        record_function_draw(DrawDistribution::Gaussian, spread, 1.0, 1.0);
        let drawn = recorder.take();
        let named: Vec<_> = drawn
            .draws
            .iter()
            .map(|draw| (draw.quantity.parameter.as_str(), draw.value))
            .collect();
        assert_eq!(named, [("p", 0.9), ("p 2", 2.1), ("q", 1.9)]);
        assert_eq!(drawn.unattributed, 1);
    }

    #[test]
    fn a_run_gathers_each_trials_draws_into_one_column_per_quantity() {
        let draw = |parameter: &str, owner: DrawOwner, value: f64| Draw {
            quantity: quantity(parameter, owner),
            value,
        };
        let mut late = TrialDraws::default();
        late.add(draw("vth0", DrawOwner::Instance("M2".into()), 0.38));
        late.add(draw("vth0", DrawOwner::Instance("M1".into()), 0.42));
        let mut early = TrialDraws::default();
        early.add(draw("vth0", DrawOwner::Instance("M1".into()), 0.41));
        let gathered = MonteCarloDraws::from_trials(vec![(7, late), (3, early)]);
        assert_eq!(gathered.trials, [3, 7]);
        assert_eq!(
            gathered.quantities[0].owner,
            DrawOwner::Instance("M1".into())
        );
        assert_eq!(gathered.columns[0], [0.41, 0.42]);
        assert!(gathered.columns[1][0].is_nan());
        assert_eq!(gathered.columns[1][1], 0.38);
        assert_eq!(gathered.row(7).map(|row| row[1]), Some(0.38));
    }

    #[test]
    fn outside_a_recording_run_nothing_is_labelled() {
        assert!(label(DrawOwner::Global, "p", DrawKind::Process).is_none());
        record_function_draw(
            DrawDistribution::Gaussian,
            DrawSpread::StandardDeviation(1.0),
            0.0,
            0.5,
        );
    }
}
