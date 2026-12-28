//! Exact active/overlay source projection into unit-aware waveform strips.

use super::logic::EventLanes;
use super::{
    AnalysisPresentationKey, FamilyTraceStyle, FamilyTraceVisibilityKey, LaneTrace, LaneTraceKind,
    SharedWaveformValues, StripModel, StripTrace, SweepShape, TraceKind, XScale,
    analysis_default_unit, run_mixed_key, stable_hash,
};
use crate::derived::DerivedSeries;
use crate::waveform::waveform_color;

mod strip_projection;
use rspice_results::analysis_payload::AnalysisResultPayload;
use rspice_results::analysis_result::AnalysisResult;
use rspice_results::analysis_type::AnalysisType;
use rspice_results::counterpart::counterpart;
use rspice_results::display_preferences::ComplexNumberDisplay;
use rspice_results::executed_deck::ExecutedDeckArchive;
use rspice_results::family_projection::{
    FamilyRenderGroup, FamilyRenderPlan, SourceSampleSelection,
};
use rspice_results::result_presentation::SourceWaveformPresentationKey;
use rspice_results::run::SimulationRun;
use rspice_results::waveform::RetainedTrace;
use rspice_ui_kit::tokens::Tokens;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
pub(crate) use strip_projection::projection_menu;
pub use strip_projection::{
    ComplexSource, StripProjection, drawn_projection, project_strips, set_projection,
};

mod member_family;
pub(crate) use member_family::member_value;
pub use member_family::{FamilyMembers, family_of, member_title};
mod retick;
pub use retick::{Retick, retick};
#[cfg(test)]
mod retick_tests;
#[cfg(test)]
mod ticked_tests;

/// The rows `selection` draws of a series, both columns of it, kept under
/// `key`. A stored column is read off the frame; the rows are drawn once it
/// has arrived.
fn selected_series_pair(
    derived: &mut DerivedSeries,
    key: u64,
    (x, y): (&SharedWaveformValues, &SharedWaveformValues),
    selection: &SourceSampleSelection,
) -> Option<(SharedWaveformValues, SharedWaveformValues)> {
    let rows = &selection.source_indices;
    let y = selected_values(derived, key, (x, y), rows);
    let x = derived.rows_or(stable_hash(&("selected-x", key)), x, rows);
    Some((x?, y?))
}

/// The values at `rows` of the series `y` against `x`, kept under `key`, as
/// [`selected_series_pair`] keeps them.
fn selected_values(
    derived: &mut DerivedSeries,
    key: u64,
    (x, y): (&SharedWaveformValues, &SharedWaveformValues),
    rows: &[usize],
) -> Option<SharedWaveformValues> {
    if x.len() != y.len() || rows.last().is_some_and(|row| *row >= x.len()) {
        return None;
    }
    derived.rows_or(stable_hash(&("selected-y", key)), y, rows)
}

struct FamilyProjection<'a> {
    group: Option<&'a FamilyRenderGroup>,
    x: SharedWaveformValues,
    y: SharedWaveformValues,
}

/// The series a column draws: one, or one for each member of the family
/// `selection` slices it into. `key` names the column and the selection.
fn projected_family_series<'a>(
    derived: &mut DerivedSeries,
    key: u64,
    (x, y): (&SharedWaveformValues, &SharedWaveformValues),
    selection: Option<&'a SourceSampleSelection>,
) -> Vec<FamilyProjection<'a>> {
    let Some(selection) = selection else {
        return vec![FamilyProjection {
            group: None,
            x: x.clone(),
            y: y.clone(),
        }];
    };
    let groups = selection
        .family_render_plan()
        .map(|plan| plan.groups())
        .filter(|groups| !groups.is_empty());
    if let Some(groups) = groups {
        return groups
            .iter()
            .filter_map(|group| {
                let key = stable_hash(&(key, group.stable_key));
                selected_values(derived, key, (x, y), &group.source_indices).and_then(|y| {
                    (group.x_values.len() == y.len()).then(|| FamilyProjection {
                        group: Some(group),
                        x: SharedWaveformValues::from(group.x_values.clone()),
                        y,
                    })
                })
            })
            .collect();
    }
    selected_series_pair(derived, key, (x, y), selection)
        .map(|(x, y)| vec![FamilyProjection { group: None, x, y }])
        .unwrap_or_default()
}

/// The colour a family's policy gives one of its curves: the theme's trace
/// hue in its category's place, in order, so the one palette that colours
/// every other curve colours a family's members too, colour-safe and light
/// themes included. `fallback`, the signal's own colour, when the policy
/// colours by no dimension.
pub fn family_color(
    style: FamilyTraceStyle,
    fallback: egui::Color32,
    traces: &[egui::Color32],
) -> egui::Color32 {
    match style.color {
        Some(color) if !traces.is_empty() => traces[color.ordinal % traces.len()],
        _ => fallback,
    }
}

/// What one DC-sweep analysis actually swept, named and given its unit.
///
/// Read out of the deck the run executed rather than out of the workspace's
/// current authoring, for the reason every other frozen-run reading is: a
/// sheet over a completed run has to describe that run. `None` whenever the
/// evidence does not settle it — a run whose decks were not retained, or one
/// with several sweeps whose points do not line up with its analyses — and
/// the analysis default stands.
fn swept_source_axis<A: AsRef<AnalysisResult<RetainedTrace>>>(
    executed_decks: &ExecutedDeckArchive,
    run: &SimulationRun<A>,
    analysis_index: usize,
) -> Option<(String, String)> {
    let source = if let Some(rspice_results::analysis_payload::AnalysisResultPayload::DcSweep {
        evidence,
    }) = &run.analyses.get(analysis_index)?.as_ref().result_payload
    {
        evidence.source.clone()
    } else {
        let deck = executed_decks.get(run.id)?;
        deck.points
            .get(analysis_index)
            .and_then(|point| dc_card_source(&point.deck))
            .or_else(|| {
                let sources: std::collections::BTreeSet<String> = deck
                    .points
                    .iter()
                    .filter_map(|point| dc_card_source(&point.deck))
                    .collect();
                (sources.len() == 1)
                    .then(|| sources.into_iter().next())
                    .flatten()
            })?
    };
    // SPICE names a source by what it is: the leading letter is the element
    // type, so it is also the quantity being swept. TEMP is the circuit
    // temperature, which a deck states in degrees Celsius. Anything else is
    // a swept parameter, which has no unit the sheet is entitled to invent.
    let unit = if source.eq_ignore_ascii_case("temp") {
        "\u{b0}C"
    } else {
        match source
            .chars()
            .next()
            .map(|first| first.to_ascii_uppercase())
        {
            Some('V') => "V",
            Some('I') => "A",
            _ => "",
        }
    };
    Some((source, unit.to_owned()))
}

