//! What a project keeps of a result for somebody else, who is shown some of
//! its signals.

use std::collections::HashMap;
use std::sync::Arc;

use rspice_core::CurrentImpulseOwner;
use rspice_results::analysis_payload::AnalysisResultPayload;
use rspice_results::cut_short::CutShort;
use rspice_results::saved_output::{SavedOutputAxis, SavedOutputBoundSource, SavedOutputReceipt};

use super::{
    PersistedField, ProjectAnalysisResult, ProjectRunChecks, ProjectWaveformData,
    analysis_type_from_key,
};

/// What is kept of an analysis.
#[derive(Debug, Clone, PartialEq)]
pub enum KeptResult {
    Whole,
    Signals(KeptSignals),
}

/// The signals of an analysis that are kept, by the names of their columns.
/// `D(net)` and `E(net)` name the history of a net whether or not it has a
/// column. Each has the colour it is drawn in, `#rrggbb`, where it is known.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeptSignals(HashMap<String, Option<String>>);

impl KeptSignals {
    pub fn keep(&mut self, name: &str, colour: Option<String>) {
        let held = self.0.entry(name.to_owned()).or_default();
        if held.is_none() {
            *held = colour;
        }
    }

    #[must_use]
    pub fn holds(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    fn holds_digital(&self, net: &str) -> bool {
        self.holds(&format!("D({net})"))
    }

    fn holds_real(&self, net: &str) -> bool {
        self.holds(&format!("E({net})"))
    }

    fn holds_any(&self, mut is_it: impl FnMut(&str) -> bool) -> bool {
        self.0.keys().any(|name| is_it(name))
    }

    /// Whether the voltage of `node` is kept, under either of its names.
    fn holds_voltage(&self, node: &str) -> bool {
        let wrapped = format!("V({node})");
        self.holds_any(|name| {
            name.eq_ignore_ascii_case(node) || name.eq_ignore_ascii_case(&wrapped)
        })
    }

    fn holds_current(&self, owner: &CurrentImpulseOwner) -> bool {
        match owner {
            CurrentImpulseOwner::Branch { branch_name } => {
                let wrapped = format!("I({branch_name})");
                self.holds_any(|name| name.eq_ignore_ascii_case(&wrapped))
            }
            // A lead's current is `Ic(Q1)`, `I(Q1:c)` or `@Q1[ic]`.
            CurrentImpulseOwner::DeviceLead { device_name, .. } => self.holds_any(|name| {
                name.starts_with(['I', 'i', '@'])
                    && name
                        .split(['(', ')', '[', ':', '@'])
                        .any(|part| part.eq_ignore_ascii_case(device_name))
            }),
        }
    }

    /// Takes what is not kept out of `payload`. Whether anything is left.
    fn reduce(&self, payload: &mut AnalysisResultPayload) -> bool {
        match payload {
            AnalysisResultPayload::TransientEvents {
                current_impulses,
                voltage_impulses,
                digital_traces,
                real_traces,
                digital_buses,
                hdl_sources,
            } => {
                digital_traces.retain(|trace| self.holds_digital(&trace.node_name));
                real_traces.retain(|trace| self.holds_real(&trace.node_name));
                digital_buses.retain(|bus| bus.members.iter().all(|net| self.holds_digital(net)));
                hdl_sources.retain(|source| {
                    self.holds_digital(&source.trace)
                        || self.holds_real(&source.trace)
                        || digital_buses.iter().any(|bus| bus.name == source.trace)
                });
                if let Some(impulses) = current_impulses {
                    (impulses.traces).retain(|trace| self.holds_current(&trace.owner));
                }
                if let Some(impulses) = voltage_impulses {
                    (impulses.traces).retain(|trace| self.holds_voltage(&trace.node_name));
                }
                !digital_traces.is_empty()
                    || !real_traces.is_empty()
                    || current_impulses.is_some()
                    || voltage_impulses.is_some()
            }
            // These hold the whole solution, which no graph reads.
            AnalysisResultPayload::Qpac { .. }
            | AnalysisResultPayload::Qpxf { .. }
            | AnalysisResultPayload::Hbxf { .. }
            | AnalysisResultPayload::Qpss { .. } => false,
            _ => true,
        }
    }
}

impl ProjectAnalysisResult {
    /// Takes out every signal that is not in `kept`, and what else the result
    /// says of one. A result that loses none stays as it is. Its digest is for
    /// the caller to make again. Whether something was taken out.
    pub fn keep_signals(&mut self, kept: &KeptSignals) -> bool {
        let has_all_columns = self.waveforms.iter().all(|column| kept.holds(&column.name));
        let has_all_events = match self.result_payload.as_ref() {
            Some(AnalysisResultPayload::TransientEvents {
                digital_traces,
                real_traces,
                ..
            }) => {
                (digital_traces.iter()).all(|trace| kept.holds_digital(&trace.node_name))
                    && (real_traces.iter()).all(|trace| kept.holds_real(&trace.node_name))
            }
            _ => true,
        };
        if has_all_columns && has_all_events {
            return false;
        }
        self.leave_out_columns(kept);
        self.reduce_payload(kept);
        if let Some(noise) = &mut self.noise_summary {
            let mut columns = self.waveforms.iter();
            if !columns.any(|column| column.name == "Noise figure (SSB)") {
                noise.noise_figure = None;
            }
        }
        // The state of the whole circuit at the end, and what was checked of
        // signals that are not here.
        self.transient_checkpoint = PersistedField::Missing;
        if let PersistedField::Value(checks) = &mut self.checks {
            let finish = checks.finish.take();
            // The reports that it counts by their place are not here.
            let cut_short = checks.cut_short.take().map(|cut| CutShort {
                assertions: Vec::new(),
                ..cut
            });
            self.checks = if finish.is_some() || cut_short.is_some() {
                PersistedField::Value(ProjectRunChecks {
                    hdl: Vec::new(),
                    assertions: Vec::new(),
                    finish,
                    soa: Vec::new(),
                    soa_unchecked: None,
                    cut_short,
                })
            } else {
                PersistedField::Missing
            };
        }
        self.leave_out_receipts();
        true
    }

