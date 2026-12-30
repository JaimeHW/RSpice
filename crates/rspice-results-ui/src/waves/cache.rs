//! Generation-bounded waveform projection cache over explicit presentation inputs.
use super::{FamilyTraceVisibilityKey, ProjectionOptions, StripModel, extent, stable_hash};
use rspice_results::{
    analysis_result::AnalysisResult,
    analysis_type::AnalysisType,
    family_projection::SourceSampleSelection,
    result_presentation::{ResultViewer, SourceWaveformPresentationKey},
    run::SimulationRun,
    visualization_document::TraceColor,
    waveform::{Fetched, RetainedTrace, SharedWaveformValues},
};
use rspice_ui_kit::tokens::Tokens;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// The view strip models are built for: the quick view, or one pane of a
/// saved document. Each keeps the models last built for it, so panes that
/// draw one analysis with other signals ticked do not stand for each other.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ModelsView {
    #[default]
    Quick,
    /// A pane of a saved document, by the pane's serial.
    Pane(rspice_vocabulary::product::ResultDocumentId, u64),
}

impl ModelsView {
    /// The view the session draws: the pane it is drawing, else the quick
    /// view.
    pub fn drawn(session: &crate::session::ResultViewerState) -> Self {
        session
            .persistent_pane_context
            .map_or(Self::Quick, |context| {
                Self::Pane(context.document_id, context.pane_id.get())
            })
    }
}

/// Inputs not already covered by the host's retained-history invalidation.
pub struct ModelCacheInput<'a> {
    /// The view the models are drawn in.
    pub view: ModelsView,
    /// The run drawn in full, over which the others are laid.
    pub shown_run: Option<rspice_vocabulary::product::RunId>,
    /// What of the other runs is laid over it.
    pub overlaid: super::Overlaid<'a>,
    pub viewer: ResultViewer,
    pub projection: ProjectionOptions<'a>,
    pub waveform_visibility: &'a crate::session::VisibilityOverrides,
    /// The colours the view gives its traces, by signal.
    pub waveform_colors: &'a HashMap<SourceWaveformPresentationKey, TraceColor>,
    /// The styles and names the view gives its traces, by signal.
    pub waveform_looks: &'a HashMap<SourceWaveformPresentationKey, crate::session::WaveformLook>,
    /// A digest of what routes the reader's expressions to panes: their
    /// text, visibility and declared units, and which failed to evaluate.
    pub expressions: u64,
    /// The X scales the reader chose, by strip.
    pub x_scales: &'a HashMap<
        rspice_results::result_presentation::AnalysisPresentationKey,
        rspice_ui_kit::plot::XScale,
    >,
    /// The strips the reader arranged each analysis into.
    pub strips: &'a HashMap<
        rspice_results::result_presentation::AnalysisPresentationKey,
        Vec<rspice_results::visualization_document::Strip>,
    >,
    /// The series derived from the run's, which a projection reads and adds to.
    pub derived: &'a mut crate::derived::DerivedSeries,
}

/// Frame cache for the strip models. Building them clones every trace name
/// and walks all overlay runs, and both the center view and the right panel
/// ask for them each frame. Retained history is tracked by the host;
/// this cache also owns the executed-deck identity and presentation inputs.
///
/// It holds the models of each view (see [`ModelsView`]): the panes of a
/// document are drawn in turn over one session, each putting its own ticks,
/// colours and strips in first, and with one set of models each pane's
/// rebuilt the other's on every frame, so nothing derived from them, such as
/// the inspector's measurements, ever finished.
#[derive(Default, Clone)]
pub struct ModelsCache {
    /// The last generation counted: each build takes the next, whatever its
    /// view, so no two builds share one.
    counted: u64,
    /// The view the models were last asked for.
    serving: ModelsView,
    /// The models last built for each view.
    views: HashMap<ModelsView, CachedModels>,
}

