//! The live half of a running digital design: one value per signal, one
//! contribution per driver, and the resolution between them.
//!
//! This is the [`DigitalEnvironment`] the canonical-IR process interpreter
//! runs against. The interpreter owns the *plan* — widths, bodies, driver
//! identities — and this owns everything that changes while a simulation runs.
//!
//! # Why a contribution per driver rather than a value per net
//!
//! IEEE 1364-2005 section 7.9 makes a net's value a function of every driver
//! on it, not of the last one to write. Two `assign` statements on one net, or
//! two instances driving one net through collapsed output ports, are two
//! contributions that must both be visible to the resolution at all times: a
//! store that wrote a drive into the net would resolve by last-write-wins and
//! would do so silently, which is the exact failure
//! [`DigitalEnvironment::drive_signal`] exists to prevent.
//!
//! So [`DigitalSignalStore`] sizes its contribution array from
//! [`CanonicalDigitalPlan::drivers`] at construction, before any process has
//! run, and every contribution starts `z` — section 7.9's value for a driver
//! that is not driving. A single-driver net therefore already resolves
//! correctly before its `assign` has ever evaluated, and keeps resolving
//! correctly when a second driver appears.
//!
//! # The resolution
//!
//! [`RESOLUTION_TABLE`] is IEEE 1364-2005 table 4-1, the `wire`/`tri` column,
//! transcribed rather than derived. `z` is its identity, which is what lets one
//! fold serve both the single- and multi-driver cases without a special case
//! that could disagree with the general one.
//!
//! Resolution is per bit, not per net: `assign bus[3:0] = ...` on an eight-bit
//! net drives four of its bits and contributes `z` to the other four, so two
//! partial drivers of one net compose rather than fight.
//!
//! # The other resolution
//!
//! A real net (Verilog-AMS LRM 2.4 section 3.7) resolves here too, beside
//! table 4-1 and for the same reason: which value a net takes from several
//! drivers is a rule over the whole net, and the whole net is what this owns.
//! What it resolves *with* is the compiler's, recorded on the signal as
//! [`DigitalRealResolution`] — the net-type keyword its author wrote.
//!
//! The rules differ from table 4-1's in one structural way, and it is worth
//! naming. Table 4-1 has an identity (`z`), so a `wire`'s fold starts from
//! all-`z` and a driver that has not run contributes nothing. A real fold has
//! no such value: section 3.7 says "if no driver is connected to a `wreal`
//! net, its value shall be zero (0.0)" and "unlike other digital nets which
//! have an initial value of `z`, `wreal` nets shall have an initial value of
//! zero". Zero is not an identity for `min`, for `max`, or for the average, so
//! the fold is over the contributions that exist rather than seeded with one —
//! and a net with no contributions at all answers `0.0` by that clause
//! directly, not by folding an empty set.
//!
//! A driver that has not run yet contributes `0.0`, which is the same clause
//! read the other way: a `wreal` "shall not store its value", so before a
//! driver has produced one there is nothing but the initial value to have.
//!
//! `wreal` itself never reaches the fold with more than one contribution:
//! section 6.5.3 permits one driver of a real-valued net, and the front end
//! refuses a second before a plan is built. The four resolved spellings are the
//! ones with something to combine.
//!
//! # What is *not* resolved
//!
//! A `reg`. IEEE 1364-2005 section 4.2.2 makes a variable a store with exactly
//! one writer at a time and no notion of a driver, so
//! [`DigitalEnvironment::write_signal`] stores what it is given. The plan says
//! which is which in [`DigitalSignal::procedurally_assignable`], and the store
//! refuses the mixed case rather than picking one reading — see
//! [`DigitalSignalStore::force`].
//!
//! # Transitions
//!
//! Every value change is recorded as a [`SignalTransition`] carrying the
//! previous value, because that is what IEEE 1364-2005 table 5-2's edge
//! classification needs and the interpreter deliberately does not report. The
//! host drains the queue after each write; a rewrite of the value a signal
//! already holds produces no transition, which is what stops a level-sensitive
//! `@*` process from re-triggering itself forever.

mod charge;
pub(crate) mod checkpoint;
mod delays;
pub(crate) use delays::DelayRequest;
mod image;
mod islands;
mod linked;
pub(crate) use linked::LinkedChanges;
mod overrides;
pub(crate) use overrides::OverridesImage;
mod traces;
pub(crate) use traces::TraceSource;
mod bindings;
use super::paged::Paged;
use bindings::ConnectedBits;
#[doc(hidden)]
pub use bindings::{DigitalBitChange, DigitalBitConnection, ExternalBitDriverId};
#[doc(hidden)]
pub use strength::BitDrive;
#[cfg(test)]
mod real_alias_tests;
mod real_bindings;
use rspice_veriloga_runtime::real_net::RealSlot;
mod repetition;
#[doc(hidden)]
pub use real_bindings::{ExternalNetChange, ExternalRealDriverId};
use real_bindings::{ExternalReals, RealConnections};
pub(crate) mod strength;
use strength::{NetResolution, StrengthBit};

use rspice_veriloga::canonical_ir::cfg::CfgValueKind;
use rspice_veriloga::canonical_ir::digital::{
    CanonicalDigitalPlan, DigitalDriver, DigitalDriverId, DigitalProcessKind,
    DigitalRealResolution, DigitalRealResolverId, DigitalSchedulingRegion, DigitalSignal,
    DigitalSignalKind,
};
use rspice_veriloga::canonical_ir::digital_eval::{
    DigitalClock, DigitalDeferredUpdate, DigitalDrive, DigitalEnvironment, DigitalEvalError,
    DigitalExpressionWait, DigitalRealDrive, DigitalWaitRequest,
};
use rspice_veriloga::canonical_ir::digital_evaluator::{
    DigitalEvaluator, DigitalEvaluatorScratch, RealResolverRuntime,
};
use rspice_veriloga::canonical_ir::digital_value::DigitalEventCount;
use rspice_veriloga::canonical_ir::digital_value::FourStateValue;
use rspice_veriloga::canonical_ir::ids::{DigitalAnalogProbeId, DigitalSignalId};
use rspice_veriloga::four_state::FourStateBit;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
};

/// IEEE 1364-2005 table 4-1: the value one `wire` bit takes from two drivers.
///
/// Rows are the accumulated value, columns the incoming contribution, both in
/// the `0 1 x z` order [`bit_index`] fixes. Transcribed from the standard as a
/// table for the same reason section 4.1's operator tables are tables: it can
/// be read against the document, whereas a chain of conditions cannot.
///
/// Three properties the fold depends on, all visible by eye and all pinned by
/// [`tests::the_resolution_table_matches_the_standard`]:
///
/// * `z` is the identity — the `z` row and the `z` column reproduce the other
///   operand, so an undriven contribution never changes an answer;
/// * `x` is absorbing — every entry in the `x` row and the `x` column is `x`;
/// * `0` against `1` is `x`, which is bus contention.
pub(crate) const RESOLUTION_TABLE: [[FourStateBit; 4]; 4] = {
    use FourStateBit::{HighImpedance as Z, One as I, Unknown as X, Zero as O};
    [
        //          0  1  x  z
        /* 0 */ [O, X, X, O],
        /* 1 */ [X, I, X, I],
        /* x */ [X, X, X, X],
        /* z */ [O, I, X, Z],
    ]
};

/// Where a bit sits in [`RESOLUTION_TABLE`].
///
/// The same order the canonical IR's own truth tables use;
/// [`tests::the_resolution_table_is_indexed_like_the_truth_tables`] pins that
/// it stays so, because a reordering of [`FourStateBit`] that permuted one set
/// of tables and not the other would be very hard to see.
const fn bit_index(bit: FourStateBit) -> usize {
    match bit {
        FourStateBit::Zero => 0,
        FourStateBit::One => 1,
        FourStateBit::Unknown => 2,
        FourStateBit::HighImpedance => 3,
    }
}

/// Combine two driver contributions on one bit.
pub(crate) const fn resolve_bit(left: FourStateBit, right: FourStateBit) -> FourStateBit {
    RESOLUTION_TABLE[bit_index(left)][bit_index(right)]
}

/// One observed change of one signal.
///
/// Carries the previous value because edge classification is a property of the
/// transition rather than of the new value, and because a level-sensitive term
/// asks whether anything moved at all.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SignalTransition {
    pub(crate) sequence: u64,
    pub(crate) expressions: Vec<u64>,
    pub(crate) signal: DigitalSignalId,
    pub(crate) values: TransitionValues,
}

/// What a signal held before and after one change.
///
/// One transition type for both value domains rather than two queues, because
/// the *ordering* is what a queue is for: a four-state net and a real net that
/// both move in one delta must be delivered in the order they moved, and two
/// queues would have to be merged by a rule nothing states.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TransitionValues {
    FourState {
        previous: FourStateValue,
        next: FourStateValue,
    },
    /// Verilog-AMS LRM 2.4 section 3.7's real net. Both values ride along for
    /// the same reason the four-state pair does — a term asks whether anything
    /// moved — even though a real has no edge to classify from them.
    Real { previous: f64, next: f64 },
}

/// Why a store operation was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StoreError {
    LinkedNetRequiresDriver {
        name: String,
    },
    /// A signal id the plan does not declare.
    UndeclaredSignal(DigitalSignalId),
    /// An external write to a net the design itself drives.
    ///
    /// A stimulus generator is a driver like any other, and a net that already
    /// has one would need it resolved against the design's rather than
    /// overwritten. Refusing is the fail-closed reading: the alternative
    /// silently discards whatever the design was contributing.
    ExternallyDrivenNetHasDrivers {
        signal: DigitalSignalId,
        name: String,
        drivers: usize,
    },
    /// A value offered at a width the signal was not declared with.
    WidthMismatch {
        signal: DigitalSignalId,
        name: String,
        declared: u32,
        offered: u32,
    },
    /// A four-state stimulus offered to a real net.
    ///
    /// Verilog-AMS LRM 2.4 section 3.7 converts between bits and a real with
    /// the explicit `$realtobits`/`$bitstoreal`; a stimulus harness that meant
    /// to drive a real should say a real.
    RealPortDrivenWithBits {
        signal: DigitalSignalId,
        name: String,
    },
    /// A real stimulus offered to a four-state net, the same mistake reversed.
    FourStatePortDrivenWithAReal {
        signal: DigitalSignalId,
        name: String,
    },
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LinkedNetRequiresDriver { name } => write!(
                f,
                "external drive of linked event net {name} requires a declared driver identity"
            ),
            Self::UndeclaredSignal(signal) => write!(
                f,
                "signal {} is not declared by this digital plan",
                usize::from(*signal)
            ),
            Self::ExternallyDrivenNetHasDrivers { name, drivers, .. } => write!(
                f,
                "`{name}` is driven by {drivers} driver(s) inside the design, so an external \
                 stimulus cannot write it; drive an undriven net instead"
            ),
            Self::WidthMismatch {
                name,
                declared,
                offered,
                ..
            } => write!(
                f,
                "`{name}` is declared {declared} bit(s) wide but was offered a {offered}-bit value"
            ),
            Self::RealPortDrivenWithBits { name, .. } => write!(
                f,
                "`{name}` is a real net and was offered a four-state value; Verilog-AMS LRM 2.4                  section 3.7 makes it carry a real, so drive it with one"
            ),
            Self::FourStatePortDrivenWithAReal { name, .. } => write!(
                f,
                "`{name}` is a four-state net and was offered a real value; drive it with a                  four-state spelling"
            ),
        }
    }
}

impl std::error::Error for StoreError {}

/// Which contributions belong to one net.
#[derive(Debug, Clone, Copy)]
struct DriverSpan {
    start: usize,
    count: usize,
}

/// One driver's contribution, kept exactly as the driver evaluated it.
#[derive(Debug, Clone)]
struct Contribution {
    /// Where the least significant bit this driver covers is stored, counting
    /// from the net's least significant end.
    ///
    /// Resolved once, when the store is built, through
    /// [`DigitalWriteSelect::low_position`](rspice_veriloga::canonical_ir::digital::DigitalWriteSelect::low_position)
    /// against the net's own declaration, because the plan names the bits a
    /// driver covers by their *declared* indices and on a range that is not
    /// anchored at zero — `wire [7:4] bus` — a declared index is not the
    /// position it is stored at. Zero for a whole-net driver and for a real
    /// net, which has no bits to cover part of. Signed, because a select the
    /// declaration does not wholly name starts below the net and only its top
    /// bits land.
    low: i64,
    value: ContributionValue,
}

/// What one driver last produced, in the domain its net carries.
#[derive(Debug, Clone)]
enum ContributionValue {
    /// The driver's most recent output, at the select's width, or `None` while
    /// the driver has not run. Both read as `z` on every bit the driver
    /// covers; the distinction is kept because a `None` is evidence about the
    /// schedule and a stored `z` is evidence about the design.
    FourState(Option<FourStateValue>),
    /// A driver that has not run contributes the net type's initial value.
    Real(Option<RealSlot>),
}

/// A captured write registered at one point in the ordered execution stream.
#[derive(Debug, Clone)]
pub(crate) struct EventCapture {
    pub sequence: u64,
    pub remaining: DigitalEventCount,
    pub terms: Vec<rspice_veriloga::canonical_ir::digital::DigitalSensitivityTerm>,
    pub update: DigitalDeferredUpdate,
}

#[derive(Clone)]
pub(super) struct ReadyUpdate {
    pub(super) order: u64,
    pub(super) update: DigitalDeferredUpdate,
}

#[derive(Clone)]
struct ExpressionSubscription {
    wait: DigitalExpressionWait,
    remaining: DigitalEventCount,
}