    /// A curve takes its colour from its place among the columns, so the ones
    /// behind a column that goes are given the colour they have.
    fn leave_out_columns(&mut self, kept: &KeptSignals) {
        let goes = |visible: bool, name: &str| visible && !kept.holds(name);
        let any_goes = (self.waveforms.iter()).any(|column| goes(column.visible, &column.name));
        let first = self.waveforms.first().cloned();
        let mut has_moved = false;
        self.waveforms.retain_mut(|column| {
            has_moved |= goes(column.visible, &column.name);
            let Some(colour) = kept.0.get(&column.name) else {
                return false;
            };
            let moves = if column.visible { has_moved } else { any_goes };
            if moves && let Some(colour) = colour {
                column.color.clone_from(colour);
            }
            true
        });
        // The lanes of its nets, and the other steps of a stepped run, are
        // drawn over the times of its first column, whatever that holds.
        if self.waveforms.is_empty()
            && let Some(first) = first
            && let Some(kind) = analysis_type_from_key(&self.analysis_type)
        {
            let axis = kind.sweep_axis();
            self.waveforms.push(ProjectWaveformData {
                name: axis.name.to_lowercase(),
                y: first.x.clone(),
                x: first.x,
                color: String::new(),
                visible: false,
                unit: Some(axis.unit).filter(|unit| !unit.is_empty()),
                complex: None,
            });
        }
    }

    fn reduce_payload(&mut self, kept: &KeptSignals) {
        let PersistedField::Value(payload) = &mut self.result_payload else {
            return;
        };
        let stays = if let AnalysisResultPayload::DcSweep { evidence } = payload {
            let places = Arc::make_mut(evidence).keep_curves(|name| kept.holds(name));
            for receipt in &mut self.saved_output_receipts {
                let bindings = receipt.source_bindings.iter_mut();
                for source in bindings.flat_map(|bindings| bindings.references.values_mut()) {
                    if let SavedOutputBoundSource::DcQuantity { quantity } = source {
                        match places.get(*quantity).copied().flatten() {
                            Some(place) => *quantity = place,
                            None => *source = SavedOutputBoundSource::Missing,
                        }
                    }
                }
            }
            places.iter().any(Option::is_some)
        } else {
            kept.reduce(payload)
        };
        if !stays {
            self.result_payload = PersistedField::Missing;
        }
    }

    /// Takes out the outputs of the test whose curve or whose sources are not
    /// here.
    fn leave_out_receipts(&mut self) {
        let waveforms = &self.waveforms;
        let is_here = |name: &str| waveforms.iter().any(|column| column.name == name);
        self.saved_output_receipts
            .retain(|receipt| is_complete(receipt, is_here));
        let first = self.waveforms.first();
        for receipt in &mut self.saved_output_receipts {
            if let Some(bindings) = &mut receipt.source_bindings
                && let SavedOutputAxis::Waveform { name } = &mut bindings.axis
                && let Some(first) = first
                && !is_here(name)
            {
                name.clone_from(&first.name);
            }
        }
    }
}

fn is_complete(receipt: &SavedOutputReceipt, is_here: impl Fn(&str) -> bool) -> bool {
    let mut made = receipt.status.materialized_waveforms();
    let Some(bindings) = &receipt.source_bindings else {
        return made.next().is_some_and(|(name, _)| is_here(name));
    };
    made.all(|(name, _)| is_here(name))
        && bindings.references.values().all(|source| match source {
            SavedOutputBoundSource::Waveform { name } => is_here(name),
            SavedOutputBoundSource::DcQuantity { .. } | SavedOutputBoundSource::Ground => true,
            SavedOutputBoundSource::Missing => false,
        })
}