#[derive(Clone)]
struct CachedModels {
    /// The generation of this build.
    generation: u64,
    fingerprint: u64,
    /// The reader's ticks the models were built from, compared by revision:
    /// hashing a hundred thousand ticks every frame cost more than the frame.
    visibility: rspice_vocabulary::source_revision::SourceRevision,
    /// The single signals of other runs the models draw.
    picked: rspice_vocabulary::source_revision::SourceRevision,
    /// Their digest, which another view's ticks put in and taken out again
    /// leave as it was, where they leave a new revision.
    ticks: Option<u64>,
    models: Arc<Vec<StripModel>>,
    /// The schematic may ask every frame. Group the digital bits only
    /// when this generation, the visible strips or their grouping changes.
    inks: Arc<std::sync::Mutex<Option<TraceInks>>>,
    /// The stored columns the models were made without, the reader service
    /// reading them off the frame: once one has arrived, a build draws what
    /// is worked out from it, a level in decibels, a noise density or the
    /// shape of a sweep that falls.
    awaiting: Vec<SharedWaveformValues>,
    /// The axes held in memory the models were made without, each classified
    /// away from the frame: once one has arrived, a build gives its curves
    /// their shape.
    classifying: Vec<crate::derived::Classification>,
}

#[derive(Default)]
struct TraceInks {
    rows: Vec<(
        rspice_results::result_presentation::AnalysisPresentationKey,
        Vec<super::lanes::LaneKey>,
        Vec<super::lanes::UserLaneBus>,
    )>,
    colors: Vec<(String, egui::Color32)>,
}

impl TraceInks {
    fn read(
        models: &[StripModel],
        session: &crate::session::ResultViewerState,
        fitted: Option<rspice_results::result_presentation::AnalysisPresentationKey>,
        cache: &mut Option<Self>,
    ) -> Vec<(String, egui::Color32)> {
        use super::lanes::{LaneSpec, lane_specs};
        // The dock fits one analysis, independent of a sheet's hide/maximize state.
        let only = fitted.or_else(|| {
            session
                .maximized_strip
                .filter(|key| models.iter().any(|model| model.analysis_key == *key))
        });
        let visible = models.iter().filter(|model| match only {
            Some(key) => key == model.analysis_key,
            None => !session.hidden_strips.contains(&model.analysis_key),
        });
        let layouts = visible.clone().map(|model| {
            let key = model.analysis_key;
            let layout = session.event_lanes.get(&key);
            (
                key,
                layout.map_or(&[][..], |l| l.order.as_slice()),
                layout.map_or(&[][..], |l| l.user_buses.as_slice()),
            )
        });
        if let Some(held) = cache
            && layouts.clone().eq(held
                .rows
                .iter()
                .map(|(key, order, buses)| (*key, order.as_slice(), buses.as_slice())))
        {
            return held.colors.clone();
        }
        let rows = layouts
            .map(|(key, order, buses)| (key, order.to_vec(), buses.to_vec()))
            .collect();
        let mut colors = Vec::new();
        let mut seen = HashSet::new();
        let mut add = |name: String, color| {
            if seen.insert(name.clone()) {
                colors.push((name, color));
            }
        };
        for model in visible {
            for trace in &model.traces {
                if trace.visible && !trace.overlay && !trace.is_expression() {
                    add(trace.source_waveform_name.clone(), trace.color);
                }
            }
            for spec in lane_specs(model, session.event_lanes.get(&model.analysis_key)) {
                match spec {
                    LaneSpec::Logic { signal, color, .. } => add(signal, color),
                    LaneSpec::Bus {
                        label,
                        members,
                        color,
                        ..
                    } => {
                        add(format!("D({label})"), color);
                        for member in members {
                            add(member.signal, color);
                        }
                    }
                }
            }
        }
        *cache = Some(Self {
            rows,
            colors: colors.clone(),
        });
        colors
    }
}

impl CachedModels {
    /// Whether a column the models were made without has arrived, or will
    /// not: either way a build reads what it can of it.
    fn read_arrived(&self) -> bool {
        self.awaiting
            .iter()
            .any(|column| !matches!(column.fetch_whole(), Fetched::Pending))
            || self
                .classifying
                .iter()
                .any(crate::derived::Classification::arrived)
    }
}

impl ModelsCache {
    /// The axes the models the view last asked for holds were made without,
    /// each classified away from the frame.
    pub fn unshaped(&self) -> &[crate::derived::Classification] {
        self.views
            .get(&self.serving)
            .map_or(&[], |cached| &cached.classifying)
    }

    /// Which generation of strip models the view last asked for holds.
    /// Anything derived from the models keys on this rather than on the data
    /// version alone: hiding a trace changes the models without changing the
    /// dataset.
    pub fn generation(&self) -> u64 {
        self.views
            .get(&self.serving)
            .map_or(self.counted, |cached| cached.generation)
    }

