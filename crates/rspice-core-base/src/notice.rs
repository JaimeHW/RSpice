//! What a run raised and went on to complete with.
//!
//! The engine says these things in its log, as prose, for whoever is watching
//! the run. A notice is the same event in a shape a reader can act on: the
//! element, the parameter, the value asked for and the value used. The host
//! that runs an analysis keeps a [`NoticeCollector`] in the run's
//! [`log_scope`], which the engine enters on every thread it
//! hands part of the run to; where no run collects, recording a notice costs
//! one thread-local read.
//!
//! Notices are deduplicated as they are recorded. A shared model card is
//! clamped once per bind, but a sweep or a Monte Carlo run binds it once per
//! point, and the reader needs the clamp once with the points it occurred at,
//! not ten thousand times. The point is the scope's, the label the run's log
//! lines carry: `sample 12`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, hash_map};
use std::sync::{Arc, Mutex};

use crate::log_scope::{self, LogLine, LogScope, LogScopeGuard};

/// One advisory a run raised.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum EngineNotice {
    /// A parameter outside the range its model can evaluate, replaced by a
    /// value it can.
    ParameterReplaced(ParameterReplacement),
    /// An operating-point convergence aid reached a solution.
    ConvergenceAid(ContinuationAid),
    /// The transient stepper was held at its minimum timestep by an element's
    /// scheduled activations.
    TimestepFloor(TimestepFloor),
    /// A mixed boundary converts against a supply the deck did not state.
    BoundarySupply {
        /// The boundary net, as the deck names it.
        boundary: String,
        kind: BoundarySupplyKind,
        /// The level it converts against, in volts.
        level: f64,
        /// The rail an inferred supply was taken from, or the template whose
        /// card holds a static one.
        from: Option<String>,
    },
    /// Windings that close a loop of fixed DC branch voltages, which shorted
    /// windings leave without a unique DC solution, given a resistance in the
    /// DC solve in place of the short, as QSPICE gives every inductor.
    DcInductorLoop {
        /// The windings, as the deck names them.
        inductors: Vec<String>,
        /// The resistance the DC solve gives each, in ohms.
        resistance: f64,
    },
    /// Capacitors the initial-condition solve held at their start, their IC=
    /// voltage or 0 V without one, because once the windings hold their
    /// initial currents nothing else sets their nodes.
    HeldCapacitors {
        /// The capacitors, as the engine names them.
        capacitors: Vec<String>,
        /// The node of each that nothing else sets, in the same order.
        nodes: Vec<String>,
        /// Whether any of them has an IC= voltage of its own.
        initial_voltages: bool,
    },
    /// A pwl table whose corners overlap: with an absolute input_domain, a
    /// segment of x_array is shorter than two corner half-widths, so the
    /// output jumps at that segment's midpoint. ngspice runs it and warns
    /// "Violation of 50% rule in breakpoints".
    OverlappingCorners {
        /// The pwl or pwlts instance, as the engine names it.
        element: String,
        /// The corner half-width, after the code model's clamp.
        input_domain: f64,
        /// The first such segment's ends.
        from: f64,
        to: f64,
    },
    /// A microstrip asks for formulas its kind does not have, and runs with
    /// the default ones.
    MicrostripFormulas {
        /// The microstrip, as the engine names it.
        element: String,
        choice: FormulaChoice,
    },
    /// A microstrip sets `TRANMODEL`, ngspice's choice of a transient model,
    /// which has nothing to choose here.
    MicrostripTransientModel {
        /// The microstrip, as the engine names it.
        element: String,
    },
    /// A converter sampled with its high reference at or below its low one,
    /// so its word clamped and its over-range flag went high.
    ConverterReference {
        /// The converter, as the engine names it.
        element: String,
        /// When it first sampled so, in seconds. Only a transient's accepted
        /// timepoints report it: a bias point's iterations read references
        /// that are not solved yet.
        time: f64,
    },
    /// PSpice U-devices whose pins at analog nodes convert through RSpice's
    /// default converters, at each device's DPWR supply, because the deck
    /// does not define the interface PSpice would put there.
    DefaultInterfaces {
        /// The devices, as the engine names them.
        devices: Vec<String>,
        /// The I/O models and interface subcircuits they name that the deck
        /// does not define.
        missing: Vec<String>,
        /// The devices among them that name no I/O model.
        unnamed: Vec<String>,
    },
    /// How near its file the rational model an N-port runs in a time-domain
    /// analysis is. A model past the fit tolerance is worth a reader's
    /// attention; one within it is for whoever asks what the last run fitted.
    NPortFit {
        /// The block, as the engine names it.
        element: String,
        /// Its file, as the deck names it.
        file: String,
        poles: usize,
        /// Whether the block sets the model's order, so the fit could not
        /// add poles.
        order_set: bool,
        /// The model's largest difference from the file, and the tolerance,
        /// both as shares of the file's value.
        difference: f64,
        tolerance: f64,
        /// Where the difference is largest, in hertz.
        frequency_hz: f64,
    },
    /// What passivity asked of an N-port's rational model.
    NPortPassive {
        /// The block, as the engine names it.
        element: String,
        /// Its file, as the deck names it.
        file: String,
        outcome: NPortPassivity,
    },
    /// An N-port's file does not reach down to DC, and what its operating
    /// point and lower frequencies use.
    NPortBelowData {
        /// The block, as the engine names it.
        element: String,
        /// Its file, as the deck names it.
        file: String,
        /// The file's lowest frequency, in hertz.
        lowest_hz: f64,
        /// Whether the block carries the phase down to DC.
        unwrapped: bool,
    },
    /// An N-port with gain whose file has no noise data, which adds no
    /// noise.
    NPortNoNoise {
        /// The block, as the engine names it.
        element: String,
        /// Its file, as the deck names it.
        file: String,
    },
}

