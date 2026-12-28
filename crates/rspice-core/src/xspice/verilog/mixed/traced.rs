//! The HDL signals a run traces by name: the nets and variables of an
//! instance's design that `.ESAVE` lists (`.esave xtb.pass xtb.mv`), which
//! the run publishes through the observer the value change dump uses.
//!
//! Also where each traced signal was declared and which of its instance's
//! processes drive it: what a waveform's "go to declaration" and "go to
//! drivers" open. Both are read from the instance's own compiled design, so
//! they are the same for every run of it and for a replay of its cached
//! artifact. The drivers are static: every process whose code, or a task or
//! function it calls, writes the signal. Which of them caused one particular
//! change is not recorded, so for a signal with one driver the list is exact
//! and for any other it is the set to look in.

use std::collections::BTreeSet;

use rspice_veriloga::canonical_ir::cfg::{CfgFunction, CfgTerminator, CfgValueKind, DigitalWait};
use rspice_veriloga::canonical_ir::digital::{
    CanonicalDigitalPlan, DigitalProcessKind, DigitalSignal, DigitalSourceLine,
};
use rspice_veriloga::canonical_ir::ids::DigitalSignalId;

use super::MixedSignalHost;
use rspice_veriloga_runtime::packed_word::{PackedField, PackedKind, PackedWordLayout};

/// One HDL net or variable, as its instance declared it.
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct HdlSignalSource {
    /// The deck instance (`xtb`).
    pub instance: String,
    /// Its name in the instance's design (`ok`; `u1.q` inside a child).
    pub identifier: String,
    pub declaration: Option<DigitalSourceLine>,
    pub drivers: Vec<HdlSignalDriver>,
}

/// A process that writes a signal.
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct HdlSignalDriver {
    /// The scope the driven signal is declared in, which a process writing
    /// it is written in: the instance, then any child path (`xtb.u1`).
    pub scope: String,
    pub kind: DigitalProcessKind,
    pub origin: Option<DigitalSourceLine>,
}

/// Every signal's static writers in one design, by process index.
#[derive(Debug, Clone, Default)]
#[doc(hidden)]
pub struct SignalWriters(Vec<BTreeSet<usize>>);

impl SignalWriters {
    #[doc(hidden)]
    pub fn of(plan: &CanonicalDigitalPlan) -> Self {
        // What each task and function writes, itself or through what it
        // calls in turn, to a fixed point over the call graph.
        let routines: Vec<_> = plan
            .routines
            .iter()
            .map(|routine| function_writes(&routine.function))
            .collect();
        let mut closed: Vec<BTreeSet<DigitalSignalId>> =
            routines.iter().map(|(writes, _)| writes.clone()).collect();
        loop {
            let mut grew = false;
            for (index, (_, calls)) in routines.iter().enumerate() {
                for callee in calls {
                    let Some(written) = closed.get(*callee).cloned() else {
                        continue;
                    };
                    let before = closed[index].len();
                    closed[index].extend(written);
                    grew |= closed[index].len() != before;
                }
            }
            if !grew {
                break;
            }
        }
        let mut writers = vec![BTreeSet::new(); plan.signals.len()];
        for (process, body) in plan.processes.iter().enumerate() {
            let (mut writes, calls) = function_writes(&body.function);
            for callee in calls {
                if let Some(written) = closed.get(callee) {
                    writes.extend(written.iter().copied());
                }
            }
            for signal in writes {
                if let Some(slot) = writers.get_mut(usize::from(signal)) {
                    slot.insert(process);
                }
            }
        }
        Self(writers)
    }
}

/// The signals a function writes, and the routines it calls.
fn function_writes(function: &CfgFunction) -> (BTreeSet<DigitalSignalId>, BTreeSet<usize>) {
    let mut writes = BTreeSet::new();
    let mut calls = BTreeSet::new();
    for value in &function.values {
        match &value.kind {
            CfgValueKind::DigitalDriverWrite { target, .. }
            | CfgValueKind::DigitalBlockingWrite { target, .. }
            | CfgValueKind::DigitalNonblockingWrite { target, .. } => {
                writes.insert(target.signal);
            }
            CfgValueKind::DigitalPackedBlockingWrite { signal, .. }
            | CfgValueKind::DigitalPackedNonblockingWrite { signal, .. } => {
                writes.insert(*signal);
            }
            CfgValueKind::DigitalCall { routine, .. } => {
                calls.insert(routine.index());
            }
            _ => {}
        }
    }
    for block in &function.blocks {
        if let CfgTerminator::Wait {
            wait: DigitalWait::Call { routine, .. },
            ..
        } = &block.terminator
        {
            calls.insert(routine.index());
        }
    }
    (writes, calls)
}