    /// How many builds of strip models there have been, of every view: a
    /// test's proof that idle frames build none.
    #[cfg(any(test, feature = "test-support"))]
    pub fn builds(&self) -> u64 {
        self.counted
    }

    /// Keep the generation across presentation invalidation so dependent
    /// envelopes cannot mistake a rebuilt model for an earlier one.
    pub fn invalidate(&mut self) {
        self.views.clear();
    }

    /// Let go of the models of every pane `drawn` says is no longer drawn;
    /// the quick view's are kept.
    pub fn keep_views(&mut self, drawn: impl Fn(&ModelsView) -> bool) {
        self.views
            .retain(|view, _| *view == ModelsView::Quick || drawn(view));
    }

    /// The strip models last built for the view last asked for, for a reader
    /// that has to agree with what the strip drew, such as a browser row
    /// taking its curve's colour, without building them itself.
    pub fn last_built(&self) -> Option<&[StripModel]> {
        self.views
            .get(&self.serving)
            .map(|cached| cached.models.as_slice())
    }

    /// The first visible curve or lane colour for each source on the
    /// schematic. A grouped bit uses its bus row's hue even when folded.
    pub fn plotted_traces(
        &self,
        session: &crate::session::ResultViewerState,
        fitted: Option<rspice_results::result_presentation::AnalysisPresentationKey>,
    ) -> Vec<(String, egui::Color32)> {
        let Some(held) = self.views.get(&self.serving) else {
            return Vec::new();
        };
        let mut cache = held
            .inks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        TraceInks::read(&held.models, session, fitted, &mut cache)
    }
}

impl std::fmt::Debug for ModelsCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ModelsCache(..)")
    }
}

fn models_fingerprint(input: &ModelCacheInput<'_>, t: &Tokens) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    input.shown_run.hash(&mut h);
    input.overlaid.whole.hash(&mut h);
    input.viewer.hash(&mut h);
    input.projection.phase_continuous.hash(&mut h);
    input.expressions.hash(&mut h);
    let mut x_scales = input
        .x_scales
        .iter()
        .map(|(analysis, scale)| {
            (
                analysis.order_key(),
                *scale == rspice_ui_kit::plot::XScale::Log10,
            )
        })
        .collect::<Vec<_>>();
    x_scales.sort_unstable();
    x_scales.hash(&mut h);
    let mut strips = input
        .strips
        .iter()
        .map(|(analysis, strips)| (analysis.order_key(), format!("{strips:?}")))
        .collect::<Vec<_>>();
    strips.sort_unstable();
    strips.hash(&mut h);
    input.projection.complex_display.hash(&mut h);
    input.projection.ac.hash(&mut h);
    input
        .projection
        .selection
        .map(SourceSampleSelection::fingerprint)
        .hash(&mut h);
    let mut hidden = input
        .projection
        .hidden_family_traces
        .iter()
        .copied()
        .collect::<Vec<_>>();
    hidden.sort_unstable_by_key(stable_hash);
    hidden.hash(&mut h);
    let mut colors = input
        .waveform_colors
        .iter()
        .map(|(key, color)| (stable_hash(key), color.rgb()))
        .collect::<Vec<_>>();
    colors.sort_unstable();
    colors.hash(&mut h);
    let mut looks = input
        .waveform_looks
        .iter()
        .map(|(key, look)| (stable_hash(key), stable_hash(look)))
        .collect::<Vec<_>>();
    looks.sort_unstable();
    looks.hash(&mut h);
    for color in &t.color.traces {
        color.to_array().hash(&mut h);
    }
    h.finish()
}

/// How the host makes the strip models: `build` projects every strip
/// afresh; `retick` changes the strips built before by the reader's ticks of
/// the signals edited since, answering which strips it changed, or `None`
/// when only a build follows the edits (see [`super::retick`]).
pub struct ModelsMaker<B, R> {
    pub build: B,
    pub retick: R,
}