/// The source named by the first `.dc` card of a deck.
fn dc_card_source(deck: &str) -> Option<String> {
    deck.lines().find_map(|line| {
        let mut tokens = line.split_whitespace();
        tokens
            .next()
            .filter(|first| first.eq_ignore_ascii_case(".dc"))?;
        tokens.next().map(str::to_owned)
    })
}

struct ProjectionContext<'a> {
    analysis_key: AnalysisPresentationKey,
    /// The theme's trace hues, which a family's members are coloured from.
    traces: &'a [egui::Color32],
    run_id: u64,
    selection_key: u64,
    sample_selection: Option<&'a SourceSampleSelection>,
    hidden_family_traces: &'a HashSet<FamilyTraceVisibilityKey>,
    phase_continuous: bool,
}

struct TraceSource<'a> {
    waveform_index: usize,
    source_waveform_name: &'a str,
    base_name: &'a str,
    source_unit: Option<&'a str>,
    signal_color: egui::Color32,
    palette_slot: Option<usize>,
    kind: TraceKind,
    source_x: &'a SharedWaveformValues,
    source_y: &'a SharedWaveformValues,
    visible: bool,
}

fn append_projected_traces(
    traces: &mut Vec<StripTrace>,
    derived: &mut DerivedSeries,
    context: &ProjectionContext<'_>,
    source: TraceSource<'_>,
) {
    let &ProjectionContext {
        analysis_key,
        run_id,
        selection_key,
        sample_selection,
        phase_continuous,
        ..
    } = context;
    let selected = stable_hash(&(analysis_key, source.source_waveform_name, selection_key));
    for projection in projected_family_series(
        derived,
        selected,
        (source.source_x, source.source_y),
        sample_selection,
    ) {
        let presentation_key = projection.group.map_or(0, |group| group.stable_key);
        let derived_key =
            stable_hash(&(analysis_key, source.source_waveform_name, source.kind as u8))
                ^ selection_key
                ^ presentation_key.rotate_left(23);
        let y = match source.kind {
            TraceKind::MagnitudeDb => derived.db(derived_key, &projection.y),
            TraceKind::NoiseDensity => derived.noise_density_nv(derived_key, &projection.y),
            TraceKind::PhaseDeg => {
                displayed_phase_series(derived, derived_key, &projection.y, phase_continuous)
            }
            _ => projection.y,
        };
        let shape = curve_shape(
            derived,
            shape_key(
                analysis_key,
                source.source_waveform_name,
                source.kind,
                presentation_key,
                run_id,
                false,
            ),
            &projection.x,
            SharedWaveformValues::ptr_eq(&projection.x, source.source_x),
        );
        traces.push(projected_trace(
            context,
            &source,
            projection.group,
            (projection.x, y),
            shape,
        ));
    }
}

/// One curve of `source` as a strip draws it: of the family member `group`
/// when it is one, over the X and Y series `(x, y)`, with the shape of `x`.
fn projected_trace(
    context: &ProjectionContext<'_>,
    source: &TraceSource<'_>,
    group: Option<&FamilyRenderGroup>,
    (x, y): (SharedWaveformValues, SharedWaveformValues),
    shape: Arc<SweepShape>,
) -> StripTrace {
    let &TraceSource {
        waveform_index,
        source_waveform_name,
        base_name,
        source_unit,
        signal_color,
        palette_slot,
        kind,
        visible,
        ..
    } = source;
    let family_style = group.map(|group| group.style);
    let family_visibility_key = group.map(|group| {
        FamilyTraceVisibilityKey::new(
            context.analysis_key,
            group.stable_key,
            source_waveform_name,
            kind,
        )
    });
    let name = group.map_or_else(
        || base_name.to_owned(),
        |group| format!("{base_name} · {}", group.label),
    );
    StripTrace {
        waveform_index,
        source_waveform_name: source_waveform_name.to_owned(),
        base_name: base_name.to_owned(),
        name,
        unit: source_unit.map(str::to_owned),
        signal_color,
        color: family_style.map_or(signal_color, |style| {
            family_color(style, signal_color, context.traces)
        }),
        palette_slot: palette_slot
            .filter(|_| family_style.is_none_or(|style| style.color.is_none())),
        x,
        y,
        shape,
        kind,
        visible: visible
            && family_visibility_key.is_none_or(|key| !context.hidden_family_traces.contains(&key)),
        run_id: context.run_id,
        overlay: false,
        presentation_key: group.map_or(0, |group| group.stable_key),
        family_group_ordinal: group.map(|group| group.ordinal),
        family_style,
        family_visibility_key,
        style: Default::default(),
    }
}

/// The fewest curves a thread of [`column_traces`] is given: one is made
/// in a few hundred nanoseconds, so fewer are made sooner by the caller
/// than a thread starts.
const THREAD_SHARE: usize = 4096;

