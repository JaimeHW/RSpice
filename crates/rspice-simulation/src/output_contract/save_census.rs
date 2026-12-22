//! How many signals a run keeps, block by block, read off the design before
//! it runs: the Save panel's size and its Blocks table's Signals column.
//!
//! Each block (an occurrence of a drawn schematic) is counted once, from
//! its master's nets and parts: a node voltage for each net but ground, an
//! event trace for each event-driven net, a current for each source and
//! two-terminal part, a current for each lead of a part with more, and a
//! power for each part. The plan's choices pick which of those it keeps,
//! and its Keep, Depth and block rules pick the blocks
//! ([`super::kept_blocks`]). A part a block draws as a subcircuit of a
//! netlist has no drawing to count from, so it counts as its leads.

use std::collections::HashMap;

use rspice_design::connectivity::summary::{NetClass, NetDomain};
use rspice_simulation_contract::output_policy::{SavedCurrents, SimulationSavePolicy};
use rspice_simulation_contract::save_blocks::SaveBlockRule;

use super::kept_blocks::kept_occurrences;
use super::selection::{OccurrenceNets, occurrences_inside_range};

/// What one block's own master holds, counted once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlockCount {
    /// Nets with a node voltage, ground aside.
    pub voltages: u64,
    /// Event-driven nets.
    pub events: u64,
    /// Voltage and current sources.
    pub sources: u64,
    /// Other parts carrying one current.
    pub two_terminal: u64,
    /// The leads of the parts with more than two.
    pub leads: u64,
    /// Every part, a block's own subcircuits aside.
    pub parts: u64,
}

impl BlockCount {
    /// What `occurrence`'s master holds.
    #[must_use]
    pub fn of(occurrence: &OccurrenceNets) -> Self {
        let mut count = Self::default();
        let mut pins: HashMap<&str, u64> = HashMap::new();
        for net in occurrence.nets() {
            match net.domain {
                NetDomain::Electrical => {
                    count.voltages += u64::from(net.class != NetClass::Ground);
                }
                NetDomain::Mixed(_) => {
                    count.voltages += 1;
                    count.events += 1;
                }
                NetDomain::Logic | NetDomain::Real | NetDomain::LogicAndReal => count.events += 1,
            }
            for terminal in &net.terminals {
                *pins.entry(terminal.reference.as_str()).or_default() += 1;
            }
        }
        let subcircuit = |reference: &str| {
            reference
                .chars()
                .next()
                .is_some_and(|first| first.eq_ignore_ascii_case(&'x'))
        };
        for (reference, leads) in &pins {
            if subcircuit(reference) {
                continue;
            }
            count.parts += 1;
            if *leads > 2 {
                count.leads += leads;
            }
        }
        for device in occurrence.devices() {
            let source = device
                .written
                .chars()
                .next()
                .is_some_and(|first| matches!(first.to_ascii_lowercase(), 'v' | 'i'));
            if source {
                count.sources += 1;
            } else {
                count.two_terminal += 1;
            }
        }
        count
    }

    /// The signals a run keeps of these under `policy`'s choices.
    #[must_use]
    pub fn kept(&self, policy: &SimulationSavePolicy) -> u64 {
        let currents = match policy.currents {
            SavedCurrents::Selected => self.sources + self.two_terminal,
            SavedCurrents::Sources => self.sources,
            SavedCurrents::AllTerminals => self.sources + self.two_terminal + self.leads,
        };
        self.voltages
            + currents
            + if policy.power { self.parts } else { 0 }
            + if policy.digital_events {
                self.events
            } else {
                0
            }
    }

    fn add(&mut self, other: &Self) {
        self.voltages += other.voltages;
        self.events += other.events;
        self.sources += other.sources;
        self.two_terminal += other.two_terminal;
        self.leads += other.leads;
        self.parts += other.parts;
    }
}

/// A design's blocks counted, each alone and with everything inside it.
#[derive(Debug, Clone, Default)]
pub struct SaveCensus {
    own: Vec<BlockCount>,
    inside: Vec<BlockCount>,
}

impl SaveCensus {
    /// Count `occurrences`, ordered as the projection orders them.
    #[must_use]
    pub fn new(occurrences: &[OccurrenceNets]) -> Self {
        let own: Vec<BlockCount> = occurrences.iter().map(BlockCount::of).collect();
        let mut inside = own.clone();
        // Deeper blocks come later, so walking back adds every block into
        // its parent after its own children.
        for index in (0..occurrences.len()).rev() {
            for child in occurrences_inside_range(occurrences, index) {
                let below = inside[child];
                inside[index].add(&below);
            }
        }
        Self { own, inside }
    }

    /// The block at `index` with everything inside it.
    #[must_use]
    pub fn inside(&self, index: usize) -> Option<&BlockCount> {
        self.inside.get(index)
    }

    /// The signals a run keeps across the design under `policy` and
    /// `rules`, the plan's outputs aside. Neither Keep, Depth nor a rule
    /// narrows the event-driven nets it records.
    #[must_use]
    pub fn kept_signals(
        &self,
        policy: &SimulationSavePolicy,
        rules: &[SaveBlockRule],
        occurrences: &[OccurrenceNets],
    ) -> u64 {
        kept_occurrences(policy, rules, occurrences)
            .iter()
            .zip(&self.own)
            .map(|((kept, _), count)| match kept {
                true => count.kept(policy),
                false if policy.digital_events => count.events,
                false => 0,
            })
            .sum()
    }
}

/// The bytes a run keeps: `signals` and the outputs over each analysis's
/// points, each value `value_bytes` wide, beside its own axis kept double.
/// `points` holds each analysis's points times the Run Set points it runs
/// at.
#[must_use]
pub fn kept_bytes(signals: u64, value_bytes: u64, points: impl IntoIterator<Item = u64>) -> u64 {
    points.into_iter().fold(0u64, |total, points| {
        total.saturating_add(
            points.saturating_mul(signals.saturating_mul(value_bytes).saturating_add(8)),
        )
    })
}

#[cfg(test)]
mod tests;