impl ModelsCache {
    /// Reuse the current projection, change it by the reader's ticks edited
    /// since it was built, or build one from host-selected sources.
    pub fn get_or_build<B, R>(
        &mut self,
        mut input: ModelCacheInput<'_>,
        tokens: &Tokens,
        envelopes: &mut extent::FamilyEnvelopeCache,
        maker: ModelsMaker<B, R>,
    ) -> Arc<Vec<StripModel>>
    where
        B: FnOnce(
            &mut crate::derived::DerivedSeries,
            ProjectionOptions<'_>,
            &crate::session::VisibilityOverrides,
        ) -> Vec<StripModel>,
        R: FnOnce(
            &mut crate::derived::DerivedSeries,
            &mut [StripModel],
            &[&SourceWaveformPresentationKey],
            ProjectionOptions<'_>,
        ) -> Option<Vec<usize>>,
    {
        let fp = models_fingerprint(&input, tokens);
        let visibility = input.waveform_visibility.revision();
        let ticks = input.waveform_visibility.digest();
        let picked = input.overlaid.signals.revision();
        let view = input.view;
        self.serving = view;
        if let Some(mut cached) = self.views.remove(&view).filter(|cached| {
            cached.fingerprint == fp && cached.picked == picked && !cached.read_arrived()
        }) {
            // The ticks it was built from, or ones another view put in since
            // and this view's own put back.
            if cached.visibility == visibility || (ticks.is_some() && cached.ticks == ticks) {
                cached.visibility = visibility;
                let models = Arc::clone(&cached.models);
                self.views.insert(view, cached);
                return models;
            }
            if let Some(models) = self.follow_ticks(cached, &mut input, maker.retick, envelopes) {
                return models;
            }
        }
        // What was noted since the last build is no part of this one.
        input.derived.take_unread();
        input.derived.take_unshaped();
        let mut built = (maker.build)(input.derived, input.projection, input.waveform_visibility);
        // The reader's X scale replaces the analysis' own, unless a
        // logarithmic axis cannot show the strip's domain.
        for model in &mut built {
            model.x_bounds = super::stack::visible_x_bounds(model, input.derived);
            if let Some(scale) = input.x_scales.get(&model.analysis_key)
                && (*scale == rspice_ui_kit::plot::XScale::Linear
                    || super::stack::log_x_refusal(model).is_none())
            {
                model.x_scale = *scale;
            }
            if let Some(strips) = input.strips.get(&model.analysis_key) {
                model.arrangement.clone_from(strips);
            }
        }
        // Only now is it settled which traces the strip draws, so only now can
        // its shared X extent be resolved.
        extent::resolve_x_ranges(&mut built, input.derived);
        built.retain(|model| match input.viewer {
            ResultViewer::DcSweep => model.analysis_type == AnalysisType::DcSweep,
            ResultViewer::Waves => model.analysis_type.is_time_domain(),
            ResultViewer::Bode => {
                model.analysis_type.is_bode_response()
                    || model.analysis_type.is_raw_frequency_curve()
            }
            ResultViewer::SParameters => model.analysis_type.is_network_response(),
            ResultViewer::NoiseContrib => match model.analysis_type {
                AnalysisType::Noise | AnalysisType::Hbnoise | AnalysisType::Qpnoise => true,
                // A periodic noise run referred to the carrier's phase keeps
                // decibels, and is the Phase Noise sheet's.
                AnalysisType::Pnoise => model.traces.iter().any(|trace| {
                    matches!(
                        trace.kind,
                        super::TraceKind::NoiseDensity | super::TraceKind::NoisePower
                    )
                }),
                _ => false,
            },
            _ => true,
        });
        let awaiting = input.derived.take_unread();
        let classifying = input.derived.take_unshaped();
        let models = Arc::new(built);
        self.next_generation(envelopes);
        self.views.insert(
            view,
            CachedModels {
                generation: self.counted,
                fingerprint: fp,
                visibility,
                picked,
                ticks,
                models: Arc::clone(&models),
                inks: Default::default(),
                awaiting,
                classifying,
            },
        );
        self.keep_envelopes(envelopes);
        models
    }