/// The curves of the `columns` of `analysis`, in their order, each drawn as
/// one curve of its own with no place in the palette yet, as
/// [`append_column_trace`] draws it with no sample selection. A tick of a
/// hundred thousand signals makes as many curves: the curves of plain
/// values are made on the machine's threads, each axis they share
/// classified once, here.
fn column_traces(
    derived: &mut DerivedSeries,
    context: &ProjectionContext<'_>,
    analysis: &AnalysisResult<RetainedTrace>,
    columns: &[usize],
    ac: AcDisplay,
) -> Vec<StripTrace> {
    let kinds: Vec<TraceKind> = columns
        .iter()
        .map(|&column| column_kind(analysis, &analysis.waveforms[column], ac))
        .collect();
    if context.sample_selection.is_some() || kinds.iter().any(|&kind| kind != TraceKind::Value) {
        // A family member, or a series derived from the column, is made by
        // the projection.
        let mut traces = Vec::with_capacity(columns.len());
        for (&column, kind) in columns.iter().zip(kinds) {
            append_column_trace(
                &mut traces,
                derived,
                context,
                analysis,
                (column, kind),
                (egui::Color32::TRANSPARENT, None),
            );
        }
        return traces;
    }
    let empty = Arc::new(SweepShape::of(&[]));
    let mut before: Option<(&SharedWaveformValues, Arc<SweepShape>)> = None;
    let shapes: Vec<Arc<SweepShape>> = columns
        .iter()
        .map(|&column| {
            let x = &analysis.waveforms[column].x;
            if let Some((axis, shape)) = &before
                && SharedWaveformValues::ptr_eq(axis, x)
            {
                return Arc::clone(shape);
            }
            let shape = derived
                .axis_shape(x, true)
                .unwrap_or_else(|| Arc::clone(&empty));
            before = Some((x, Arc::clone(&shape)));
            shape
        })
        .collect();
    let one = |(&column, shape): (&usize, &Arc<SweepShape>)| {
        let waveform = &analysis.waveforms[column];
        let base_name = rspice_results::harmonic_spectrum::distortion_curve_name(
            analysis.analysis_type,
            &waveform.name,
        );
        let unit = analysis.display_unit(waveform);
        let source = TraceSource {
            waveform_index: column,
            source_waveform_name: &waveform.name,
            base_name: &base_name,
            source_unit: unit.as_deref(),
            signal_color: egui::Color32::TRANSPARENT,
            palette_slot: None,
            kind: TraceKind::Value,
            source_x: &waveform.x,
            source_y: &waveform.y,
            visible: true,
        };
        let series = (waveform.x.clone(), waveform.y.clone());
        projected_trace(context, &source, None, series, Arc::clone(shape))
    };
    let threads = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let share = columns.len().div_ceil(threads).max(THREAD_SHARE);
    if columns.len() <= share {
        return columns.iter().zip(&shapes).map(one).collect();
    }
    std::thread::scope(|scope| {
        let shares: Vec<_> = columns
            .chunks(share)
            .zip(shapes.chunks(share))
            .map(|(columns, shapes)| {
                let spawned = std::thread::Builder::new()
                    .name("strip curves".to_owned())
                    .spawn_scoped(scope, move || {
                        columns.iter().zip(shapes).map(one).collect::<Vec<_>>()
                    });
                // A share no thread could take is made here.
                spawned.map_err(|_| columns.iter().zip(shapes).map(one).collect::<Vec<_>>())
            })
            .collect();
        let mut traces = Vec::with_capacity(columns.len());
        for share in shares {
            traces.extend(match share {
                Ok(thread) => thread
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                Err(made) => made,
            });
        }
        traces
    })
}

/// The form a column of `analysis` is drawn in, its complex parts aside.
fn column_kind(
    analysis: &AnalysisResult<RetainedTrace>,
    waveform: &RetainedTrace,
    ac: AcDisplay,
) -> TraceKind {
    let is_phase = waveform.name.starts_with("phase(");
    let is_mag = waveform.name.starts_with('|');
    let is_time_complex_phase = || {
        analysis.analysis_type.is_time_domain()
            && is_phase
            && analysis.waveforms.iter().any(|candidate| {
                candidate.complex.as_ref().is_some_and(|complex| {
                    waveform.name == format!("phase({})", complex.source_name)
                })
            })
    };
    let unit = analysis.display_unit(waveform);
    let density = matches!(
        unit.as_deref(),
        None | Some("A²/Hz" | "A^2/Hz" | "V²/Hz" | "V^2/Hz" | "s²/Hz" | "s^2/Hz")
    );
    if unit.as_deref().is_some_and(|u| u.starts_with("dB")) {
        // Already transformed. Neither a magnitude-like alias nor a
        // noise analysis licenses another conversion.
        TraceKind::Value
    } else if ((analysis.analysis_type.uses_complex_bode_projection()
        || analysis.analysis_type == AnalysisType::Qpnoise)
        && is_phase)
        || is_time_complex_phase()
    {
        // Drawn in degrees; the pane shows the reader's angle unit.
        TraceKind::PhaseDeg
    } else if analysis.analysis_type.uses_complex_bode_projection()
        && is_mag
        && !ac.linear_magnitude
    {
        TraceKind::MagnitudeDb
    } else if density
        && matches!(
            analysis.analysis_type,
            AnalysisType::Noise | AnalysisType::Hbnoise | AnalysisType::Pnoise
        )
    {
        // A periodic noise run referred to the carrier's phase keeps
        // decibels, read as they are.
        // Voltage and current PSDs share the square-root projection;
        // the retained unit selects nV/√Hz or nA/√Hz.
        TraceKind::NoiseDensity
    } else {
        TraceKind::Value
    }
}

/// Project column `waveform_index` of `analysis`, drawn as `kind`, onto
/// `traces`, in `color` at `palette_slot` until the strip ranks it.
fn append_column_trace(
    traces: &mut Vec<StripTrace>,
    derived: &mut DerivedSeries,
    projection: &ProjectionContext<'_>,
    analysis: &AnalysisResult<RetainedTrace>,
    (waveform_index, kind): (usize, TraceKind),
    (color, palette_slot): (egui::Color32, Option<usize>),
) {
    let waveform = &analysis.waveforms[waveform_index];
    append_projected_traces(
        traces,
        derived,
        projection,
        TraceSource {
            waveform_index,
            source_waveform_name: &waveform.name,
            base_name: &rspice_results::harmonic_spectrum::distortion_curve_name(
                analysis.analysis_type,
                &waveform.name,
            ),
            source_unit: analysis.display_unit(waveform).as_deref(),
            signal_color: color,
            palette_slot,
            kind,
            source_x: &waveform.x,
            source_y: &waveform.y,
            visible: true,
        },
    );
}