/// What making an N-port's rational model passive did to it.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum NPortPassivity {
    /// The model was changed until it was passive.
    Made {
        /// Its largest difference from the file afterwards, and the fit
        /// tolerance, both as shares of the file's value.
        difference: f64,
        tolerance: f64,
        /// Where the difference is largest, in hertz.
        frequency_hz: f64,
        /// Whether the block sets the model's order, so the fit could not
        /// add poles.
        order_set: bool,
        /// How far its DC response moved from the file's, as a share of the
        /// signal, where the change could not keep it: the operating point
        /// reads the file, so a transient starts that far from it.
        dc_difference: Option<f64>,
    },
    /// No passive model was found near the file, so the model gains this
    /// much, at this frequency in hertz.
    Gains { gain: f64, frequency_hz: f64 },
}

impl NPortPassivity {
    /// Whether the model stayed within the fit tolerance and kept its DC
    /// response, so nothing asked for was lost.
    pub fn within_tolerance(&self) -> bool {
        matches!(self, Self::Made { difference, tolerance, dc_difference: None, .. } if difference <= tolerance)
    }
}

/// A share as a sentence writes it: `4.3 %`.
fn percent(share: f64) -> String {
    let value = 100.0 * share;
    if value == 0.0 || !value.is_finite() {
        return format!("{value} %");
    }
    // Two significant digits; a whole number keeps all of its own.
    let digits = (1.0 - value.abs().log10().floor()).max(0.0) as usize;
    let rounded = format!("{value:.digits$}");
    let trimmed = if rounded.contains('.') {
        rounded.trim_end_matches('0').trim_end_matches('.')
    } else {
        &rounded
    };
    format!("{trimmed} %")
}

/// A frequency as a sentence writes it: `300 kHz`, `6 GHz`.
pub fn frequency_text(hz: f64) -> String {
    let (value, unit) = if hz >= 1e9 {
        (hz / 1e9, "GHz")
    } else if hz >= 1e6 {
        (hz / 1e6, "MHz")
    } else if hz >= 1e3 {
        (hz / 1e3, "kHz")
    } else {
        (hz, "Hz")
    };
    let rounded = format!("{value:.3}");
    let trimmed = rounded.trim_end_matches('0').trim_end_matches('.');
    format!("{trimmed} {unit}")
}

/// What [`EngineNotice::NPortBelowData`] says of the block it names.
pub fn nport_below_data_message(file: &str, lowest_hz: f64, unwrapped: bool) -> String {
    let lowest = frequency_text(lowest_hz);
    if unwrapped {
        format!(
            "'{file}' starts at {lowest}. DC and lower frequencies use its {lowest} values, \
             with their phase carried down to DC."
        )
    } else {
        format!("'{file}' starts at {lowest}. DC and lower frequencies use its {lowest} values.")
    }
}

/// What [`EngineNotice::NPortNoNoise`] says of `block`, as its reader names
/// it.
pub fn nport_no_noise_message(file: &str, block: &str) -> String {
    format!("'{file}' has gain and no noise data, so {block} adds no noise.")
}

/// Why a rational model can stay further from its file than the tolerance.
fn nport_fit_cause(order_set: bool) -> &'static str {
    if order_set {
        "The block sets the model's order; a higher one can follow the file more closely."
    } else {
        "The file may hold more delay than the fit follows, or data that is not causal."
    }
}

/// What [`EngineNotice::NPortFit`] says of the block it names, when its model
/// is past the tolerance.
pub fn nport_fit_message(
    file: &str,
    poles: usize,
    order_set: bool,
    difference: f64,
    tolerance: f64,
    frequency_hz: f64,
) -> String {
    format!(
        "A rational model of '{file}' with {poles} pole{} is still {} from the file at {} (the \
         tolerance is {}). {}",
        if poles == 1 { "" } else { "s" },
        percent(difference),
        frequency_text(frequency_hz),
        percent(tolerance),
        nport_fit_cause(order_set),
    )
}

/// What the last run's fit of a block came to, for the reader of its
/// settings.
pub fn nport_fitted_message(poles: usize, difference: f64, frequency_hz: f64) -> String {
    let model = match poles {
        0 => "a constant".to_owned(),
        1 => "1 pole".to_owned(),
        poles => format!("{poles} poles"),
    };
    format!(
        "The last run fitted {model}; the worst error was {} at {}.",
        percent(difference),
        frequency_text(frequency_hz)
    )
}