    /// The strips of `cached`, changed by the reader's ticks edited since
    /// they were built: a tick changes the strip of its signal by the curves
    /// it adds or takes away, and leaves every other strip as it was. `None`
    /// when only a build follows: the edits are no longer known, a strip is
    /// shared with a reader off the frame, or an edited strip is one the
    /// reader arranged or put on a logarithmic X, which its curves decide.
    fn follow_ticks<'a>(
        &mut self,
        cached: CachedModels,
        input: &mut ModelCacheInput<'a>,
        retick: impl FnOnce(
            &mut crate::derived::DerivedSeries,
            &mut [StripModel],
            &[&SourceWaveformPresentationKey],
            ProjectionOptions<'_>,
        ) -> Option<Vec<usize>>,
        envelopes: &mut extent::FamilyEnvelopeCache,
    ) -> Option<Arc<Vec<StripModel>>> {
        let ticks: &'a crate::session::VisibilityOverrides = input.waveform_visibility;
        let edited: Vec<&SourceWaveformPresentationKey> =
            ticks.edits_since(&cached.visibility)?.collect();
        if edited.iter().any(|key| {
            input.strips.contains_key(&key.analysis())
                || input.x_scales.get(&key.analysis()) == Some(&rspice_ui_kit::plot::XScale::Log10)
        }) {
            return None;
        }
        let mut models = Arc::try_unwrap(cached.models).ok()?;
        input.derived.take_unread();
        input.derived.take_unshaped();
        let touched = retick(&mut *input.derived, &mut models, &edited, input.projection)?;
        for &place in &touched {
            let model = &mut models[place];
            model.x_bounds = super::stack::visible_x_bounds(model, input.derived);
            extent::resolve_x_ranges(std::slice::from_mut(model), input.derived);
        }
        let mut awaiting = cached.awaiting;
        awaiting.extend(input.derived.take_unread());
        let mut classifying = cached.classifying;
        classifying.extend(input.derived.take_unshaped());
        let models = Arc::new(models);
        self.next_generation(envelopes);
        self.views.insert(
            input.view,
            CachedModels {
                generation: self.counted,
                fingerprint: cached.fingerprint,
                visibility: ticks.revision(),
                picked: cached.picked,
                ticks: ticks.digest(),
                models: Arc::clone(&models),
                inks: Default::default(),
                awaiting,
                classifying,
            },
        );
        self.keep_envelopes(envelopes);
        Some(models)
    }

    /// Count a new generation of strip models.
    fn next_generation(&mut self, envelopes: &mut extent::FamilyEnvelopeCache) {
        self.counted = self.counted.wrapping_add(1);
        if self.counted == 0 {
            *envelopes = extent::FamilyEnvelopeCache::default();
        }
    }

    /// Let go of the envelopes of every build no view holds any more.
    fn keep_envelopes(&self, envelopes: &mut extent::FamilyEnvelopeCache) {
        envelopes.keep_generations(|generation| {
            self.views
                .values()
                .any(|cached| cached.generation == generation)
        });
    }
}

/// Apply quick-view presentation overrides after constructing the immutable
/// dataset projection. Family visibility remains the more specific gate, so
/// revealing a source never accidentally reveals a hidden family member.
///
/// With the reader's visibility known, each curve then takes its place in
/// the canvas `palette`'s cycle (see [`rank_palette_slots`]), and the colour
/// the view gives it in `colors`, when it gives one.
pub fn apply_waveform_visibility<A: AsRef<AnalysisResult<RetainedTrace>>>(
    models: &mut [StripModel],
    active_run: Option<&SimulationRun<A>>,
    overrides: &crate::session::VisibilityOverrides,
    colors: &HashMap<SourceWaveformPresentationKey, TraceColor>,
    hidden_family_traces: &HashSet<FamilyTraceVisibilityKey>,
    palette: &[egui::Color32],
) {
    let Some(run) = active_run else {
        return;
    };
    for model in models {
        let Some(analysis) = run.analyses.get(model.analysis_index).map(AsRef::as_ref) else {
            continue;
        };
        // The model holds the curves of the signals on the plot alone, so a
        // curve is drawn unless the reader hid its member of a family.
        let mut source_visible = Vec::with_capacity(model.traces.len());
        for trace in &mut model.traces {
            // Another run's curve is of a column of its own run.
            let shown = trace.overlay || analysis.waveforms.get(trace.waveform_index).is_some();
            source_visible.push(shown);
            let family_shown = trace
                .family_visibility_key
                .is_none_or(|key| !hidden_family_traces.contains(&key));
            trace.visible = shown && family_shown;
        }
        model.forget_trace_panes();
        let first_lane_slot =
            rank_palette_slots(model, analysis, &source_visible, overrides, colors, palette);
        for lane in &mut model.lane_traces {
            let key = SourceWaveformPresentationKey::new(
                model.analysis_key,
                lane.source_waveform_name.clone(),
            );
            // A net with no column is off the plot until the reader plots it.
            let dataset_default = lane
                .waveform_index
                .and_then(|index| analysis.waveforms.get(index))
                .is_some_and(|waveform| waveform.visible);
            lane.visible = overrides.get(&key).copied().unwrap_or(dataset_default);
        }
        rank_lane_hues(model, analysis, first_lane_slot, colors, palette);
    }
}