/// The signal store and driver resolution for one compiled digital plan.
///
/// `Clone` is written out in `image.rs`, so a trial image can be refilled.
pub(crate) struct DigitalSignalStore {
    plan: Arc<CanonicalDigitalPlan>,
    connected: Option<ConnectedBits>,
    external_reals: Option<ExternalReals>,
    connected_reals: Option<Arc<RealConnections>>,
    external_changes: Vec<ExternalNetChange>,
    external_batch: Option<Vec<(DigitalSignalId, TransitionValues)>>,
    expression_waits: BTreeMap<u64, ExpressionSubscription>,
    /// Satisfied automatic waits interleaved by the number of signal
    /// transitions preceding the local write in this dispatch.
    frame_wakes: Vec<(usize, u64)>,
    expression_inputs: Paged<BTreeSet<u64>>,
    expression_scratch: DigitalEvaluatorScratch,
    /// What evaluates every function of the plan the store runs itself.
    evaluator: DigitalEvaluator,
    /// Every resolution function the plan declares, made ready to run and
    /// held in resolver id order (IEEE 1800-2017 section 6.6.7). Empty for
    /// every plan with no real nettype, which is every plan the four
    /// Verilog-AMS resolutions serve.
    real_resolvers: Arc<[RealResolverRuntime]>,
    /// The first resolution that failed, with the function's name, for the
    /// host to report. Written through `&self` because resolving a net is a
    /// read of the store: a failure recorded here is a run failure, so only
    /// the first one matters and the rest are a consequence of it.
    resolver_failure: OnceLock<(String, DigitalEvalError)>,
    expression_error: Option<(usize, DigitalEvalError)>,
    expression_captures: Vec<(u64, DigitalDeferredUpdate)>,
    /// Current value of every four-state signal, at its declared width.
    ///
    /// A real net has a slot here too, of width zero, and it is never read:
    /// one array per signal id means a signal's value has exactly one place to
    /// live, and paying a zero-width value for a real net is cheaper than a
    /// second index from signal id to real slot that could disagree with this
    /// one.
    values: Paged<FourStateValue>,
    /// Current value of every real net (Verilog-AMS LRM 2.4 section 3.7), in
    /// the same signal space and read only for a signal the plan calls real.
    reals: Paged<RealSlot>,
    /// What each signal carries, cached from the plan.
    kinds: Arc<[DigitalSignalKind]>,
    /// Declared width per signal, cached so a hot path does not walk the plan.
    widths: Arc<[u32]>,
    /// Whether each signal is a variable (`reg`) rather than a net.
    variables: Arc<[bool]>,
    /// Contributions, grouped by net. Indexed through [`Self::spans`].
    contributions: Vec<Contribution>,
    /// Each net's slice of [`Self::contributions`].
    spans: Arc<[DriverSpan]>,
    /// Nonblocking and otherwise deferred updates, in the order they were
    /// evaluated. The host partitions them by region when it drains.
    deferred: Vec<ReadyUpdate>,
    deferred_ordered: bool,
    event_captures: Vec<EventCapture>,
    /// Monotonic logical order for writes, registrations and ready updates.
    /// Exhaustion is an explicit run failure; ordering never wraps.
    sequence: Option<u64>,
    /// Captures awaiting transfer to the host's future event queue. Kept apart
    /// so an untimed process never scans every update already ready for NBA.
    delayed: Vec<ReadyUpdate>,
    /// Value changes since the host last drained, oldest first.
    transitions: Vec<SignalTransition>,
    /// How many of the host's consumers of a change watch each signal: a
    /// waiting process or an event capture. A change of a signal none of
    /// them watches, that no expression wait reads, and that no change
    /// observer can see is not queued, because its dispatch would visit
    /// nothing. Without this a loop that writes a variable millions of times
    /// in one activation held a queued change per write until the activation
    /// ended.
    watchers: Paged<u32>,
    /// Queue every change: a monitor, a dump, a traced variable, a module
    /// path or a timing check reads the changes of any signal. Once set it
    /// stays set for the store's life.
    queue_every_change: bool,
    /// Queue every change of the running activation: a continuous
    /// assignment's, whose wait sees its own writes however late it starts
    /// waiting, so its feedback propagates.
    queue_activation: bool,
    /// The continuous-domain quantity each of the plan's probes reads
    /// (Verilog-AMS LRM 2.4 section 7.3.3), in probe id order.
    ///
    /// `None` until an analog solution has been sampled into it, which is what
    /// makes a design run without one refuse by name rather than compute
    /// against a fabricated zero. Empty for every plan with no probe, which is
    /// every plan a purely digital run produces — so the vector costs a design
    /// without cross-domain reads nothing and cannot be written by one.
    ///
    /// Written by the mixed host's physical sampler and the analog-variable
    /// producer callback. A digital process can only read this bank.
    analog_samples: Vec<Option<f64>>,
    /// Conservatively invalidate variable samples on resolved digital changes
    /// until the circuit supplies narrower producer-input dependencies.
    analog_variable_probes: Vec<DigitalAnalogProbeId>,
    analog_variable_inputs:
        Option<Arc<std::collections::HashMap<DigitalSignalId, Vec<DigitalAnalogProbeId>>>>,
    activation_clock: Option<DigitalClock>,
    traces: traces::StoreTraces,
    /// Digital edges analog event controls wait on; see
    /// `mixed/digital_edges.rs`. Trial-scoped and never checkpointed.
    analog_edges: super::mixed::digital_edges::AnalogEdgeLatch,
    /// `force` and procedural `assign` in effect (IEEE 1364-2005 section
    /// 9.3); see `store/overrides.rs`.
    overrides: overrides::Overrides,
    /// How each net resolves, and each contribution's drive strength; see
    /// `store/strength.rs`. Fixed by the plan.
    strengths: Arc<StrengthTables>,
    /// Per MOS switch of `strengths`, the strength of the net bit it passes,
    /// as of the last time that net resolved. Derived from the contributions,
    /// so a checkpoint rebuilds it rather than storing it.
    passed: Vec<StrengthBit>,
    /// Per bidirectional switch direction, what its island passes through it
    /// (`store/islands.rs`). Derived like `passed`.
    bridged: Vec<StrengthBit>,
    /// Which `trireg` bits hold charge, and what has changed about that for
    /// the host's decay timers (`store/charge.rs`).
    charge: charge::ChargeState,
    /// Driver and net delays, and the values held back for the host's
    /// pending slots (`store/delays.rs`).
    delays: delays::StoreDelays,
    /// How many writes from outside the design this store has taken: an A/D
    /// decision, a converter's or a code model's drive, an analog variable's
    /// sample. Only its changes are read, by the run-ahead that predicts the
    /// committed store from an earlier one (`mixed/shared/lookahead.rs`): a
    /// store that took no such write since the prediction began is a prefix
    /// of the prediction. Never checkpointed.
    external_writes: u64,
    /// The changes of the signals enrolled instances read, since the circuit
    /// last refreshed their views (`store/linked.rs`). Never checkpointed.
    linked_changes: LinkedChanges,
}

/// The plan's net types and drive strengths, indexed as the store is.
#[derive(Debug, Default)]
struct StrengthTables {
    /// Per signal. Every entry is [`NetResolution::Wire`] for a plan without
    /// net types or strengths.
    nets: Vec<NetResolution>,
    /// Per contribution slot.
    slots: Vec<rspice_veriloga::canonical_ir::digital::DigitalDriveStrength>,
    /// Per contribution slot, the gate a gated driver is. Empty for a plan
    /// without gated drivers.
    gates: Vec<Option<strength::SlotGate>>,
    /// The MOS switches that pass a net bit's strength, and for each net they
    /// read, which of them read it.
    switches: Vec<strength::Switch>,
    readers: std::collections::HashMap<DigitalSignalId, Vec<usize>>,
    /// The bidirectional switches' islands.
    islands: islands::Islands,
    /// Per signal, a `trireg` net's charge. Empty for a plan without one.
    charges: Vec<Option<charge::Charge>>,
    /// Whether any net resolves by strength.
    any: bool,
}

impl StrengthTables {
    fn new(
        plan: &CanonicalDigitalPlan,
        spans: &[DriverSpan],
        contributions: &[Contribution],
    ) -> Self {
        use rspice_veriloga::canonical_ir::digital::{DigitalDriveStrength, DigitalGateKind};
        let mut tables = Self {
            nets: vec![NetResolution::Wire; plan.signals.len()],
            slots: vec![DigitalDriveStrength::STRONG; contributions.len()],
            gates: Vec::new(),
            switches: Vec::new(),
            readers: std::collections::HashMap::new(),
            islands: islands::Islands::default(),
            charges: Vec::new(),
            any: false,
        };
        if !plan.strength.gates.is_empty() {
            tables.gates = vec![None; contributions.len()];
        }
        // A plan's net bit as `(signal, storage position)`, if in range.
        let net_bit = |signal: DigitalSignalId, low: i64| {
            let width = plan
                .signals
                .get(usize::from(signal))?
                .declared_range()
                .width();
            let bit = u32::try_from(low).ok()?;
            (bit < width).then_some((signal, bit))
        };
        let mut bridges = Vec::new();
        for gate in &plan.strength.gates {
            let signal = usize::from(gate.driver.signal);
            let Some(span) = spans.get(signal) else {
                continue;
            };
            let offset = gate.driver.index as usize;
            if offset >= span.count {
                continue;
            }
            let slot = span.start + offset;
            tables.gates[slot] = Some(match gate.kind {
                DigitalGateKind::Tristate => strength::SlotGate::Tristate,
                DigitalGateKind::Mos { resistive } => {
                    let switch = gate.source.as_ref().and_then(|source| {
                        let range = plan
                            .signals
                            .get(usize::from(source.signal))?
                            .declared_range();
                        let bit = u32::try_from(source.select.low_position(range)).ok()?;
                        (bit < range.width()).then(|| {
                            tables.switches.push(strength::Switch {
                                target: gate.driver.signal,
                                source: source.signal,
                                bit,
                            });
                            tables.switches.len() - 1
                        })
                    });
                    if let Some(switch) = switch {
                        let source = tables.switches[switch].source;
                        tables.readers.entry(source).or_default().push(switch);
                    }
                    strength::SlotGate::Mos { resistive, switch }
                }
                DigitalGateKind::Tran { resistive } => {
                    let source = gate.source.as_ref().and_then(|source| {
                        let range = plan
                            .signals
                            .get(usize::from(source.signal))?
                            .declared_range();
                        net_bit(source.signal, source.select.low_position(range))
                    });
                    let target = net_bit(gate.driver.signal, contributions[slot].low);
                    let bridge = source.zip(target).map(|(source, target)| {
                        bridges.push(islands::BridgeEnd {
                            slot,
                            resistive,
                            target,
                            source,
                        });
                        bridges.len() - 1
                    });
                    strength::SlotGate::Tran { bridge }
                }
            });
            // A gated driver's output is a strength (see `store/strength.rs`).
            if let Some(net) = tables.nets.get_mut(signal)
                && *net == NetResolution::Wire
            {
                *net = NetResolution::Strength(None);
            }
        }
        tables.islands = islands::Islands::new(&bridges, &plan.bit_aliases);
        for net in &plan.strength.nets {
            if let Some(entry) = tables.nets.get_mut(usize::from(net.signal)) {
                *entry = NetResolution::of(net.net_type);
            }
            if let Some(charge) = charge::Charge::of(net.net_type, plan.timing.precision_exponent) {
                if tables.charges.is_empty() {
                    tables.charges = vec![None; plan.signals.len()];
                }
                if let Some(entry) = tables.charges.get_mut(usize::from(net.signal)) {
                    *entry = Some(charge);
                }
            }
        }
        tables.islands.mark_charged(&tables.charges);
        for driver in &plan.strength.drivers {
            let signal = usize::from(driver.driver.signal);
            let (Some(span), Some(net)) = (spans.get(signal), tables.nets.get_mut(signal)) else {
                continue;
            };
            let offset = driver.driver.index as usize;
            if offset < span.count {
                tables.slots[span.start + offset] = driver.strength;
            }
            // A wired net carries no strength (see `store/strength.rs`).
            if *net == NetResolution::Wire {
                *net = NetResolution::Strength(None);
            }
        }
        tables.any = !tables.gates.is_empty()
            || tables
                .nets
                .iter()
                .any(|net| matches!(net, NetResolution::Strength(_)));
        tables
    }
}

impl DigitalSignalStore {
    /// What evaluates the functions of the store's plan that no process runs.
    pub(crate) fn evaluator(&self) -> &DigitalEvaluator {
        &self.evaluator
    }

    pub(crate) fn current_sequence(&self) -> Option<u64> {
        self.sequence
    }

    fn next_sequence(&mut self) -> u64 {
        self.sequence = self.sequence.and_then(|value| value.checked_add(1));
        self.sequence.unwrap_or(u64::MAX)
    }

    pub(super) fn has_activation_captures(&self) -> bool {
        !self.expression_captures.is_empty()
            || !self.event_captures.is_empty()
            || !self.delayed.is_empty()
    }

    pub(crate) fn take_event_captures(&mut self) -> Vec<EventCapture> {
        std::mem::take(&mut self.event_captures)
    }

    fn ready_update(&mut self, update: DigitalDeferredUpdate, order: u64) {
        if self.deferred.last().is_some_and(|last| last.order > order) {
            self.deferred_ordered = false;
        }
        self.deferred.push(ReadyUpdate { order, update });
    }

    pub(crate) fn release_event_capture(&mut self, capture: EventCapture) {
        // Eligible updates from ordered statements retain capture order, even
        // when their event conditions become true in the opposite order.
        self.ready_update(capture.update, capture.sequence);
    }

    pub(crate) fn register_expression_wait(
        &mut self,
        wait: DigitalExpressionWait,
        remaining: DigitalEventCount,
    ) -> u64 {
        let sequence = self.next_sequence();
        self.insert_expression_wait(sequence, wait, remaining);
        sequence
    }

    fn insert_expression_wait(
        &mut self,
        sequence: u64,
        wait: DigitalExpressionWait,
        remaining: DigitalEventCount,
    ) {
        for signal in wait.dependencies() {
            self.expression_inputs[usize::from(*signal)].insert(sequence);
        }
        self.expression_waits
            .insert(sequence, ExpressionSubscription { wait, remaining });
    }

    pub(crate) fn bind_wait_frame(
        &mut self,
        token: u64,
        owner: usize,
        slots: &[rspice_veriloga::canonical_ir::digital_eval::DigitalScalar],
    ) {
        if let Some(subscription) = self.expression_waits.get_mut(&token) {
            subscription.wait.bind_frame(owner, slots);
        }
    }

    pub(crate) fn take_frame_wakes(&mut self) -> Vec<(usize, u64)> {
        std::mem::take(&mut self.frame_wakes)
    }

    pub(crate) fn observe_fork_slot(
        &mut self,
        owner: usize,
        slot: u32,
        value: &rspice_veriloga::canonical_ir::digital_eval::DigitalScalar,
    ) -> Result<(), DigitalEvalError> {
        if self.expression_waits.is_empty() {
            return Ok(());
        }
        let mut waits = std::mem::take(&mut self.expression_waits);
        let mut scratch = std::mem::take(&mut self.expression_scratch);
        let (plan, evaluator) = (Arc::clone(&self.plan), self.evaluator.clone());
        let start = self.frame_wakes.len();
        let result = waits.iter_mut().try_for_each(|(&token, subscription)| {
            if subscription.wait.observe_slot(
                &plan,
                owner,
                slot,
                value,
                &evaluator,
                self,
                &mut scratch,
            )? && subscription.remaining.consume()
            {
                self.frame_wakes.push((self.transitions.len(), token));
            }
            Ok(())
        });
        self.expression_scratch = scratch;
        self.expression_waits = waits;
        for index in start..self.frame_wakes.len() {
            self.cancel_expression_wait(self.frame_wakes[index].1);
        }
        result
    }