/// What [`EngineNotice::NPortPassive`] says of the block it names.
pub fn nport_passive_message(file: &str, outcome: NPortPassivity) -> String {
    match outcome {
        NPortPassivity::Made {
            difference,
            tolerance,
            frequency_hz,
            order_set,
            dc_difference,
        } => {
            let missed = difference > tolerance;
            let mut message = format!(
                "The transient model of '{file}' was made passive; it differs from the file by \
                 at most {}",
                percent(difference)
            );
            if missed {
                message.push_str(&format!(
                    " (at {}), more than the {} tolerance",
                    frequency_text(frequency_hz),
                    percent(tolerance)
                ));
            }
            if let Some(dc) = dc_difference {
                message.push_str(&format!(
                    ". The operating point and the start of a transient can differ by up to {}",
                    percent(dc)
                ));
            }
            message.push('.');
            if missed {
                message.push(' ');
                message.push_str(nport_fit_cause(order_set));
            }
            message
        }
        NPortPassivity::Gains { gain, frequency_hz } => format!(
            "No passive model was found near '{file}'; its transient model gains {gain:.4} at \
             {}, so a circuit that closes a loop around it may grow without bound.",
            frequency_text(frequency_hz)
        ),
    }
}

/// What [`EngineNotice::HeldCapacitors`] says: which capacitors start where,
/// and which nodes nothing else sets.
pub fn held_capacitors_message(
    capacitors: &[&str],
    nodes: &[&str],
    initial_voltages: bool,
) -> String {
    fn listed(names: &[&str]) -> String {
        match names {
            [] => String::new(),
            [one] => (*one).to_owned(),
            [head @ .., last] => format!("{} and {last}", head.join(", ")),
        }
    }
    let one = capacitors.len() == 1;
    let nodes = format!(
        "{} {}",
        if nodes.len() == 1 { "node" } else { "nodes" },
        listed(nodes)
    );
    if initial_voltages {
        format!(
            "Nothing else sets {nodes} at the initial-condition solve, so {} {}",
            listed(capacitors),
            if one {
                "starts at its initial voltage"
            } else {
                "start at their initial voltages, and at 0 V where they have none"
            }
        )
    } else {
        format!(
            "{} {} no initial voltage, and nothing else sets {nodes} at the \
             initial-condition solve, so {} at 0 V",
            listed(capacitors),
            if one { "has" } else { "have" },
            if one { "it starts" } else { "they start" }
        )
    }
}

/// What [`EngineNotice::OverlappingCorners`] says.
pub fn overlapping_corners_message(element: &str, input_domain: f64, from: f64, to: f64) -> String {
    format!(
        "{element}: input_domain={input_domain} is more than half of the x_array segment from \
         {from} to {to}, so neighbouring corners overlap and the output jumps at the \
         segment's midpoint"
    )
}

/// A choice among published formulas that a device does not have.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FormulaChoice {
    /// What kind of device it is: "a single microstrip line".
    pub device: String,
    /// What is chosen: "substrate model".
    pub choice: String,
    /// The number asked for.
    pub requested: i64,
    /// The numbers there are and whose formulas each is, the one used first.
    pub available: Vec<(i64, String)>,
}

/// What [`EngineNotice::MicrostripFormulas`] says of `element`, as its reader
/// names it.
pub fn microstrip_formulas_message(element: &str, choice: &FormulaChoice) -> String {
    let mut message = format!(
        "{element} asks for {} {}, which {} does not have.",
        choice.choice, choice.requested, choice.device
    );
    let Some(((number, used), others)) = choice.available.split_first() else {
        return message;
    };
    message.push_str(&format!(
        " It runs with {used}'s formulas ({number}) instead"
    ));
    let others: Vec<String> = others
        .iter()
        .map(|(number, name)| format!("{name} ({number})"))
        .collect();
    match others.as_slice() {
        [] => {}
        [other] => message.push_str(&format!("; {other} is the other choice")),
        [most @ .., last] => {
            message.push_str(&format!("; {} and {last} are the others", most.join(", ")))
        }
    }
    message.push('.');
    message
}

/// What [`EngineNotice::MicrostripTransientModel`] says of `element`, as its
/// reader names it.
pub fn microstrip_transient_model_message(element: &str) -> String {
    format!(
        "{element} sets TRANMODEL, which has no effect in RSpice: a transient always includes \
         the line's losses and dispersion."
    )
}

/// Where a boundary's unstated supply came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum BoundarySupplyKind {
    /// The one rail that reaches the boundary.
    Inferred,
    /// No rail reaches it, so the default level.
    Defaulted,
    /// An auto-bridge template's card, which converts against the level
    /// formatted into it and does not follow the supply.
    TemplateStatic,
}

/// A parameter the model replaced, and why.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ParameterReplacement {
    /// The model family that made the replacement, as it names itself: `BSIM4`.
    pub family: String,
    /// The model card the element was bound to, as the deck names it.
    pub model: Option<String>,
    /// The element being bound when the replacement was made, as the engine
    /// names it (`XAMP.M1`). For a [`ParameterScope::Model`] replacement it
    /// is the first element bound to the card, which is where the card is
    /// evaluated; every other element of the card shares the value.
    pub element: Option<String>,
    pub scope: ParameterScope,
    /// The parameter, lowercase, as the model card spells it.
    pub parameter: String,
    /// The value the card or the instance gave, after temperature and size
    /// scaling where the model applies them first.
    pub requested: f64,
    /// The value the model evaluates instead.
    pub applied: f64,
    /// The bound `requested` crossed, where the model states one.
    pub limit: Option<f64>,
}

