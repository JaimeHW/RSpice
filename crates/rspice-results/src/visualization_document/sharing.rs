//! A view for another person, who gets some of the results it was made over.

use std::collections::{HashMap, HashSet};

use rspice_vocabulary::product::{AnalysisInstanceId, ContentDigest, DatasetId, ResultDocumentId};

use super::{
    Abscissa, DatasetBinding, EntityRef, EventLaneRef, MarkerCurve, PaneId, SheetSettingValue,
    StripMember, TraceId, VisualizationDocument, VisualizationError, apply, journal,
};
use crate::calculator::retained::find_waveform;
use crate::calculator::typed_parser::try_parse;
use crate::result_presentation::WaveformPresentationKey;
use crate::waveform::RetainedWaveform;

/// What is left of a run that some analyses or signals were taken out of.
#[derive(Debug, Clone)]
pub struct KeptRun {
    pub content_digest: ContentDigest,
    pub analyses: HashSet<AnalysisInstanceId>,
    /// The signals of each analysis that lost some.
    pub signals: HashMap<AnalysisInstanceId, KeptNames>,
}

impl KeptRun {
    /// Whether the run still has `curve`, one of its own.
    fn draws(&self, curve: &WaveformPresentationKey) -> bool {
        let analysis = curve.analysis.retained_instance_id();
        let name = &curve.trace.source_name;
        self.analyses.contains(&analysis)
            && self
                .signals
                .get(&analysis)
                .is_none_or(|names| names.holds(name) || names.reads(name, &[], |_| false))
    }
}

/// The names of the signals that are left of an analysis.
#[derive(Debug, Clone, Default)]
pub struct KeptNames(Vec<RetainedWaveform>);

impl KeptNames {
    /// The names of its columns, and `D(name)` for a net or a bus that has
    /// none.
    pub fn new(names: impl IntoIterator<Item = String>) -> Self {
        let named = |name| RetainedWaveform::new(name, Vec::new(), Vec::new());
        Self(names.into_iter().map(named).collect())
    }

    fn holds(&self, column: &str) -> bool {
        self.0.iter().any(|held| held.name == column)
    }

    fn finds(&self, signal: &str) -> bool {
        find_waveform(&self.0, signal).is_some()
    }

    /// Whether everything that the signal or formula `text` names is here.
    /// `buses` are the ones the reader made, whose nets are. A formula can
    /// name signals of `others`, too.
    fn reads(&self, text: &str, buses: &[String], others: impl Fn(&str) -> bool) -> bool {
        let is_bus = |signal: &str| {
            let name = signal.strip_prefix("D(");
            let name = name.and_then(|name| name.strip_suffix(')'));
            name.is_some_and(|name| buses.iter().any(|bus| bus.eq_ignore_ascii_case(name)))
        };
        let is_here = |signal: &str| is_bus(signal) || self.finds(signal);
        is_here(text)
            || try_parse(text).is_ok_and(|formula| {
                let signals = formula.signals();
                signals.iter().all(|(signal, run)| match run {
                    Some(_) => others(signal),
                    None => is_here(signal),
                })
            })
    }
}

/// A pane of a document that somebody saved.
pub type SavedPane = (ResultDocumentId, PaneId);

impl VisualizationDocument {
    /// Takes out every pane that draws an analysis that is not in `kept`, and
    /// everything on it, and reads the runs that stay as they are now. A
    /// document that somebody saved keeps only the panes that are in `panes`.
    /// Answers whether the view still has a pane.
    pub fn keep_results(
        &mut self,
        kept: &HashMap<DatasetId, KeptRun>,
        panes: &HashSet<SavedPane>,
    ) -> Result<bool, VisualizationError> {
        let is_saved = self.working_view().is_none();
        let stays = |dataset: DatasetBinding, analysis: Option<AnalysisInstanceId>| {
            kept.get(&dataset.dataset_id)
                .is_some_and(|run| analysis.is_none_or(|analysis| run.analyses.contains(&analysis)))
        };
        let mut gone: HashSet<PaneId> = self
            .panes
            .iter()
            .filter(|pane| {
                let binding = pane.binding;
                is_saved && !panes.contains(&(self.id, pane.id))
                    || binding
                        .is_some_and(|binding| !stays(binding.dataset, Some(binding.analysis_id)))
            })
            .map(|pane| pane.id)
            .collect();
        gone.extend(
            (self.traces.iter())
                .filter(|trace| !stays(trace.binding, trace.source_analysis()))
                .map(|trace| trace.pane_id),
        );
        gone.extend(
            (self.expression_traces.iter())
                .filter(|trace| trace.datasets.iter().any(|dataset| !stays(*dataset, None)))
                .map(|trace| trace.pane_id),
        );
        let mut removed = Vec::new();
        let revision = self.revision;
        self.remove_panes_cascade(gone.into_iter().collect(), revision, &mut removed);
        if self.panes.is_empty() {
            return Ok(false);
        }
        self.leave_out_markers(&mut removed, |_, curve| match curve {
            MarkerCurve::OtherRun(curve) => {
                (kept.get(&curve.analysis.dataset_id())).is_some_and(|run| run.draws(curve))
            }
            MarkerCurve::Trace(_) | MarkerCurve::Expression { .. } => true,
        });
        self.leave_out_signals(kept, &mut removed);
        let used: HashSet<_> = self.panes.iter().map(|pane| pane.page_id).collect();
        self.pages.retain(|page| used.contains(&page.id));
        self.link_groups
            .retain(|group| !group.members.iter().any(|member| removed.contains(member)));
        self.comparisons.retain(|_| false);
        self.datasets
            .retain(|dataset| kept.contains_key(&dataset.binding.dataset_id));
        for index in 0..self.datasets.len() {
            let previous = self.datasets[index].binding;
            let Some(run) = kept.get(&previous.dataset_id) else {
                continue;
            };
            let next = DatasetBinding::new(previous.dataset_id, run.content_digest);
            if next == previous {
                continue;
            }
            let dataset = &mut self.datasets.edit()[index];
            dataset.binding = next;
            if let Some(source) = &mut dataset.run {
                source.keep_analyses(&run.analyses);
            }
            self.rebind_consumers(
                previous,
                next,
                |analysis| analysis,
                "shared",
                apply::RebindMode::Follow,
            )?;
        }
        self.changes = journal::Changes::fresh();
        self.validate()?;
        Ok(true)
    }