/// How AC results are drawn: the reader's choice, applied to every pane.
/// The default is decibels over a decade frequency axis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct AcDisplay {
    /// Magnitude as the retained linear quantity rather than in decibels.
    pub linear_magnitude: bool,
    /// AC and noise frequency on a linear rather than a decade axis.
    pub linear_frequency: bool,
}

/// Local projection choices; source selection and evidence status remain host-owned.
#[derive(Clone, Copy)]
pub struct ProjectionOptions<'a> {
    pub phase_continuous: bool,
    pub complex_display: ComplexNumberDisplay,
    pub ac: AcDisplay,
    pub selection: Option<&'a SourceSampleSelection>,
    pub hidden_family_traces: &'a HashSet<FamilyTraceVisibilityKey>,
    /// The reader's ticks: a signal named here is on the plot or off it
    /// whatever the dataset chose; one not named is where its dataset put it.
    /// A strip model holds the curves of the signals on the plot and no
    /// others: the data browser is the catalogue of every signal.
    pub waveform_visibility: &'a HashMap<SourceWaveformPresentationKey, bool>,
    /// Where an analysis's signals are found by name. With it, a projection
    /// reads the columns the dataset plots and the ones the reader ticked;
    /// without it, it walks every column.
    pub signals: Option<SignalLookup<'a>>,
}

/// The retained analyses' signal indices, and the revision of the retained
/// runs they index.
#[derive(Clone, Copy)]
pub struct SignalLookup<'a> {
    pub indices: &'a crate::signal_index::SignalIndices,
    pub revision: &'a rspice_vocabulary::source_revision::SourceRevision,
}