/// Whose value a replaced parameter is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ParameterScope {
    /// The model card's, shared by every element bound to it.
    Model,
    /// One element's, after its own geometry and instance parameters.
    Instance,
}

/// The transient stepper held at its minimum timestep.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TimestepFloor {
    /// The element whose activations held the step, as the engine names it,
    /// where the schedule names one.
    pub element: Option<String>,
    /// The minimum timestep, in seconds.
    pub floor: f64,
    /// When the step was first reported held there, in seconds.
    pub time: f64,
}

/// An operating-point convergence aid: a homotopy that solves a deformed
/// circuit and walks the deformation back to the circuit itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum ContinuationAid {
    /// A conductance from every node to ground, stepped down to the GMIN
    /// floor the direct solve uses.
    GminStepping,
    /// The independent sources, ramped up to full strength.
    SourceStepping,
    /// A pseudo-capacitance on every unknown, its timestep grown until the
    /// circuit sits at DC.
    PseudoTransient,
    /// The gate generation-recombination branches of JFET-family devices,
    /// ramped up to full strength.
    GateGenerationStepping,
}

impl std::fmt::Display for ContinuationAid {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::GminStepping => "GMIN stepping",
            Self::SourceStepping => "source stepping",
            Self::PseudoTransient => "pseudo-transient continuation",
            Self::GateGenerationStepping => "gate-generation continuation",
        })
    }
}

impl ContinuationAid {
    /// The aid's continuation parameter at `value`, in the aid's own units.
    #[doc(hidden)]
    pub fn stage(self, value: crate::Value) -> String {
        match self {
            Self::GminStepping => format!("gmin = {value:.3e} S"),
            Self::SourceStepping => format!("source scale = {value:.4}"),
            Self::PseudoTransient => format!("pseudo-timestep = {value:.3e} s"),
            Self::GateGenerationStepping => format!("gate-generation scale = {value:.4}"),
        }
    }
}

/// What makes two notices the same notice: the kind, the object it is about
/// and, for a replacement, the parameter. A model-card replacement is about
/// the card, so the element that happened to bind it first does not split it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum NoticeKey {
    ParameterReplaced {
        family: String,
        scope: ParameterScope,
        parameter: String,
        /// The card of a model-scope replacement, the element of an
        /// instance-scope one.
        subject: Option<String>,
    },
    ConvergenceAid(ContinuationAid),
    TimestepFloor {
        element: Option<String>,
    },
    BoundarySupply {
        boundary: String,
        kind: BoundarySupplyKind,
    },
    DcInductorLoop {
        inductors: Vec<String>,
    },
    HeldCapacitors {
        capacitors: Vec<String>,
    },
    OverlappingCorners {
        element: String,
    },
    MicrostripFormulas {
        element: String,
        choice: String,
    },
    MicrostripTransientModel {
        element: String,
    },
    ConverterReference {
        element: String,
    },
    DefaultInterfaces {
        devices: Vec<String>,
    },
    NPortFit {
        element: String,
        missed: bool,
    },
    NPortPassive {
        element: String,
    },
    NPortBelowData {
        element: String,
    },
    NPortNoNoise {
        element: String,
    },
}

impl EngineNotice {
    fn key(&self) -> NoticeKey {
        match self {
            Self::ParameterReplaced(replacement) => NoticeKey::ParameterReplaced {
                family: replacement.family.clone(),
                scope: replacement.scope,
                parameter: replacement.parameter.clone(),
                subject: match replacement.scope {
                    ParameterScope::Model => replacement.model.clone(),
                    ParameterScope::Instance => replacement.element.clone(),
                },
            },
            Self::ConvergenceAid(aid) => NoticeKey::ConvergenceAid(*aid),
            Self::TimestepFloor(floor) => NoticeKey::TimestepFloor {
                element: floor.element.clone(),
            },
            Self::BoundarySupply { boundary, kind, .. } => NoticeKey::BoundarySupply {
                boundary: boundary.to_ascii_uppercase(),
                kind: *kind,
            },
            Self::DcInductorLoop { inductors, .. } => NoticeKey::DcInductorLoop {
                inductors: inductors
                    .iter()
                    .map(|name| name.to_ascii_uppercase())
                    .collect(),
            },
            Self::HeldCapacitors { capacitors, .. } => NoticeKey::HeldCapacitors {
                capacitors: capacitors
                    .iter()
                    .map(|name| name.to_ascii_uppercase())
                    .collect(),
            },
            Self::OverlappingCorners { element, .. } => NoticeKey::OverlappingCorners {
                element: element.to_ascii_uppercase(),
            },
            Self::MicrostripFormulas { element, choice } => NoticeKey::MicrostripFormulas {
                element: element.to_ascii_uppercase(),
                choice: choice.choice.clone(),
            },
            Self::MicrostripTransientModel { element } => NoticeKey::MicrostripTransientModel {
                element: element.to_ascii_uppercase(),
            },
            Self::ConverterReference { element, .. } => NoticeKey::ConverterReference {
                element: element.to_ascii_uppercase(),
            },
            Self::DefaultInterfaces { devices, .. } => NoticeKey::DefaultInterfaces {
                devices: devices
                    .iter()
                    .map(|name| name.to_ascii_uppercase())
                    .collect(),
            },
            Self::NPortFit {
                element,
                difference,
                tolerance,
                ..
            } => NoticeKey::NPortFit {
                element: element.to_ascii_uppercase(),
                missed: difference > tolerance,
            },
            Self::NPortPassive { element, .. } => NoticeKey::NPortPassive {
                element: element.to_ascii_uppercase(),
            },
            Self::NPortBelowData { element, .. } => NoticeKey::NPortBelowData {
                element: element.to_ascii_uppercase(),
            },
            Self::NPortNoNoise { element, .. } => NoticeKey::NPortNoNoise {
                element: element.to_ascii_uppercase(),
            },
        }
    }
}