    /// Takes out the markers on the curves that `keep` refuses.
    fn leave_out_markers(
        &mut self,
        removed: &mut Vec<EntityRef>,
        keep: impl Fn(PaneId, &MarkerCurve) -> bool,
    ) {
        self.markers.retain(|marker| {
            let stays = keep(marker.pane_id, &marker.on);
            if !stays {
                removed.push(EntityRef::Marker(marker.id));
            }
            stays
        });
    }

    /// Takes out what names a signal that is not in `kept`.
    fn leave_out_signals(
        &mut self,
        kept: &HashMap<DatasetId, KeptRun>,
        removed: &mut Vec<EntityRef>,
    ) {
        let reduced: HashMap<PaneId, &KeptNames> = (self.panes.iter())
            .filter_map(|pane| {
                let binding = pane.binding?;
                let run = kept.get(&binding.dataset.dataset_id)?;
                Some((pane.id, run.signals.get(&binding.analysis_id)?))
            })
            .collect();
        if reduced.is_empty() {
            return;
        }
        let gone: Vec<TraceId> = (self.traces.iter())
            .filter(|trace| {
                let names = reduced.get(&trace.pane_id);
                names.is_some_and(|names| !names.holds(trace.signal()))
            })
            .map(|trace| trace.id)
            .collect();
        let is_gone: HashSet<TraceId> = gone.iter().copied().collect();
        self.user_buses.retain(|bus| {
            let names = reduced.get(&bus.pane_id);
            !bus.members.iter().any(|member| is_gone.contains(member))
                && names.is_none_or(|names| bus.nets.iter().all(|net| names.holds(net)))
        });
        let revision = self.revision;
        self.remove_traces_cascade(gone, revision, removed);

        let buses: HashMap<PaneId, Vec<String>> =
            self.user_buses
                .iter()
                .fold(HashMap::new(), |mut buses, bus| {
                    buses.entry(bus.pane_id).or_default().push(bus.name.clone());
                    buses
                });
        let in_a_run = |signal: &str| {
            kept.values().any(|run| {
                let mut analyses = run.analyses.iter().map(|id| run.signals.get(id));
                analyses.any(|names| names.is_none_or(|names| names.finds(signal)))
            })
        };
        let reads = |pane: PaneId, text: &str| {
            let buses = buses.get(&pane).map_or(&[][..], Vec::as_slice);
            (reduced.get(&pane)).is_none_or(|names| names.reads(text, buses, in_a_run))
        };
        self.retain_event_lanes(|order, lane| match lane {
            EventLaneRef::Trace { .. } => true,
            EventLaneRef::Net { name } => reads(order.pane_id, name),
            EventLaneRef::Bus { name } => reads(order.pane_id, &format!("D({name})")),
        });
        self.expression_traces
            .retain(|trace| reads(trace.pane_id, &trace.text));
        self.leave_out_markers(removed, |pane, curve| match curve {
            MarkerCurve::Expression { text, .. } => reads(pane, text),
            MarkerCurve::Trace(_) | MarkerCurve::OtherRun(_) => true,
        });
        self.xy_plots.retain(|plot| match &plot.abscissa {
            Abscissa::Signal { name } => reads(plot.pane_id, name),
            Abscissa::Expression { text } => reads(plot.pane_id, text),
        });
        self.measurements.retain(|measurement| {
            let text = measurement.expression.as_deref();
            let stays = text.is_none_or(|text| reads(measurement.pane_id, text));
            if !stays {
                removed.push(EntityRef::Measurement(measurement.id));
            }
            stays
        });
        self.spectrum_settings.retain(|held| {
            let source = held.settings.source.as_deref();
            source.is_none_or(|source| reads(held.pane_id, source))
        });
        self.sheet_settings.retain(|held| match &held.setting {
            SheetSettingValue::Bode { measured_signal } => reads(held.pane_id, measured_signal),
            _ => true,
        });
        for held in self.sheet_settings.edit() {
            if let SheetSettingValue::Smith { settings, markers } = &mut held.setting {
                let stays = |name: &String| reads(held.pane_id, name);
                settings.responses.retain(stays);
                settings.toggled.retain(stays);
                markers.retain(|marker| stays(&marker.trace));
            }
        }
        for pane in (self.panes).iter_mut_where(|pane| !pane.strips.is_empty()) {
            let id = pane.id;
            for strip in &mut pane.strips {
                for axis in &mut strip.axes {
                    axis.members.retain(|member| match member {
                        StripMember::Signal { name, .. } => reads(id, name),
                        StripMember::Expression { text } => reads(id, text),
                    });
                }
                strip.axes.retain(|axis| !axis.members.is_empty());
            }
            pane.strips.retain(|strip| !strip.axes.is_empty());
        }
    }
}