/// Build strip models for every plottable analysis of the active run.
/// `phase_continuous` swaps phase traces to their unwrapped series.
///
/// This is the raw dataset projection: `visible` carries only the retained
/// data flag, so `x_range` is left unresolved. Callers pair this with
/// their visibility overrides and then resolve the visible X ranges.
pub fn build_models<A: AsRef<AnalysisResult<RetainedTrace>>, R: AsRef<SimulationRun<A>>>(
    display_runs: &[&R],
    executed_decks: &ExecutedDeckArchive,
    derived: &mut DerivedSeries,
    tokens: &Tokens,
    options: ProjectionOptions<'_>,
    mut incomplete_reason: impl FnMut(usize) -> Option<&'static str>,
) -> Vec<StripModel> {
    let ProjectionOptions {
        phase_continuous,
        complex_display,
        ac,
        selection,
        hidden_family_traces,
        waveform_visibility,
        signals,
    } = options;
    let frequency_scale = if ac.linear_frequency {
        XScale::Linear
    } else {
        XScale::Log10
    };
    let Some((&run, overlay_runs)) = display_runs.split_first() else {
        return Vec::new();
    };
    let run = run.as_ref();
    let mut models = Vec::new();
    let families = member_family::member_families(&run.analyses);

    for (analysis_index, analysis) in run.analyses.iter().map(AsRef::as_ref).enumerate() {
        let analysis_key = AnalysisPresentationKey::new(run.dataset_id, analysis);
        if analysis.waveforms.is_empty() {
            continue;
        }
        let family = match families.get(&analysis_index) {
            Some(member_family::FamilyRole::Member) => continue,
            Some(member_family::FamilyRole::Host(members)) => Some(members),
            None => None,
        };
        let displays_cartesian_complex = (analysis.analysis_type == AnalysisType::Qpnoise
            || analysis.analysis_type.uses_complex_bode_projection()
            || analysis.analysis_type.is_time_domain())
            && complex_display == ComplexNumberDisplay::RealImaginary
            && analysis
                .waveforms
                .iter()
                .any(|waveform| waveform.complex.is_some());
        let sample_selection = selection.filter(|selection| {
            selection.dataset_id == run.dataset_id && selection.analysis_sequence == analysis.id
        });
        let (mut x_scale, mut x_dimension_key, mut x_label, mut x_unit) =
            match analysis.analysis_type {
                AnalysisType::Qpac => (XScale::Linear, "qpac-probe-offset", "Probe offset", "Hz"),
                AnalysisType::Qpsp => (frequency_scale, "qpsp-offset", "Offset", "Hz"),
                AnalysisType::Qpnoise => (
                    XScale::Linear,
                    "qpnoise-output-frequency",
                    "Output frequency",
                    "Hz",
                ),
                AnalysisType::Qpxf => (
                    XScale::Linear,
                    "qpxf-output-frequency",
                    "Output frequency",
                    "Hz",
                ),
                kind if kind.is_frequency_sweep() => (frequency_scale, "frequency", "f", "Hz"),
                AnalysisType::Noise | AnalysisType::Pnoise | AnalysisType::Hbnoise => {
                    (frequency_scale, "frequency", "f", "Hz")
                }
                kind if kind.is_time_domain() => (XScale::Linear, "time", "t", "s"),
                AnalysisType::DcSweep => (XScale::Linear, "dc-sweep", "x", "V"),
                _ => (XScale::Linear, "x", "x", ""),
            };
        // Cartesian complex parts and a linear magnitude carry the source
        // quantity, not the magnitude projection's decibels, so those cases
        // override the analysis default.
        let y_unit = if displays_cartesian_complex
            || (ac.linear_magnitude && analysis.analysis_type.uses_complex_bode_projection())
        {
            ""
        } else {
            analysis_default_unit(analysis.analysis_type)
        };
        // Exact retained DC evidence names the swept source. Historical
        // results can still use their frozen executed deck when available.
        let swept_source = (analysis.analysis_type == AnalysisType::DcSweep)
            .then(|| swept_source_axis(executed_decks, run, analysis_index))
            .flatten();
        if let Some((source, unit)) = swept_source.as_ref() {
            x_label = source;
            x_unit = unit;
        }
        // Imported coordinates are source data. A generic DC analysis does
        // not make an imported current or temperature sweep a voltage.
        if let Some(coordinate) = analysis.imported_coordinate() {
            x_label = &coordinate.name;
            x_unit = coordinate.unit.as_deref().unwrap_or("");
        }
        // An AC or noise swept over a variable at one frequency reads against
        // the swept values, on the scale their spacing stepped by.
        if let Some(AnalysisResultPayload::SweptVariable { logarithmic, .. }) =
            &analysis.result_payload
            && let Some((label, unit)) = analysis.swept_variable_axis()
        {
            x_scale = if *logarithmic {
                XScale::Log10
            } else {
                XScale::Linear
            };
            x_dimension_key = "swept-variable";
            x_label = label;
            x_unit = unit;
        }
        if let Some(axis) = sample_selection
            .and_then(SourceSampleSelection::family_render_plan)
            .map(FamilyRenderPlan::x_axis)
        {
            // Family policies currently persist no logarithmic scale. Exact
            // manifest coordinates therefore use the only truthful default.
            x_scale = XScale::Linear;
            x_dimension_key = &axis.dimension_key;
            x_label = &axis.label;
            x_unit = &axis.unit;
        }

        let mut traces = Vec::new();
        let strip_misses = derived.misses();
        let event_lanes = event_lanes_of(derived, analysis_key, analysis);
        let mut lane_traces = Vec::new();
        // A trace's place in the palette's cycle is its rank among the curves
        // the dataset plots, and then among the ones a reader may add, never
        // its column number: two plotted curves eight columns apart took one
        // hue and one marker. Ranking by the dataset's own visibility, not
        // the reader's, means hiding a curve recolours none of the others.
        let index = signals.and_then(|lookup| {
            lookup
                .indices
                .index(lookup.revision, analysis_key, analysis)
        });
        let dataset_plotted = index.as_ref().map_or_else(
            || {
                analysis
                    .waveforms
                    .iter()
                    .filter(|waveform| waveform.visible)
                    .count()
            },
            |index| index.plotted().len(),
        );
        let mut plotted_rank = 0;
        let mut added_rank = 0;
        // The colours given so far: no two curves of an analysis share one.
        let mut given: Vec<egui::Color32> = Vec::new();
        let selection_key = sample_selection
            .map(SourceSampleSelection::fingerprint)
            .unwrap_or_default()
            .rotate_left(17);
        let projection = ProjectionContext {
            analysis_key,
            traces: &tokens.color.traces,
            run_id: run.id,
            selection_key,
            sample_selection,
            hidden_family_traces,
            phase_continuous,
        };
        // The reader's ticks of this analysis, by name. A signal they do not
        // name is on the plot when its dataset plots it.
        let ticks: HashMap<&str, bool> = waveform_visibility
            .iter()
            .filter(|(key, _)| key.analysis() == analysis_key)
            .map(|(key, shown)| (key.source_name(), *shown))
            .collect();
        // Each curve the dataset plots keeps its place in the palette's cycle
        // whatever the reader takes off the plot: the places of the curves it
        // plots, counted in column order whether shown or not.
        let mut dataset_rank = 0;
        let mut dataset_ranks = HashMap::new();
        // The columns to project. A column neither the dataset nor the reader
        // plots adds nothing, so with the analysis indexed only the plotted
        // and the ticked are read: after a million-device run, a tick is not
        // a walk of a million columns. An analysis of event lanes or STB
        // reads every column to sort them.
        let indexed = index.is_some();
        let columns: Box<dyn Iterator<Item = usize>> = match index
            .filter(|_| event_lanes.is_none() && analysis.analysis_type != AnalysisType::Stb)
        {
            Some(index) => {
                let mut columns = index.plotted().to_vec();
                for name in ticks.keys() {
                    columns.extend(index.columns_named(analysis, name));
                }
                columns.sort_unstable();
                columns.dedup();
                Box::new(columns.into_iter())
            }
            None => Box::new(0..analysis.waveforms.len()),
        };
        for waveform_index in columns {
            let waveform = &analysis.waveforms[waveform_index];
            // STB's optional complex contour feeds the dedicated Nyquist
            // viewer. Its Bode sheet is the retained loop-gain pair only;
            // presenting the contour's linear magnitude beside an already-dB
            // loop gain would mix two different projections and units.
            if analysis.analysis_type == AnalysisType::Stb
                && !rspice_results::bode::retained::is_stb_bode_trace(&waveform.name)
            {
                continue;
            }
            if let Some(lane) = event_lanes.as_deref().and_then(|lanes| {
                let color = waveform_color(waveform, waveform_index, tokens);
                lane_trace(lanes, waveform, waveform_index, color)
            }) {
                lane_traces.push(lane);
                continue;
            }
            let shown = if ticks.is_empty() {
                waveform.visible
            } else {
                ticks
                    .get(waveform.name.as_str())
                    .copied()
                    .unwrap_or(waveform.visible)
            };
            if !shown && !waveform.visible {
                continue;
            }
            let slot = if waveform.visible {
                plotted_rank += 1;
                plotted_rank - 1
            } else {
                added_rank += 1;
                dataset_plotted + added_rank - 1
            };
            // A colour the run gave an earlier curve gives way to this one's
            // place in the palette: curves sharing a strip, or an axis, are
            // told apart by colour first.
            let mut color = waveform_color(waveform, slot, tokens);
            if given.contains(&color) {
                color = tokens.color.traces[slot % tokens.color.traces.len()];
            }
            given.push(color);
            // Every trace has its place in the cycle, whoever chose its
            // colour, so its curve and its legend swatch agree.
            let palette_slot = Some(slot);
            let is_phase = waveform.name.starts_with("phase(");
            if displays_cartesian_complex {
                if let Some(complex) = &waveform.complex {
                    if waveform.visible {
                        dataset_ranks.insert((waveform_index, TraceKind::Real), dataset_rank);
                        dataset_ranks
                            .insert((waveform_index, TraceKind::Imaginary), dataset_rank + 1);
                        dataset_rank += 2;
                    }
                    if !shown {
                        continue;
                    }
                    for (kind, name, signal_color, slot, y) in [
                        (
                            TraceKind::Real,
                            format!("re({})", complex.source_name),
                            color,
                            palette_slot,
                            &complex.real,
                        ),
                        (
                            TraceKind::Imaginary,
                            format!("im({})", complex.source_name),
                            tokens.color.traces[(slot + 1) % tokens.color.traces.len()],
                            Some(slot + 1),
                            &complex.imag,
                        ),
                    ] {
                        append_projected_traces(
                            &mut traces,
                            derived,
                            &projection,
                            TraceSource {
                                waveform_index,
                                source_waveform_name: &waveform.name,
                                base_name: &name,
                                source_unit: analysis.display_unit(waveform).as_deref(),
                                signal_color,
                                palette_slot: slot,
                                kind,
                                source_x: &waveform.x,
                                source_y: y,
                                visible: shown,
                            },
                        );
                    }
                    continue;
                }
                if is_phase
                    && analysis.waveforms.iter().any(|candidate| {
                        candidate.complex.as_ref().is_some_and(|complex| {
                            waveform.name == format!("phase({})", complex.source_name)
                        })
                    })
                {
                    continue;
                }
            }
            let kind = column_kind(analysis, waveform, ac);
            if waveform.visible {
                dataset_ranks.insert((waveform_index, kind), dataset_rank);
                dataset_rank += 1;
            }
            if !shown {
                continue;
            }
            append_column_trace(
                &mut traces,
                derived,
                &projection,
                analysis,
                (waveform_index, kind),
                (color, palette_slot),
            );
        }
        // A selection slices one analysis's own rows; with one in force the
        // host is drawn as that analysis alone.
        let family = family.filter(|_| sample_selection.is_none());
        if let Some(members) = family {
            traces =
                member_family::member_traces(traces, members, &run.analyses, derived, &projection);
        }
        let signal_trace_count = traces.len();
        // An overlay run is compared member for member: each member's curve
        // against the overlay run's own solve of that member, as ViVA and
        // ADS overlay a swept dataset's every subtrace.
        let overlay_signals = traces[..signal_trace_count]
            .iter()
            .map(|trace| {
                let source = family
                    .zip(trace.family_group_ordinal)
                    .and_then(|(members, ordinal)| members.members.get(ordinal))
                    .map_or(analysis_index, |member| member.analysis);
                (
                    source,
                    trace.source_waveform_name.clone(),
                    trace.base_name.clone(),
                    trace.name.clone(),
                    trace.unit.clone(),
                    trace.signal_color,
                    trace.color,
                    trace.palette_slot,
                    trace.kind,
                    trace.visible,
                    trace.presentation_key,
                    trace.family_group_ordinal,
                    trace.family_style,
                )
            })
            .collect::<Vec<_>>();

        // Overlay runs: read each analysis's counterpart and merge
        // traces by signal name. Signal owns hue —
        // overlay traces reuse the active trace's color and visibility —
        // run owns weight (applied at draw time).
        let mut overlaid_run_count = 0usize;
        let mut rejected_overlay_count = 0usize;
        for overlay_run in overlay_runs {
            let overlay_run = (*overlay_run).as_ref();
            // The overlay run's counterpart of each analysis a curve reads:
            // the host's, and with a family every member's. A member the
            // overlay run did not solve draws no overlay curve.
            let mut counterparts: Vec<(usize, Option<&AnalysisResult<RetainedTrace>>)> = Vec::new();
            let mut counterpart = |source: usize| match counterparts
                .iter()
                .find(|(analysis, _)| *analysis == source)
            {
                Some(&(_, found)) => found,
                None => {
                    let found = run
                        .analyses
                        .get(source)
                        .and_then(|own| counterpart(run, own.as_ref(), overlay_run).ok())
                        .map(AsRef::as_ref);
                    counterparts.push((source, found));
                    found
                }
            };
            let Some(overlay_analysis) = counterpart(analysis_index).or_else(|| {
                overlay_signals
                    .iter()
                    .find_map(|signal| counterpart(signal.0))
            }) else {
                continue;
            };
            let coordinates_differ =
                |own: &AnalysisResult<RetainedTrace>, overlay: &AnalysisResult<RetainedTrace>| {
                    (own.imported_coordinate().is_some() || overlay.imported_coordinate().is_some())
                        && own.waveform_coordinate_unit() != overlay.waveform_coordinate_unit()
                };
            if overlay_signals.iter().any(|signal| {
                counterpart(signal.0).is_some_and(|overlay| {
                    run.analyses
                        .get(signal.0)
                        .is_some_and(|own| coordinates_differ(own.as_ref(), overlay))
                })
            }) {
                rejected_overlay_count += 1;
                continue;
            }

            let overlay_family_plan = match sample_selection
                .map(|selection| {
                    selection.overlay_render_plan(
                        overlay_analysis.analysis_type,
                        overlay_analysis.family_metadata.as_ref(),
                    )
                })
                .transpose()
            {
                Ok(plan) => plan.flatten(),
                Err(_) => {
                    rejected_overlay_count += 1;
                    continue;
                }
            };

            let mut contributed = false;
            let mut projected_overlay_traces = Vec::new();
            let mut incompatible_source = false;
            for (
                source,
                source_name,
                base_name,
                signal_name,
                signal_unit,
                signal_color,
                display_color,
                palette_slot,
                signal_kind,
                signal_visible,
                presentation_key,
                family_group_ordinal,
                family_style,
            ) in &overlay_signals
            {
                let Some((overlay_index, overlay_waveform)) =
                    counterpart(*source).and_then(|overlay_analysis| {
                        overlay_analysis
                            .waveforms
                            .iter()
                            .enumerate()
                            .find(|(_, waveform)| waveform.name == *source_name)
                    })
                else {
                    continue;
                };

                // Display projections can share a unit (for example dB) even
                // when their source samples use different physical scales.
                if overlay_waveform.unit != *signal_unit {
                    incompatible_source = true;
                    break;
                }

                // Keyed by the analysis the curve reads, so each member's
                // projection of the overlay is its own.
                let base_key = (*source as u64) << 32 | overlay_index as u64;
                let derived_key = run_mixed_key(base_key, overlay_run.id, true);
                // A curve still being read off the frame is no reason to
                // leave its run out.
                let misses = derived.misses();
                let selected = stable_hash(&(derived_key, *signal_kind as u8, selection_key));
                let source_y = match *signal_kind {
                    TraceKind::MagnitudeDb => derived.db(derived_key, &overlay_waveform.y),
                    TraceKind::NoiseDensity => {
                        derived.noise_density_nv(derived_key, &overlay_waveform.y)
                    }
                    TraceKind::PhaseDeg => displayed_phase_series(
                        derived,
                        derived_key,
                        &overlay_waveform.y,
                        phase_continuous,
                    ),
                    TraceKind::Real => {
                        let Some(complex) = &overlay_waveform.complex else {
                            continue;
                        };
                        complex.real.clone()
                    }
                    TraceKind::Imaginary => {
                        let Some(complex) = &overlay_waveform.complex else {
                            continue;
                        };
                        complex.imag.clone()
                    }
                    _ => overlay_waveform.y.clone(),
                };
                let projected = if let Some(plan) = overlay_family_plan.as_ref() {
                    let Some(group) = family_group_ordinal
                        .and_then(|ordinal| plan.groups().get(ordinal))
                        .filter(|group| group.stable_key == *presentation_key)
                    else {
                        incompatible_source = true;
                        break;
                    };
                    let Some(y) = selected_values(
                        derived,
                        stable_hash(&(selected, group.stable_key)),
                        (&overlay_waveform.x, &source_y),
                        &group.source_indices,
                    ) else {
                        if derived.misses() > misses {
                            continue;
                        }
                        incompatible_source = true;
                        break;
                    };
                    if y.len() != group.x_values.len() {
                        incompatible_source = true;
                        break;
                    }
                    (SharedWaveformValues::from(group.x_values.clone()), y)
                } else if let Some(selection) = sample_selection {
                    let Some(series) = selected_series_pair(
                        derived,
                        selected,
                        (&overlay_waveform.x, &source_y),
                        selection,
                    ) else {
                        if derived.misses() > misses {
                            continue;
                        }
                        incompatible_source = true;
                        break;
                    };
                    series
                } else {
                    (overlay_waveform.x.clone(), source_y)
                };
                let shape = curve_shape(
                    derived,
                    shape_key(
                        analysis_key,
                        source_name,
                        *signal_kind,
                        *presentation_key,
                        overlay_run.id,
                        true,
                    ),
                    &projected.0,
                    SharedWaveformValues::ptr_eq(&projected.0, &overlay_waveform.x),
                );
                projected_overlay_traces.push(StripTrace {
                    waveform_index: overlay_index,
                    source_waveform_name: source_name.clone(),
                    base_name: base_name.clone(),
                    name: signal_name.clone(),
                    unit: signal_unit.clone(),
                    signal_color: *signal_color,
                    color: *display_color,
                    palette_slot: *palette_slot,
                    x: projected.0,
                    y: projected.1,
                    shape,
                    kind: *signal_kind,
                    visible: *signal_visible,
                    run_id: overlay_run.id,
                    overlay: true,
                    presentation_key: *presentation_key,
                    family_group_ordinal: *family_group_ordinal,
                    family_style: *family_style,
                    family_visibility_key: None,
                    style: Default::default(),
                });
                contributed = true;
            }
            if incompatible_source {
                rejected_overlay_count += 1;
                continue;
            }
            if contributed {
                traces.extend(projected_overlay_traces);
                overlaid_run_count += 1;
            }
        }

        if let Some(lanes) = event_lanes.as_deref() {
            history_lane_traces(lanes, analysis, tokens, &mut lane_traces);
        }

        let mut subtitle = match family {
            Some(members) => member_family::family_subtitle(&analysis.label, members),
            None => analysis.label.clone(),
        };
        if overlaid_run_count > 0 {
            subtitle = format!(
                "{subtitle} · +{overlaid_run_count} run{} overlaid",
                if overlaid_run_count == 1 { "" } else { "s" }
            );
        }
        if rejected_overlay_count > 0 {
            subtitle = format!(
                "{subtitle} · {rejected_overlay_count} incompatible overlay{} hidden",
                if rejected_overlay_count == 1 { "" } else { "s" }
            );
        }

        // A strip of one curve per column, of this run alone, follows an
        // edit of the reader's ticks by the curves it adds or takes away.
        let retickable = indexed
            && event_lanes.is_none()
            && !matches!(
                analysis.analysis_type,
                AnalysisType::Stb | AnalysisType::Pnoise
            )
            && family.is_none()
            && sample_selection.is_none()
            && !displays_cartesian_complex
            && overlay_runs.is_empty();
        models.push(StripModel {
            analysis_index,
            analysis_key,
            analysis_type: analysis.analysis_type,
            kind_tag: analysis.analysis_type.short_label().to_uppercase(),
            subtitle,
            incomplete: incomplete_reason(analysis_index),
            reading: derived.misses() > strip_misses,
            x_scale,
            x_dimension_key: x_dimension_key.to_owned(),
            x_label: x_label.to_owned(),
            x_unit: x_unit.to_owned(),
            y_unit,
            phase_continuous,
            signal_trace_count,
            traces,
            points: family.map_or_else(Vec::new, |family| {
                family
                    .members
                    .iter()
                    .map(|point| {
                        AnalysisPresentationKey::new(
                            run.dataset_id,
                            run.analyses[point.analysis].as_ref(),
                        )
                    })
                    .collect()
            }),
            dataset_ranks,
            dataset_plotted: dataset_rank,
            signal_columns: analysis.waveforms.len(),
            complex_sources: strip_projection::complex_sources(analysis),
            x_range: None,
            x_bounds: None,
            live_frame: None,
            marker_positions: super::MarkerPositions::default(),
            event_lanes,
            lane_traces,
            lane_hues: Vec::new(),
            event_markers: analysis
                .waveforms
                .first()
                .and_then(|waveform| waveform.x.ends())
                .and_then(|axis| super::logic::RunMarkers::of(&analysis.checks, axis))
                .map(Arc::new),
            expression_panes: Vec::new(),
            arrangement: Vec::new(),
            trace_panes: std::sync::OnceLock::new(),
            trace_facts: std::sync::OnceLock::new(),
            pane_names: std::sync::OnceLock::new(),
            abscissa_signals: std::sync::OnceLock::new(),
            traces_by_x: std::sync::OnceLock::new(),
            revision: super::next_revision(),
            retickable,
        });
    }
    derived.forget_build_axes();
    models
}