    /// Drop a thread's expression subscription: a `disable` ended its wait.
    pub(crate) fn cancel_expression_wait(&mut self, token: u64) {
        if let Some(subscription) = self.expression_waits.remove(&token) {
            for input in subscription.wait.dependencies() {
                self.expression_inputs[usize::from(*input)].remove(&token);
            }
        }
    }

    pub(crate) fn take_expression_captures(&mut self) -> Vec<(u64, DigitalDeferredUpdate)> {
        std::mem::take(&mut self.expression_captures)
    }

    pub(crate) fn take_expression_error(&mut self) -> Option<(usize, DigitalEvalError)> {
        self.expression_error.take()
    }

    pub(crate) fn release_expression_capture(
        &mut self,
        sequence: u64,
        update: DigitalDeferredUpdate,
    ) {
        self.ready_update(update, sequence);
    }

    /// Evaluate at the write, before a later write can hide an intermediate
    /// value. Only subscriptions indexed by this input are visited.
    fn observe_expressions(&mut self, signal: DigitalSignalId) -> Vec<u64> {
        if self.expression_inputs[usize::from(signal)].is_empty() || self.expression_error.is_some()
        {
            return Vec::new();
        }
        let mut waits = std::mem::take(&mut self.expression_waits);
        let mut scratch = std::mem::take(&mut self.expression_scratch);
        let (plan, evaluator) = (Arc::clone(&self.plan), self.evaluator.clone());
        let candidates: Vec<_> = self.expression_inputs[usize::from(signal)]
            .iter()
            .copied()
            .collect();
        let mut satisfied = Vec::new();
        for id in candidates {
            let wait = waits.get_mut(&id).expect("indexed expression wait");
            let occurred = wait
                .wait
                .observe(&plan, signal, &evaluator, self, &mut scratch);
            match occurred {
                Ok(true) if wait.remaining.consume() => {
                    let wait = waits.remove(&id).unwrap();
                    for input in wait.wait.dependencies() {
                        self.expression_inputs[usize::from(*input)].remove(&id);
                    }
                    satisfied.push(id);
                }
                Ok(_) => {}
                Err(error) => {
                    self.expression_error = Some((usize::from(wait.wait.process()), error));
                    break;
                }
            }
        }
        self.expression_scratch = scratch;
        self.expression_waits = waits;
        satisfied
    }

    pub(crate) fn set_activation_clock(&mut self, clock: DigitalClock) {
        self.activation_clock = Some(clock);
    }

    /// A read-only monitor region borrows a complete settled sample bank,
    /// including the analog variables that ordinary processes request lazily.
    pub(super) fn swap_observation(
        &mut self,
        samples: &mut Vec<Option<f64>>,
        clock: &mut Option<DigitalClock>,
    ) {
        std::mem::swap(&mut self.analog_samples, samples);
        std::mem::swap(&mut self.activation_clock, clock);
    }

    /// Give every net with drivers, still high impedance, an unknown value
    /// until its first driver has run.
    ///
    /// A net with drivers takes their output value (IEEE 1364-2005 section
    /// 4.2.1), which is unknown before any has run, so a driver's first `x`
    /// is no change: an `always @(w)` on a net an unknown variable drives does
    /// not wake at time zero, as in Icarus Verilog. A net its type drives
    /// (`tri0`, `supply1`) or a `trireg` keeps the value it already has.
    ///
    /// A net whose only drivers assign a constant `z` (`assign v = 1'bz;`)
    /// stays `z`: such a driver adds nothing to the resolution (section 7.10)
    /// and Icarus elaborates it away, so the net never changes and an
    /// `always @(v)` does not wake.
    pub(crate) fn start_driven_nets_unknown(&mut self) {
        for driver in &self.plan.drivers {
            let index = usize::from(driver.id.signal);
            let width = self.widths[index];
            if !self.variables[index]
                && !self.kinds[index].is_real()
                && self.values[index].bit(0) == FourStateBit::HighImpedance
                && self.values[index] == FourStateValue::splat(width, FourStateBit::HighImpedance)
                && !assigns_constant_high_impedance(&self.plan, driver)
            {
                self.values[index] = FourStateValue::splat(width, FourStateBit::Unknown);
            }
        }
        self.rebase_analog_events();
    }

    /// Establish baselines exactly when the effective inputs are populated
    /// without transitions (startup, staged initialization or restart).
    fn rebase_analog_events(&mut self) {
        if self.plan.analog_event_expressions.is_empty() {
            return;
        }
        let (plan, evaluator) = (Arc::clone(&self.plan), self.evaluator.clone());
        let mut scratch = std::mem::take(&mut self.expression_scratch);
        let values = (0..plan.analog_event_expressions.len())
            .map(|index| evaluator.analog_event(&plan, index, self, &mut scratch))
            .collect::<Result<Vec<_>, _>>();
        self.expression_scratch = scratch;
        match values {
            Ok(previous) => self.analog_edges.rebase(&plan, previous),
            Err(error) => self.expression_error = Some((0, error)),
        }
    }

    /// Build a store for one plan.
    ///
    /// Initial values follow IEEE 1364-2005 directly and are not a policy this
    /// store gets to choose: a variable holds `x` (section 4.2.2) and a net
    /// holds the resolution of its drivers, which before any driver has run is
    /// `z` on every bit (section 7.9). An undriven net is therefore `z` and
    /// stays `z` until something outside the design writes it.
    #[cfg(test)]
    pub(crate) fn new(plan: &CanonicalDigitalPlan) -> Self {
        Self::from_plan(Arc::new(plan.clone()))
    }

    pub(crate) fn from_plan(plan: Arc<CanonicalDigitalPlan>) -> Self {
        let count = plan.signals.len();
        let mut widths = Vec::with_capacity(count);
        let mut kinds = Vec::with_capacity(count);
        let mut variables = Vec::with_capacity(count);
        let mut values = Vec::with_capacity(count);
        for signal in &plan.signals {
            widths.push(signal.width);
            kinds.push(signal.kind);
            variables.push(signal.procedurally_assignable);
            values.push(signal.record_default().unwrap_or_else(|| {
                FourStateValue::splat(
                    signal.width,
                    if signal.kind.is_two_state() {
                        FourStateBit::Zero
                    } else if signal.procedurally_assignable || signal.nettype {
                        FourStateBit::Unknown
                    } else {
                        FourStateBit::HighImpedance
                    },
                )
            }));
        }
        // Verilog-AMS LRM 2.4 section 3.7 states this as the net's own initial
        // value and not as a consequence of having no drivers: "unlike other
        // digital nets which have an initial value of `z`, wreal nets shall
        // have an initial value of zero". So it is written here, where the
        // four-state initial values are, rather than left to the fold.
        let mut reals = vec![RealSlot::default(); count];
        // Declaration values are part of the initial accepted store. They do
        // not create drivers, events, or assignments to replay after rejection.
        for (index, signal) in plan.signals.iter().enumerate() {
            if signal.kind.resolution() == Some(DigitalRealResolution::FourState) {
                reals[index] = RealSlot::Z;
            }
            match &signal.initial_value {
                Some(rspice_veriloga::canonical_ir::digital::DigitalInitialValue::FourState(
                    value,
                )) => values[index] = value.clone(),
                Some(rspice_veriloga::canonical_ir::digital::DigitalInitialValue::Real(value)) => {
                    reals[index] = RealSlot::from_abi(*value)
                }
                None => {}
            }
        }

        // Grouped by net so resolution reads one contiguous slice, and sized
        // from the plan so a driver that has never run still occupies its slot.
        // IDs are dense within each signal, but successive drivers need
        // not target the same net. Count and prefix-sum once, then scatter
        // by local driver index, preserving resolver and checkpoint order.
        let mut spans = vec![DriverSpan { start: 0, count: 0 }; count];
        for driver in &plan.drivers {
            spans[usize::from(driver.id.signal)].count += 1;
        }
        let mut start = 0;
        for span in &mut spans {
            span.start = start;
            start += span.count;
        }
        let mut contributions = vec![
            Contribution {
                low: 0,
                value: ContributionValue::FourState(None)
            };
            start
        ];
        for driver in &plan.drivers {
            let index = usize::from(driver.id.signal);
            let slot = spans[index].start + driver.id.index as usize;
            let declared = &plan.signals[index];
            let contribution = &mut contributions[slot];
            if declared.kind.is_real() {
                contribution.value = ContributionValue::Real(None);
            } else {
                contribution.low = driver.target.select.low_position(declared.declared_range());
            }
        }
        let real_resolvers: Arc<[RealResolverRuntime]> = plan
            .real_resolvers
            .iter()
            .map(RealResolverRuntime::new)
            .collect();

        let strengths = Arc::new(StrengthTables::new(&plan, &spans, &contributions));
        let passed = vec![StrengthBit::HIGH_Z; strengths.switches.len()];
        let bridged = vec![StrengthBit::HIGH_Z; strengths.islands.bridge_count()];
        // A net its type drives (`tri0`, `supply1`, ...) starts at that
        // driver's value, which is the resolution of its drivers before any
        // has run.
        for (index, net) in strengths.nets.iter().enumerate() {
            if let NetResolution::Strength(Some(implicit)) = net {
                values[index] = FourStateValue::splat(widths[index], implicit.value());
            }
        }
        let charge = charge::ChargeState::new(&strengths, &widths, &mut values);
        let connected_reals =
            (!plan.real_aliases.is_empty()).then(|| Arc::new(RealConnections::new(&plan)));
        let delays = delays::StoreDelays::new(&plan, &spans);
        let mut store = Self {
            delays,
            strengths,
            passed,
            bridged,
            charge,
            connected_reals,
            values: values.into(),
            reals: reals.into(),
            kinds: kinds.into(),
            widths: widths.into(),
            variables: variables.into(),
            contributions,
            spans: spans.into(),
            deferred: Vec::new(),
            deferred_ordered: true,
            event_captures: Vec::new(),
            sequence: Some(0),
            delayed: Vec::new(),
            transitions: Vec::new(),
            watchers: vec![0; plan.signals.len()].into(),
            queue_every_change: false,
            queue_activation: false,
            analog_samples: vec![None; plan.analog_probes.len()],
            analog_variable_probes: plan.analog_probes.iter().filter_map(|probe| {
                matches!(probe.target, rspice_veriloga::canonical_ir::digital::DigitalAnalogProbeTarget::Variable { .. })
                    .then_some(probe.id)
            }).collect(),
            analog_variable_inputs: None,
            activation_clock: None,
            traces: traces::StoreTraces::default(),
            analog_edges: Default::default(),
            evaluator: DigitalEvaluator::new(&plan),
            plan,
            connected: None,
            external_reals: None,
            external_changes: Vec::new(),
            external_batch: None,
            expression_waits: BTreeMap::new(),
            frame_wakes: Vec::new(),
            expression_inputs: vec![BTreeSet::new(); count].into(),
            expression_scratch: DigitalEvaluatorScratch::default(),
            real_resolvers,
            resolver_failure: OnceLock::new(),
            expression_error: None,
            expression_captures: Vec::new(),
            overrides: Default::default(),
            external_writes: 0,
            linked_changes: LinkedChanges::default(),
        };
        if !store.plan.bit_aliases.is_empty() {
            store
                .connect_bits(&[])
                .expect("validated HDL wire-bit aliases");
        }
        store.initialize_delays();
        store.activate_nettype_resolutions();
        store.rebase_analog_events();
        store
    }

    /// Publish one converged analog solution's probe values into the store.
    ///
    /// Refresh electrical probes from the candidate solution and invalidate
    /// variable probes until their producer completes a normal evaluation.
    ///
    /// A slice of a different length than the plan declared probes is a caller
    /// that built the store from one plan and the samples from another, so it
    /// writes nothing rather than a prefix — a partially refreshed bank would
    /// let a process read one net at this timepoint and another at the last.
    pub(crate) fn sample_analog_probes(&mut self, values: &[Option<f64>]) {
        if values.len() != self.analog_samples.len() {
            debug_assert!(
                false,
                "analog probe sample has {} values for {} declared probes",
                values.len(),
                self.analog_samples.len()
            );
            return;
        }
        for (slot, value) in self.analog_samples.iter_mut().zip(values) {
            *slot = *value;
        }
        // Physical solution samples cannot certify an analog evaluation's
        // published variables, even if their buffer slots contain numbers.
        for id in &self.analog_variable_probes {
            self.analog_samples[usize::from(*id)] = None;
        }
    }

    /// Whether [`Self::sample_analog_probes`] with `values` would leave the
    /// bank exactly as it is.
    pub(crate) fn analog_samples_match(&self, values: &[Option<f64>]) -> bool {
        values.len() == self.analog_samples.len()
            && self
                .analog_samples
                .iter()
                .zip(values)
                .enumerate()
                .all(|(index, (held, value))| {
                    let sampled = if self
                        .analog_variable_probes
                        .iter()
                        .any(|id| usize::from(*id) == index)
                    {
                        None
                    } else {
                        *value
                    };
                    held.map(f64::to_bits) == sampled.map(f64::to_bits)
                })
    }

    /// Whether a host's dispatch round would find nothing pending: no
    /// transition, deferred update, override, charge or delay request, and no
    /// error waiting to be reported.
    pub(crate) fn dispatch_is_idle(&self) -> bool {
        self.transitions.is_empty() && self.deferred.is_empty() && self.only_changes_pending()
    }

    /// An Active dispatch can consume the transition buffer directly.
    /// Deferred updates still wait for their own region.
    pub(super) fn only_changes_pending(&self) -> bool {
        self.sequence.is_some()
            && self.frame_wakes.is_empty()
            && self.expression_error.is_none()
            && self.resolver_failure.get().is_none()
            && self.overrides_settled()
            && !self.has_charge_refusal()
            && !self.has_charge_changes()
            && !self.has_delay_requests()
    }

    pub(crate) fn sample_analog_variables(&mut self, samples: &[(DigitalAnalogProbeId, f64)]) {
        self.external_writes = self.external_writes.wrapping_add(1);
        for &(id, value) in samples {
            self.analog_samples[usize::from(id)] = Some(value);
        }
    }

    pub(crate) fn bind_analog_variable_inputs(
        &mut self,
        inputs: std::collections::HashMap<DigitalSignalId, Vec<DigitalAnalogProbeId>>,
    ) {
        self.analog_variable_inputs = Some(Arc::new(inputs));
    }

    /// Also keeps the analog edge watch list and the list of signals enrolled
    /// instances read, which are wiring of the same kind.
    pub(crate) fn inherit_analog_variable_inputs(&mut self, source: &Self) {
        self.analog_variable_inputs = source.analog_variable_inputs.clone();
        self.analog_edges.inherit(&source.analog_edges);
        self.linked_changes.inherit(&source.linked_changes);
    }