/// One notice, as its earliest point raised it, and every time the run raised
/// it again.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RecordedNotice {
    pub notice: EngineNotice,
    /// How many times the run raised it.
    pub occurrences: usize,
    /// Every point it was raised at, where the run names its points: in the
    /// run's own order of them where it numbers them (a Monte Carlo run's
    /// samples), however its threads happened to finish, and otherwise in
    /// the order first raised.
    pub points: Vec<String>,
    /// Every distinct point it was raised at, as a 64-bit digest of its
    /// label, in ascending order. A reader merging several analyses' records
    /// counts their points by these, so a point that two of them raise it at
    /// is counted once.
    pub point_identities: Vec<u64>,
    /// The line of the run's log that states it, as the host that keeps the
    /// log numbered that line ([`log_scope::logged`]): the warning its site
    /// logged just before raising it, the first time a raise had one kept.
    /// `None` for a notice the engine raises without a warning of its own,
    /// an operating-point aid, and for one whose every warning was withheld.
    #[serde(default)]
    pub line: Option<u64>,
}

/// Where one raise stands in the run: the numbered point that raised it
/// (none for a raise outside any, which the run makes before and after its
/// points, on its own thread), then the order of raising. A numbered point
/// runs on one thread, so the order among its own raises is its own; the
/// order across points, which threads decide, never enters.
type Place = (Option<u64>, u64);

/// One notice as the collector keeps it while the run raises it.
#[derive(Debug)]
struct Entry {
    recorded: RecordedNotice,
    /// Every point it was raised at, so a point that raises it twice, as a
    /// sample solved in two analyses does, is counted once.
    identities: HashSet<u64>,
    /// Its earliest raise, whose notice `recorded` holds.
    first: Place,
    /// Each point it was raised at, where that point first raised it.
    named: Vec<(Place, String)>,
}

impl Entry {
    fn count_at(&mut self, point: Option<&str>, place: Place) {
        let recorded = &mut self.recorded;
        recorded.occurrences = recorded.occurrences.saturating_add(1);
        let Some(point) = point else {
            return;
        };
        if self.identities.insert(crate::numerics::fnv1a(point)) {
            self.named.push((place, point.to_owned()));
        }
    }

    fn recorded(self) -> RecordedNotice {
        let mut recorded = self.recorded;
        let mut named = self.named;
        // Numbered points in their numbers' order, then the rest as raised.
        named.sort_by_key(|((member, raised), _)| (member.is_none(), *member, *raised));
        recorded.points = named.into_iter().map(|(_, point)| point).collect();
        recorded.point_identities = self.identities.into_iter().collect();
        recorded.point_identities.sort_unstable();
        recorded
    }
}

/// The notices one run has raised so far.
#[derive(Debug, Default)]
struct Ledger {
    /// In the order first raised; [`NoticeCollector::take`] states them in
    /// the order of their earliest raise.
    entries: Vec<Entry>,
    /// Where each notice sits in `entries`, so raising it again costs a
    /// lookup, not a scan of every notice a large design has raised.
    index: HashMap<NoticeKey, usize>,
    /// Raises recorded so far.
    raised: u64,
}

/// Where one run's notices are recorded.
///
/// Shared, because a run may solve on more than one thread: a Monte Carlo run
/// evaluates its samples on workers, and a parallel sweep its chunks, each
/// inside the run's log scope.
#[derive(Debug, Clone, Default)]
pub struct NoticeCollector(Arc<Mutex<Ledger>>);

impl NoticeCollector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record on this thread, and on every thread it hands work to, until
    /// the guard is dropped.
    ///
    /// Into the run this thread is executing; on a thread outside any run,
    /// into a scope of the collector's own. A host that keeps the run's log
    /// scope itself sets the collector there with [`LogScope::collecting`].
    #[must_use]
    pub fn install(&self) -> LogScopeGuard {
        let scope = log_scope::capture().unwrap_or_else(|| LogScope::new(Arc::new(())));
        log_scope::enter(Some(scope.collecting(self.clone())))
    }

    /// Everything recorded so far, leaving the collector empty: what the run
    /// raised outside its points first, as raised, then what its points
    /// raised, in their order where the run numbers them (a Monte Carlo
    /// run's samples), so a run that solves its points side by side states
    /// the same notices, in the same order and with the same details, however
    /// its threads happened to finish.
    pub fn take(&self) -> Vec<RecordedNotice> {
        let mut entries = std::mem::take(&mut *self.lock()).entries;
        entries.sort_by_key(|entry| entry.first);
        entries.into_iter().map(Entry::recorded).collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn record(
        &self,
        notice: EngineNotice,
        point: Option<&str>,
        member: Option<u64>,
        line: Option<u64>,
    ) {
        let mut ledger = self.lock();
        let Ledger {
            entries,
            index,
            raised,
        } = &mut *ledger;
        let place = (member, *raised);
        *raised += 1;
        match index.entry(notice.key()) {
            hash_map::Entry::Occupied(at) => {
                let entry = &mut entries[*at.get()];
                entry.count_at(point, place);
                entry.recorded.line = entry.recorded.line.or(line);
                if place < entry.first {
                    entry.first = place;
                    entry.recorded.notice = notice;
                }
            }
            hash_map::Entry::Vacant(slot) => {
                slot.insert(entries.len());
                let mut entry = Entry {
                    recorded: RecordedNotice {
                        notice,
                        occurrences: 0,
                        points: Vec::new(),
                        point_identities: Vec::new(),
                        line,
                    },
                    identities: HashSet::new(),
                    first: place,
                    named: Vec::new(),
                };
                entry.count_at(point, place);
                entries.push(entry);
            }
        }
    }
}