/// Give each curve of `models` the style and name the view gives its
/// signal in `looks`. A family member keeps its member's tag after the name.
pub fn apply_waveform_looks(
    models: &mut [StripModel],
    looks: &HashMap<SourceWaveformPresentationKey, crate::session::WaveformLook>,
) {
    if looks.is_empty() {
        return;
    }
    for model in models {
        for trace in &mut model.traces {
            give_look(trace, model.analysis_key, looks);
        }
    }
}

/// Give `trace`, a curve of the analysis `analysis`, the style and name the
/// view gives its signal in `looks`.
pub(crate) fn give_look(
    trace: &mut super::StripTrace,
    analysis: rspice_results::result_presentation::AnalysisPresentationKey,
    looks: &HashMap<SourceWaveformPresentationKey, crate::session::WaveformLook>,
) {
    if looks.is_empty() {
        return;
    }
    let Some(look) = looks.get(&SourceWaveformPresentationKey::new(
        analysis,
        trace.source_waveform_name.clone(),
    )) else {
        return;
    };
    trace.style = look.style;
    if let Some(name) = look.name.as_deref() {
        trace.name = match trace.name.strip_prefix(trace.base_name.as_str()) {
            Some(tag) if !tag.is_empty() => format!("{name}{tag}"),
            _ => name.to_owned(),
        };
    }
}

/// The colour a curve or real lane of `analysis` reading `signal` draws in:
/// the one the view gives it, else the one its run's column stores, else
/// `hue`, its palette place.
pub(crate) fn drawn_color(
    colors: &HashMap<SourceWaveformPresentationKey, TraceColor>,
    analysis: rspice_results::result_presentation::AnalysisPresentationKey,
    signal: &str,
    stored: &str,
    hue: egui::Color32,
) -> egui::Color32 {
    // A view that gives no colour asks for none: a strip ranks a hundred
    // thousand curves.
    (!colors.is_empty())
        .then(|| colors.get(&SourceWaveformPresentationKey::new(analysis, signal)))
        .flatten()
        .map_or_else(
            || crate::presentation::trace_color(stored, hue),
            |color| crate::presentation::chosen_trace_color(*color),
        )
}

/// Give the lanes of `model` hues from the palette's cycle in turn after the
/// curves the strip shows: each real lane, which is a curve in its unit's
/// pane, and then the logic and bus rows ([`StripModel::lane_hues`]).
///
/// A lane's hue was its place among the analysis' columns, so whether it
/// repeated a plotted curve's hue was chance: on the SAR review strip EOC
/// drew in exactly the green of B3's curve. Ranked after the shown curves,
/// no lane shares a hue with one until the curves and lanes together
/// outnumber the palette.
/// As with curves, the real lanes the dataset plots rank first and keep that
/// rank whatever the reader hides, then the ones the reader added; a column
/// that stores a colour keeps it, and a colour the view gives one wins.
pub(crate) fn rank_lane_hues(
    model: &mut StripModel,
    analysis: &AnalysisResult<RetainedTrace>,
    first_slot: usize,
    colors: &HashMap<SourceWaveformPresentationKey, TraceColor>,
    palette: &[egui::Color32],
) {
    use super::LaneTraceKind;
    if palette.is_empty() {
        return;
    }
    let column = |lane: &super::LaneTrace| {
        lane.waveform_index
            .and_then(|index| analysis.waveforms.get(index))
    };
    let dataset = |lane: &super::LaneTrace| column(lane).is_some_and(|waveform| waveform.visible);
    let real = |lane: &super::LaneTrace| lane.kind == LaneTraceKind::Real;
    let plotted = model
        .lane_traces
        .iter()
        .filter(|lane| real(lane) && dataset(lane))
        .count();
    let added = model
        .lane_traces
        .iter()
        .filter(|lane| real(lane) && !dataset(lane) && lane.visible)
        .count();
    let (mut plotted_rank, mut added_rank, mut spare_rank) = (0, plotted, plotted + added);
    let analysis_key = model.analysis_key;
    for lane in model.lane_traces.iter_mut().filter(|lane| real(lane)) {
        let counter = if dataset(lane) {
            &mut plotted_rank
        } else if lane.visible {
            &mut added_rank
        } else {
            &mut spare_rank
        };
        let slot = first_slot + *counter;
        *counter += 1;
        let stored = column(lane).map_or("", |waveform| waveform.color.as_str());
        lane.color = drawn_color(
            colors,
            analysis_key,
            &lane.source_waveform_name,
            stored,
            palette[slot % palette.len()],
        );
    }
    let rows_from = first_slot + plotted + added;
    model.lane_hues = (0..palette.len())
        .map(|k| palette[(rows_from + k) % palette.len()])
        .collect();
}