    pub(crate) fn linked_changes(&self) -> &LinkedChanges {
        &self.linked_changes
    }

    pub(crate) fn linked_changes_mut(&mut self) -> &mut LinkedChanges {
        &mut self.linked_changes
    }

    pub(crate) fn analog_edges(&self) -> &super::mixed::digital_edges::AnalogEdgeLatch {
        &self.analog_edges
    }

    pub(crate) fn analog_edges_mut(&mut self) -> &mut super::mixed::digital_edges::AnalogEdgeLatch {
        &mut self.analog_edges
    }

    /// A new procedural occurrence can change retained variables without
    /// changing any of their combinational digital inputs.
    pub(crate) fn clear_analog_variables(&mut self) {
        for id in &self.analog_variable_probes {
            self.analog_samples[usize::from(*id)] = None;
        }
    }

    fn invalidate_analog_variables(&mut self, signal: DigitalSignalId) {
        let probes = match &self.analog_variable_inputs {
            Some(inputs) => inputs.get(&signal).map(Vec::as_slice).unwrap_or(&[]),
            None => &self.analog_variable_probes,
        };
        for id in probes {
            self.analog_samples[usize::from(*id)] = None;
        }
    }

    /// The count of writes from outside the design; see the field.
    pub(crate) fn external_writes(&self) -> u64 {
        self.external_writes
    }

    /// The value a signal holds right now.
    pub(crate) fn value(&self, signal: DigitalSignalId) -> Option<&FourStateValue> {
        self.values.get(usize::from(signal))
    }

    /// Write a signal from outside the design.
    ///
    /// This is how a stimulus generator drives a top-level input, and it is
    /// deliberately not the same operation as a driver's contribution: an
    /// external writer has no [`DigitalDriverId`], so its value cannot enter
    /// the resolution. A net the design drives is refused rather than
    /// overwritten.
    pub(crate) fn force(
        &mut self,
        signal: DigitalSignalId,
        value: FourStateValue,
        plan: &CanonicalDigitalPlan,
    ) -> Result<(), StoreError> {
        self.check_force(signal, &value, plan)?;
        self.external_writes = self.external_writes.wrapping_add(1);
        self.publish_input(signal, value);
        Ok(())
    }

    /// Whether [`Self::force`] would be accepted, without writing anything.
    ///
    /// Every reason `force` refuses is a property of the design and the value
    /// offered, not of anything the write does, so the whole refusal can be
    /// asked in advance. That is what lets a caller publishing a *bank* of
    /// co-timed drives establish that all of them are acceptable before any of
    /// them lands, instead of snapshotting the running host so a later refusal
    /// can be undone. The rule is stated here once and `force` asks it, so the
    /// predicate and the write can never disagree about what is allowed.
    pub(crate) fn check_force(
        &self,
        signal: DigitalSignalId,
        value: &FourStateValue,
        plan: &CanonicalDigitalPlan,
    ) -> Result<(), StoreError> {
        let index = usize::from(signal);
        let declared = *self
            .widths
            .get(index)
            .ok_or(StoreError::UndeclaredSignal(signal))?;
        let name = signal_name(plan, signal);
        if self.is_real(signal) {
            return Err(StoreError::RealPortDrivenWithBits { signal, name });
        }
        if value.width() != declared {
            return Err(StoreError::WidthMismatch {
                signal,
                name,
                declared,
                offered: value.width(),
            });
        }
        let drivers = self.spans[index].count;
        if drivers > 0 {
            return Err(StoreError::ExternallyDrivenNetHasDrivers {
                signal,
                name,
                drivers,
            });
        }
        if self.force_changes_connected_bit(signal, value) {
            return Err(StoreError::LinkedNetRequiresDriver { name });
        }
        Ok(())
    }

    /// Write a real net from outside the design.
    ///
    /// The real twin of [`Self::force`], and refused on the same ground: a net
    /// the design already drives would need the stimulus resolved against the
    /// design's contribution rather than overwritten, and there is no driver
    /// identity for a stimulus to occupy.
    pub(crate) fn force_real(
        &mut self,
        signal: DigitalSignalId,
        value: f64,
        plan: &CanonicalDigitalPlan,
    ) -> Result<(), StoreError> {
        self.check_force_real(signal, plan)?;
        self.external_writes = self.external_writes.wrapping_add(1);
        self.publish_real(signal, value);
        Ok(())
    }

    pub(crate) fn check_force_real(
        &self,
        signal: DigitalSignalId,
        plan: &CanonicalDigitalPlan,
    ) -> Result<(), StoreError> {
        let index = usize::from(signal);
        if index >= self.reals.len() {
            return Err(StoreError::UndeclaredSignal(signal));
        }
        let name = signal_name(plan, signal);
        if !self.is_real(signal) {
            return Err(StoreError::FourStatePortDrivenWithAReal { signal, name });
        }
        let drivers = self
            .real_members(&signal)
            .iter()
            .map(|member| {
                self.spans[usize::from(*member)].count + self.external_real_values(*member).count()
            })
            .sum();
        if drivers > 0 {
            return Err(StoreError::ExternallyDrivenNetHasDrivers {
                signal,
                name,
                drivers,
            });
        }
        Ok(())
    }

    /// Remove timed captures for transfer to the host's event schedule.
    pub(super) fn take_delayed_updates(&mut self) -> Vec<ReadyUpdate> {
        std::mem::take(&mut self.delayed)
    }

    /// IEEE 1800-2023 §4.6 orders NBAs by execution, not by wakeup.
    /// An active process may already have queued a newer write this tick.
    pub(super) fn release_delayed_update(&mut self, mut capture: ReadyUpdate) {
        capture.update.wait = None;
        self.ready_update(capture.update, capture.order);
    }

    /// Apply every deferred update belonging to one region, oldest first.
    ///
    /// Partitioned rather than drained wholesale so a promotion moves exactly
    /// one region: a nonblocking update must not be applied in the same pass as
    /// an inactive-region one, or `#0` would stop meaning "after the active
    /// region and before the nonblocking one".
    pub(crate) fn apply_deferred_in<E>(
        &mut self,
        region: DigitalSchedulingRegion,
        mut apply: impl FnMut(&mut Self, DigitalDeferredUpdate) -> Result<(), E>,
    ) -> Result<bool, E> {
        if !self
            .deferred
            .iter()
            .any(|ready| ready.update.region == region)
        {
            return Ok(false);
        }
        // Normal NBA traffic is append-only and already ordered. Timed and
        // event-controlled captures can become ready out of order, so sort
        // only when that happened, before any update in the region is applied.
        if !self.deferred_ordered {
            self.deferred.sort_by_key(|ready| ready.order);
            self.deferred_ordered = true;
        }
        // Lend the original queue to the promotion. Extraction compacts
        // later regions in place. On error the unexecuted tail of this
        // region still drains, exactly as when the whole batch was taken
        // before applying its first item.
        let mut queue = std::mem::take(&mut self.deferred);
        let mut result = Ok(true);
        for ready in queue.extract_if(.., |ready| ready.update.region == region) {
            if result.is_ok() {
                result = apply(self, ready.update).map(|()| true);
            }
        }
        // A new update generated during promotion belongs to a later
        // iteration, never to the region currently being drained.
        if !self.deferred.is_empty() {
            self.deferred_ordered &= queue
                .last()
                .is_none_or(|last| last.order <= self.deferred[0].order);
            queue.append(&mut self.deferred);
        }
        self.deferred = queue;
        result
    }

    /// Value changes since the last drain, oldest first.
    ///
    /// The tests' reader. The host drains through
    /// [`Self::drain_transitions_into`], which is the same operation without
    /// the allocation; this one hands back an owned queue, which is what an
    /// assertion about one wants and what no hot path should ask for.
    #[cfg(test)]
    pub(crate) fn take_transitions(&mut self) -> Vec<SignalTransition> {
        std::mem::take(&mut self.transitions)
    }

    /// Changes a running process made that have not been dispatched.
    pub(crate) fn pending_changes(&self) -> &[SignalTransition] {
        &self.transitions
    }

    pub(super) fn consume_single_change(&mut self) {
        debug_assert_eq!(self.transitions.len(), 1);
        self.transitions.clear();
    }

    /// Drain the value changes into a buffer the caller owns.
    ///
    /// The same drain as [`Self::take_transitions`] with the allocation taken
    /// out of it: the caller's cleared buffer becomes the queue and the queue
    /// becomes the caller's, so the two capacities swap rather than one being
    /// obtained and the other dropped. A dispatch round happens whenever
    /// anything moves, which on a gate-level design is most activations.
    pub(crate) fn drain_transitions_into(&mut self, out: &mut Vec<SignalTransition>) {
        out.clear();
        std::mem::swap(&mut self.transitions, out);
    }

    /// The value a real net holds right now.
    pub(crate) fn real_value(&self, signal: DigitalSignalId) -> Option<f64> {
        self.reals
            .get(usize::from(signal))
            .copied()
            .map(RealSlot::to_abi)
    }

    /// Whether the plan calls this signal real.
    pub(crate) fn is_real(&self, signal: DigitalSignalId) -> bool {
        self.kinds
            .get(usize::from(signal))
            .is_some_and(|kind| kind.is_real())
    }

    pub(super) fn is_two_state(&self, signal: DigitalSignalId) -> bool {
        self.kinds
            .get(usize::from(signal))
            .is_some_and(|kind| kind.is_two_state())
    }

    /// External stimulus and file loads bypass the procedural evaluator.
    /// Convert before admitting the value beneath a force or observing any
    /// transition. Ordinary procedural writes already arrive converted.
    pub(super) fn publish_input(&mut self, signal: DigitalSignalId, mut value: FourStateValue) {
        if self.kinds[usize::from(signal)].is_two_state() {
            value.coerce_two_state();
        }
        self.publish(signal, value);
    }

    /// Store a value and record the transition if it is one. An overridden
    /// signal takes the value beneath its override instead.
    fn publish(&mut self, signal: DigitalSignalId, value: FourStateValue) {
        let value = if self.overrides.is_empty() {
            value
        } else {
            self.admit(signal, value)
        };
        self.publish_unadmitted(signal, value);
    }

    /// Store a value as the signal's effective one.
    fn publish_unadmitted(&mut self, signal: DigitalSignalId, value: FourStateValue) {
        let index = usize::from(signal);
        if self.values[index] == value {
            return;
        }
        let previous = std::mem::replace(&mut self.values[index], value.clone());
        self.record_bit_change(signal, previous, value);
    }

    fn record_bit_change(
        &mut self,
        signal: DigitalSignalId,
        previous: FourStateValue,
        value: FourStateValue,
    ) {
        self.record_transition(
            signal,
            TransitionValues::FourState {
                previous,
                next: value,
            },
        );
    }

    /// One more of the host's consumers watches `signal`'s changes.
    pub(crate) fn watch(&mut self, signal: DigitalSignalId) {
        if let Some(count) = self.watchers.get_mut(usize::from(signal)) {
            *count += 1;
        }
    }

    /// `left` fewer do.
    pub(crate) fn unwatch(&mut self, signal: DigitalSignalId, left: usize) {
        if left == 0 {
            return;
        }
        if let Some(count) = self.watchers.get_mut(usize::from(signal)) {
            let left = left as u32;
            debug_assert!(*count >= left, "a signal unwatched more often than watched");
            // Wrapping keeps a miscount on the side of queueing.
            *count = count.wrapping_sub(left);
        }
    }

    /// How many consumers watch `signal`.
    #[cfg(test)]
    pub(crate) fn watcher_count(&self, signal: DigitalSignalId) -> usize {
        self.watchers[usize::from(signal)] as usize
    }

    /// Queue every change from now on.
    pub(crate) fn queue_every_change(&mut self) {
        self.queue_every_change = true;
    }

    /// Whether every change of the activation starting now is queued.
    pub(crate) fn queue_activation(&mut self, every: bool) {
        self.queue_activation = every;
    }

    /// Whether anything the dispatch visits can read a change of `signal`
    /// recorded now: a consumer the host counts, a capture made earlier in
    /// this activation (the host takes it in only when the activation ends,
    /// but it sees the activation's later writes), or an observer of every
    /// change.
    fn change_is_read(&self, signal: DigitalSignalId) -> bool {
        self.queue_every_change
            || self.queue_activation
            || self.watchers.get(usize::from(signal)) != Some(&0)
            || self
                .event_captures
                .iter()
                .any(|capture| capture.terms.iter().any(|term| term.signal == signal))
    }

    fn record_transition(&mut self, signal: DigitalSignalId, values: TransitionValues) {
        if let Some(pending) = &mut self.external_batch {
            pending.push((signal, values));
            return;
        }
        self.linked_changes.note(signal);
        self.trace_transition(signal, &values);
        if self.analog_edges.observe(signal, &values) && self.expression_error.is_none() {
            let mut edges = std::mem::take(&mut self.analog_edges);
            let (plan, evaluator) = (Arc::clone(&self.plan), self.evaluator.clone());
            let mut scratch = std::mem::take(&mut self.expression_scratch);
            if let Err(error) = edges.observe_computed(&plan, signal, |index| {
                evaluator.analog_event(&plan, index, self, &mut scratch)
            }) {
                self.expression_error = Some((0, error));
            }
            self.expression_scratch = scratch;
            self.analog_edges = edges;
        }
        self.invalidate_analog_variables(signal);
        self.note_override_input(signal);
        let sequence = self.next_sequence();
        let expressions = self.observe_expressions(signal);
        if expressions.is_empty() && !self.change_is_read(signal) {
            // Any other consumer that starts watching later sees only changes
            // after it started, so nothing the dispatch visits reads this one.
            return;
        }
        self.transitions.push(SignalTransition {
            sequence,
            expressions,
            signal,
            values,
        });
    }

    /// Store a real value and record the transition if it is one.
    ///
    /// Direct real subscriptions compare numerical values without tolerance.
    /// A signed-zero bit change also reaches computed subscriptions such as
    /// `@($realtobits(r))`; dispatch still rejects it for a direct `@(r)`.
    fn publish_real(&mut self, signal: DigitalSignalId, value: f64) {
        let Some(topology) = self.connected_reals.as_ref().map(Arc::clone) else {
            self.publish_real_member(signal, value);
            return;
        };
        let members = topology.members(signal);
        if members.len() == 1 {
            self.publish_real_member(signal, value);
            return;
        }
        // Install every alias value before computed subscriptions inspect any
        // one of them; r0-r1 must never observe a transient alias disagreement.
        let own_batch = self.external_batch.is_none();
        if own_batch {
            self.external_batch = Some(Vec::new());
        }
        let start = self.external_changes.len();
        for &member in members {
            self.publish_real_member(member, value);
        }
        if own_batch {
            for (index, change) in self.external_changes[start..].iter_mut().enumerate() {
                change.set_start(index == 0);
            }
            for (member, values) in self.external_batch.take().unwrap() {
                self.record_transition(member, values);
            }
        }
    }