impl LogScope {
    /// The same run, recording the notices it raises in `notices`, on this
    /// thread and on every thread it hands work to.
    #[must_use]
    pub fn collecting(mut self, notices: NoticeCollector) -> Self {
        self.notices = Some(Arc::new(notices));
        self
    }

    /// Where the run records its notices, if it does.
    pub(crate) fn notices(&self) -> Option<&NoticeCollector> {
        self.notices.as_deref()?.downcast_ref()
    }
}

/// The element being bound on this thread and the card it is bound to.
#[derive(Debug, Clone, Default)]
#[doc(hidden)]
pub struct Binding {
    element: Option<String>,
    model: Option<String>,
}

thread_local! {
    static BINDING: RefCell<Binding> = RefCell::new(Binding::default());
}

/// Restores the thread's previous binding when dropped.
#[doc(hidden)]
pub struct ContextGuard<T: 'static> {
    key: &'static std::thread::LocalKey<RefCell<T>>,
    previous: Option<T>,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl<T: 'static> Drop for ContextGuard<T> {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            let _ = self.key.try_with(|cell| *cell.borrow_mut() = previous);
        }
    }
}

fn replace_context<T: 'static>(
    key: &'static std::thread::LocalKey<RefCell<T>>,
    value: T,
) -> ContextGuard<T> {
    let previous = key
        .try_with(|cell| std::mem::replace(&mut *cell.borrow_mut(), value))
        .ok();
    ContextGuard {
        key,
        previous,
        _thread_bound: std::marker::PhantomData,
    }
}

/// Name the element being bound, and its model card, for the replacements
/// its model makes while the guard lives.
#[doc(hidden)]
pub fn binding(element: &str, model: Option<&str>) -> ContextGuard<Binding> {
    replace_context(
        &BINDING,
        Binding {
            element: Some(element.to_owned()),
            model: model.map(str::to_owned),
        },
    )
}

/// Whether the run on this thread records its notices.
fn collecting() -> bool {
    log_scope::with_current(|scope| scope.notices().is_some()).unwrap_or(false)
}

/// Record `notice` with the collector of the run on this thread, if it has
/// one, at the point of the run this thread is solving, stated by `stated`:
/// the line of the warning its site logged just before raising it
/// ([`log_scope::warn_line!`]), or [`LogLine::NONE`] for a notice raised
/// without one.
#[doc(hidden)]
pub fn record(notice: EngineNotice, stated: LogLine) {
    let _ = log_scope::with_current(|scope| {
        if let Some(collector) = scope.notices() {
            collector.record(notice, scope.point(), scope.member(), stated.line());
        }
    });
}

/// Record that `family` replaced `parameter` of the element or card being
/// bound on this thread, as the warning `stated` says in prose.
#[doc(hidden)]
pub fn parameter_replaced(
    family: &str,
    scope: ParameterScope,
    parameter: &str,
    requested: f64,
    applied: f64,
    limit: Option<f64>,
    stated: LogLine,
) {
    if !collecting() {
        return;
    }
    let binding = BINDING
        .try_with(|binding| binding.borrow().clone())
        .unwrap_or_default();
    record(
        EngineNotice::ParameterReplaced(ParameterReplacement {
            family: family.to_owned(),
            model: binding.model,
            element: binding.element,
            scope,
            parameter: parameter.to_ascii_lowercase(),
            requested,
            applied,
            limit,
        }),
        stated,
    );
}

/// Record that the boundary net `boundary` converts against a supply the deck
/// did not state, as the line `stated` says in prose.
#[doc(hidden)]
pub fn boundary_supply(
    boundary: &str,
    kind: BoundarySupplyKind,
    level: f64,
    from: Option<&str>,
    stated: LogLine,
) {
    if !collecting() {
        return;
    }
    record(
        EngineNotice::BoundarySupply {
            boundary: boundary.to_owned(),
            kind,
            level,
            from: from.map(str::to_owned),
        },
        stated,
    );
}

