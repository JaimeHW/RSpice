//! Module path delays (IEEE 1364-2005 section 14): which delay a path
//! destination's change waits for.
//!
//! The store holds a destination's new value back as a net's
//! (`store/delays.rs`), and the pending slot applies the inertial rule to it
//! as to any delayed net. Its delay is chosen here, as Icarus Verilog
//! chooses it except where IEEE 1364-2005 says otherwise:
//!
//! - each path keeps the tick its source last changed (for an
//!   edge-sensitive path, last made its edge);
//! - of the paths that count, those whose source changed last decide, and
//!   among them the least delay; a conditional path counts unless its
//!   condition net is 0, so a condition that is `x` or `z` counts as true
//!   (section 14.2.4.1; Icarus Verilog reads it as false), and an `ifnone`
//!   path only when no other path counts or its own source changed later
//!   than theirs;
//! - the change is due that delay after that source's change, or at once
//!   when that is already past (section 14.4: the larger of the path delay
//!   and the distributed delays already behind the value);
//! - a parallel connection times corresponding bits independently (§14.2.5).
//!   A full connection to a vector retains the least significant bit's
//!   transition unless that destination also has parallel paths;
//! - the path that gives the delay gives the pulse limits, and the
//!   destination its pulse style, that decide what becomes of a pulse
//!   (section 14.6, in `delays.rs`).

use super::*;
use rspice_veriloga::canonical_ir::digital::DigitalEdge;
use rspice_veriloga::four_state::FourStateBit;

/// One module path, its delays and pulse limits in the plan's ticks.
#[derive(Debug, Clone)]
struct Path {
    wake: usize,
    parallel: bool,
    edge: Option<DigitalEdge>,
    condition: Option<DigitalSignalId>,
    ifnone: bool,
    ticks: [u64; 12],
    limits: Option<[u64; 2]>,
}

/// The paths by source and by destination, and each destination's pulse
/// style.
#[derive(Debug, Clone)]
struct PathTables {
    paths: Vec<Path>,
    by_source: BTreeMap<DigitalSignalId, Vec<usize>>,
    by_destination: BTreeMap<DigitalSignalId, Vec<usize>>,
    modes: BTreeMap<DigitalSignalId, PathMode>,
}

/// How a destination times its bits and shows a pulse (§14.2.5, §14.6.4).
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct PathMode {
    pub(super) parallel: bool,
    /// `pulsestyle_ondetect`.
    pub(super) on_detect: bool,
    /// `showcancelled`.
    pub(super) show_cancelled: bool,
}

/// The delay of a destination's change, and the pulse limits of the path
/// that gives it: `None` for the default, which rejects every pulse.
#[derive(Debug, Clone, Copy)]
pub(super) struct PathDelay {
    pub(super) source_tick: u64,
    pub(super) ticks: u64,
    pub(super) limits: Option<[u64; 2]>,
}

/// The module paths and the tick each one's source last changed.
#[derive(Debug, Clone)]
pub(super) struct PathDelays {
    tables: Arc<PathTables>,
    wakes: Vec<u64>,
}

impl PathDelays {
    /// Preserve source timestamps and the delivery tick of every pending pulse.
    pub(super) fn annotate(
        &mut self,
        plan: &CanonicalDigitalPlan,
        drops: super::delays::Drops,
        changes: &super::sdf::Changes,
    ) {
        let kept = plan.delays.paths.iter().enumerate().filter(|(_, path)| {
            if path.delayed_signal {
                !drops.checks
            } else {
                !drops.paths
            }
        });
        for ((index, _), path) in kept.zip(&mut Arc::make_mut(&mut self.tables).paths) {
            if let Some(&(ticks, limits)) = changes.paths.get(&index) {
                path.ticks = ticks;
                path.limits = limits;
            }
        }
    }

    /// The plan's paths that `keep` keeps; `None` when that is none.
    pub(super) fn for_plan(
        plan: &CanonicalDigitalPlan,
        keep: impl Fn(&rspice_veriloga::canonical_ir::digital::DigitalModulePath) -> bool,
    ) -> Option<Self> {
        let kept: Vec<_> = plan.delays.paths.iter().filter(|path| keep(path)).collect();
        if kept.is_empty() {
            return None;
        }
        let precision = plan.timing.precision_exponent;
        let mut tables = PathTables {
            paths: Vec::with_capacity(kept.len()),
            by_source: BTreeMap::new(),
            by_destination: BTreeMap::new(),
            modes: BTreeMap::new(),
        };
        let mut wakes = 0;
        // Paths from the same source and edge share the per-bit clock.
        let mut parallel = std::collections::HashMap::new();
        for (index, path) in kept.into_iter().enumerate() {
            let scale = u32::try_from(i32::from(path.delay.exponent) - i32::from(precision))
                .ok()
                .and_then(|finer| 10_u64.checked_pow(finer));
            let wake = if path.parallel {
                *parallel.entry((path.source, path.edge)).or_insert_with(|| {
                    tables.by_source.entry(path.source).or_default().push(index);
                    let first = wakes;
                    wakes += plan.signals[usize::from(path.source)].width as usize;
                    first
                })
            } else {
                tables.by_source.entry(path.source).or_default().push(index);
                wakes += 1;
                wakes - 1
            };
            tables.paths.push(Path {
                wake,
                parallel: path.parallel,
                edge: path.edge,
                condition: path.condition,
                ifnone: path.ifnone,
                // A delay the design's precision cannot count is past any
                // run's end.
                ticks: path.delay.ticks_at(precision).unwrap_or([u64::MAX; 12]),
                limits: path.pulse_limits.map(|limits| {
                    limits.map(|limit| {
                        scale
                            .and_then(|scale| limit.checked_mul(scale))
                            .unwrap_or(u64::MAX)
                    })
                }),
            });
            if path.parallel || path.on_detect || path.show_cancelled {
                let mode = tables.modes.entry(path.destination).or_default();
                mode.parallel |= path.parallel;
                mode.on_detect |= path.on_detect;
                mode.show_cancelled |= path.show_cancelled;
            }
            tables
                .by_destination
                .entry(path.destination)
                .or_default()
                .push(index);
        }
        Some(Self {
            wakes: vec![0; wakes],
            tables: Arc::new(tables),
        })
    }