    fn publish_real_member(&mut self, signal: DigitalSignalId, value: f64) {
        let value = if self.overrides.is_empty() {
            value
        } else {
            self.admit_real(signal, value)
        };
        self.publish_real_member_unadmitted(signal, value);
    }

    fn publish_real_member_unadmitted(&mut self, signal: DigitalSignalId, value: f64) {
        let index = usize::from(signal);
        if self.reals[index].to_bits() == value.to_bits() {
            return;
        }
        let previous =
            std::mem::replace(&mut self.reals[index], RealSlot::from_abi(value)).to_abi();
        if self
            .external_reals
            .as_ref()
            .is_some_and(|real| real.topology.observed.contains(&signal))
        {
            self.external_changes.push(ExternalNetChange::Real {
                signal,
                previous,
                value,
                starts_publication: true,
            });
        }
        self.record_transition(
            signal,
            TransitionValues::Real {
                previous,
                next: value,
            },
        );
    }

    /// Give every net of a real nettype the value its own resolution
    /// function answers, before the run starts.
    ///
    /// IEEE 1800-2017 section 6.7.3: the function "shall be activated at
    /// time zero at least once", and "this activation occurs even for such
    /// nets with no drivers or no value changes on drivers at time zero",
    /// its note naming that case — "the value would be determined by the
    /// resolution function executed with an empty array of driver values".
    /// The same clause says the net's initial value "shall be set before any
    /// initial or always procedures are started", which is why the answer is
    /// written as the value the net starts out holding rather than published
    /// as a transition: no process has run, so there is no reader to tell
    /// that the net ever held the data type's default.
    ///
    /// A net with drivers is activated too. Its drivers have produced
    /// nothing yet, so the function sees an array of the right length full
    /// of the element default, which is the state the clause describes as
    /// "no value changes on drivers at time zero".
    ///
    /// Each member of a net resolves the whole net, so writing only its own
    /// slot still leaves every member of an aliased net holding the one
    /// value: the loop reaches each of them in turn.
    fn activate_nettype_resolutions(&mut self) {
        if self.real_resolvers.is_empty() {
            return;
        }
        for index in 0..self.kinds.len() {
            let signal = DigitalSignalId::from(index);
            match self.kinds[index] {
                DigitalSignalKind::Real(resolution) if resolution.is_user_function() => {
                    let value = self.resolve_real(signal);
                    self.reals[index] = RealSlot::from_abi(value);
                }
                DigitalSignalKind::ResolvedIntegral { .. } => {
                    self.values[index] = self.resolve(signal);
                }
                _ => continue,
            }
            if self.resolver_failure.get().is_some() {
                return;
            }
        }
    }

    /// Read packed contributions directly and reuse the evaluator's buffers.
    /// Normal wires and unresolved nettypes never invoke a function.
    fn resolve(&mut self, signal: DigitalSignalId) -> FourStateValue {
        let index = usize::from(signal);
        let DigitalSignalKind::ResolvedIntegral {
            resolver,
            two_state,
        } = self.kinds[index]
        else {
            return self.resolve_builtin(signal);
        };
        let span = self.spans[index];
        let width = self.widths[index];
        let drivers = &self.contributions[span.start..span.start + span.count];
        // An uninitialized slot is still a driver. A missing or unknown
        // index reads the element default as well.
        let read =
            |offset: Option<usize>| match offset.and_then(|i| drivers.get(i)).map(|c| &c.value) {
                Some(ContributionValue::FourState(Some(value))) => value.clone(),
                _ if two_state => FourStateValue::zero(width),
                _ => self.plan.signals[index]
                    .record_default()
                    .unwrap_or_else(|| FourStateValue::splat(width, FourStateBit::Unknown)),
            };
        let Some(runtime) = self.real_resolvers.get(resolver.index()) else {
            let _ = self.resolver_failure.set((
                format!("a net names the resolution function {resolver}"),
                DigitalEvalError::UnsealedPlan,
            ));
            return read(None);
        };
        match runtime.resolve_packed(span.count, &read, &mut self.expression_scratch) {
            Ok(value) => value,
            Err(error) => {
                let _ = self
                    .resolver_failure
                    .set((runtime.name().to_owned(), error));
                read(None)
            }
        }
    }

    /// Fold every contribution of one net into its resolved value.
    ///
    /// Starts from all-`z` and folds in declaration order. `z` is
    /// [`RESOLUTION_TABLE`]'s identity, so the starting value contributes
    /// nothing and a net with one driver resolves to exactly that driver's
    /// output over the bits it covers.
    fn resolve_builtin(&self, signal: DigitalSignalId) -> FourStateValue {
        let index = usize::from(signal);
        let width = self.widths[index];
        let span = self.spans[index];
        let combine: fn(FourStateBit, FourStateBit) -> FourStateBit =
            match self.strengths.nets[index] {
                NetResolution::Wire => {
                    // A single ordinary driver covering the entire wire
                    // resolves bit for bit to its contribution, including X/Z.
                    if span.count == 1
                        && self.slot_gate(span.start).is_none()
                        && let Contribution {
                            low: 0,
                            value: ContributionValue::FourState(Some(value)),
                        } = &self.contributions[span.start]
                        && value.width() == width
                    {
                        return value.clone();
                    }
                    // No contribution yet. A nettype starts at its data
                    // type's default, distinct from an explicit drive of Z.
                    if self.plan.signals[index].nettype {
                        if let Some(value) = self.plan.signals[index].record_default() {
                            return value;
                        }
                        return if self.kinds[index].is_two_state() {
                            FourStateValue::zero(width)
                        } else {
                            FourStateValue::splat(width, FourStateBit::Unknown)
                        };
                    }
                    resolve_bit
                }
                NetResolution::WiredAnd => |a, b| strength::wired_bit(true, a, b),
                NetResolution::WiredOr => |a, b| strength::wired_bit(false, a, b),
                NetResolution::Strength(_) => {
                    let bits = self.resolve_strengths(signal);
                    let mut resolved = FourStateValue::splat(width, FourStateBit::HighImpedance);
                    for (position, bit) in bits.into_iter().enumerate() {
                        resolved.set_bit(position as u32, bit.value());
                    }
                    return resolved;
                }
            };
        let mut resolved = FourStateValue::splat(width, FourStateBit::HighImpedance);
        for slot in span.start..span.start + span.count {
            let contribution = &self.contributions[slot];
            let ContributionValue::FourState(Some(value)) = &contribution.value else {
                continue;
            };
            // A gated driver on a wired net contributes its strength's value.
            let gated = self.slot_gate(slot).is_some();
            for offset in 0..value.width() - u32::from(gated) {
                let position = contribution.low + i64::from(offset);
                if position < 0 || position >= i64::from(width) {
                    continue;
                }
                let position = position as u32;
                let bit = if gated {
                    self.contribution_bit(slot, value, offset).value()
                } else {
                    value.bit(offset)
                };
                resolved.set_bit(position, combine(resolved.bit(position), bit));
            }
        }
        resolved
    }

    fn slot_gate(&self, slot: usize) -> Option<strength::SlotGate> {
        self.strengths.gates.get(slot).copied().flatten()
    }

    /// The strength contribution `slot` makes at bit `offset` of its own
    /// value: the bit at the driver's drive strength, or for a gated driver
    /// what its gate makes of the data bit under the enable above the data.
    fn contribution_bit(&self, slot: usize, value: &FourStateValue, offset: u32) -> StrengthBit {
        self.contribution_bit_as(slot, value, offset, false)
    }

    /// [`Self::contribution_bit`]; `free` reads what a switch passes with no
    /// `trireg`'s charge counted (`store/charge.rs`).
    fn contribution_bit_as(
        &self,
        slot: usize,
        value: &FourStateValue,
        offset: u32,
        free: bool,
    ) -> StrengthBit {
        self.gated_bit(slot, value, offset, free, None)
    }

    /// [`Self::contribution_bit_as`], a three-state gate or MOS switch read
    /// under `enable` instead of its own when one is given.
    fn gated_bit(
        &self,
        slot: usize,
        value: &FourStateValue,
        offset: u32,
        free: bool,
        enable: Option<FourStateBit>,
    ) -> StrengthBit {
        let data = value.bit(offset);
        let enable = || enable.unwrap_or_else(|| value.bit(value.width() - 1));
        match self.slot_gate(slot) {
            None => StrengthBit::driven(data, self.strengths.slots[slot]),
            Some(strength::SlotGate::Tristate) => {
                strength::tristate(data, enable(), self.strengths.slots[slot])
            }
            Some(strength::SlotGate::Mos { resistive, switch }) => {
                let enable = enable();
                // The passed net's strength, while it still carries the value
                // the switch last read; a strong drive of the data otherwise.
                let passed = switch
                    .filter(|_| offset == 0)
                    .map(|switch| self.passed[switch])
                    .filter(|passed| passed.value() == data)
                    .unwrap_or(StrengthBit::strong(data));
                strength::mos(passed, enable, resistive)
            }
            Some(strength::SlotGate::Tran { bridge }) => {
                bridge
                    .filter(|_| offset == 0)
                    .map_or(StrengthBit::HIGH_Z, |bridge| {
                        if free {
                            self.charge.bridged_free(bridge)
                        } else {
                            self.bridged(bridge)
                        }
                    })
            }
        }
    }

    /// Fold one strength net's contributions, and the driver its type adds,
    /// into a strength range per bit (IEEE 1364-2005 section 7.10). A
    /// `trireg`'s charge is one of them while its own drivers may all be `z`
    /// (`store/charge.rs`).
    fn resolve_strengths(&self, signal: DigitalSignalId) -> Vec<StrengthBit> {
        self.resolve_strengths_as(signal, false)
    }

    /// [`Self::resolve_strengths`]; `free` leaves every `trireg`'s charge
    /// out, which is what the net's drivers alone make of it.
    fn resolve_strengths_as(&self, signal: DigitalSignalId, free: bool) -> Vec<StrengthBit> {
        let (mut bits, own) = self.fold_strengths(signal, free);
        if !free && !own.is_empty() {
            self.resolve_charge(signal, &own, &mut bits);
        }
        bits
    }

    /// The contributions of [`Self::resolve_strengths_as`] without the
    /// charge, and for a `trireg` what each bit has from its own drivers,
    /// which decides whether its charge counts.
    fn fold_strengths(
        &self,
        signal: DigitalSignalId,
        free: bool,
    ) -> (Vec<StrengthBit>, Vec<charge::OwnDrive>) {
        let index = usize::from(signal);
        let width = self.widths[index];
        let span = self.spans[index];
        let mut bits = vec![StrengthBit::HIGH_Z; width as usize];
        let charged = self.charge_of(signal).is_some();
        let mut own = vec![charge::OwnDrive::default(); if charged { width as usize } else { 0 }];
        for slot in span.start..span.start + span.count {
            let contribution = &self.contributions[slot];
            let ContributionValue::FourState(Some(value)) = &contribution.value else {
                continue;
            };
            let gate = self.slot_gate(slot);
            let bridge = matches!(gate, Some(strength::SlotGate::Tran { .. }));
            for offset in 0..value.width() - u32::from(gate.is_some()) {
                let position = contribution.low + i64::from(offset);
                if position < 0 || position >= i64::from(width) {
                    continue;
                }
                let passed = self.contribution_bit_as(slot, value, offset, free);
                let bit = &mut bits[position as usize];
                *bit = bit.resolve(passed);
                if let Some(own) = own.get_mut(position as usize) {
                    if bridge {
                        own.pass(passed);
                    } else {
                        self.note_own_drive(own, slot, (value, offset), passed, free);
                    }
                }
            }
        }
        if let NetResolution::Strength(Some(implicit)) = self.strengths.nets[index] {
            for bit in &mut bits {
                *bit = bit.resolve(implicit);
            }
        }
        (bits, own)
    }

    /// The strength of every bit of `signal`, least significant first, for
    /// `%v`: a strength net's resolved ranges, and a strong drive of the value
    /// everywhere else. A bit whose value a `force` or a connection decides
    /// prints that value at strong.
    pub(crate) fn strengths_of(&self, signal: DigitalSignalId) -> Vec<StrengthBit> {
        let index = usize::from(signal);
        let Some(value) = self.values.get(index) else {
            return Vec::new();
        };
        let resolved = matches!(self.strengths.nets[index], NetResolution::Strength(_))
            .then(|| self.resolve_strengths(signal));
        (0..value.width())
            .map(|bit| {
                let current = value.bit(bit);
                match &resolved {
                    Some(bits)
                        if bits[bit as usize].value() == current
                            && self.forced_bit(signal, bit).is_none() =>
                    {
                        bits[bit as usize]
                    }
                    _ => StrengthBit::strong(current),
                }
            })
            .collect()
    }

    /// The strength of the net bit MOS switch `switch` passes.
    fn switch_source(&self, switch: usize) -> StrengthBit {
        let switch = self.strengths.switches[switch];
        self.strengths_of(switch.source)
            .get(switch.bit as usize)
            .copied()
            .unwrap_or(StrengthBit::HIGH_Z)
    }

    /// Re-resolve the nets the MOS switches reading `signal` drive, where the
    /// strength they pass changed (IEEE 1364-2005 section 7.12): a strength
    /// can change without the value that wakes the switch changing.
    ///
    /// Bounded, because switches can be wired in a loop; each step only
    /// follows a strength that changed, so a settled loop stops on its own.
    fn pass_strengths(&mut self, signal: DigitalSignalId, depth: u32) {
        const MAX_SWITCH_DEPTH: u32 = 64;
        if self.strengths.readers.is_empty() || depth > MAX_SWITCH_DEPTH {
            return;
        }
        let tables = Arc::clone(&self.strengths);
        let Some(readers) = tables.readers.get(&signal) else {
            return;
        };
        for &switch in readers {
            let passed = self.switch_source(switch);
            if passed == self.passed[switch] {
                continue;
            }
            self.passed[switch] = passed;
            self.settle(tables.switches[switch].target, depth + 1);
        }
    }

    /// Re-resolve and publish `signal` after one of its contributions changed,
    /// with every switch island it belongs to, and pass the strengths it now
    /// has on through the MOS switches reading it. A net with a net delay
    /// holds the resolved value back for the host instead.
    fn settle(&mut self, signal: DigitalSignalId, depth: u32) {
        if self.settle_islands(signal, depth) {
            return;
        }
        self.note_ambiguous_charge(signal);
        let resolved = self.resolve(signal);
        if self.hold_net(signal, &resolved) {
            return;
        }
        self.publish_settled(signal, resolved, depth);
    }

    /// Publish a net's resolved value and carry its consequences on.
    fn publish_settled(&mut self, signal: DigitalSignalId, resolved: FourStateValue, depth: u32) {
        self.publish_connected(signal, resolved);
        self.note_holding(signal);
        self.pass_strengths(signal, depth);
    }