/// The committed event history of a transient analysis, as lanes, built once
/// per retained data version.
fn event_lanes_of(
    derived: &mut DerivedSeries,
    analysis_key: AnalysisPresentationKey,
    analysis: &AnalysisResult<RetainedTrace>,
) -> Option<Arc<EventLanes>> {
    let Some(AnalysisResultPayload::TransientEvents {
        digital_traces,
        real_traces,
        digital_buses,
        ..
    }) = analysis.result_payload.as_ref()
    else {
        return None;
    };
    if digital_traces.is_empty() && real_traces.is_empty() {
        return None;
    }
    Some(derived.event_lanes_or(stable_hash(&analysis_key), || {
        EventLanes::from_evidence(digital_traces, real_traces, digital_buses)
    }))
}

/// A `D(net)` or `E(net)` column whose net the event history records, as the
/// lane that draws it from that history.
fn lane_trace(
    lanes: &EventLanes,
    waveform: &RetainedTrace,
    waveform_index: usize,
    color: egui::Color32,
) -> Option<LaneTrace> {
    let inner = |prefix: &str| {
        waveform
            .name
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(')'))
    };
    let (net, kind) = if let Some(net) = inner("D(").filter(|net| lanes.logic(net).is_some()) {
        (net, LaneTraceKind::Logic)
    } else {
        let net = inner("E(").filter(|net| lanes.real(net).is_some())?;
        (net, LaneTraceKind::Real)
    };
    Some(LaneTrace {
        waveform_index: Some(waveform_index),
        source_waveform_name: waveform.name.clone(),
        net: net.to_owned(),
        kind,
        unit: waveform.unit.clone(),
        color,
        x: waveform.x.clone(),
        visible: waveform.visible,
    })
}

