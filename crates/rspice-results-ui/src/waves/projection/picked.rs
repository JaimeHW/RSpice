//! Single signals of other runs, each drawn beside the shown run's own on the
//! strip of the analysis it answers to.
//!
//! A whole run laid over the shown one repeats the curves on the plot; a
//! signal picked by itself is drawn whatever else is there, so one the shown
//! run does not have is drawn too.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rspice_results::analysis_result::AnalysisResult;
use rspice_results::counterpart::counterparts;
use rspice_results::family_projection::SourceSampleSelection;
use rspice_results::result_presentation::{OverlaidSignals, SourceWaveformPresentationKey};
use rspice_results::run::SimulationRun;
use rspice_results::waveform::RetainedTrace;
use rspice_vocabulary::product::DatasetId;

use super::member_family::{FamilyRole, member_families, member_traces};
use super::{
    AcDisplay, AnalysisPresentationKey, HiddenFamilyTraces, ProjectionContext, SignalLookup,
    append_column_trace, append_complex_parts, column_kind, coordinates_differ,
};
use crate::derived::DerivedSeries;
use crate::waves::StripTrace;

/// What of other runs is drawn over the run shown.
#[derive(Clone, Copy)]
pub struct Overlaid<'a> {
    /// The runs that repeat every curve on the plot.
    pub whole: &'a [DatasetId],
    /// The signals drawn by themselves.
    pub signals: &'a OverlaidSignals,
}

/// The signal of another run a curve draws by itself.
#[derive(Debug, PartialEq, Eq)]
pub struct Picked {
    pub key: SourceWaveformPresentationKey,
    /// The analysis of its run the curve reads.
    pub(super) analysis: usize,
}

/// A signal of another run on the strip of `host`, an analysis of the run
/// shown.
struct Pick<'r, A> {
    host: usize,
    run: &'r SimulationRun<A>,
    families: Arc<HashMap<usize, FamilyRole>>,
    analysis: usize,
    column: usize,
    key: &'r SourceWaveformPresentationKey,
}

/// The signals picked, each with the strip it is drawn on. One whose analysis
/// no strip of the run shown answers to is on none.
pub(super) struct Picks<'r, A>(Vec<Pick<'r, A>>);