/// A net or variable of an instance's design that has a value to trace.
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct HdlVariable {
    pub signal: DigitalSignalId,
    /// Its name as declared.
    pub identifier: String,
    pub real: bool,
    /// `[msb:lsb]` as declared, for a vector; a scalar and a real have none.
    pub range: Option<(i64, i64)>,
    pub coding: crate::xspice::WordCoding,
    /// Declared packed fields and enum encodings over the original member bits.
    pub layout: Option<std::sync::Arc<PackedWordLayout>>,
    /// LSB of a projected member in the single atomic record value.
    pub(crate) member_offset: Option<u32>,
}

impl HdlVariable {
    fn record(&self) -> Option<&PackedWordLayout> {
        self.layout
            .as_deref()
            .filter(|l| matches!(l.kind, PackedKind::Record(_)))
    }

    fn member(&self, field: &PackedField) -> Self {
        use crate::xspice::WordCoding;
        Self {
            signal: self.signal,
            identifier: format!("{}.{}", self.identifier, field.name),
            real: field.kind == PackedKind::Real,
            range: field.range,
            coding: if field.signed {
                WordCoding::TwosComplement
            } else {
                WordCoding::Unsigned
            },
            layout: None,
            member_offset: Some(field.offset),
        }
    }

    pub(crate) fn append_to(self, variables: &mut Vec<Self>) {
        if let Some(layout) = self.record() {
            variables.extend(layout.fields.iter().map(|field| self.member(field)));
        } else {
            variables.push(self);
        }
    }

    /// How many trace slots it publishes: one per bit, or one real.
    #[doc(hidden)]
    pub fn slots(&self) -> usize {
        match self.range {
            Some((msb, lsb)) => {
                usize::try_from(msb.abs_diff(lsb)).map_or(usize::MAX, |span| span.saturating_add(1))
            }
            None => 1,
        }
    }
}

/// Whether a signal holds a value: a named event has none.
fn valued(signal: &DigitalSignal) -> bool {
    signal.kind.is_real() || signal.width > 0
}

/// Whether a signal is one the design declares at module scope, which a
/// save of a whole design records: not a task's or function's own storage,
/// and not a value the compiler made.
fn declared_at_module_scope(signal: &DigitalSignal) -> bool {
    valued(signal) && signal.local.is_none() && !signal.synthetic
}

/// How many levels below the instance a signal of its design sits: 1 for
/// the instance's own module, 2 inside a child instance or block (`u1.q`).
fn level(identifier: &str) -> u32 {
    u32::try_from(identifier.matches('.').count())
        .unwrap_or(u32::MAX)
        .saturating_add(1)
}

impl MixedSignalHost {
    /// The net or variable `identifier` names in this instance's design: the
    /// one declared with exactly that name, or else the only one whose name
    /// matches it ignoring case, as a deck that folds case spells it. A port
    /// of a child instance (`u1.clk`) is the net it connects, traced under
    /// the port's name; a bit of a vector (`y1[3]`) is the vector, whose
    /// bits are traced each under its own name.
    #[doc(hidden)]
    pub fn hdl_variable(&self, identifier: &str) -> Option<HdlVariable> {
        self.try_hdl_variable(identifier).ok().flatten()
    }

    fn named_hdl_variable(&self, identifier: &str) -> Result<Option<HdlVariable>, String> {
        let plan = self.digital_plan();
        let signals = plan
            .signals
            .iter()
            .map(|signal| (signal.name.as_str(), signal));
        let aliases = plan.signal_aliases.iter().filter_map(|alias| {
            let signal = plan.signals.get(usize::from(alias.signal))?;
            Some((alias.name.as_str(), signal))
        });
        let candidates = signals
            .chain(aliases)
            .filter(|(_, signal)| valued(signal))
            .map(|(name, signal)| (name, (name, signal)));
        if let Some((name, signal)) =
            crate::xspice::event_trace::event_named(identifier, candidates)?
        {
            return Ok(Some(Self::traced_variable(signal, name.to_owned())));
        }
        Ok(None)
    }

    pub(crate) fn try_hdl_variable(&self, identifier: &str) -> Result<Option<HdlVariable>, String> {
        if let Some(variable) = self.named_hdl_variable(identifier)? {
            return Ok(Some(variable));
        }
        if let Some((parent, member)) = identifier.rsplit_once('.')
            && let Some(variable) = self.named_hdl_variable(parent)?
            && let Some(layout) = variable.record()
            && let Some(field) = crate::xspice::event_trace::event_named(
                member,
                layout
                    .fields
                    .iter()
                    .map(|field| (field.name.as_str(), field)),
            )?
        {
            return Ok(Some(variable.member(field)));
        }
        if let Some((vector, bit)) = identifier
            .strip_suffix(']')
            .and_then(|s| s.rsplit_once('['))
            && let Ok(bit) = bit.trim().parse::<i64>()
            && let Some(variable) = self.try_hdl_variable(vector)?
            && variable.record().is_none()
            && let Some((msb, lsb)) = variable.range
            && (msb.min(lsb)..=msb.max(lsb)).contains(&bit)
        {
            return Ok(Some(variable));
        }
        Ok(None)
    }