    /// Re-read every switch's passed strength from restored contributions,
    /// until a chain of switches settles.
    fn rederive_passed_strengths(&mut self) {
        for _ in 0..=self.passed.len() + self.strengths.islands.len() {
            let mut changed = self.solve_islands();
            for switch in 0..self.passed.len() {
                let passed = self.switch_source(switch);
                changed |= passed != self.passed[switch];
                self.passed[switch] = passed;
            }
            if !changed {
                break;
            }
        }
    }

    /// Combine every contribution to one real net into its resolved value.
    ///
    /// Verilog-AMS LRM 2.4 section 3.7 for the empty and single cases, and the
    /// net's own declared resolution for the rest. Written as a fold over the
    /// contributions that exist rather than one seeded with an identity,
    /// because none of these four has one: `0.0` is an identity for `sum` and
    /// for nothing else, and seeding `min` with it would clamp every net that
    /// ought to answer a positive number.
    ///
    /// `Single` reaching here with more than one contribution cannot happen —
    /// section 6.5.3 permits one driver and the front end refuses a second —
    /// but it is still given the honest answer for what it has rather than a
    /// `debug_assert`: the first driver's contribution, which is what one
    /// driver means.
    fn resolve_real(&self, signal: DigitalSignalId) -> f64 {
        self.resolve_real_and_contention(signal).0
    }

    fn resolve_real_and_contention(&self, signal: DigitalSignalId) -> (f64, bool) {
        let index = usize::from(signal);
        let Some(resolution) = self.kinds[index].resolution() else {
            return (0.0, false);
        };
        let initial = if resolution == DigitalRealResolution::FourState {
            RealSlot::Z
        } else {
            RealSlot::default()
        };
        let members = self.real_members(&signal);
        // A receiving converter's sample of the node is the net's value while
        // none of the net's own drivers has produced one, and nothing after.
        let receiving = self.receives_fallback(members);
        let contributions = members
            .iter()
            .filter(|_| !receiving)
            .flat_map(|member| {
                let span = self.spans[usize::from(*member)];
                self.contributions[span.start..span.start + span.count].iter()
            })
            .map(|contribution| match contribution.value {
                ContributionValue::Real(value) => value.unwrap_or(initial),
                ContributionValue::FourState(_) => initial,
            })
            .chain(
                members
                    .iter()
                    .flat_map(|member| self.resolving_external_reals(*member, receiving)),
            );
        if resolution == DigitalRealResolution::FourState {
            let (resolved, multiple) = RealSlot::resolve(contributions);
            return (resolved.to_abi(), multiple);
        }
        let mut contributions = contributions.map(RealSlot::to_abi).peekable();

        // Verilog-AMS LRM 2.4 section 3.7: "If no driver is connected to a
        // wreal net, its value shall be zero (0.0)." Answered from the clause
        // rather than by folding an empty sequence, so that the three
        // resolutions with no identity do not each need an answer for a case
        // the standard already gives one.
        //
        // A nettype net is the exception, and it is not this clause's: IEEE
        // 1800-2017 section 6.7.3 says the resolution function "shall be
        // activated at time zero at least once", and that "this activation
        // occurs even for such nets with no drivers", its note naming the
        // case — "the value would be determined by the resolution function
        // executed with an empty array of driver values". A net whose
        // function answers a level for no drivers is the ordinary way a
        // real-number-modelling library gives an undriven node a defined
        // one, so the call is made and its answer taken.
        if contributions.peek().is_none() && !resolution.is_user_function() {
            return (0.0, false);
        }

        let value = match resolution {
            DigitalRealResolution::FourState => unreachable!("four-state real handled above"),
            DigitalRealResolution::Single => contributions.next().unwrap_or(0.0),
            DigitalRealResolution::Sum | DigitalRealResolution::Average => {
                resolve_real_sum(contributions, resolution == DigitalRealResolution::Average)
            }
            DigitalRealResolution::Minimum | DigitalRealResolution::Maximum => {
                // A finite driver must not hide an arithmetic fault at the
                // real-to-electrical boundary. min/max would discard NaN
                // and could select a finite number over an infinity.
                let minimum = resolution == DigitalRealResolution::Minimum;
                let mut extreme = if minimum {
                    f64::INFINITY
                } else {
                    f64::NEG_INFINITY
                };
                for value in contributions {
                    if !value.is_finite() {
                        return (value, false);
                    }
                    extreme = if minimum {
                        extreme.min(value)
                    } else {
                        extreme.max(value)
                    };
                }
                extreme
            }
            // A real nettype's own resolution function (IEEE 1800-2017
            // section 6.6.7). The whole net's drivers go in at once, because
            // the function sees the array and not a running total: nothing
            // says a user's rule is associative, so folding pairwise could
            // answer a number the function never returns.
            //
            // The order is the design's and not the schedule's: each member
            // net of the connection in signal order, then each of its
            // drivers in declaration order, then the external drivers bound
            // to it. Which driver last ran never reaches the array, so the
            // same design resolves to the same number however its processes
            // happened to be ordered.
            DigitalRealResolution::Function(resolver) => {
                let drivers: Vec<f64> = contributions.collect();
                self.call_resolver(resolver, &drivers)
            }
        };
        (value, false)
    }

    /// Install one contribution and report contention even if the resolved
    /// numeric value did not change.
    pub(crate) fn drive_real_and_check(&mut self, drive: DigitalRealDrive) -> bool {
        if self.hold_real_drive(&drive) {
            return false;
        }
        self.apply_real_drive(drive)
    }

    /// Publish a real contribution once its inertial delay has expired.
    pub(crate) fn apply_real_drive(&mut self, drive: DigitalRealDrive) -> bool {
        let Some(slot) = self.contribution_slot(drive.driver) else {
            debug_assert!(false, "drive from a driver the plan does not declare");
            return false;
        };
        let signal = drive.driver.signal;
        let was_receiving = self.receives_fallback(self.real_members(&signal));
        self.contributions[slot].value =
            ContributionValue::Real(Some(RealSlot::from_abi(drive.value)));
        let (resolved, multiple) = self.resolve_real_and_contention(signal);
        self.publish_real(signal, resolved);
        self.note_real_drive(signal, was_receiving);
        multiple
    }

    /// Call a real nettype's resolution function over the values of one net's
    /// drivers (IEEE 1800-2017 section 6.6.7).
    ///
    /// A fresh working set per call: resolving a net is a read of the store,
    /// and a store shared behind an `Arc` has no scratch of its own to lend
    /// through `&self`. Only a design that declares a resolution function
    /// pays for it — no other net kind reaches here — and the allocation is
    /// one `Vec` per settle of such a net. Were it to matter, the scratch
    /// would move into the resolver's runtime behind its own lock, which is
    /// a change to this method and nothing else.
    ///
    /// A function that fails leaves the net at `0.0` and records the failure
    /// for the host to raise. The number is not an answer and is never meant
    /// to be read: the run stops at the next drain.
    fn call_resolver(&self, resolver: DigitalRealResolverId, drivers: &[f64]) -> f64 {
        let Some(runtime) = self.real_resolvers.get(resolver.index()) else {
            // A sealed plan cannot reach here: its signals are checked
            // against its own table. Recorded rather than ignored so a plan
            // built another way does not resolve silently to zero.
            let _ = self.resolver_failure.set((
                format!("a net names the resolution function {resolver}"),
                DigitalEvalError::UnsealedPlan,
            ));
            return 0.0;
        };
        let mut scratch = DigitalEvaluatorScratch::default();
        match runtime.resolve(drivers, &mut scratch) {
            Ok(value) => value,
            Err(error) => {
                let _ = self
                    .resolver_failure
                    .set((runtime.name().to_owned(), error));
                0.0
            }
        }
    }

    /// The first resolution that failed, if one did.
    pub(crate) fn take_resolver_failure(&mut self) -> Option<(String, DigitalEvalError)> {
        self.resolver_failure.take()
    }
    /// The contribution slot of one driver, if the plan declared it.
    fn contribution_slot(&self, driver: DigitalDriverId) -> Option<usize> {
        let span = self.spans.get(usize::from(driver.signal))?;
        let offset = driver.index as usize;
        (offset < span.count).then_some(span.start + offset)
    }

    /// Store a driver's value as its contribution and settle its net.
    fn apply_slot_drive(&mut self, slot: usize, signal: DigitalSignalId, value: FourStateValue) {
        self.contributions[slot].value = ContributionValue::FourState(Some(value));
        // A MOS switch reads the strength of the net it passes when it runs.
        if let Some(strength::SlotGate::Mos {
            switch: Some(switch),
            ..
        }) = self.slot_gate(slot)
        {
            self.passed[switch] = self.switch_source(switch);
        }
        self.settle(signal, 0);
    }
}

/// Sum a nonempty driver list with Neumaier compensation. Unscheduled
/// drivers count toward the mean with their initial values.
fn resolve_real_sum(mut drivers: impl Iterator<Item = f64>, average: bool) -> f64 {
    use rspice_veriloga_runtime::arithmetic::exact_sum_div;

    // FastTwoSum with the larger operand first. For a finite sum the
    // residual is exactly the part lost to rounding.
    let add = |a: f64, b: f64| {
        let sum = a + b;
        let error = if a.abs() >= b.abs() {
            (a - sum) + b
        } else {
            (b - sum) + a
        };
        (sum, error)
    };

    let mut sum = drivers.next().expect("nonempty real net");
    let mut count = 1usize;
    let mut correction = 0.0;
    let divisor = |count: usize| if average { count as f64 } else { 1.0 };
    while let Some(value) = drivers.next() {
        count += 1;
        let (next, error) = add(sum, value);
        let (corrected, lost) = if error == 0.0 || correction == 0.0 {
            (correction + error, 0.0)
        } else {
            add(correction, error)
        };
        if !next.is_finite() || lost != 0.0 {
            // Until this write, sum + correction represented every driver
            // exactly. Recover before either component loses another bit.
            let mut terms = vec![sum, correction, value];
            for driver in drivers {
                terms.push(driver);
                count += 1;
            }
            return exact_sum_div(&terms, divisor(count));
        }
        correction = corrected;
        sum = next;
    }
    // With two drivers, halving the rounded finite sum is exact whenever
    // the add rounded at all (spacing below twice MIN_POSITIVE is uniform).
    if correction == 0.0 || count == 2 {
        sum / divisor(count)
    } else if !average {
        sum + correction
    } else {
        exact_sum_div(&[sum, correction], divisor(count))
    }
}

/// Whether `driver` is a continuous assignment of a constant that is `z` on
/// every bit, which reads nothing and so never drives anything else.
fn assigns_constant_high_impedance(plan: &CanonicalDigitalPlan, driver: &DigitalDriver) -> bool {
    let Some(process) = plan.process(driver.process) else {
        return false;
    };
    if process.kind != DigitalProcessKind::ContinuousAssign || process.static_sensitivity.is_some()
    {
        return false;
    }
    let function = &process.function;
    let mut writes = function
        .values
        .iter()
        .filter_map(|value| match &value.kind {
            CfgValueKind::DigitalDriverWrite {
                driver: written,
                value,
                enable,
                ..
            } if *written == driver.id => Some((*value, *enable)),
            _ => None,
        })
        .peekable();
    writes.peek().is_some()
        && writes.all(|(value, enable)| {
            enable.is_none()
                && matches!(
                    &function.value(value).kind,
                    CfgValueKind::FourStateConstant(constant)
                        if constant == &FourStateValue::splat(
                            constant.width(),
                            FourStateBit::HighImpedance,
                        )
                )
        })
}

/// The plan's name for a signal, or a positional stand-in.
///
/// Only ever used to build a diagnostic, so an id the plan does not declare
/// produces a readable message rather than a second failure.
pub(crate) fn signal_name(plan: &CanonicalDigitalPlan, signal: DigitalSignalId) -> String {
    plan.signal(signal)
        .map(|declared: &DigitalSignal| declared.name.to_string())
        .unwrap_or_else(|| format!("signal#{}", usize::from(signal)))
}

impl DigitalEnvironment for DigitalSignalStore {
    fn read_clock(&self) -> Option<DigitalClock> {
        self.activation_clock
    }
    fn driver_query(
        &self,
        port: DigitalSignalId,
        query: rspice_veriloga::canonical_ir::DigitalDriverQuery,
        index: Option<u64>,
    ) -> Result<FourStateValue, String> {
        self.connected_driver_query(port, query, index)
    }
    fn read_signal(&self, signal: DigitalSignalId) -> Option<FourStateValue> {
        self.values.get(usize::from(signal)).cloned()
    }

    fn write_signal(&mut self, signal: DigitalSignalId, value: FourStateValue) {
        // A procedural write to a net would be a semantic error the front end
        // rejects, so reaching here with one means the plan and the store
        // disagree; storing it anyway is the lesser evil to panicking inside an
        // interpreter, and `variables` records the fact for the host's audit.
        debug_assert!(
            self.variables
                .get(usize::from(signal))
                .copied()
                .unwrap_or(true),
            "procedural write to a net; the front end should have refused it"
        );
        if usize::from(signal) >= self.values.len() {
            return;
        }
        self.publish(signal, value);
    }

    fn defer_update(&mut self, mut update: DigitalDeferredUpdate) {
        let sequence = self.next_sequence();
        let (remaining, wait) = match update.wait.take() {
            Some(DigitalWaitRequest::Repeated { count, event }) => (count, Some(*event)),
            wait => (DigitalEventCount::one(), wait),
        };
        match wait {
            Some(DigitalWaitRequest::Expressions(wait)) => {
                self.insert_expression_wait(sequence, wait, remaining);
                self.expression_captures.push((sequence, update));
            }
            Some(DigitalWaitRequest::Event(terms)) => self.event_captures.push(EventCapture {
                sequence,
                remaining,
                terms,
                update,
            }),
            Some(DigitalWaitRequest::Delay(delay)) if delay != 0 => {
                update.wait = Some(DigitalWaitRequest::Delay(delay));
                self.delayed.push(ReadyUpdate {
                    order: sequence,
                    update,
                });
            }
            Some(DigitalWaitRequest::Repeated { .. }) => {
                unreachable!("interpreter emits a single repeat control")
            }
            _ => self.ready_update(update, sequence),
        }
    }

    fn drive_signal(&mut self, mut drive: DigitalDrive) {
        let Some(slot) = self.contribution_slot(drive.driver) else {
            // A drive naming a driver the plan does not list. Dropping it is
            // the only thing that keeps the resolution honest — there is no
            // slot to put it in and folding it into the net directly would be
            // the last-write-wins bug.
            debug_assert!(false, "drive from a driver the plan does not declare");
            return;
        };
        // The contribution is a value of the net's declared data type.
        // Apply conversion before inertial filtering and checkpoint capture.
        if self.kinds[usize::from(drive.driver.signal)].is_two_state() {
            drive.value.coerce_two_state();
        }
        // A delayed driver's value waits for the host (`store/delays.rs`).
        if self.hold_drive(slot, &drive) {
            return;
        }
        self.apply_slot_drive(slot, drive.driver.signal, drive.value);
    }