/// Give each curve of `model` its place in the palette's cycle, and the hue
/// of that place unless its waveform stores a colour of its own.
///
/// The curves the dataset plots rank first, in column order, and keep that
/// rank whatever the reader hides, so hiding one recolours none of the
/// others. A curve the reader adds comes after them, at the place its signal
/// took when they plotted it (see [`VisibilityOverrides::plot_place`]), as a
/// waveform viewer gives a newly plotted signal the next free colour: adding
/// one recolours none on the plot, and the curves on the strip take
/// distinct hues before any repeats one with a dash. One with no place of
/// its own takes the lowest place free, in column order. A real and an
/// imaginary part rank apart; a family's members share their source's
/// place; an overlay run's curve takes the place of the active run's curve
/// it is merged with, and a signal of another run drawn by itself the place
/// of the active run's curve of that signal, or, without one, a place after
/// them all. `source_visible` is each trace's source visibility
/// with the reader's overrides applied. Returns the first place after the
/// shown curves'.
///
/// [`VisibilityOverrides::plot_place`]: crate::session::VisibilityOverrides::plot_place
fn rank_palette_slots(
    model: &mut StripModel,
    analysis: &AnalysisResult<RetainedTrace>,
    source_visible: &[bool],
    ticks: &crate::session::VisibilityOverrides,
    colors: &HashMap<SourceWaveformPresentationKey, TraceColor>,
    palette: &[egui::Color32],
) -> usize {
    use super::TraceKind;
    if palette.is_empty() {
        return 0;
    }
    // A family's curve coloured by its step has a place too, for the colour
    // its signal takes once the strip draws several.
    let ranked = |trace: &super::StripTrace| {
        let by_step = trace
            .family_style
            .is_some_and(|style| style.color.is_some());
        (trace.palette_slot.is_some() || by_step) && !trace.overlay
    };
    // Each source once, in the order its first curve comes, found by its key:
    // a strip can draw a million curves, so none is found by searching the
    // others.
    let mut sources: Vec<RankedSource> = Vec::new();
    let mut source_at = HashMap::<(usize, TraceKind), usize>::new();
    let held = ticks.plot_places(model.analysis_key);
    for (trace, shown) in model.traces.iter().zip(source_visible) {
        if !ranked(trace) {
            continue;
        }
        let key = (trace.waveform_index, trace.kind);
        let dataset = analysis
            .waveforms
            .get(trace.waveform_index)
            .is_some_and(|waveform| waveform.visible);
        match source_at.entry(key) {
            std::collections::hash_map::Entry::Occupied(at) => {
                sources[*at.get()].shown |= *shown;
            }
            std::collections::hash_map::Entry::Vacant(at) => {
                at.insert(sources.len());
                sources.push(RankedSource {
                    key,
                    dataset,
                    shown: *shown,
                    place: held.get(trace.source_waveform_name.as_str()).copied(),
                });
            }
        }
    }
    // The curves the dataset plots keep the places they were counted to as
    // the model was built, the ones the reader took off the plot among them.
    let plotted = model.dataset_plotted;
    let mut slots = HashMap::<(usize, TraceKind), usize>::with_capacity(sources.len());
    let mut places = AddedPlaces::default();
    for source in &sources {
        if source.dataset
            && let Some(&rank) = model.dataset_ranks.get(&source.key)
        {
            slots.insert(source.key, rank);
        } else if source.shown
            && let Some(place) = places.take(source.place)
        {
            slots.insert(source.key, plotted + place);
        }
    }
    for source in sources.iter().filter(|source| source.shown) {
        slots
            .entry(source.key)
            .or_insert_with(|| plotted + places.lowest_free());
    }
    let end = plotted + places.end();
    let mut spare_rank = end;
    for source in &sources {
        slots.entry(source.key).or_insert_with(|| {
            spare_rank += 1;
            spare_rank - 1
        });
    }
    let mut merged = HashMap::new();
    let analysis_key = model.analysis_key;
    for trace in model.traces.iter_mut().filter(|trace| ranked(trace)) {
        let key = (trace.waveform_index, trace.kind);
        let Some(&slot) = slots.get(&key) else {
            continue;
        };
        let hue = palette[slot % palette.len()];
        let stored = analysis
            .waveforms
            .get(trace.waveform_index)
            .filter(|_| trace.kind != TraceKind::Imaginary)
            .map_or("", |waveform| waveform.color.as_str());
        trace.palette_slot = Some(slot);
        // An imaginary part keeps its own palette place, as it does against
        // a colour the run stores.
        trace.signal_color = if trace.kind == TraceKind::Imaginary {
            hue
        } else {
            drawn_color(
                colors,
                analysis_key,
                &trace.source_waveform_name,
                stored,
                hue,
            )
        };
        trace.color = trace.family_style.map_or(trace.signal_color, |style| {
            super::projection::family_color(style, trace.signal_color, palette)
        });
        merged.insert(
            (trace.source_waveform_name.clone(), trace.name.clone()),
            (slot, trace.signal_color, trace.color),
        );
    }
    for trace in model.traces.iter_mut().filter(|trace| trace.overlay) {
        if let Some(&(slot, signal_color, color)) =
            merged.get(&(trace.source_waveform_name.clone(), trace.name.clone()))
        {
            trace.palette_slot = Some(slot);
            trace.signal_color = signal_color;
            trace.color = color;
        }
    }
    end + rank_picked(model, end, colors, palette)
}