/// Record that the pins of the PSpice U-devices `devices` at analog nodes
/// convert through RSpice's default converters, because the deck does not
/// define `missing` and `unnamed` name no I/O model, as the line `stated`
/// says in prose.
#[doc(hidden)]
pub fn default_interfaces(
    devices: &[String],
    missing: &[String],
    unnamed: &[String],
    stated: LogLine,
) {
    if !collecting() {
        return;
    }
    record(
        EngineNotice::DefaultInterfaces {
            devices: devices.to_vec(),
            missing: missing.to_vec(),
            unnamed: unnamed.to_vec(),
        },
        stated,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clamp(parameter: &str) {
        stated_clamp(parameter, LogLine::NONE);
    }

    fn stated_clamp(parameter: &str, stated: LogLine) {
        parameter_replaced(
            "BSIM4",
            ParameterScope::Model,
            parameter,
            0.05,
            0.1,
            Some(0.1),
            stated,
        );
    }

    /// A card clamped at every point of a sweep is one notice that names the
    /// points, and an element of the same card does not split it.
    #[test]
    fn a_repeated_notice_is_counted_with_the_points_it_was_raised_at() {
        let collector = NoticeCollector::new();
        let _installed = collector.install();
        for index in 0..12 {
            let _point = log_scope::enter_point(|| format!("sample {}", index + 1));
            let _binding = binding(if index == 0 { "M1" } else { "M2" }, Some("nch"));
            clamp("PBS");
        }
        {
            let _binding = binding("M1", Some("pch"));
            clamp("pbs");
        }

        let recorded = collector.take();
        assert_eq!(recorded.len(), 2, "{recorded:#?}");
        assert_eq!(recorded[0].occurrences, 12);
        assert_eq!(recorded[0].points.len(), 12);
        assert_eq!(recorded[0].points[0], "sample 1");
        assert_eq!(recorded[0].point_identities.len(), 12);
        assert!(
            recorded[0].points.iter().all(|point| {
                recorded[0]
                    .point_identities
                    .binary_search(&crate::numerics::fnv1a(point))
                    .is_ok()
            }),
            "a named point is among the identities: {:?}",
            recorded[0]
        );
        let EngineNotice::ParameterReplaced(first) = &recorded[0].notice else {
            panic!("a replacement")
        };
        assert_eq!(first.parameter, "pbs");
        assert_eq!(first.element.as_deref(), Some("M1"));
        assert_eq!(recorded[1].occurrences, 1);
        assert!(recorded[1].points.is_empty(), "raised outside any point");
        assert!(collector.take().is_empty(), "taking empties the collector");
    }

    /// Points the run numbers state their notices in the run's order of them,
    /// with the earliest point's details, whatever order they raised them
    /// in: a Monte Carlo run's samples finish as their threads do.
    #[test]
    fn numbered_points_state_their_notices_in_their_own_order() {
        let take = |order: &[u64]| {
            let collector = NoticeCollector::new();
            let _installed = collector.install();
            for &member in order {
                let _point = log_scope::enter_member(member, || format!("sample {}", member + 1));
                // Each sample clamps its own element of the shared card, and
                // the second alone clamps a second parameter.
                let _binding = binding(&format!("M{member}"), Some("nch"));
                clamp("pbs");
                if member == 1 {
                    clamp("pbd");
                }
            }
            collector.take()
        };
        let in_order = take(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(in_order, take(&[7, 3, 9, 1, 0, 8, 2, 6, 5, 4]));
        assert_eq!(in_order.len(), 2, "{in_order:#?}");
        assert_eq!(
            in_order[0].points,
            (1..=10).map(|n| format!("sample {n}")).collect::<Vec<_>>()
        );
        let EngineNotice::ParameterReplaced(first) = &in_order[0].notice else {
            panic!("a replacement")
        };
        assert_eq!(first.element.as_deref(), Some("M0"));
        assert_eq!(in_order[1].points, ["sample 2"]);
    }

    /// A point that raises a notice again — a sample solved in two analyses
    /// binds its card twice — is one point.
    #[test]
    fn a_point_that_raises_a_notice_twice_is_counted_once() {
        let collector = NoticeCollector::new();
        let _installed = collector.install();
        for _ in 0..2 {
            for index in 0..12 {
                let _point = log_scope::enter_point(|| format!("sample {}", index + 1));
                let _binding = binding("M1", Some("nch"));
                clamp("pbs");
            }
        }
        let recorded = collector.take();
        assert_eq!(recorded.len(), 1, "{recorded:#?}");
        assert_eq!(recorded[0].occurrences, 24);
        assert_eq!(recorded[0].points.len(), 12);
        assert_eq!(recorded[0].point_identities.len(), 12);
    }

    /// A clamp on every element of a large design, raised again at a second
    /// point, is one notice per element, in the order first raised, each
    /// with both points, however many the collector already holds.
    #[test]
    fn many_notices_are_each_recorded_once_in_the_order_first_raised() {
        const ELEMENTS: usize = 20_000;
        let collector = NoticeCollector::new();
        let _installed = collector.install();
        for point in ["sample 1", "sample 2"] {
            let _point = log_scope::enter_point(|| point.to_owned());
            for element in 0..ELEMENTS {
                let _binding = binding(&format!("M{element}"), Some("nch"));
                parameter_replaced(
                    "BSIM4",
                    ParameterScope::Instance,
                    "pseff",
                    -1.0,
                    0.0,
                    Some(0.0),
                    LogLine::NONE,
                );
            }
        }

        let recorded = collector.take();
        assert_eq!(recorded.len(), ELEMENTS);
        for (element, notice) in recorded.iter().enumerate() {
            let EngineNotice::ParameterReplaced(replacement) = &notice.notice else {
                panic!("a replacement")
            };
            assert_eq!(
                replacement.element.as_deref(),
                Some(format!("M{element}").as_str())
            );
            assert_eq!(notice.occurrences, 2);
            assert_eq!(notice.points, ["sample 1", "sample 2"]);
        }
    }

    /// A worker the run hands work to records into the run's collector once
    /// it enters the run's scope, and the guard puts the thread back as it
    /// found it.
    #[test]
    fn a_worker_records_into_the_collector_of_the_scope_it_enters() {
        let collector = NoticeCollector::new();
        let captured = {
            let _installed = collector.install();
            log_scope::capture()
        };
        assert!(!collecting(), "the guard restores");
        std::thread::scope(|threads| {
            threads.spawn(|| {
                record(
                    EngineNotice::ConvergenceAid(ContinuationAid::SourceStepping),
                    LogLine::NONE,
                );
                let _run = log_scope::enter(captured.clone());
                let _sample = log_scope::enter_point(|| "sample 3".to_owned());
                record(
                    EngineNotice::ConvergenceAid(ContinuationAid::GminStepping),
                    LogLine::NONE,
                );
            });
        });
        let recorded = collector.take();
        assert_eq!(
            recorded.len(),
            1,
            "only the line inside the run: {recorded:#?}"
        );
        assert_eq!(recorded[0].points, ["sample 3"]);
    }

    /// Each notice recorded, by the parameter it replaced, with its line.
    fn named_lines(recorded: Vec<RecordedNotice>) -> Vec<(String, Option<u64>)> {
        recorded
            .into_iter()
            .map(|recorded| {
                let name = match &recorded.notice {
                    EngineNotice::ParameterReplaced(replacement) => replacement.parameter.clone(),
                    other => format!("{other:?}"),
                };
                (name, recorded.line)
            })
            .collect()
    }

    /// A notice names the line the host kept for the warning its own site
    /// logged just before raising it. Two clamps in a row each name their
    /// own, a clamp on a worker names the worker's, and a clamp raised again
    /// keeps the first line it named.
    ///
    /// The host answers from its logger, inside the log call: each closure
    /// handed to `stating` stands for one warning and that answer.
    #[test]
    fn a_notice_names_the_line_its_own_site_logged() {
        let collector = NoticeCollector::new();
        let _installed = collector.install();
        let _binding = binding("M1", Some("nch"));
        stated_clamp("pbs", log_scope::stating(|| log_scope::logged(Some(7))));
        stated_clamp("pbsws", log_scope::stating(|| log_scope::logged(Some(8))));
        let captured = log_scope::capture();
        std::thread::scope(|threads| {
            threads.spawn(|| {
                let _run = log_scope::enter(captured.clone());
                let _sample = log_scope::enter_point(|| "sample 2".to_owned());
                stated_clamp("pbd", log_scope::stating(|| log_scope::logged(Some(9))));
            });
        });
        stated_clamp("pbs", log_scope::stating(|| log_scope::logged(Some(12))));

        assert_eq!(
            named_lines(collector.take()),
            [
                ("pbs".to_owned(), Some(7)),
                ("pbsws".to_owned(), Some(8)),
                ("pbd".to_owned(), Some(9)),
            ]
        );
    }

    /// A notice raised without a warning of its own names no line, however
    /// recently another site's warning was kept: only the site that logged
    /// a warning states its line. Nor does a notice whose own warning the
    /// host withheld, or never saw, take the line kept before it.
    #[test]
    fn a_notice_raised_after_an_unrelated_warning_names_no_line() {
        let collector = NoticeCollector::new();
        let _installed = collector.install();
        let _binding = binding("M1", Some("nch"));
        // Another site's warning, kept as line 3, then notices with no
        // warning of their own.
        log_scope::logged(Some(3));
        record(
            EngineNotice::ConvergenceAid(ContinuationAid::GminStepping),
            LogLine::NONE,
        );
        clamp("pbs");
        // Line 4 kept, then a warning the host withheld.
        log_scope::logged(Some(4));
        stated_clamp("pbd", log_scope::stating(|| log_scope::logged(None)));
        // Line 5 kept, then a warning no host keeping a log was offered:
        // this test binary installs no such logger.
        log_scope::logged(Some(5));
        let unseen = log_scope::warn_line!("BSIM4: given pbsws is less than 0.1; set to 0.1");
        stated_clamp("pbsws", unseen);

        assert_eq!(
            named_lines(collector.take()),
            [
                ("ConvergenceAid(GminStepping)".to_owned(), None),
                ("pbs".to_owned(), None),
                ("pbd".to_owned(), None),
                ("pbsws".to_owned(), None),
            ]
        );
    }

    /// Installed on a thread already executing a run, the collector joins
    /// that run's scope rather than replacing it.
    #[test]
    fn installing_inside_a_run_keeps_the_run() {
        let _run = log_scope::enter(Some(LogScope::new(Arc::new("run"))));
        let collector = NoticeCollector::new();
        let _installed = collector.install();
        let owner =
            log_scope::capture().and_then(|scope| scope.owner().downcast_ref::<&str>().copied());
        assert_eq!(owner, Some("run"));
        record(
            EngineNotice::ConvergenceAid(ContinuationAid::GminStepping),
            LogLine::NONE,
        );
        assert_eq!(collector.take().len(), 1);
    }
}