    fn write_real_signal(&mut self, signal: DigitalSignalId, value: f64) {
        // The real twin of `write_signal`, and it shares that method's reading
        // of a write that should not have reached here: a procedural write to a
        // `wreal` is IEEE 1364-2005 section 6.2's refusal and the front end
        // makes it, so a store that sees one is out of step with its plan.
        debug_assert!(
            self.variables
                .get(usize::from(signal))
                .copied()
                .unwrap_or(true),
            "procedural write to a real net; the front end should have refused it"
        );
        if usize::from(signal) >= self.reals.len() {
            return;
        }
        // Published rather than folded. A variable has no contribution slot,
        // because it has no drivers to combine — which is exactly why this is
        // not `drive_real_signal`.
        self.publish_real(signal, value);
    }

    fn read_real_signal(&self, signal: DigitalSignalId) -> Option<f64> {
        self.real_value(signal)
    }

    fn read_analog_flow(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        self.read_analog_potential(probe)
    }

    fn read_analog_variable(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        self.read_analog_potential(probe)
    }

    fn read_analog_potential(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        // Two different `None`s collapse to one on purpose: a probe the store
        // was not built for, and a probe no solution has been sampled into
        // yet. A physical read refuses either absence; a variable read requests
        // a sampling barrier. The interpreter first checks the declaration.
        self.analog_samples
            .get(usize::from(probe))
            .copied()
            .flatten()
    }

    fn drive_real_signal(&mut self, drive: DigitalRealDrive) {
        self.drive_real_and_check(drive);
    }

    fn procedural_override(
        &mut self,
        site: rspice_veriloga::canonical_ir::digital::DigitalOverrideId,
    ) -> Result<(), DigitalEvalError> {
        self.apply_override(site)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use FourStateBit::{HighImpedance as Z, One as I, Unknown as X, Zero as O};
    use rspice_veriloga::canonical_ir::diagnostic::SourceSpanRef;
    use rspice_veriloga::canonical_ir::digital::{
        DigitalDriver, DigitalWriteSelect, DigitalWriteTarget,
    };
    use rspice_veriloga::canonical_ir::ids::DigitalProcessId;

    fn span() -> SourceSpanRef {
        SourceSpanRef {
            source_file_id: 0,
            start: 0,
            end: 0,
        }
    }

    fn signal(index: usize, name: &str, width: u32, reg: bool) -> DigitalSignal {
        DigitalSignal {
            synthetic: false,
            local: None,
            initial_value: None,
            id: DigitalSignalId::from(index),
            name: name.into(),
            kind: DigitalSignalKind::FourState,
            nettype: false,
            width,
            bounds: (width > 1).then_some((i64::from(width) - 1, 0)),
            signed: false,
            integer: false,
            procedurally_assignable: reg,
            input_variable: false,
            sv_word: false,
            sv_layout: None,
            event: false,
            span: span(),
            origin: None,
        }
    }

    /// A real net with the resolution its net-type keyword named. Width zero,
    /// because Verilog-AMS LRM 2.4 section 3.7 gives one no bits.
    fn real_signal(index: usize, name: &str, resolution: DigitalRealResolution) -> DigitalSignal {
        DigitalSignal {
            synthetic: false,
            local: None,
            initial_value: None,
            id: DigitalSignalId::from(index),
            name: name.into(),
            kind: DigitalSignalKind::Real(resolution),
            nettype: false,
            width: 0,
            bounds: None,
            signed: false,
            integer: false,
            procedurally_assignable: false,
            input_variable: false,
            sv_word: false,
            sv_layout: None,
            event: false,
            span: span(),
            origin: None,
        }
    }

    fn driver(signal: usize, index: u32, select: DigitalWriteSelect) -> DigitalDriver {
        DigitalDriver {
            id: DigitalDriverId {
                signal: DigitalSignalId::from(signal),
                index,
            },
            target: DigitalWriteTarget {
                signal: DigitalSignalId::from(signal),
                select,
            },
            process: DigitalProcessId::from(0usize),
            span: span(),
        }
    }

    fn value(spelling: &str) -> FourStateValue {
        let bits: Vec<FourStateBit> = spelling
            .chars()
            .map(|character| match character {
                '0' => O,
                '1' => I,
                'x' => X,
                'z' => Z,
                other => panic!("not a four-state digit: {other}"),
            })
            .collect();
        FourStateValue::from_bits_msb_first(&bits)
    }

    /// Table 4-1, written out. A test that re-derived the table from a rule
    /// would agree with a wrong transcription of it.
    #[test]
    fn the_resolution_table_matches_the_standard() {
        // z is the identity in both directions.
        for bit in [O, I, X, Z] {
            assert_eq!(resolve_bit(Z, bit), bit);
            assert_eq!(resolve_bit(bit, Z), bit);
        }
        // x is absorbing in both directions.
        for bit in [O, I, X, Z] {
            assert_eq!(resolve_bit(X, bit), X);
            assert_eq!(resolve_bit(bit, X), X);
        }
        // Agreement survives, disagreement is contention.
        assert_eq!(resolve_bit(O, O), O);
        assert_eq!(resolve_bit(I, I), I);
        assert_eq!(resolve_bit(O, I), X);
        assert_eq!(resolve_bit(I, O), X);
    }

    /// The table is commutative, which is what makes a fold's answer
    /// independent of the order the drivers happen to be listed in.
    #[test]
    fn the_resolution_is_commutative() {
        for left in [O, I, X, Z] {
            for right in [O, I, X, Z] {
                assert_eq!(resolve_bit(left, right), resolve_bit(right, left));
            }
        }
    }

    #[test]
    fn the_resolution_table_is_indexed_like_the_truth_tables() {
        use rspice_veriloga::canonical_ir::digital_value::TABLE_ORDER;
        for (index, bit) in TABLE_ORDER.into_iter().enumerate() {
            assert_eq!(bit_index(bit), index);
        }
    }

    #[test]
    fn deferred_regions_reuse_storage_and_drain_only_the_failing_batch() {
        use DigitalSchedulingRegion::{Inactive, NonBlockingAssign as Nba};
        use rspice_veriloga::canonical_ir::digital_eval::DigitalUpdate;
        let plan = CanonicalDigitalPlan {
            signals: vec![signal(0, "q", 1, true)],
            ..Default::default()
        };
        let mut store = DigitalSignalStore::new(&plan);
        let update = |region, bits| DigitalDeferredUpdate {
            target: DigitalWriteTarget {
                signal: DigitalSignalId::from(0usize),
                select: DigitalWriteSelect::Whole,
            },
            value: DigitalUpdate::FourState(value(bits)),
            region,
            wait: None,
        };
        // Late delivery of an earlier capture needs sorting once, and
        // co-timed updates retain their order within the region.
        store.ready_update(update(Nba, "0"), 3);
        store.ready_update(update(Inactive, "x"), 2);
        store.ready_update(update(Nba, "1"), 1);
        store.ready_update(update(Nba, "z"), 3);
        let capacity = store.deferred.capacity();
        let mut seen = Vec::new();
        let result = store.apply_deferred_in(Nba, |store, update_now| {
            seen.push(update_now.value);
            if seen.len() == 1 {
                store.ready_update(update(Nba, "x"), 4);
                Ok(())
            } else {
                Err("stop after second update")
            }
        });
        assert_eq!(result, Err("stop after second update"));
        assert_eq!(seen, [update(Nba, "1").value, update(Nba, "0").value]);
        assert_eq!(store.deferred.capacity(), capacity);
        for region in [Inactive, Nba] {
            let result = store.apply_deferred_in(region, |_, actual| {
                assert_eq!(actual, update(region, "x"));
                Ok::<_, ()>(())
            });
            assert_eq!(result, Ok(true));
        }
        assert!(store.deferred.is_empty());
        assert_eq!(store.deferred.capacity(), capacity);
    }

    #[test]
    fn a_variable_starts_unknown_and_an_undriven_net_starts_high_impedance() {
        let plan = CanonicalDigitalPlan {
            signals: vec![signal(0, "q", 4, true), signal(1, "w", 4, false)],
            processes: Vec::new(),
            drivers: Vec::new(),
            ..CanonicalDigitalPlan::default()
        };
        let store = DigitalSignalStore::new(&plan);
        assert_eq!(
            store
                .value(DigitalSignalId::from(0usize))
                .unwrap()
                .spelling(),
            "xxxx"
        );
        assert_eq!(
            store
                .value(DigitalSignalId::from(1usize))
                .unwrap()
                .spelling(),
            "zzzz"
        );
    }

    /// A net whose only driver has not run yet is `z`, and becomes that
    /// driver's value the moment it does. This is the property that lets a
    /// resolver be correct before the schedule has run anything.
    #[test]
    fn a_single_driver_net_resolves_to_that_driver() {
        let plan = CanonicalDigitalPlan {
            signals: vec![signal(0, "y", 1, false)],
            processes: Vec::new(),
            drivers: vec![driver(0, 0, DigitalWriteSelect::Whole)],
            ..CanonicalDigitalPlan::default()
        };
        let mut store = DigitalSignalStore::new(&plan);
        // The test reads the queue itself, as a host with a monitor would.
        store.queue_every_change();
        assert_eq!(
            store
                .value(DigitalSignalId::from(0usize))
                .unwrap()
                .spelling(),
            "z"
        );

        store.drive_signal(DigitalDrive {
            driver: DigitalDriverId {
                signal: DigitalSignalId::from(0usize),
                index: 0,
            },
            target: DigitalWriteTarget {
                signal: DigitalSignalId::from(0usize),
                select: DigitalWriteSelect::Whole,
            },
            value: value("1"),
        });
        assert_eq!(
            store
                .value(DigitalSignalId::from(0usize))
                .unwrap()
                .spelling(),
            "1"
        );
        assert_eq!(store.take_transitions().len(), 1);
    }

    /// The tristate bus of the corpus's four-state case, in miniature: two
    /// conditional drivers on one net through all four driver states.
    #[test]
    fn two_drivers_resolve_per_the_standard_through_every_driver_state() {
        let net = DigitalSignalId::from(0usize);
        let plan = CanonicalDigitalPlan {
            signals: vec![signal(0, "bus", 1, false)],
            processes: Vec::new(),
            drivers: vec![
                driver(0, 0, DigitalWriteSelect::Whole),
                driver(0, 1, DigitalWriteSelect::Whole),
            ],
            ..CanonicalDigitalPlan::default()
        };
        let mut store = DigitalSignalStore::new(&plan);
        let mut drive = |index: u32, spelling: &str| {
            store.drive_signal(DigitalDrive {
                driver: DigitalDriverId { signal: net, index },
                target: DigitalWriteTarget {
                    signal: net,
                    select: DigitalWriteSelect::Whole,
                },
                value: value(spelling),
            });
            store.value(net).unwrap().spelling()
        };

        assert_eq!(drive(0, "z"), "z", "neither driver on");
        assert_eq!(drive(1, "z"), "z");
        assert_eq!(drive(0, "1"), "1", "one driver high");
        assert_eq!(drive(0, "z"), "z");
        assert_eq!(drive(1, "0"), "0", "the other driver low");
        assert_eq!(
            drive(0, "1"),
            "x",
            "contention resolves to x, not to either"
        );
    }

    /// `assign bus[3:0] = ...` and `assign bus[7:4] = ...` compose rather than
    /// fight, because resolution is per bit.
    #[test]
    fn two_partial_drivers_of_one_net_cover_different_bits() {
        let net = DigitalSignalId::from(0usize);
        let plan = CanonicalDigitalPlan {
            signals: vec![signal(0, "bus", 8, false)],
            processes: Vec::new(),
            drivers: vec![
                driver(0, 0, DigitalWriteSelect::Part { msb: 3, lsb: 0 }),
                driver(0, 1, DigitalWriteSelect::Part { msb: 7, lsb: 4 }),
            ],
            ..CanonicalDigitalPlan::default()
        };
        let mut store = DigitalSignalStore::new(&plan);
        store.drive_signal(DigitalDrive {
            driver: DigitalDriverId {
                signal: net,
                index: 0,
            },
            target: DigitalWriteTarget {
                signal: net,
                select: DigitalWriteSelect::Part { msb: 3, lsb: 0 },
            },
            value: value("1010"),
        });
        assert_eq!(store.value(net).unwrap().spelling(), "zzzz1010");
        store.drive_signal(DigitalDrive {
            driver: DigitalDriverId {
                signal: net,
                index: 1,
            },
            target: DigitalWriteTarget {
                signal: net,
                select: DigitalWriteSelect::Part { msb: 7, lsb: 4 },
            },
            value: value("0011"),
        });
        assert_eq!(store.value(net).unwrap().spelling(), "00111010");
    }

    /// The same composition on a net whose range does not reach bit zero.
    ///
    /// `wire [7:4] bus` is four bits called 7, 6, 5 and 4, and a driver of
    /// `bus[7:6]` covers its top half. Reading the declared indices as
    /// positions would have put that driver's contribution at positions 7 and
    /// 6 — off a four-bit net — and left the whole declaration undrivable.
    #[test]
    fn a_partial_driver_of_a_net_declared_above_bit_zero_covers_the_bits_it_names() {
        let net = DigitalSignalId::from(0usize);
        let mut declared = signal(0, "bus", 4, false);
        declared.bounds = Some((7, 4));
        let plan = CanonicalDigitalPlan {
            signals: vec![declared],
            processes: Vec::new(),
            drivers: vec![
                driver(0, 0, DigitalWriteSelect::Part { msb: 7, lsb: 6 }),
                driver(0, 1, DigitalWriteSelect::Bit(4)),
            ],
            ..CanonicalDigitalPlan::default()
        };
        let mut store = DigitalSignalStore::new(&plan);
        store.drive_signal(DigitalDrive {
            driver: DigitalDriverId {
                signal: net,
                index: 0,
            },
            target: DigitalWriteTarget {
                signal: net,
                select: DigitalWriteSelect::Part { msb: 7, lsb: 6 },
            },
            value: value("10"),
        });
        assert_eq!(store.value(net).unwrap().spelling(), "10zz");
        store.drive_signal(DigitalDrive {
            driver: DigitalDriverId {
                signal: net,
                index: 1,
            },
            target: DigitalWriteTarget {
                signal: net,
                select: DigitalWriteSelect::Bit(4),
            },
            value: value("1"),
        });
        assert_eq!(store.value(net).unwrap().spelling(), "10z1");
    }

    /// A rewrite of the value a signal already holds is not an event. Without
    /// this a level-sensitive process feeding itself would never settle.
    #[test]
    fn storing_an_unchanged_value_produces_no_transition() {
        let plan = CanonicalDigitalPlan {
            signals: vec![signal(0, "q", 2, true)],
            processes: Vec::new(),
            drivers: Vec::new(),
            ..CanonicalDigitalPlan::default()
        };
        let mut store = DigitalSignalStore::new(&plan);
        // The test reads the queue itself, as a host with a monitor would.
        store.queue_every_change();
        store.write_signal(DigitalSignalId::from(0usize), value("01"));
        assert_eq!(store.take_transitions().len(), 1);
        store.write_signal(DigitalSignalId::from(0usize), value("01"));
        assert!(store.take_transitions().is_empty());
    }

    #[test]
    fn forcing_a_net_the_design_drives_is_refused() {
        let plan = CanonicalDigitalPlan {
            signals: vec![signal(0, "y", 1, false), signal(1, "a", 1, false)],
            processes: Vec::new(),
            drivers: vec![driver(0, 0, DigitalWriteSelect::Whole)],
            ..CanonicalDigitalPlan::default()
        };
        let mut store = DigitalSignalStore::new(&plan);
        let error = store
            .force(DigitalSignalId::from(0usize), value("1"), &plan)
            .expect_err("the design drives `y`");
        assert!(matches!(
            error,
            StoreError::ExternallyDrivenNetHasDrivers { .. }
        ));
        // An undriven net is the stimulus generator's to write.
        store
            .force(DigitalSignalId::from(1usize), value("1"), &plan)
            .expect("`a` has no driver inside the design");
    }

    #[test]
    fn forcing_at_the_wrong_width_is_refused() {
        let plan = CanonicalDigitalPlan {
            signals: vec![signal(0, "a", 4, false)],
            processes: Vec::new(),
            drivers: Vec::new(),
            ..CanonicalDigitalPlan::default()
        };
        let mut store = DigitalSignalStore::new(&plan);
        let error = store
            .force(DigitalSignalId::from(0usize), value("01"), &plan)
            .expect_err("two bits is not four");
        assert!(matches!(error, StoreError::WidthMismatch { .. }));
    }

    // ------------------------------------------------------------------
    // Real nets (Verilog-AMS LRM 2.4 section 3.7)
    // ------------------------------------------------------------------

    fn real_plan(resolution: DigitalRealResolution, drivers: u32) -> CanonicalDigitalPlan {
        CanonicalDigitalPlan {
            signals: vec![real_signal(0, "bus", resolution)],
            processes: Vec::new(),
            drivers: (0..drivers)
                .map(|index| driver(0, index, DigitalWriteSelect::Whole))
                .collect(),
            ..CanonicalDigitalPlan::default()
        }
    }

    fn drive_real(store: &mut DigitalSignalStore, index: u32, value: f64) -> f64 {
        store.drive_real_signal(DigitalRealDrive {
            driver: DigitalDriverId {
                signal: DigitalSignalId::from(0usize),
                index,
            },
            value,
        });
        store
            .real_value(DigitalSignalId::from(0usize))
            .expect("declared")
    }

    /// "If no driver is connected to a wreal net, its value shall be zero
    /// (0.0). Unlike other digital nets which have an initial value of `z`,
    /// wreal nets shall have an initial value of zero." — section 3.7, which
    /// is the whole of the undriven ruling and needs no fold to reach.
    #[test]
    fn an_undriven_real_net_is_zero_and_not_high_impedance() {
        let plan = real_plan(DigitalRealResolution::Single, 0);
        let store = DigitalSignalStore::new(&plan);
        assert_eq!(store.real_value(DigitalSignalId::from(0usize)), Some(0.0));

        // And so is a net whose one driver has not run yet, for the same
        // clause: a wreal "shall not store its value".
        let plan = real_plan(DigitalRealResolution::Single, 1);
        let store = DigitalSignalStore::new(&plan);
        assert_eq!(store.real_value(DigitalSignalId::from(0usize)), Some(0.0));
    }

    /// A net with one driver is that driver's value, before and after every
    /// resolution has anything to combine.
    #[test]
    fn a_single_driver_real_net_resolves_to_that_driver() {
        for resolution in [
            DigitalRealResolution::Single,
            DigitalRealResolution::Sum,
            DigitalRealResolution::Average,
            DigitalRealResolution::Minimum,
            DigitalRealResolution::Maximum,
        ] {
            let plan = real_plan(resolution, 1);
            let mut store = DigitalSignalStore::new(&plan);
            assert_eq!(drive_real(&mut store, 0, -2.5), -2.5, "{resolution:?}");
        }
    }

    #[test]
    fn real_extrema_preserve_nonfinite_drivers_in_either_order_and_recover() {
        for resolution in [
            DigitalRealResolution::Minimum,
            DigitalRealResolution::Maximum,
        ] {
            let plan = real_plan(resolution, 2);
            for fault in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                for index in [0, 1] {
                    let mut store = DigitalSignalStore::new(&plan);
                    drive_real(&mut store, index, fault);
                    let value = drive_real(&mut store, 1 - index, 2.5);
                    assert_eq!(value.to_bits(), fault.to_bits());
                    assert_eq!(drive_real(&mut store, index, 2.5), 2.5);
                }
            }
        }
    }