/// Give each signal of another run drawn by itself its ink: the active run's
/// curve of the signal has it, or the places from `first` on, one for each
/// signal of each run, which are counted.
fn rank_picked(
    model: &mut StripModel,
    first: usize,
    colors: &HashMap<SourceWaveformPresentationKey, TraceColor>,
    palette: &[egui::Color32],
) -> usize {
    if model.traces.iter().all(|trace| trace.picked.is_none()) {
        return 0;
    }
    let (own, others): (Vec<_>, Vec<_>) = model.traces.iter_mut().partition(|t| !t.overlay);
    let own: HashMap<_, _> = own
        .iter()
        .map(|trace| {
            let signal = (trace.source_waveform_name.as_str(), trace.kind);
            (signal, (trace.palette_slot, trace.signal_color))
        })
        .collect();
    let mut alone = HashMap::new();
    for trace in others {
        let Some(picked) = trace.picked.clone() else {
            continue;
        };
        let signal = (trace.source_waveform_name.as_str(), trace.kind);
        let (slot, ink) = own.get(&signal).copied().unwrap_or_else(|| {
            let place = first + alone.len();
            let slot = *alone
                .entry((picked.key.clone(), trace.kind))
                .or_insert(place);
            let hue = palette[slot % palette.len()];
            let name = picked.key.source_name();
            let ink = drawn_color(colors, picked.key.analysis(), name, "", hue);
            (Some(slot), ink)
        });
        trace.palette_slot = slot;
        trace.signal_color = ink;
        trace.color = trace.family_style.map_or(ink, |style| {
            super::projection::family_color(style, ink, palette)
        });
    }
    alone.len()
}

/// A signal's curves on a strip as their palette place is decided: whether
/// the dataset plots them, whether the reader shows them, and the place the
/// signal holds since the reader plotted it.
struct RankedSource {
    key: (usize, super::TraceKind),
    dataset: bool,
    shown: bool,
    place: Option<usize>,
}

/// The places among a strip's added curves given out so far: the place each
/// signal holds first, then the lowest free to the curves with none.
#[derive(Default)]
pub(crate) struct AddedPlaces {
    taken: HashSet<usize>,
    lowest: usize,
}

impl AddedPlaces {
    /// `place`, unless no place was asked for or a curve before took it.
    pub(crate) fn take(&mut self, place: Option<usize>) -> Option<usize> {
        place.filter(|place| self.taken.insert(*place))
    }

    pub(crate) fn lowest_free(&mut self) -> usize {
        while self.taken.contains(&self.lowest) {
            self.lowest += 1;
        }
        self.taken.insert(self.lowest);
        self.lowest
    }

    /// The first place after every one given out.
    pub(crate) fn end(&self) -> usize {
        self.taken.iter().max().map_or(0, |last| last + 1)
    }
}