/// A lane for each net the run keeps only as event history.
///
/// A native mixed run retains its digital and real nets as their exact
/// histories and no `D()` or `E()` column, so a lane cannot be one of the
/// analysis' columns. It still answers to that column's name, the name an
/// imported rawfile's column has, so plotting, the layout and the cursor
/// table treat both alike. It stays off the plot until the reader plots it.
fn history_lane_traces(
    lanes: &EventLanes,
    analysis: &AnalysisResult<RetainedTrace>,
    tokens: &Tokens,
    lane_traces: &mut Vec<LaneTrace>,
) {
    let Some(grid) = analysis.waveforms.first().map(|waveform| &waveform.x) else {
        return;
    };
    let nets = lanes
        .logic
        .iter()
        .map(|lane| (lane.name(), LaneTraceKind::Logic, "D"))
        .chain(
            lanes
                .real
                .iter()
                .map(|lane| (lane.name(), LaneTraceKind::Real, "E")),
        );
    let palette = &tokens.color.traces;
    for (net, kind, prefix) in nets {
        let name = format!("{prefix}({net})");
        if lane_traces
            .iter()
            .any(|lane| lane.source_waveform_name == name)
        {
            continue;
        }
        let color = palette[(analysis.waveforms.len() + lane_traces.len()) % palette.len()];
        lane_traces.push(LaneTrace {
            waveform_index: None,
            source_waveform_name: name,
            net: net.to_owned(),
            kind,
            unit: None,
            color,
            x: grid.clone(),
            visible: false,
        });
    }
}