    #[test]
    fn real_sums_and_means_survive_large_intermediate_values_and_cancellation() {
        use DigitalRealResolution::{Average, Sum};
        for (resolution, values, expected) in [
            (Sum, [1e16, 1.0, -1e16], 1.0),
            (Average, [1e16, -1e16, 1.0], 1.0 / 3.0),
            (Average, [f64::MAX; 3], f64::MAX),
            (Sum, [f64::MAX, f64::MAX, -f64::MAX], f64::MAX),
        ] {
            let mut store = DigitalSignalStore::new(&real_plan(resolution, 3));
            drive_real(&mut store, 0, values[0]);
            drive_real(&mut store, 1, values[1]);
            assert_eq!(drive_real(&mut store, 2, values[2]), expected);
        }
        let mut store = DigitalSignalStore::new(&real_plan(Average, 2));
        drive_real(&mut store, 0, 1e308);
        assert_eq!(drive_real(&mut store, 1, 1e308), 1e308);
        assert_eq!(drive_real(&mut store, 1, f64::INFINITY), f64::INFINITY);
        let m = f64::MAX;
        assert_eq!(
            resolve_real_sum([m, m, m, 1., -m, -m, -m].into_iter(), false),
            1.0
        );
        for values in [
            [1e50, 1e24, 1., -1e24, -1e50],
            [1e50, -1e50, 1e24, -1e24, 1.],
        ] {
            assert_eq!(resolve_real_sum(values.into_iter(), false), 1.0);
            assert_eq!(resolve_real_sum(values.into_iter(), true), 0.2);
        }
        // Rounding the numerator to 1 before dividing loses one ulp.
        assert_eq!(
            resolve_real_sum([1., 1e-16, 0.].into_iter(), true),
            (1.0f64 / 3.0).next_up()
        );
    }

    /// Each resolved spelling, pinned against the arithmetic its keyword names.
    ///
    /// Two drivers holding 3.0 and -1.0: their sum is 2.0, their average 1.0,
    /// their least -1.0 and their greatest 3.0. Written out rather than derived
    /// from a shared helper, so a fold that changed would have to be changed
    /// here too.
    #[test]
    fn each_resolution_combines_its_drivers_as_its_keyword_says() {
        for (resolution, expected) in [
            (DigitalRealResolution::Sum, 2.0),
            (DigitalRealResolution::Average, 1.0),
            (DigitalRealResolution::Minimum, -1.0),
            (DigitalRealResolution::Maximum, 3.0),
        ] {
            let plan = real_plan(resolution, 2);
            let mut store = DigitalSignalStore::new(&plan);
            drive_real(&mut store, 0, 3.0);
            assert_eq!(drive_real(&mut store, 1, -1.0), expected, "{resolution:?}");
        }
    }

    /// A driver that has not run contributes the section 3.7 initial value, so
    /// `wrealmin` over one driver at 3.0 and one that has never evaluated is
    /// `0.0` and not `3.0`. Stated as a test because it is the case where "no
    /// identity to seed with" has a visible consequence.
    #[test]
    fn a_driver_that_has_not_run_contributes_the_initial_value() {
        let plan = real_plan(DigitalRealResolution::Minimum, 2);
        let mut store = DigitalSignalStore::new(&plan);
        assert_eq!(drive_real(&mut store, 0, 3.0), 0.0);

        let plan = real_plan(DigitalRealResolution::Average, 2);
        let mut store = DigitalSignalStore::new(&plan);
        assert_eq!(
            drive_real(&mut store, 0, 4.0),
            2.0,
            "divided by two, not one"
        );
    }

    /// A change nothing waits for is stored and not queued: a loop that writes
    /// a variable millions of times in one activation holds no queue. One
    /// consumer is enough to queue it, and its leaving ends that.
    #[test]
    fn a_change_is_queued_only_while_something_can_read_it() {
        let plan = real_plan(DigitalRealResolution::Single, 1);
        let mut store = DigitalSignalStore::new(&plan);
        let signal = DigitalSignalId::from(0usize);
        drive_real(&mut store, 0, 1.0);
        assert!(store.take_transitions().is_empty());
        assert_eq!(store.real_value(signal), Some(1.0));
        store.watch(signal);
        drive_real(&mut store, 0, 2.0);
        assert_eq!(store.take_transitions().len(), 1);
        store.unwatch(signal, 1);
        drive_real(&mut store, 0, 3.0);
        assert!(store.take_transitions().is_empty());
        assert_eq!(store.real_value(signal), Some(3.0));
    }

    /// A rewrite of the value a real net already holds is not an event, the
    /// same rule the four-state side has — and the test is exact, so a change
    /// of one unit in the last place *is* one.
    #[test]
    fn a_real_transition_is_recorded_on_an_exact_change() {
        let plan = real_plan(DigitalRealResolution::Single, 1);
        let mut store = DigitalSignalStore::new(&plan);
        // The test reads the queue itself, as a host with a monitor would.
        store.queue_every_change();
        drive_real(&mut store, 0, 1.0);
        assert_eq!(store.take_transitions().len(), 1);
        drive_real(&mut store, 0, 1.0);
        assert!(store.take_transitions().is_empty());
        drive_real(&mut store, 0, 1.0 + f64::EPSILON);
        assert_eq!(store.take_transitions().len(), 1, "no tolerance is applied");
    }

    /// The two domains do not substitute for one another at the stimulus
    /// boundary either.
    #[test]
    fn a_stimulus_in_the_wrong_domain_is_refused() {
        let plan = CanonicalDigitalPlan {
            signals: vec![
                real_signal(0, "level", DigitalRealResolution::Single),
                signal(1, "a", 1, false),
            ],
            processes: Vec::new(),
            drivers: Vec::new(),
            ..CanonicalDigitalPlan::default()
        };
        let mut store = DigitalSignalStore::new(&plan);
        assert!(matches!(
            store
                .force(DigitalSignalId::from(0usize), value("1"), &plan)
                .expect_err("`level` carries a real"),
            StoreError::RealPortDrivenWithBits { .. }
        ));
        assert!(matches!(
            store
                .force_real(DigitalSignalId::from(1usize), 1.0, &plan)
                .expect_err("`a` carries bits"),
            StoreError::FourStatePortDrivenWithAReal { .. }
        ));
        store
            .force_real(DigitalSignalId::from(0usize), 1.5, &plan)
            .expect("an undriven real net is the stimulus generator's to write");
        assert_eq!(store.real_value(DigitalSignalId::from(0usize)), Some(1.5));
    }

    /// The boundary reads a bit's strongest 0-side and 1-side strengths, and
    /// the converters the XSPICE strength they map to.
    #[test]
    fn the_boundary_drive_carries_the_strongest_component_of_each_value() {
        use crate::xspice::{DigitalState, DigitalStrength};
        use rspice_veriloga::canonical_ir::digital::{
            DigitalDriveStrength, DigitalDriverStrength, DigitalStrengthLevel as L,
            DigitalStrengthPlan,
        };
        let y = DigitalSignalId::from(0usize);
        let pull = DigitalDriverId {
            signal: y,
            index: 0,
        };
        let plan = CanonicalDigitalPlan {
            signals: vec![signal(0, "y", 1, false)],
            drivers: vec![
                driver(0, 0, DigitalWriteSelect::Whole),
                driver(0, 1, DigitalWriteSelect::Whole),
            ],
            strength: DigitalStrengthPlan {
                drivers: vec![DigitalDriverStrength {
                    driver: pull,
                    strength: DigitalDriveStrength {
                        zero: L::Pull,
                        one: L::Pull,
                    },
                }],
                ..DigitalStrengthPlan::default()
            },
            ..CanonicalDigitalPlan::default()
        };
        let mut store = DigitalSignalStore::new(&plan);
        let mut drive = |index, spelling| {
            store.drive_signal(DigitalDrive {
                driver: DigitalDriverId { signal: y, index },
                target: DigitalWriteTarget {
                    signal: y,
                    select: DigitalWriteSelect::Whole,
                },
                value: value(spelling),
            });
        };
        drive(0, "1");
        let mut reads = Vec::new();
        reads.push(store.boundary_drive(y, 0).unwrap());
        let mut drive = |index, spelling| {
            store.drive_signal(DigitalDrive {
                driver: DigitalDriverId { signal: y, index },
                target: DigitalWriteTarget {
                    signal: y,
                    select: DigitalWriteSelect::Whole,
                },
                value: value(spelling),
            });
            store.boundary_drive(y, 0).unwrap()
        };
        reads.push(drive(1, "0"));
        reads.push(drive(1, "z"));
        reads.push(drive(0, "x"));
        let shown: Vec<_> = reads
            .iter()
            .map(|read| {
                let value = crate::xspice::logic_map::xspice_value(*read);
                (
                    read.value,
                    read.zero,
                    read.one,
                    (value.state, value.strength),
                )
            })
            .collect();
        use FourStateBit::{One as I, Unknown as X, Zero as O};
        assert_eq!(
            shown,
            [
                (
                    I,
                    L::HighZ,
                    L::Pull,
                    (DigitalState::OneR, DigitalStrength::Resistive)
                ),
                (
                    O,
                    L::Strong,
                    L::HighZ,
                    (DigitalState::Zero, DigitalStrength::Strong)
                ),
                (
                    I,
                    L::HighZ,
                    L::Pull,
                    (DigitalState::OneR, DigitalStrength::Resistive)
                ),
                (
                    X,
                    L::Pull,
                    L::Pull,
                    (DigitalState::UnknownR, DigitalStrength::Resistive)
                ),
            ]
        );
    }
}