    /// Every signal of this instance's design inside `scope` (the instance
    /// itself when empty, `u1` for a child), down to `depth` levels below
    /// it, all of them without one. Each signal comes once, under the name
    /// its own scope declared it by; a port of the instance itself is the
    /// deck's net, recorded under the deck's name, so it is left out. A
    /// child scope also brings its ports, under its own names (`u1.clk`).
    #[doc(hidden)]
    pub fn hdl_signals(&self, scope: &str, depth: Option<u32>) -> Vec<HdlVariable> {
        let plan = self.digital_plan();
        let mut ports = std::collections::HashSet::new();
        self.traced_port_signals(|_, signal| {
            ports.insert(signal);
        });
        let within = |name: &str| -> bool {
            let inside = if scope.is_empty() {
                name
            } else {
                let Some((head, rest)) = name.split_at_checked(scope.len()) else {
                    return false;
                };
                match rest.strip_prefix('.') {
                    Some(inside) if head == scope => inside,
                    _ => return false,
                }
            };
            depth.is_none_or(|depth| level(inside) <= depth)
        };
        let declared = plan
            .signals
            .iter()
            .filter(|signal| declared_at_module_scope(signal) && !ports.contains(&signal.id))
            .filter(|signal| within(&signal.name))
            .map(|signal| Self::traced_variable(signal, signal.name.to_string()));
        let child_ports = plan
            .signal_aliases
            .iter()
            .filter(|_| !scope.is_empty())
            .filter(|alias| within(&alias.name))
            .filter_map(|alias| {
                let signal = plan.signals.get(usize::from(alias.signal))?;
                valued(signal).then(|| Self::traced_variable(signal, alias.name.to_string()))
            });
        let mut variables = Vec::new();
        for variable in declared.chain(child_ports) {
            variable.append_to(&mut variables);
        }
        variables
    }

    /// Whether `scope` names a child instance or block of this instance's
    /// design (`u1`, `g[0]`): a scope some signal is declared inside.
    #[doc(hidden)]
    pub fn has_hdl_scope(&self, scope: &str) -> bool {
        self.try_hdl_scope(scope).ok().flatten().is_some()
    }

    pub(crate) fn try_hdl_scope(&self, scope: &str) -> Result<Option<&str>, String> {
        let scopes = self.digital_plan().signals.iter().filter_map(|signal| {
            let (head, rest) = signal.name.split_at_checked(scope.len())?;
            rest.starts_with('.').then_some((head, head))
        });
        crate::xspice::event_trace::event_named(scope, scopes)
    }

    /// Whether the deck connects this instance to any of its nets: one that
    /// connects to none is a testbench, a design with no ports.
    #[doc(hidden)]
    pub fn connects_to_deck(&self) -> bool {
        let mut connected = self.electrical_terminal_nodes().next().is_some();
        if !connected {
            self.traced_port_signals(|_, _| connected = true);
        }
        connected
    }

    fn traced_variable(signal: &DigitalSignal, identifier: String) -> HdlVariable {
        let real = signal.kind.is_real();
        let range = if real {
            None
        } else {
            signal.bounds.or_else(|| {
                (signal.width > 1 || signal.sv_layout.is_some())
                    .then(|| (i64::from(signal.width) - 1, 0))
            })
        };
        HdlVariable {
            signal: signal.id,
            identifier,
            real,
            range,
            coding: super::BoundaryBus::coding_for(signal),
            layout: signal.sv_layout.clone(),
            member_offset: None,
        }
    }

    /// Every circuit node one of this instance's ports may be traced on,
    /// with the port's signal: a bridge's node, an event port's net, and the
    /// deck net a port moved onto a converter's endpoint is recorded under.
    /// A node may come more than once.
    #[doc(hidden)]
    pub fn traced_port_signals(&self, mut sink: impl FnMut(usize, DigitalSignalId)) {
        self.boundary_trace_bindings(|node, signal, _, _| sink(node, signal));
        for port in &self.event_ports {
            sink(port.node, port.signal);
            if let Some(deck) = port.trace_node.filter(|deck| *deck > 0) {
                sink(deck, port.signal);
            }
        }
    }

    /// Where `signal` was declared, and the processes `writers` says write it.
    #[doc(hidden)]
    pub fn signal_source(
        &self,
        signal: DigitalSignalId,
        writers: &SignalWriters,
    ) -> Option<HdlSignalSource> {
        let plan = self.digital_plan();
        let declared = plan.signals.get(usize::from(signal))?;
        let scope = match declared.name.rsplit_once('.') {
            Some((child, _)) => format!("{}.{child}", self.instance),
            None => self.instance.clone(),
        };
        let drivers = writers
            .0
            .get(usize::from(signal))
            .into_iter()
            .flatten()
            .filter_map(|process| plan.processes.get(*process))
            .map(|process| HdlSignalDriver {
                scope: scope.clone(),
                kind: process.kind,
                origin: process.origin.clone(),
            })
            .collect();
        Some(HdlSignalSource {
            instance: self.instance.clone(),
            identifier: declared.name.to_string(),
            declaration: declared.origin.clone(),
            drivers,
        })
    }
}