impl<'r, A: AsRef<AnalysisResult<RetainedTrace>>> Picks<'r, A> {
    pub(super) fn of<R: AsRef<SimulationRun<A>>>(
        shown: &SimulationRun<A>,
        others: &[&'r R],
        signals: Option<&'r OverlaidSignals>,
        lookup: Option<SignalLookup<'_>>,
    ) -> Self {
        let mut picks = Vec::new();
        for other in others.iter().map(|other| (*other).as_ref()) {
            let Some(of_run) = signals.and_then(|signals| signals.of_run(other.dataset_id)) else {
                continue;
            };
            let families = Arc::new(member_families(&other.analyses));
            let hosts = strip_hosts(shown, other);
            for (index, analysis) in other.analyses.iter().map(AsRef::as_ref).enumerate() {
                let key = AnalysisPresentationKey::new(other.dataset_id, analysis);
                let named: HashMap<&str, _> = of_run
                    .iter()
                    .filter(|signal| signal.analysis() == key)
                    .map(|signal| (signal.source_name(), signal))
                    .collect();
                let Some(host) = hosts[index].filter(|_| !named.is_empty()) else {
                    continue;
                };
                let held =
                    lookup.and_then(|lookup| lookup.indices.index(lookup.revision, key, analysis));
                let mut columns: Vec<usize> = match &held {
                    Some(index) => named
                        .keys()
                        .flat_map(|name| index.columns_named(analysis, name))
                        .collect(),
                    None => (0..analysis.waveforms.len())
                        .filter(|&column| named.contains_key(&*analysis.waveforms[column].name))
                        .collect(),
                };
                columns.sort_unstable();
                picks.extend(columns.into_iter().map(|column| Pick {
                    host,
                    run: other,
                    families: Arc::clone(&families),
                    analysis: index,
                    column,
                    key: named[&*analysis.waveforms[column].name],
                }));
            }
        }
        Self(picks)
    }

    /// Lay the signals picked for the strip of `own`, the analysis at `host`,
    /// over `traces`, its curves, and count the ones that cannot be drawn on
    /// it. A run that repeats every curve has drawn some of its already.
    pub(super) fn draw_on(
        &self,
        (host, own): (usize, &AnalysisResult<RetainedTrace>),
        traces: &mut Vec<StripTrace>,
        derived: &mut DerivedSeries,
        strip: &ProjectionContext<'_>,
        (ac, complex_parts): (AcDisplay, bool),
    ) -> usize {
        let mut picks = self.0.iter().filter(|pick| pick.host == host).peekable();
        if picks.peek().is_none() {
            return 0;
        }
        let drawn: HashSet<(u64, String)> = traces
            .iter()
            .filter(|trace| trace.overlay)
            .map(|trace| (trace.run_id, trace.source_waveform_name.clone()))
            .collect();
        let none_hidden = HiddenFamilyTraces::default();
        let mut rejected = 0;
        for pick in picks {
            let analysis = pick.run.analyses[pick.analysis].as_ref();
            let waveform = &analysis.waveforms[pick.column];
            if drawn.contains(&(pick.run.id, waveform.name.to_string())) {
                continue;
            }
            let selection = strip
                .sample_selection
                .map(|selection| {
                    selection.over(analysis.analysis_type, analysis.family_metadata.as_ref())
                })
                .transpose();
            let (Ok(selection), false) = (selection, coordinates_differ(own, analysis)) else {
                rejected += 1;
                continue;
            };
            let context = ProjectionContext {
                analysis_key: pick.key.analysis(),
                traces: strip.traces,
                run_id: pick.run.id,
                selection_key: selection
                    .as_ref()
                    .map(SourceSampleSelection::fingerprint)
                    .unwrap_or_default()
                    .rotate_left(17),
                sample_selection: selection.as_ref(),
                hidden_family_traces: &none_hidden,
                phase_continuous: strip.phase_continuous,
            };
            // The strip gives each its colour once it is known what is drawn.
            let ink = (egui::Color32::TRANSPARENT, Some(0));
            let mut curves = Vec::new();
            if complex_parts && waveform.complex.is_some() {
                append_complex_parts(
                    &mut curves,
                    derived,
                    &context,
                    analysis,
                    pick.column,
                    [ink; 2],
                );
            } else {
                append_column_trace(
                    &mut curves,
                    derived,
                    &context,
                    analysis,
                    (pick.column, column_kind(analysis, waveform, ac)),
                    ink,
                );
            }
            let family = match pick.families.get(&pick.analysis) {
                Some(FamilyRole::Host(family)) if selection.is_none() => Some(family),
                _ => None,
            };
            if let Some(family) = family {
                curves = member_traces(curves, family, &pick.run.analyses, derived, &context);
            }
            traces.extend(curves.into_iter().map(|curve| {
                let read = family
                    .zip(curve.family_group_ordinal)
                    .and_then(|(family, ordinal)| family.members.get(ordinal))
                    .map_or(pick.analysis, |member| member.analysis);
                StripTrace {
                    overlay: true,
                    other_run: Some(pick.key.analysis()),
                    family_visibility_key: None,
                    picked: Some(Arc::new(Picked {
                        key: pick.key.clone(),
                        analysis: read,
                    })),
                    ..curve
                }
            }));
        }
        rejected
    }
}

/// For each analysis of `other`, in order, the analysis of `shown` whose
/// strip draws its signals: the one that answers to it, or, when none does,
/// the first of its kind. `None` where `shown` has no analysis of that kind
/// to draw them on.
#[must_use]
pub fn strip_hosts<A: AsRef<AnalysisResult<RetainedTrace>>>(
    shown: &SimulationRun<A>,
    other: &SimulationRun<A>,
) -> Vec<Option<usize>> {
    let drawn = |index: &usize| {
        let analysis = shown.analyses[*index].as_ref();
        !analysis.waveforms.is_empty()
    };
    // A member of a family is drawn on the strip of the family's first.
    let mut host_of = HashMap::new();
    for (host, role) in member_families(&shown.analyses) {
        if let FamilyRole::Host(family) = role {
            host_of.extend(family.members.iter().map(|member| (member.analysis, host)));
        }
    }
    counterparts(other, shown)
        .into_iter()
        .zip(&other.analyses)
        .map(|(answer, analysis)| {
            let kind = analysis.as_ref().analysis_type;
            let answer = answer.ok().filter(drawn).or_else(|| {
                (0..shown.analyses.len())
                    .filter(|&index| shown.analyses[index].as_ref().analysis_type == kind)
                    .find(drawn)
            })?;
            Some(host_of.get(&answer).copied().unwrap_or(answer))
        })
        .collect()
}