    /// Note a change of `signal` at `tick` on every path it is the source
    /// of. For a parallel path each bit sees only its own transitions.
    pub(super) fn note_change(&mut self, transition: &SignalTransition, tick: u64) {
        let Some(paths) = self.tables.by_source.get(&transition.signal) else {
            return;
        };
        let TransitionValues::FourState { previous, next } = &transition.values else {
            return;
        };
        for &index in paths {
            let path = &self.tables.paths[index];
            let counts = |from, to| match path.edge {
                None => true,
                Some(DigitalEdge::Posedge) => {
                    from != to && (from == FourStateBit::Zero || to == FourStateBit::One)
                }
                Some(DigitalEdge::Negedge) => {
                    from != to && (from == FourStateBit::One || to == FourStateBit::Zero)
                }
            };
            if path.parallel {
                for bit in 0..next.width() {
                    let (from, to) = (previous.bit(bit), next.bit(bit));
                    if from != to && counts(from, to) {
                        self.wakes[path.wake + bit as usize] = tick;
                    }
                }
            } else if counts(previous.bit(0), next.bit(0)) {
                self.wakes[path.wake] = tick;
            }
        }
    }

    pub(super) fn mode(&self, destination: DigitalSignalId) -> PathMode {
        self.tables
            .modes
            .get(&destination)
            .copied()
            .unwrap_or_default()
    }

    /// The source tick, delay and pulse limits of the path a change from
    /// `from` to `to` follows. An undelayed change is due now.
    pub(super) fn delay(
        &self,
        store: &DigitalSignalStore,
        destination: DigitalSignalId,
        bit: u32,
        (from, to): (&FourStateValue, &FourStateValue),
        now: u64,
    ) -> PathDelay {
        let undelayed = PathDelay {
            source_tick: now,
            ticks: 0,
            limits: None,
        };
        let Some(paths) = self.tables.by_destination.get(&destination) else {
            return undelayed;
        };
        // Section 14.2.4.1: a condition that is `x` or `z` is true; its net
        // already holds just the least significant bit of a vector's.
        let counts = |index: usize| {
            self.tables.paths[index].condition.is_none_or(|condition| {
                store
                    .value(condition)
                    .is_none_or(|value| value.bit(0) != FourStateBit::Zero)
            })
        };
        // The paths whose source changed last, then any `ifnone` path whose
        // source changed later still, or the latest `ifnone` paths when no
        // other path counts (two of those tie only past tick 0, as in Icarus
        // Verilog).
        let transition = transition_index(from.bit(0), to.bit(0));
        let mut chosen: Option<PathDelay> = None;
        for fallback in [false, true] {
            let normal = chosen.map_or(0, |delay| delay.source_tick);
            for &index in paths {
                let path = &self.tables.paths[index];
                if path.ifnone != fallback || (!fallback && !counts(index)) {
                    continue;
                }
                let offset = if path.parallel { bit as usize } else { 0 };
                let wake = self.wakes[path.wake + offset];
                if fallback && chosen.is_some() && wake <= normal {
                    continue;
                }
                let ticks = path.ticks[transition];
                if chosen.is_none_or(|delay| {
                    wake > delay.source_tick || (wake == delay.source_tick && ticks < delay.ticks)
                }) {
                    chosen = Some(PathDelay {
                        source_tick: wake,
                        ticks,
                        limits: path.limits,
                    });
                }
            }
        }
        chosen.unwrap_or(undelayed)
    }

    /// Source clocks in declaration order, sharing identical parallel inputs.
    pub(super) fn image(&self) -> &[u64] {
        &self.wakes
    }

    /// Restore the same source clock layout as the authenticated plan.
    pub(super) fn restore(&mut self, wakes: &[u64]) -> Result<(), String> {
        if wakes.len() != self.wakes.len() {
            return Err("host specify section has the wrong path clock count".into());
        }
        self.wakes.copy_from_slice(wakes);
        Ok(())
    }
}

/// A transition's place in a path's twelve delays (table 14-3), as Icarus
/// Verilog reads a bit that did not change: `0` to `0` as a rise, `1` to
/// `1` as a fall, `x` to `x` as `x` to `0` and `z` to `z` as `z` to `0`.
pub(super) fn transition_index(from: FourStateBit, to: FourStateBit) -> usize {
    use FourStateBit::{HighImpedance as Z, One, Unknown as X, Zero};
    match (from, to) {
        (Zero, Zero | One) => 0,
        (One, Zero | One) => 1,
        (Zero, Z) => 2,
        (Z, One) => 3,
        (One, Z) => 4,
        (Z, Zero | Z) => 5,
        (Zero, X) => 6,
        (X, One) => 7,
        (One, X) => 8,
        (X, Zero | X) => 9,
        (X, Z) => 10,
        (Z, X) => 11,
    }
}