fn displayed_phase_series(
    derived: &mut DerivedSeries,
    key: u64,
    phase_degrees: &SharedWaveformValues,
    continuous: bool,
) -> SharedWaveformValues {
    if continuous {
        derived.unwrapped(key, phase_degrees)
    } else {
        phase_degrees.clone()
    }
}

/// The structure of `x`, the axis of the curve `key` names. A stored axis still being read off
/// the frame has none yet, nor has a long axis held in memory while it is classified away from
/// it, and the curve stands as empty, or as it stood before the data changed, until a build
/// after it has arrived ([`crate::derived::DerivedSeries::axis_shape_or`]). `held` when `x` is
/// the run's own column rather than a projection the build made of it.
fn curve_shape(
    derived: &mut DerivedSeries,
    key: u64,
    x: &SharedWaveformValues,
    held: bool,
) -> Arc<SweepShape> {
    derived
        .axis_shape_or(key, x, held)
        .unwrap_or_else(|| Arc::new(SweepShape::of(&[])))
}

/// Identity of one trace's X column for the sweep-shape memo.
///
/// The abscissa is projected before the ordinate is: a family group selects
/// its own exact rows, and an overlay run carries its own coordinates, so the
/// key has to name the group and the run as well as the signal. It is not
/// [`super::trace_key`], because that folds in the phase wrap/unwrap choice — which
/// changes Y and leaves X exactly where it was.
fn shape_key(
    analysis_key: AnalysisPresentationKey,
    source_waveform_name: &str,
    kind: TraceKind,
    presentation_key: u64,
    run_id: u64,
    overlay: bool,
) -> u64 {
    run_mixed_key(
        stable_hash(&(
            analysis_key,
            source_waveform_name,
            kind as u8,
            presentation_key,
            "x-shape",
        )),
        run_id,
        overlay,
    )
}
