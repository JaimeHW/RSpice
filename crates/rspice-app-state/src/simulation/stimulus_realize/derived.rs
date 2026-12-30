//! Where the proof surface looks, what it marks, and what it states.
//!
//! Everything here is a choice of *x-range* or a restatement of a number the
//! engine resolved. Nothing evaluates a waveform: the trace comes from
//! [`sample_trace`], which asks the transient's own evaluator, and every
//! substituted field — a pulse width the card omitted, a sine frequency the
//! ngspice dialect defaults to `1 / TSTOP`, an exponential time constant it
//! defaults to TSTEP — is read back out of `rspice_core`'s resolvers rather
//! than worked out again up here. The breakpoints a trace is measured at come from those
//! same resolvers, which is why they are stated here beside the guides that
//! label a handful of them.
//!
//! That is the whole discipline of this module. The mockup carries a
//! substitution table because a browser has no engine to ask; the application
//! has one, and a second table would be a second answer that nobody diffs
//! against the first until a run disagrees with the picture that sold it.
//!
//! The one judgement it does make is the fit span per family: how much of a
//! waveform you have to see before you have seen it. Three sine periods, four
//! edge times of a zero-width pulse, six time constants of an exponential
//! decay. Those are presentation, and they are derived from the resolved
//! timing so that a card whose period defaulted is framed by the period it
//! actually got.

use rspice_core::circuit::VoltageSources;
use rspice_core::netlist::SourceSpec;

use super::drawn::{Realisation, drawn};
use super::table::Table;
use super::variables::{PreviewVariables, VariableUsed};
use super::{
    DETACHED_NETS, PreviewTiming, PreviewWindow, StimulusSource, WaveformReadouts, WaveformTrace,
    evaluate_at, preview_defect, sample_trace, transient_part,
};
use crate::state::stimulus_library::definition::{StimulusDefinition, StimulusKind};
use rspice_design::properties::pwl_table;
use rspice_design::stimulus_library::defaults::played_value;
use rspice_results::number_format::fmt_reading;

/// How many columns the instrument asks the engine for.
///
/// Finer than the widest stage the instrument fits in, so the curve is limited
/// by the stroke rather than by the sampling, and re-evaluated only when the
/// record, the window or the transient changes.
const PREVIEW_SAMPLES: usize = 480;

/// Which window the surface is looking through.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SpanChoice {
    /// The shape's own span: [`legible_window`] of it alone, the window every
    /// surface that draws a stimulus opens it in.
    Fit,
    /// The test's transient window, which is what a run will show.
    Transient,
    /// A window the reader chose, by typing it, zooming or panning.
    Window {
        /// Where it starts, in seconds.
        start: f64,
        /// Where it stops, in seconds.
        stop: f64,
    },
}

/// One labelled breakpoint the surface draws a rule at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Guide {
    /// Where it lands, in seconds of source time.
    pub time: f64,
    /// What the card calls it.
    pub label: &'static str,
}

/// One authored PWL point, as the plot marks it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PwlMarker {
    /// Source time, including the card's TD.
    pub time: f64,
    /// Level at that time.
    pub value: f64,
    /// Row index in the authored table, so a marker and a row select together.
    pub index: usize,
    /// The source times a drag may move the point between: its neighbours'
    /// times, where an equal time makes a step, and never before the delay.
    pub reach: (f64, f64),
    /// A source time the point must stay after: the repeat time, for the last
    /// point of a table that repeats.
    pub after: Option<f64>,
    /// Whether the table writes the point's time as a number, which a drag
    /// may move. A design variable or an expression stays as written.
    pub time_moves: bool,
    /// The same of its level.
    pub level_moves: bool,
}

/// One figure the strip states about a stimulus.
#[derive(Debug, Clone, PartialEq)]
pub struct Readout {
    /// What it is.
    pub label: String,
    /// Its value, which the surface spells in the reader's significant digits.
    pub reading: Reading,
}

/// A figure, kept as the number it is until a surface spells it, so every
/// readout follows the reader's significant digits through the Results
/// reading formatter.
#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    /// A quantity in a unit.
    Quantity(f64, String),
    /// A spread either side of a level: `±1 V`.
    Spread(f64, String),
    /// A count of rows, bits or samples.
    Count(usize),
    /// A small signal: its magnitude in a unit and its phase in degrees.
    Phasor {
        /// Magnitude.
        magnitude: f64,
        /// Phase, in degrees.
        degrees: f64,
        /// The magnitude's unit.
        unit: String,
    },
    /// The time something starts again from: `from 2 µs`.
    From(f64),
    /// Words.
    Words(String),
}

impl Reading {
    /// The figure as a surface prints it, in `digits` significant digits.
    #[must_use]
    pub fn text(&self, digits: usize) -> String {
        match self {
            Self::Quantity(value, unit) => quantity(*value, unit, digits),
            Self::Spread(value, unit) => format!("\u{b1}{}", quantity(value.abs(), unit, digits)),
            Self::Count(count) => count.to_string(),
            Self::Phasor {
                magnitude,
                degrees,
                unit,
            } => format!(
                "{} \u{2220} {}",
                quantity(*magnitude, unit, digits),
                quantity(*degrees, "\u{b0}", digits)
            ),
            Self::From(time) => format!("from {}", quantity(*time, "s", digits)),
            Self::Words(words) => words.clone(),
        }
    }
}

/// A quantity through the Results reading formatter, or a dash when the
/// number is not one a reader can act on.
fn quantity(value: f64, unit: &str, digits: usize) -> String {
    if value.is_finite() {
        fmt_reading(value, unit, digits)
    } else {
        "\u{2014}".to_owned()
    }
}

/// Everything the proof surface needs about one definition, in one window.
///
/// Built in one pass because every part of it comes from the same parse: a
/// realization whose guides came from one reading of the card and whose curve
/// came from another is the disagreement this whole module exists to close.
#[derive(Debug, Clone, PartialEq)]
pub struct StimulusRealization {
    /// The window drawn, in seconds of source time.
    pub window: PreviewWindow,
    /// The waveform, as the engine steps it: a curve where the window can
    /// carry one, a measured envelope where it cannot.
    pub trace: WaveformTrace,
    /// Breakpoint rules, already clipped to the window.
    pub guides: Vec<Guide>,
    /// Authored PWL points inside the window.
    pub markers: Vec<PwlMarker>,
    /// The figures the strip states, in reading order.
    pub derived: Vec<Readout>,
    /// What the curve covers vertically.
    pub readouts: Option<WaveformReadouts>,
    /// Why there is no curve, when there is none.
    pub defect: Option<String>,
    /// The active test's variables the stimulus reads, at the values it was
    /// drawn with.
    pub variables: Vec<VariableUsed>,
    /// What a noise or random curve is one draw of.
    pub realisation: Option<Realisation>,
    /// Whether the stimulus is a level and a small signal only, with no shape
    /// over time to draw.
    pub level_only: bool,
    /// Where the test's transient stops, when the window reaches past it.
    pub run_end: Option<f64>,
    /// The shape's delay, as the engine resolved it: where a window that
    /// starts past zero starts from, which the plot's time axis states.
    pub delay: f64,
}

impl StimulusRealization {
    /// Realize one stimulus in one window, under this transient, with the
    /// active test's `variables`, reading a data file from the project's
    /// folder `data_root`.
    pub fn of(
        record: &StimulusDefinition,
        choice: SpanChoice,
        timing: PreviewTiming,
        variables: &PreviewVariables,
        data_root: Option<&std::path::Path>,
    ) -> Self {
        let source = StimulusSource::of(record);
        let used = variables.used_by(source.component());
        let spec = match source.spec(data_root, variables) {
            Ok(spec) => spec,
            Err(reason) => {
                return Self {
                    window: timing.window(PREVIEW_SAMPLES),
                    trace: WaveformTrace::Curve(Vec::new()),
                    guides: Vec::new(),
                    markers: Vec::new(),
                    derived: Vec::new(),
                    readouts: None,
                    defect: Some(reason),
                    variables: used,
                    realisation: None,
                    level_only: false,
                    run_end: None,
                    delay: 0.0,
                };
            }
        };
        let transient = transient_part(&spec);
        let window = match choice {
            SpanChoice::Transient => timing.window(PREVIEW_SAMPLES),
            SpanChoice::Window { start, stop }
                if start.is_finite() && stop.is_finite() && stop > start =>
            {
                PreviewWindow {
                    start,
                    stop,
                    samples: PREVIEW_SAMPLES,
                }
            }
            SpanChoice::Fit | SpanChoice::Window { .. } => {
                legible_window(&[&spec], timing, PREVIEW_SAMPLES)
            }
        };
        let name = source.component().spice_instance_name();
        let played = match preview_defect(&spec) {
            Some(defect) => Err(defect),
            None => drawn(&spec, &name, timing, window.stop),
        };
        let (trace, defect) = match &played {
            Ok(drawn) => (sample_trace(drawn, window, timing), None),
            Err(reason) => (WaveformTrace::Curve(Vec::new()), Some(reason.clone())),
        };
        let readouts = trace.readouts();
        // A band drawn over five hundred cycles has every breakpoint a family
        // names inside its first column, and five rules on one column is five
        // labels on top of each other. Keep what the window can tell apart.
        let span = window.stop - window.start;
        let resolution = matches!(trace, WaveformTrace::Envelope { .. })
            .then(|| span / (PREVIEW_SAMPLES - 1) as f64);
        let mut guides = guides(transient, timing);
        guides.retain(|guide| {
            guide.time > window.start && guide.time <= window.stop && guide.time.is_finite()
        });
        collapse(&mut guides, resolution, |guide| guide.time);
        let written = played_value(record.component_type(), "pwl_data", &record.value);
        let mut markers = markers(transient, written);
        markers.retain(|marker| marker.time >= window.start && marker.time <= window.stop);
        collapse(&mut markers, resolution, |marker| marker.time);
        Self {
            window,
            trace,
            guides,
            markers,
            derived: readouts_of(record, &spec, played.as_deref().ok(), window, timing),
            readouts,
            defect,
            variables: used,
            realisation: Realisation::of(&spec, &name, timing),
            level_only: is_level(transient),
            run_end: (window.stop > timing.tstop).then_some(timing.tstop),
            delay: onset(transient, timing),
        }
    }

    /// The specification this definition realizes to, or the generator's
    /// refusals.
    ///
    /// The specification rather than the whole card, because the head of a
    /// library record's card is scaffolding: the nets are [`DETACHED_NETS`]
    /// placeholders — a definition has no sheet to resolve them against — and
    /// the instance name is the library's own key rather than any placed
    /// source's reference, so the line would not parse as the source card it
    /// resembles. What is left is the text every follower's card carries
    /// verbatim, and the text [`source_spec`](super::source_spec) hands the engine's own parser.
    ///
    /// Stated here so the footer and the findings read one result rather than
    /// asking the generator twice and disagreeing about whether it refused.
    pub fn spec(record: &StimulusDefinition) -> Result<String, Vec<String>> {
        let card =
            crate::simulation::stimulus_realize::definition_card_text(record, DETACHED_NETS)?;
        super::specification_of(&card)
            .map(ToOwned::to_owned)
            .ok_or_else(|| {
                vec![format!(
                    "'{}' writes a netlist line that names no waveform",
                    record.name()
                )]
            })
    }
}

/// Whether a shape is a level and a small signal only: nothing changes over
/// time, so the instrument states it rather than drawing a flat line.
const fn is_level(shape: &SourceSpec) -> bool {
    matches!(
        shape,
        SourceSpec::Dc(_) | SourceSpec::DcAc { .. } | SourceSpec::Ac { .. }
    )
}

/// Drop the entries a window cannot draw apart from the one before them.
///
/// `None` keeps every entry: only a window measured column by column packs
/// enough of them into one column for this to be the difference between a mark
/// and a smear.
fn collapse<T>(entries: &mut Vec<T>, resolution: Option<f64>, time: impl Fn(&T) -> f64) {
    let Some(resolution) = resolution.filter(|resolution| *resolution > 0.0) else {
        return;
    };
    let mut previous: Option<f64> = None;
    entries.retain(|entry| {
        let at = time(entry);
        if previous.is_some_and(|previous| (at - previous).abs() < resolution) {
            return false;
        }
        previous = Some(at);
        true
    });
}

/// The unit a definition of this kind is measured in.
fn unit(record: &StimulusDefinition) -> &'static str {
    match record.kind() {
        StimulusKind::Voltage => "V",
        StimulusKind::Current => "A",
    }
}

/// The period a preview may measure one column's extremes over, instead of the
/// whole of the time that column covers.
///
/// For every family that repeats exactly, this is the fundamental: the values a
/// strictly periodic waveform takes over one period are the values it takes
/// over any longer stretch, so a window holding five hundred cycles costs the
/// same to measure as one holding five.
///
/// `AM` and `SFFM` are the deliberate exception, and it is the carrier rather
/// than the fundamental they answer with. Their fundamental is the modulating
/// period, and measuring a column over one of those would flatten the
/// modulation into a single band; measuring it over one carrier period reports
/// the carrier's swing *at that column's time*, which is what makes the
/// modulation visible at all. Several tones answer with the fastest one's.
///
/// A pulse train that ends has no period here: its last pulses are drawn from
/// their own edges, however long the window is.
pub(super) fn resolution_period(spec: &SourceSpec, timing: PreviewTiming) -> Option<f64> {
    match spec {
        SourceSpec::Sffm {
            carrier_freq,
            modulation_index,
            signal_freq,
            ..
        } => {
            let (fc, _, _) =
                sffm_parameters(*carrier_freq, *modulation_index, *signal_freq, timing);
            positive_period(1.0 / fc)
        }
        SourceSpec::Am {
            modulating_freq,
            carrier_freq,
            ..
        } => {
            let (_, fc) = am_frequencies(*modulating_freq, *carrier_freq, timing);
            positive_period(1.0 / fc)
        }
        SourceSpec::MultiTone(source) => positive_period(1.0 / source.highest_frequency()?),
        SourceSpec::ExpTrain(train) if train.last_edge().is_none() => positive_period(train.period),
        other => fundamental_period(other, timing),
    }
}

/// A period a window can be divided by, or `None` for one that cannot.
fn positive_period(period: f64) -> Option<f64> {
    (period.is_finite() && period > 0.0).then_some(period)
}

/// The period this waveform repeats at, where it has one.
fn fundamental_period(spec: &SourceSpec, timing: PreviewTiming) -> Option<f64> {
    match spec {
        SourceSpec::Pulse { .. } => positive_period(pulse_timing(spec, timing)?.4),
        SourceSpec::Sin { frequency, .. } => {
            positive_period(1.0 / sin_frequency(*frequency, timing))
        }
        SourceSpec::Sffm {
            carrier_freq,
            modulation_index,
            signal_freq,
            ..
        } => {
            let (_, fm, _) =
                sffm_parameters(*carrier_freq, *modulation_index, *signal_freq, timing);
            positive_period(1.0 / fm)
        }
        SourceSpec::Am {
            modulating_freq,
            carrier_freq,
            ..
        } => {
            let (fm, _) = am_frequencies(*modulating_freq, *carrier_freq, timing);
            positive_period(1.0 / fm)
        }
        SourceSpec::Pat { sample, data, .. } => {
            positive_period(pattern_bits(data).len() as f64 * resolved_sample(*sample, timing))
        }
        _ => None,
    }
}

/// A stored shape in its own window, at the density a list mini draws at.
///
/// A list row shows what a definition *is*, not what one run makes of it: a
/// supply brownout that takes forty milliseconds is a flat line over a
/// millisecond transient, and a row of flat lines tells a reader nothing about
/// which definition they want. The instrument's Fit view and this are the same
/// window, [`legible_window`], so the picture in the list is the picture the
/// row opens. A noise or random shape is the one realisation the editor draws
/// for a source named `drawn_for`.
///
/// The refusals are the instrument's too, carried through unrewritten.
pub fn shape_trace(
    spec: Result<SourceSpec, String>,
    drawn_for: &str,
    samples: usize,
    timing: PreviewTiming,
) -> Result<WaveformTrace, String> {
    let spec = spec?;
    let window = legible_window(&[&spec], timing, samples);
    draw_trace(&spec, drawn_for, window, timing)
}

/// A stored stimulus in its own window, as a list mini draws it, read with the
/// active test's `variables` and a data file from the project's folder
/// `data_root`.
pub fn definition_trace(
    definition: &StimulusDefinition,
    data_root: Option<&std::path::Path>,
    variables: &PreviewVariables,
    samples: usize,
    timing: PreviewTiming,
) -> Result<WaveformTrace, String> {
    let source = StimulusSource::of(definition);
    shape_trace(
        source.spec(data_root, variables),
        &source.component().spice_instance_name(),
        samples,
        timing,
    )
}

/// One stimulus over one window, as the engine steps it: a noise or random
/// shape as the one realisation a run of the source named `drawn_for` would
/// draw, every other shape as itself.
///
/// # Errors
///
/// Why the shape cannot be drawn here, in a sentence for the reader.
pub fn draw_trace(
    spec: &SourceSpec,
    drawn_for: &str,
    window: PreviewWindow,
    timing: PreviewTiming,
) -> Result<WaveformTrace, String> {
    if let Some(defect) = preview_defect(spec) {
        return Err(defect);
    }
    let drawn = drawn(spec, drawn_for, timing, window.stop)?;
    Ok(sample_trace(&drawn, window, timing))
}

/// What share of a window a delay may take before the window starts at the
/// delay instead of at zero: past half, what follows it would be squeezed into
/// the end of the plot.
const DELAY_SHARE: f64 = 0.5;

/// How much of the shape a window that starts at the delay shows before it,
/// as a share of what follows: enough for the level held before the delay and
/// the first edge to read as an edge.
const LEAD_SHARE: f64 = 0.1;

/// The window a preview of these waveforms draws, so that each reads as the
/// shape it is.
///
/// Each shape's own window is its fit span: three periods past the delay of a
/// waveform that repeats, six time constants of an exponential, the whole of a
/// table. It starts at zero, unless the delay would take more than half of it,
/// in which case it starts just before the delay and the plot says so: a
/// 1 MHz clock delayed by 100 µs is three cycles at the delay, not three
/// cycles squeezed into the last few pixels of a 103 µs window. Where several
/// shapes share one window, as the Use dialog's before and after do, it is the
/// union of theirs, so the first edge of each is in it. A shape that keeps
/// repeating looks the same at any later time, so where every shape that
/// starts earlier than the latest one keeps repeating, the window starts at
/// the latest one: a 1 µs clock beside a clock delayed by 100 µs is both
/// clocks' cycles at the delay, not a hundred cycles of one drawn as a band.
///
/// A level with no shape over time (`DC`, `AC`) asks for no window of its own;
/// with nothing else asking, the window is the test's transient.
pub fn legible_window(
    specs: &[&SourceSpec],
    timing: PreviewTiming,
    samples: usize,
) -> PreviewWindow {
    let own = specs
        .iter()
        .filter_map(|spec| {
            let shape = transient_part(spec);
            shape_window(shape, timing).map(|window| (window, keeps_repeating(shape, timing)))
        })
        .collect::<Vec<_>>();
    let (mut start, mut stop) = own.iter().fold(
        (f64::INFINITY, f64::NEG_INFINITY),
        |(start, stop), (own, _)| (start.min(own.0), stop.max(own.1)),
    );
    let latest = own
        .iter()
        .map(|((start, _), _)| *start)
        .fold(f64::NEG_INFINITY, f64::max);
    if latest > start
        && own
            .iter()
            .all(|((own_start, _), repeats)| *own_start >= latest || *repeats)
    {
        let longest = own
            .iter()
            .filter(|(_, repeats)| *repeats)
            .map(|((own_start, own_stop), _)| own_stop - own_start)
            .fold(0.0, f64::max);
        start = latest;
        stop = stop.max(latest + longest);
    }
    if start.is_finite() && stop.is_finite() && stop > start {
        PreviewWindow {
            start,
            stop,
            samples,
        }
    } else {
        timing.window(samples)
    }
}

/// Whether this shape goes on doing what it does for as long as a run lasts,
/// so that a window anywhere past its delay shows what it is.
fn keeps_repeating(shape: &SourceSpec, timing: PreviewTiming) -> bool {
    match shape {
        SourceSpec::Pulse { pulse_count, .. } => {
            *pulse_count <= 0.0 && fundamental_period(shape, timing).is_some()
        }
        SourceSpec::Sin { damping, .. } => *damping == 0.0,
        SourceSpec::Pat { repeat_count, .. } => *repeat_count < 0,
        SourceSpec::Pwl { repeat_from, .. } | SourceSpec::PwlFile { repeat_from, .. } => {
            repeat_from.is_some()
        }
        SourceSpec::Sffm { .. }
        | SourceSpec::Am { .. }
        | SourceSpec::MultiTone(_)
        | SourceSpec::Prbs(_)
        | SourceSpec::ExpTrain(_)
        | SourceSpec::TrNoise { .. }
        | SourceSpec::TrRandom { .. } => true,
        _ => false,
    }
}

/// One shape's own window, or `None` for a level with no shape over time.
fn shape_window(shape: &SourceSpec, timing: PreviewTiming) -> Option<(f64, f64)> {
    if is_level(shape) {
        return None;
    }
    let stop = fit_span(shape, timing);
    if !stop.is_finite() || stop <= 0.0 {
        return None;
    }
    let onset = onset(shape, timing);
    let shown = stop - onset;
    if onset > DELAY_SHARE * stop && shown > 0.0 {
        Some(((onset - LEAD_SHARE * shown).max(0.0), stop))
    } else {
        Some((0.0, stop))
    }
}

/// When this waveform starts doing what it does: its delay.
pub(super) fn onset(spec: &SourceSpec, timing: PreviewTiming) -> f64 {
    let delay = match spec {
        SourceSpec::Pulse { .. } => pulse_timing(spec, timing).map_or(0.0, |timing| timing.0),
        SourceSpec::Exp { timing_rule, .. } => {
            let (rise, _, fall, _) = exp_timing(spec, timing);
            timing_rule.first_edge(rise, fall)
        }
        SourceSpec::ExpTrain(_) => super::prepared(spec, timing)
            .exp_train()
            .expect("EXP train")
            .first_edge(),
        SourceSpec::Sin { delay, .. }
        | SourceSpec::Sffm { delay, .. }
        | SourceSpec::Am { delay, .. }
        | SourceSpec::Pat { delay, .. }
        | SourceSpec::Pwl { delay, .. }
        | SourceSpec::PwlFile { delay, .. }
        | SourceSpec::TrRandom { delay, .. } => *delay,
        SourceSpec::MultiTone(source) => source.delay,
        SourceSpec::Prbs(prbs) => prbs.timing().delay,
        _ => 0.0,
    };
    if delay.is_finite() {
        delay.max(0.0)
    } else {
        0.0
    }
}

/// The variable a `{NAME}` level names, if the text is one.
///
/// A level held by a design variable is the ordinary case rather than a
/// defect: the netlister resolves it at elaboration, and only a preview parsing
/// against an empty scope cannot. Surfaces that draw a mark where a curve would
/// be ask this, so that ordinary case never wears a warning.
pub(crate) fn design_variable(value: &str) -> Option<String> {
    let trimmed = value.trim();
    let inner = trimmed.strip_prefix('{')?.strip_suffix('}')?.trim();
    (!inner.is_empty()).then(|| inner.to_owned())
}

/// How many bits of a bit pattern a window shows: as many as the plot can
/// draw as distinct bits, or the whole pattern when it is shorter.
const LEGIBLE_BITS: u64 = 32;

/// How much of this waveform you have to see before you have seen it.
fn fit_span(spec: &SourceSpec, timing: PreviewTiming) -> f64 {
    let stop = timing.tstop;
    match spec {
        SourceSpec::Pulse { pulse_count, .. } => {
            let Some((delay, rise, fall, width, period)) = pulse_timing(spec, timing) else {
                return stop;
            };
            let lead = delay.max(0.0);
            if period == 0.0 {
                return lead + (4.0 * (rise + width + fall)).min(stop);
            }
            if is_one_triangle(width, period, timing) {
                return lead + ((rise + fall) * 4.0).min(stop);
            }
            let cycles = if *pulse_count > 0.0 {
                pulse_count.min(3.0) + 0.3
            } else {
                2.0
            };
            // Whole periods where the run holds them; one whole period where it
            // is longer than the run but not far longer than the pulse; and a
            // one-shot pulse framed by its own edges, not by a period it never
            // reaches.
            let active = 4.0 * (rise + width + fall);
            let shown = if cycles * period <= stop {
                cycles * period
            } else if period <= stop.max(active) {
                period
            } else {
                active.max(stop).min(period)
            };
            lead + shown
        }
        SourceSpec::Sin {
            frequency, delay, ..
        } => delay.max(0.0) + 3.0 / sin_frequency(*frequency, timing),
        SourceSpec::Exp { .. } => {
            let (td1, tau1, td2, tau2) = exp_timing(spec, timing);
            let rise = td1 + 6.0 * tau1;
            // A fall that never comes (an infinite TD2) frames the rise alone.
            if td2.is_finite() {
                (td2 + 6.0 * tau2).max(rise)
            } else {
                rise
            }
        }
        SourceSpec::ExpTrain(_) => {
            let prepared = super::prepared(spec, timing);
            let train = prepared.exp_train().expect("EXP train");
            (train.td1 + 3.0 * train.period)
                .max(train.td2 + 6.0 * train.tau2)
                .max(train.td1 + 6.0 * train.tau1)
        }
        // A table's own span past its delay, read from its points whether
        // they are typed on the card or held in a file, and a twentieth more;
        // or, for one that repeats, its first pass and one and a half of its
        // repeated ones. Counted from the delay, so a long delay is where the
        // window starts rather than a share of what it holds.
        SourceSpec::Pwl { .. } | SourceSpec::PwlFile { .. } => match Table::of(spec) {
            Some(Ok(table)) => {
                let span = table.last_table_time().max(0.0);
                let more = table.repeated_pass().map_or(0.05 * span, |pass| 1.5 * pass);
                table.end().max(0.0) + more
            }
            _ => stop,
        },
        SourceSpec::Pat {
            delay,
            sample,
            data,
            repeat_count,
            ..
        } => {
            let pattern = pattern_bits(data).len().max(1) as f64 * resolved_sample(*sample, timing);
            let cycles = if *repeat_count < 0 {
                2.2
            } else {
                1.0 + f64::from(*repeat_count).clamp(0.0, 1.5)
            };
            delay.max(0.0) + pattern * cycles * 1.08
        }
        SourceSpec::Sffm {
            carrier_freq,
            modulation_index,
            signal_freq,
            delay,
            ..
        } => {
            let (_, fm, _) =
                sffm_parameters(*carrier_freq, *modulation_index, *signal_freq, timing);
            delay.max(0.0) + 2.0 / fm
        }
        SourceSpec::Am {
            modulating_freq,
            carrier_freq,
            delay,
            ..
        } => {
            let (fm, _) = am_frequencies(*modulating_freq, *carrier_freq, timing);
            delay.max(0.0) + 2.5 / fm
        }
        SourceSpec::TrNoise { nt, .. } => {
            if nt.is_finite() && *nt > 0.0 {
                (nt * 240.0).min(stop)
            } else {
                stop
            }
        }
        // A train is drawn as the run draws it, and the run draws none past
        // its own end, so neither is shown past it.
        SourceSpec::TrRandom {
            sample_interval,
            delay,
            ..
        } => (delay.max(0.0) + resolved_sample(*sample_interval, timing) * 40.0).min(stop),
        // Enough bits to read them as bits: a fast pattern over the whole
        // run is a solid block.
        SourceSpec::Prbs(source) => {
            let clock = source.timing();
            let bits = source.sequence_period().min(LEGIBLE_BITS) as f64;
            (clock.delay.max(0.0) + clock.bit_period * bits).min(stop)
        }
        // Three cycles of the slowest tone, so every tone is seen to beat
        // against the others.
        SourceSpec::MultiTone(source) => {
            let slowest = source
                .tones()
                .iter()
                .map(|tone| tone.frequency)
                .fold(f64::INFINITY, f64::min);
            (source.delay.max(0.0) + 3.0 / slowest).min(stop)
        }
        _ => stop,
    }
}

/// The breakpoints this family names, at the times the engine resolved.
fn guides(spec: &SourceSpec, timing: PreviewTiming) -> Vec<Guide> {
    let mut guides = Vec::new();
    match spec {
        SourceSpec::Pulse {
            pulse_count,
            period: stated_period,
            ..
        } => {
            let Some((delay, rise, fall, width, period)) = pulse_timing(spec, timing) else {
                return guides;
            };
            guides.push(Guide {
                time: delay,
                label: "TD",
            });
            guides.push(Guide {
                time: delay + rise,
                label: "TR",
            });
            if VoltageSources::pulse_holds_v2(spec) {
                return guides;
            }
            let [_, _, plateau, end] = VoltageSources::pulse_event_clocks(delay, rise, fall, width);
            guides.push(Guide {
                time: plateau,
                label: "PW",
            });
            guides.push(Guide {
                time: end,
                label: "TF",
            });
            // A pulse with no authored period marks none.
            if stated_period.is_nan() {
                return guides;
            }
            guides.push(Guide {
                time: delay + period,
                label: "PER",
            });
            if *pulse_count > 0.0 {
                guides.push(Guide {
                    time: delay + pulse_count * period,
                    label: "NP·PER",
                });
            }
        }
        SourceSpec::Exp { timing_rule, .. } => {
            let (td1, _, td2, _) = exp_timing(spec, timing);
            guides.push(Guide {
                time: td1,
                label: "TD1",
            });
            if timing_rule.schedules_fall(td1, td2) {
                guides.push(Guide {
                    time: td2,
                    label: if *timing_rule == rspice_core::netlist::ExpTimingRule::Qspice {
                        "TD1+TD2"
                    } else {
                        "TD2"
                    },
                });
            }
        }
        SourceSpec::ExpTrain(train) => {
            guides.push(Guide {
                time: train.td1,
                label: "TD1",
            });
            // A negative LT delay precharges each pulse at its own
            // period boundary. It does not advance the next start.
            let lead = train.td1.max(train.first_edge());
            let next = lead + train.period;
            if train.period > 0.0 && train.recent_edges(next)[0] == Some(next) {
                guides.push(Guide {
                    time: next,
                    label: if lead > train.td1 { "PER" } else { "TD1+PER" },
                });
            }
        }
        SourceSpec::Sin { delay, .. }
        | SourceSpec::Am { delay, .. }
        | SourceSpec::TrRandom { delay, .. } => guides.push(Guide {
            time: *delay,
            label: "TD",
        }),
        SourceSpec::Pwl {
            points,
            delay,
            repeat_from,
        } => {
            guides.push(Guide {
                time: *delay,
                label: "TD",
            });
            if let (Some(knot), Some((last, _))) = (repeat_from, points.last())
                && knot < last
            {
                guides.push(Guide {
                    time: delay + knot.max(points[0].0),
                    label: "R",
                });
            }
        }
        SourceSpec::Pat {
            delay,
            sample,
            data,
            ..
        } => {
            guides.push(Guide {
                time: *delay,
                label: "TD",
            });
            guides.push(Guide {
                time: delay + pattern_bits(data).len() as f64 * resolved_sample(*sample, timing),
                label: "PAT",
            });
        }
        _ => {}
    }
    guides
}

/// Everything the waveform's own timing says happens inside a window.
pub(super) struct Breakpoints {
    /// The times, clipped to the window, in no particular order.
    pub times: Vec<f64>,
    /// Whether this family has more corners in this window than the caller
    /// asked for. A window carrying more corners than a plot has columns
    /// cannot be drawn as a polyline at all, which is what makes it an
    /// envelope by construction rather than a curve with corners missing.
    pub saturated: bool,
}

/// Where this waveform changes direction or value inside `[from, to]`.
///
/// These are the engine's own resolved times — the edges a transient schedules
/// its own breakpoints at — and they exist so that a preview never has to guess
/// one. A 1 ns edge in a 100 µs window falls between two columns of any grid a
/// plot can afford, and the sample that lands nearest it draws a level the
/// source held for a nanosecond as if it had held it for a microsecond.
///
/// `budget` bounds the work and the answer both: a family with more corners
/// here than the budget reports `saturated`, and stops looking.
///
/// Two limits are deliberate. A `PWL FILE=` table's knots live behind the
/// engine's own loader cache and are not reachable from here, so that family
/// reports none. A repeating `PWL`'s later passes are not enumerated either:
/// where the seam falls is `rspice_core`'s geometry, and restating it up here
/// would be a second answer to a question the engine already answers.
pub(super) fn breakpoints_between(
    spec: &SourceSpec,
    timing: PreviewTiming,
    from: f64,
    to: f64,
    budget: usize,
) -> Breakpoints {
    let mut collector = Collector::new(from, to, budget);
    match spec {
        SourceSpec::Pulse {
            pulse_count,
            timing_rule,
            ..
        } => {
            if let Some((delay, rise, fall, width, period)) = pulse_timing(spec, timing) {
                collector.corner(delay);
                if period == 0.0 {
                    let [_, crest, plateau, end] =
                        VoltageSources::pulse_event_clocks(delay, rise, fall, width);
                    collector.corner(crest);
                    if !VoltageSources::pulse_holds_v2(spec) {
                        collector.corner(plateau);
                        collector.corner(end);
                    }
                } else if period.is_finite() && period > 0.0 {
                    let offsets = [0.0, rise, rise + width, rise + width + fall];
                    let (origin, ends) = VoltageSources::pulse_event_bounds(
                        delay,
                        period,
                        offsets.into_iter().fold(0.0, f64::max),
                        *pulse_count,
                        *timing_rule,
                    );
                    let mut cycle = ((from - origin) / period).floor().max(0.0);
                    // Subtracting a large advance can round a zoomed start
                    // up to the next cycle. The previous fall can still be
                    // visible before that reset.
                    if cycle > 0.0 && period.mul_add(cycle, origin) > from {
                        cycle -= 1.0;
                    }
                    while !collector.full() {
                        let base = period.mul_add(cycle, origin);
                        if !base.is_finite() || base > to || base > ends {
                            break;
                        }
                        let clocks = VoltageSources::pulse_event_clocks(base, rise, fall, width);
                        for (offset, clock) in offsets.into_iter().zip(clocks) {
                            if offset <= period
                                && (base >= 0.0 || clock <= base + period)
                                && clock <= ends
                            {
                                collector.corner(clock);
                            }
                        }
                        // A late zoom window can still exceed the range
                        // where adding one advances a binary64 index.
                        if cycle + 1.0 <= cycle {
                            collector.saturated = true;
                            break;
                        }
                        cycle += 1.0;
                    }
                    if *pulse_count > 0.0 {
                        if *timing_rule == rspice_core::netlist::PulseTimingRule::Qspice
                            && pulse_count.fract() != 0.0
                        {
                            collector.corner(ends.next_down());
                        }
                        collector.corner(ends);
                    }
                }
            }
        }
        SourceSpec::Exp { timing_rule, .. } => {
            let (td1, tau1, td2, tau2) = exp_timing(spec, timing);
            // Include the opposite limit. QSPICE publishes a negative
            // relative fall delay's accumulated decay at the first onset.
            let mut edge = |clock: f64, jump| {
                collector.corner(clock);
                if jump {
                    collector.corner(clock.next_up());
                }
            };
            if *timing_rule == rspice_core::netlist::ExpTimingRule::Qspice && td2 < td1 {
                collector.corner(td1.next_down());
                collector.corner(td1);
            } else if timing_rule.first_edge(td1, td2) < td1 {
                edge(td2, tau2 == 0.0);
                edge(td1, tau1 == 0.0);
            } else {
                edge(td1, tau1 == 0.0 || td2 < td1);
                if timing_rule.schedules_fall(td1, td2) {
                    edge(td2, tau2 == 0.0);
                }
            }
        }
        SourceSpec::ExpTrain(_) => {
            let prepared = super::prepared(spec, timing);
            let train = prepared.exp_train().expect("EXP train");
            for time in train.edges_between(from, to) {
                if let Some(other) = train.adjacent_jump_sample(time) {
                    collector.corner(time.min(other));
                    collector.corner(time.max(other));
                } else {
                    collector.corner(time);
                }
                if collector.full() {
                    break;
                }
            }
        }
        SourceSpec::Prbs(source) => {
            for time in source.edges_between(from, to) {
                collector.corner(time);
                if collector.full() {
                    break;
                }
            }
        }
        SourceSpec::Sin { delay, .. } | SourceSpec::Am { delay, .. } => collector.step(*delay),
        SourceSpec::Pwl { points, delay, .. } => {
            // The source is exactly zero until TD, so a table whose first
            // level is not zero opens with a jump rather than a corner.
            if let Some((first, value)) = points.first()
                && *value != 0.0
            {
                collector.step(delay + first);
            }
            let ahead = points.partition_point(|(time, _)| delay + time < from);
            for (time, _) in &points[ahead..] {
                if collector.full() || delay + time > to {
                    break;
                }
                collector.corner(delay + time);
            }
        }
        SourceSpec::Pat {
            vhi,
            vlo,
            delay,
            rise,
            fall,
            sample,
            data,
            repeat_count,
        } => {
            let sample = resolved_sample(*sample, timing);
            let duration = pattern_bits(data).len() as f64 * sample;
            if duration.is_finite() && duration > 0.0 {
                let (origin, final_start) =
                    VoltageSources::pat_cycle_bounds(*delay, duration, *repeat_count);
                let mut cycle = ((from - origin) / duration).floor().max(0.0);
                while !collector.full() {
                    let base = origin + cycle * duration;
                    if !base.is_finite() || base > to || base > final_start {
                        break;
                    }
                    // PAT transitions are centred on changed bit boundaries.
                    // The next pattern supplies the shared seam.
                    let mut valid = false;
                    VoltageSources::visit_pat_points(
                        *vhi,
                        *vlo,
                        *rise,
                        *fall,
                        sample,
                        data,
                        |offset, _| {
                            valid = true;
                            if offset != duration || base == final_start {
                                collector.corner(base + offset);
                            }
                        },
                    );
                    if !valid || base == final_start {
                        break;
                    }
                    if cycle + 1.0 <= cycle {
                        collector.saturated = true;
                        break;
                    }
                    cycle += 1.0;
                }
            }
        }
        _ => {}
    }
    collector.finish()
}

/// Collects the breakpoints inside one interval, and stops looking once it has
/// more of them than the caller can use.
struct Collector {
    times: Vec<f64>,
    from: f64,
    to: f64,
    budget: usize,
    saturated: bool,
}

impl Collector {
    const fn new(from: f64, to: f64, budget: usize) -> Self {
        Self {
            times: Vec::new(),
            from,
            to,
            budget,
            saturated: false,
        }
    }

    /// A corner of a continuous waveform: one time, where the slope changes.
    fn corner(&mut self, time: f64) {
        if !time.is_finite() || time < self.from || time > self.to {
            return;
        }
        if self.times.len() >= self.budget {
            self.saturated = true;
            return;
        }
        self.times.push(time);
    }

    /// A step: the instant before the jump as well as the jump, so that the
    /// edge is drawn where it happens rather than as a ramp from wherever the
    /// grid last landed.
    fn step(&mut self, time: f64) {
        self.corner(just_before(time));
        self.corner(time);
    }

    /// Whether the budget is spent and nothing more is worth computing.
    const fn full(&self) -> bool {
        self.saturated
    }

    fn finish(self) -> Breakpoints {
        Breakpoints {
            times: self.times,
            saturated: self.saturated,
        }
    }
}

/// The instant before a discontinuity, at the finest separation the time
/// itself can carry. A jump at zero has no instant before it inside a window
/// that starts there, and the clip drops the negative result.
fn just_before(time: f64) -> f64 {
    time - (time.abs() * 8.0 * f64::EPSILON).max(f64::MIN_POSITIVE)
}

/// The authored points a PWL table marks on the plot, as `written`.
///
/// Each mark is a handle a drag moves by rewriting its row's tokens of the
/// written table, split as the engine's reader splits them, so a table that
/// is not written one token per value is marked nowhere: a rewrite would land
/// on the wrong tokens.
fn markers(spec: &SourceSpec, written: &str) -> Vec<PwlMarker> {
    let written = pwl_table::tokens(written);
    let moves = |token: usize| {
        matches!(
            pwl_table::reading(&written[token]),
            pwl_table::Reading::Number(_)
        )
    };
    match spec {
        SourceSpec::Pwl {
            points,
            delay,
            repeat_from,
        } if written.len() == points.len() * 2 => {
            let last = points.len().saturating_sub(1);
            points
                .iter()
                .enumerate()
                .map(|(index, (time, value))| {
                    let earlier = index.checked_sub(1).map_or(0.0, |before| points[before].0);
                    let later = points.get(index + 1).map_or(f64::INFINITY, |after| after.0);
                    PwlMarker {
                        time: delay + time,
                        value: *value,
                        index,
                        reach: (delay + earlier.max(0.0), delay + later),
                        after: repeat_from
                            .filter(|_| index == last)
                            .map(|from| delay + from),
                        time_moves: moves(2 * index),
                        level_moves: moves(2 * index + 1),
                    }
                })
                .collect()
        }
        _ => Vec::new(),
    }
}

/// One figure for the strip.
fn readout(label: &str, reading: Reading) -> Readout {
    Readout {
        label: label.to_owned(),
        reading,
    }
}

/// A quantity in a unit.
fn amount(value: f64, unit: &str) -> Reading {
    Reading::Quantity(value, unit.to_owned())
}

/// The figures the strip states: the operating point and the small signal the
/// engine reads off the whole card, then the shape's own, per family.
///
/// The operating point is the engine's own value under the preview's dialect,
/// not a second reading of the card: what a `PWL` holds before its delay, or
/// what an `SFFM` biases at, differs between dialects, and the strip says what
/// this run will use. `drawn` is the one realisation a noise or random shape
/// was drawn as, which is what its RMS is measured on.
fn readouts_of(
    record: &StimulusDefinition,
    spec: &SourceSpec,
    drawn: Option<&SourceSpec>,
    window: PreviewWindow,
    timing: PreviewTiming,
) -> Vec<Readout> {
    let unit = unit(record);
    let mut rows = vec![readout(
        "OP",
        amount(
            rspice_core::engine::extract_dc_value_with_limits(
                spec,
                timing.rules.dialect,
                rspice_core::ResourceLimits::default(),
            ),
            unit,
        ),
    )];
    let (magnitude, phase) = rspice_core::engine::extract_ac_value(spec);
    if magnitude.is_finite() && magnitude != 0.0 {
        rows.push(readout(
            "AC",
            Reading::Phasor {
                magnitude,
                degrees: phase.to_degrees(),
                unit: unit.to_owned(),
            },
        ));
        rows.push(readout(
            "AC level",
            amount(
                20.0 * magnitude.abs().log10(),
                if unit == "A" { "dBA" } else { "dBV" },
            ),
        ));
    }
    let shape = transient_part(spec);
    match shape {
        SourceSpec::Sin {
            amplitude,
            frequency,
            damping,
            ..
        } => {
            let frequency = sin_frequency(*frequency, timing);
            rows.push(readout("f", amount(frequency, "Hz")));
            rows.push(readout("T", amount(1.0 / frequency, "s")));
            // The swing is twice the amplitude's size whichever way the card
            // signs it; a damped sine only has that swing at its delay.
            let swing = amount(2.0 * amplitude.abs(), unit);
            if damping.is_finite() && *damping != 0.0 {
                rows.push(readout(&format!("{unit}pp at TD"), swing));
                rows.push(readout("τ", amount(1.0 / damping, "s")));
            } else {
                rows.push(readout(&format!("{unit}pp"), swing));
            }
        }
        SourceSpec::Pulse {
            v1,
            v2,
            pulse_count,
            period: stated_period,
            ..
        } => {
            let Some((delay, _, _, width, period)) = pulse_timing(shape, timing) else {
                return rows;
            };
            rows.push(readout("Δ", amount(v2 - v1, unit)));
            rows.push(readout(
                "PW",
                if VoltageSources::pulse_holds_v2(shape) {
                    Reading::Words("held".to_owned())
                } else {
                    amount(width, "s")
                },
            ));
            // A pulse with no authored period states no period or duty cycle.
            let once = stated_period.is_nan();
            rows.push(readout(
                "PER",
                if once {
                    Reading::Words("one pulse".to_owned())
                } else {
                    amount(period, "s")
                },
            ));
            if is_one_triangle(width, period, timing) {
                rows.push(readout("duty", Reading::Words("one triangle".to_owned())));
            } else if !once {
                rows.push(readout(
                    "duty",
                    if period > 0.0 {
                        // PW / PER, the duty cycle the editor's field reads
                        // and writes, so the two never disagree; the engine
                        // cuts a pulse that outlasts its period at the period.
                        amount((width / period).clamp(0.0, 1.0) * 100.0, "%")
                    } else {
                        Reading::Words("held".to_owned())
                    },
                ));
            }
            if !once && *pulse_count > 0.0 {
                rows.push(readout("NP", Reading::Words(format!("{pulse_count}"))));
                rows.push(readout("ends", amount(delay + pulse_count * period, "s")));
            }
        }
        SourceSpec::Pwl {
            points,
            repeat_from,
            ..
        } => {
            rows.extend(table_readouts(shape, unit));
            rows.push(readout(
                "max slew",
                match max_slew(points) {
                    Some(slew) => amount(slew, &format!("{unit}/s")),
                    None => Reading::Words("a step".to_owned()),
                },
            ));
            rows.push(readout("repeats", repeat_reading(*repeat_from)));
        }
        SourceSpec::PwlFile {
            path,
            repeat_from,
            wav_channel,
            ..
        } => {
            rows.push(readout("file", Reading::Words(file_name(path))));
            rows.extend(table_readouts(shape, unit));
            // A recording plays one of its channels, and that is what a reader
            // of it needs; it repeats only where the card says so.
            let recording = wav_channel.is_some()
                || std::path::Path::new(path)
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("wav"));
            if recording {
                rows.push(readout(
                    "channel",
                    Reading::Words(wav_channel.unwrap_or(0).to_string()),
                ));
            }
            if !recording || repeat_from.is_some() {
                rows.push(readout("repeats", repeat_reading(*repeat_from)));
            }
        }
        SourceSpec::Pat {
            sample,
            data,
            repeat_count,
            ..
        } => {
            let bits = pattern_bits(data);
            let sample = resolved_sample(*sample, timing);
            rows.push(readout("bits", Reading::Count(bits.len())));
            rows.push(readout("rate", amount(1.0 / sample, "b/s")));
            rows.push(readout("pattern", amount(bits.len() as f64 * sample, "s")));
            rows.push(readout(
                "plays",
                Reading::Words(match i64::from(*repeat_count) + 1 {
                    ..=0 => "forever".to_owned(),
                    1 => "once".to_owned(),
                    2 => "twice".to_owned(),
                    count => format!("{count} times"),
                }),
            ));
        }
        SourceSpec::Exp {
            v1, timing_rule, ..
        } => {
            let (td1, tau1, td2, tau2) = exp_timing(shape, timing);
            rows.push(readout("τ rise", amount(tau1, "s")));
            rows.push(readout("τ fall", amount(tau2, "s")));
            // How far the level gets before the fall starts, as the engine
            // steps it: the asymptote only where the fall never comes.
            let peak = if timing_rule.first_edge(td1, td2) < td1 {
                evaluate_at(shape, td1, timing)
            } else if td2.is_finite() && td2 > td1 {
                evaluate_at(shape, td2, timing)
            } else {
                evaluate_at(shape, td1 + 10.0 * tau1, timing)
            };
            rows.push(readout("Δ", amount(peak - v1, unit)));
        }
        SourceSpec::ExpTrain(_) => {
            let prepared = super::prepared(shape, timing);
            let train = prepared.exp_train().expect("EXP train");
            rows.push(readout("τ rise", amount(train.tau1, "s")));
            rows.push(readout("τ fall", amount(train.tau2, "s")));
            rows.push(readout("PER", amount(train.period, "s")));
            rows.push(readout("Δ", amount(train.v2 - train.v1, unit)));
        }
        SourceSpec::Sffm {
            carrier_freq,
            modulation_index,
            signal_freq,
            ..
        } => {
            let (fc, fm, mdi) =
                sffm_parameters(*carrier_freq, *modulation_index, *signal_freq, timing);
            rows.push(readout("FC", amount(fc, "Hz")));
            rows.push(readout("FM", amount(fm, "Hz")));
            rows.push(readout("MDI", amount(mdi, "")));
            rows.push(readout(
                "deviation",
                Reading::Spread(mdi * fm, "Hz".to_owned()),
            ));
        }
        SourceSpec::Am {
            modulation_offset,
            modulation_amplitude,
            modulating_freq,
            carrier_freq,
            ..
        } => {
            let (fm, fc) = am_frequencies(*modulating_freq, *carrier_freq, timing);
            rows.push(readout("FC", amount(fc, "Hz")));
            rows.push(readout("FM", amount(fm, "Hz")));
            rows.push(readout(
                "depth",
                if *modulation_offset == 0.0 {
                    Reading::Words("suppressed carrier".to_owned())
                } else {
                    amount(modulation_amplitude / modulation_offset.abs() * 100.0, "%")
                },
            ));
        }
        SourceSpec::TrNoise {
            na,
            nt,
            nalpha,
            namp,
            rts_amplitude,
            ..
        } => {
            rows.push(readout("white RMS", amount(*na, unit)));
            if namp.is_finite() && *namp > 0.0 {
                rows.push(readout("1/f", amount(*namp, unit)));
                rows.push(readout("α", amount(*nalpha, "")));
            }
            if rts_amplitude.is_finite() && *rts_amplitude > 0.0 {
                rows.push(readout(
                    "RTS",
                    Reading::Spread(*rts_amplitude, unit.to_owned()),
                ));
            }
            if let Some(rms) = drawn.and_then(|drawn| drawn_rms(drawn, window)) {
                rows.push(readout("RMS drawn", amount(rms, unit)));
            }
            rows.push(readout("NT", amount(*nt, "s")));
        }
        SourceSpec::TrRandom {
            distribution,
            sample_interval,
            parameter1,
            ..
        } => {
            rows.push(readout(
                "type",
                Reading::Words(distribution_label(*distribution).to_owned()),
            ));
            rows.push(readout(
                "TS",
                amount(resolved_sample(*sample_interval, timing), "s"),
            ));
            rows.push(readout(
                distribution_parameter_label(*distribution),
                match distribution {
                    // The engine draws a uniform sample between −PARAM1 and
                    // +PARAM1, so PARAM1 is half the range.
                    1 => Reading::Spread(*parameter1, unit.to_owned()),
                    4 => amount(*parameter1, ""),
                    _ => amount(*parameter1, unit),
                },
            ));
        }
        _ => {}
    }
    rows
}

/// What a table states: how many rows, what span of time, and the levels it
/// stays between.
fn table_readouts(shape: &SourceSpec, unit: &str) -> Vec<Readout> {
    let Some(Ok(table)) = Table::of(shape) else {
        return Vec::new();
    };
    let (low, high) = table.level_range();
    vec![
        readout("rows", Reading::Count(table.rows())),
        readout("span", amount(table.span(), "s")),
        readout("min", amount(low, unit)),
        readout("max", amount(high, unit)),
    ]
}

/// What a table's repeat does.
fn repeat_reading(repeat_from: Option<f64>) -> Reading {
    match repeat_from {
        Some(knot) => Reading::From(knot),
        None => Reading::Words("never".to_owned()),
    }
}

/// The RMS of one drawn realisation about its own mean, over the window.
fn drawn_rms(drawn: &SourceSpec, window: PreviewWindow) -> Option<f64> {
    let SourceSpec::Pwl { points, delay, .. } = drawn else {
        return None;
    };
    let levels = points
        .iter()
        .filter(|(time, _)| (window.start..=window.stop).contains(&(delay + time)))
        .map(|(_, level)| *level)
        .collect::<Vec<_>>();
    if levels.len() < 2 {
        return None;
    }
    let count = levels.len() as f64;
    let mean = levels.iter().sum::<f64>() / count;
    let variance = levels
        .iter()
        .map(|level| (level - mean).powi(2))
        .sum::<f64>()
        / count;
    Some(variance.sqrt())
}

/// Whether a resolved `PULSE` is a single zero-width triangle: no width, and a
/// period that never comes round within the run.
fn is_one_triangle(width: f64, period: f64, timing: PreviewTiming) -> bool {
    width <= 0.0 && (period == 0.0 || period >= timing.tstop)
}

/// The `PULSE` timing this transient resolves, in card order.
fn pulse_timing(spec: &SourceSpec, timing: PreviewTiming) -> Option<(f64, f64, f64, f64, f64)> {
    VoltageSources::resolve_source_pulse_timing_with_defaults(
        spec,
        timing.tstep,
        timing.tstop,
        timing.rules,
    )
}

/// The `EXP` timing this transient resolves, in card order: TD1, TAU1, TD2,
/// TAU2. Every one of the four has a substitution the card does not show, and
/// the fit span, the guides, the readouts and the breakpoints all have to be
/// looking at the same four numbers.
fn exp_timing(spec: &SourceSpec, timing: PreviewTiming) -> (f64, f64, f64, f64) {
    VoltageSources::resolve_source_exp_timing_with_defaults(
        spec,
        timing.step_for(spec),
        timing.tstop,
        timing.tmax,
        timing.rules,
    )
    .expect("EXP source")
}

fn sin_frequency(frequency: f64, timing: PreviewTiming) -> f64 {
    VoltageSources::resolve_sin_frequency_with_dialect(
        frequency,
        timing.tstep,
        timing.tstop,
        timing.rules,
    )
}

fn sffm_parameters(
    carrier: f64,
    modulation_index: f64,
    signal: f64,
    timing: PreviewTiming,
) -> (f64, f64, f64) {
    VoltageSources::resolve_sffm_parameters_with_dialect(
        carrier,
        modulation_index,
        signal,
        timing.tstep,
        timing.tstop,
        timing.rules,
    )
}

fn am_frequencies(modulating: f64, carrier: f64, timing: PreviewTiming) -> (f64, f64) {
    VoltageSources::resolve_am_frequencies_with_dialect(
        modulating,
        carrier,
        timing.tstep,
        timing.tstop,
        timing.rules,
    )
}

/// A `PAT` or `TRRANDOM` sample interval, falling back to the analysis step
/// exactly as the engine's own timing defaults do.
fn resolved_sample(sample: f64, timing: PreviewTiming) -> f64 {
    if sample.is_finite() && sample > 0.0 {
        sample
    } else {
        timing.tstep
    }
}

/// The bits of a `PAT` pattern, without the leading `B` marker the card
/// carries.
fn pattern_bits(data: &str) -> &str {
    let trimmed = data.trim();
    trimmed
        .strip_prefix('B')
        .or_else(|| trimmed.strip_prefix('b'))
        .unwrap_or(trimmed)
}

/// The steepest segment of an authored point list, or `None` where two
/// points share a time and change level: a step, steeper than any slope.
fn max_slew(points: &[(f64, f64)]) -> Option<f64> {
    points.windows(2).try_fold(0.0_f64, |steepest, pair| {
        let step = pair[1].0 - pair[0].0;
        let rise = (pair[1].1 - pair[0].1).abs();
        if step > 0.0 {
            Some(steepest.max(rise / step))
        } else if rise > 0.0 {
            None
        } else {
            Some(steepest)
        }
    })
}

/// The file's own name, which is what a one-line readout has room for.
fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
        .to_owned()
}

/// What `TRRANDOM`'s integer TYPE selects.
///
/// The words are the property sheet's; the integer is what the card carries.
const fn distribution_label(distribution: u8) -> &'static str {
    match distribution {
        1 => "uniform",
        2 => "Gaussian",
        3 => "exponential",
        4 => "Poisson",
        _ => "unknown",
    }
}

/// What `PARAM1` means under each distribution.
const fn distribution_parameter_label(distribution: u8) -> &'static str {
    match distribution {
        1 => "range",
        2 => "σ",
        3 => "mean",
        4 => "λ",
        _ => "PARAM1",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ComponentType;

    fn definition(kind: ComponentType, value: &str, params: &str) -> StimulusDefinition {
        let mut definition = StimulusDefinition::new("probe", kind).expect("placeable");
        definition.value = value.to_owned();
        definition.params = params.to_owned();
        definition
    }

    fn timing(tstop: f64) -> PreviewTiming {
        PreviewTiming {
            tstep: tstop / 1000.0,
            tstop,
            from_analysis: true,
            ..PreviewTiming::default()
        }
    }

    fn readout(realization: &StimulusRealization, label: &str) -> String {
        realization
            .derived
            .iter()
            .find(|row| row.label == label)
            .map(|row| row.reading.text(4))
            .unwrap_or_else(|| panic!("no {label} readout in {:?}", realization.derived))
    }

    fn guide(realization: &StimulusRealization, label: &str) -> Option<f64> {
        realization
            .guides
            .iter()
            .find(|guide| guide.label == label)
            .map(|guide| guide.time)
    }

    #[test]
    fn pat_preview_centres_only_changed_bits_after_a_long_advance() {
        let spec = rspice_core::netlist::parse_source_spec_text(
            "PAT(1 0 -18014398509481984 .25 .5 1 b110) R=-1",
            0,
            &rspice_core::netlist::ParamContext::new(),
        )
        .unwrap();
        // 2^54 leaves one second of phase in a three-bit pattern.
        let points = breakpoints_between(&spec, timing(3.), 0., 2.125, 4);
        assert_eq!(points.times, [0.75, 1.25, 1.875, 2.]);
        assert!(points.saturated);
    }

    #[test]
    fn advanced_pulse_fall_preview_keeps_clocks_between_plot_columns() {
        let start = 2.0_f64.powi(-42);
        let fall = 2.0_f64.powi(-50);
        let timing = timing(2.0 * start);
        for period in [0.0, 2048.0] {
            let spec = SourceSpec::Pulse {
                v1: 0.0,
                v2: 1.0,
                delay: -1024.0,
                rise: 0.5,
                fall,
                width: 1023.5 + start,
                period,
                pulse_count: 0.0,
                width_defaults_to_zero: false,
                timing_rule: Default::default(),
            };
            let timing = PreviewTiming {
                rules: rspice_core::config::SpiceDialect::Xyce.into(),
                ..timing
            };
            let points = breakpoints_between(&spec, timing, 0.0, timing.tstop, 4);
            assert_eq!(points.times, [start, start + fall]);
            let marks = guides(&spec, timing);
            assert!(marks.iter().any(|g| g.label == "PW" && g.time == start));
            assert!(
                marks
                    .iter()
                    .any(|g| g.label == "TF" && g.time == start + fall)
            );
            assert_eq!(evaluate_at(&spec, start + fall / 2.0, timing), 0.5);
        }
    }

    #[test]
    fn advanced_pulse_fall_preview_keeps_the_cycle_active_at_the_zoom_start() {
        let reset = 2.0_f64.powi(-42);
        let start = reset - reset / 32.0;
        let fall = reset / 256.0;
        let spec = SourceSpec::Pulse {
            v1: 0.0,
            v2: 1.0,
            delay: -1024.0,
            rise: 0.5 - reset / 32.0,
            fall,
            width: 1023.5 + reset,
            period: 1024.0 + reset,
            pulse_count: 0.0,
            width_defaults_to_zero: false,
            timing_rule: Default::default(),
        };
        let in_window =
            |from, budget| breakpoints_between(&spec, timing(1e-11), from, 1e-11, budget);
        let from = reset - reset / 16.0;
        assert_eq!(in_window(from, 3).times, [start, start + fall, reset]);
        assert!(in_window(from, 2).saturated);
        assert_eq!(in_window(reset, 1).times, [reset]);
    }

    #[test]
    fn pulse_preview_skips_expired_periods_before_the_window() {
        let spec = rspice_core::netlist::parse_source_spec_text(
            "PULSE(0 1 -18014398509481984 .125 .125 .375 1)",
            0,
            &rspice_core::netlist::ParamContext::new(),
        )
        .unwrap();
        let points = breakpoints_between(&spec, timing(3.0), 0.99, 2.125, 6);
        assert_eq!(points.times, [1., 1.125, 1.5, 1.625, 2., 2.125]);
        assert!(!points.saturated);

        let tiny = rspice_core::netlist::parse_source_spec_text(
            "PULSE(0 1 0 1e-18 1e-18 1e-18 5e-18)",
            0,
            &rspice_core::netlist::ParamContext::new(),
        )
        .unwrap();
        assert!(breakpoints_between(&tiny, timing(3.), 1., 2., 8).saturated);

        let deck = rspice_core::netlist::Netlist::parse(
            "cutoff\n.options rspice_dialect=qspice\nV1 n 0 PULSE(0 1 0 1 1 4 8 .25)\n.end",
        )
        .unwrap();
        let rspice_core::netlist::ElementKind::VoltageSource(q) = &deck.elements[0].kind else {
            panic!("expected a source");
        };
        let points = breakpoints_between(q, timing(3.), 1.5, 3., 2);
        assert_eq!(points.times, [2.0_f64.next_down(), 2.0]);
        assert_eq!(evaluate_at(q, points.times[0], timing(3.)), 1.0);
        assert_eq!(evaluate_at(q, points.times[1], timing(3.)), 0.0);
    }

    /// `PULSE(V1 V2 TD TR TF 0)` resolves to PER = TSTOP, one zero-width
    /// triangle, and the strip has to say so rather than computing a duty
    /// cycle from the fields the card shows.
    #[test]
    fn a_zero_width_pulse_reads_zero_width_and_one_triangle() {
        let spec = rspice_core::netlist::parse_source_spec_text(
            "PULSE(0 5 0 1n 1n 0)",
            0,
            &rspice_core::netlist::ParamContext::new(),
        )
        .expect("spec");
        let timing = timing(1e-3);
        let (_, rise, fall, width, period) =
            pulse_timing(&spec, timing).expect("a pulse resolves its timing");

        assert_eq!(width, 0.0);
        assert!((period - timing.tstop).abs() < 1e-18);
        assert!((fit_span(&spec, timing) - (rise + fall) * 4.0).abs() < 1e-18);
    }

    #[test]
    fn an_authored_pulse_states_its_period_and_duty() {
        let record = definition(
            ComponentType::VoltageSourcePulse,
            "0",
            "v2=5 tr=1u tf=1u pw=500u per=1m",
        );
        let realization = StimulusRealization::of(
            &record,
            SpanChoice::Fit,
            timing(1e-2),
            &PreviewVariables::none(),
            None,
        );

        assert_eq!(readout(&realization, "PER"), "1 ms");
        // PW / PER, as the duty cycle field states it: the edges are not
        // counted into the width.
        assert_eq!(readout(&realization, "duty"), "50 %");
        assert_eq!(readout(&realization, "Δ"), "5 V");
        assert_eq!(guide(&realization, "PER"), Some(1e-3));
    }

    /// A pulse with no period plays once, and the strip says so: it read
    /// "PER 6 ms · duty 0.01667 %" off the run's end, beside a Period field
    /// that says the pulse has no period.
    #[test]
    fn a_pulse_with_no_period_reads_one_pulse_and_no_duty() {
        let record = definition(ComponentType::VoltageSourcePulse, "0", "v2=1 pw=1u");
        let realization = StimulusRealization::of(
            &record,
            SpanChoice::Fit,
            timing(6e-3),
            &PreviewVariables::none(),
            None,
        );

        assert_eq!(readout(&realization, "PER"), "one pulse");
        assert!(
            realization.derived.iter().all(|row| row.label != "duty"),
            "{:?}",
            realization.derived
        );
        assert_eq!(guide(&realization, "PER"), None);
    }

    fn ngspice_timing(tstop: f64) -> PreviewTiming {
        PreviewTiming {
            rules: rspice_core::config::SpiceDialect::Ngspice.into(),
            ..timing(tstop)
        }
    }

    /// An omitted SIN frequency is `1 / TSTOP` under the ngspice dialect, so
    /// the strip's `f` is a property of the reading transient and not of the
    /// card. RSpice's own rules run it at 0 Hz, as LTspice does.
    #[test]
    fn an_omitted_sine_frequency_reads_the_plans_rules() {
        let spec = rspice_core::netlist::parse_source_spec_text(
            "SIN(0 1)",
            0,
            &rspice_core::netlist::ParamContext::new(),
        )
        .expect("spec");
        assert!((sin_frequency_of(&spec, ngspice_timing(1e-3)) - 1e3).abs() < 1e-6);
        assert!((sin_frequency_of(&spec, ngspice_timing(1e-1)) - 10.0).abs() < 1e-9);
        assert_eq!(sin_frequency_of(&spec, timing(1e-3)), 0.0);
    }

    fn sin_frequency_of(spec: &SourceSpec, timing: PreviewTiming) -> f64 {
        let SourceSpec::Sin { frequency, .. } = spec else {
            panic!("a SIN card parses as a SIN spec");
        };
        sin_frequency(*frequency, timing)
    }

    /// An SFFM carrier or modulating frequency authored as zero is read as
    /// omitted and becomes `1 / TSTOP`, as QSPICE reads it.
    #[test]
    fn an_sffm_carrier_of_zero_reads_the_engine_substitution() {
        let record = definition(
            ComponentType::VoltageSourceSffm,
            "0",
            "va=1 fc=0 mdi=0 fm=0",
        );
        let realization = StimulusRealization::of(
            &record,
            SpanChoice::Fit,
            timing(1e-3),
            &PreviewVariables::none(),
            None,
        );

        assert_eq!(readout(&realization, "FC"), "1 kHz");
        assert_eq!(readout(&realization, "FM"), "1 kHz");
    }

    #[test]
    fn ltspice_exp_preview_uses_the_authored_maximum_step() {
        let spec = SourceSpec::Exp {
            v1: 0.0,
            v2: 1.0,
            td1: 1.0,
            tau1: 0.0,
            td2: 0.0,
            tau2: f64::NAN,
            timing_rule: rspice_core::netlist::ExpTimingRule::Ltspice,
        };
        let timing = PreviewTiming {
            tstep: 0.1,
            tmax: Some(2.0),
            ..timing(8.0)
        };
        assert_eq!(exp_timing(&spec, timing), (1.0, 0.002, 1.002, 0.002));
        assert_eq!(
            breakpoints_between(&spec, timing, 0.0, 8.0, 2).times,
            [1.0, 1.002]
        );
        assert!((evaluate_at(&spec, 1.002, timing) + (-1.0_f64).exp_m1()).abs() < 1e-12);
        // The setup uses a positive fallback for both automatic TSTEP and
        // unresolved expressions. Only a written zero selects TMAX / 1000.
        let automatic = PreviewTiming {
            automatic_step: true,
            unread_step: true,
            tstep: PreviewTiming::default().tstep,
            ..timing
        };
        assert_eq!(exp_timing(&spec, automatic), exp_timing(&spec, timing));
        assert_eq!(
            evaluate_at(&spec, 1.002, automatic),
            evaluate_at(&spec, 1.002, timing)
        );
        let unresolved = PreviewTiming {
            automatic_step: false,
            ..automatic
        };
        assert_eq!(exp_timing(&spec, unresolved).1, unresolved.tstep);

        let deck = rspice_core::netlist::Netlist::parse(
            "train\n.options rspice_dialect=ltspice\nV1 n 0 EXP(0 1 1 0 0 0 5)\n.end",
        )
        .unwrap();
        let rspice_core::netlist::ElementKind::VoltageSource(train) = &deck.elements[0].kind else {
            panic!("expected a source");
        };
        assert_eq!(onset(train, automatic), 1.0);
        assert_eq!(
            breakpoints_between(train, automatic, 0.0, 8.0, 4).times,
            [1.0, 1.002, 6.0, 1.002 + 5.0],
        );
        assert!((evaluate_at(train, 1.002 + 5.0, automatic) + (-1.0_f64).exp_m1()).abs() < 1e-12);
    }

    #[test]
    fn exp_train_preview_marks_both_sides_of_resets() {
        let timing = timing(20.0);
        let shape = |profile, args| {
            let deck = rspice_core::netlist::Netlist::parse(&format!(
                "train\n.options rspice_dialect={profile}\nV1 n 0 EXP(0 1 {args})\n.end"
            ))
            .unwrap();
            let rspice_core::netlist::ElementKind::VoltageSource(spec) = &deck.elements[0].kind
            else {
                panic!("expected a source");
            };
            spec.clone()
        };
        let lt = shape("ltspice", "-1 1 1 1 5 2 8");
        assert!(
            guides(&lt, timing)
                .iter()
                .any(|g| g.time == 5.0 && g.label == "PER")
        );
        assert_eq!(
            breakpoints_between(&lt, timing, 2.5, 5.5, 5).times,
            [3.0, 3.0_f64.next_up(), 4.0, 5.0, 5.0_f64.next_up()]
        );
        let drop = shape("ltspice", "1 0.5 2 0.5 5 2 8");
        assert_eq!(
            breakpoints_between(&drop, timing, 4.5, 5.5, 2).times,
            [5.0, 5.0_f64.next_up()]
        );
        let q = shape("qspice", "1 1 5 2 7");
        assert_eq!(
            breakpoints_between(&q, timing, 14.5, 15.5, 2).times,
            [15.0_f64.next_down(), 15.0]
        );
        for (profile, args, expected) in [
            ("ltspice", "0 1 -1 1 5", [0.0, 0.0_f64.next_up()]),
            ("qspice", "1 1 -1 1 5", [1.0_f64.next_down(), 1.0]),
            ("qspice", "1 1 -1 1", [1.0_f64.next_down(), 1.0]),
        ] {
            let spec = shape(profile, args);
            let clocks = breakpoints_between(&spec, timing, 0.0, 2.0, 2);
            assert!(!clocks.saturated);
            assert_eq!(clocks.times, expected);
            assert_eq!(evaluate_at(&spec, expected[0], timing), 0.0);
            assert_eq!(evaluate_at(&spec, expected[1], timing), (-1.0_f64).exp_m1());
        }
    }

    #[test]
    fn exp_preview_captures_the_outgoing_value_of_a_jump() {
        use rspice_core::netlist::ExpTimingRule::{Ltspice, Qspice};
        let timing = timing(5.0);
        for (timing_rule, tau1, td2, outgoing) in [
            (Ltspice, 1.0, -1.0, (-2.0_f64).exp_m1()),
            (Qspice, 0.0, 2.0, 1.0),
        ] {
            let spec = SourceSpec::Exp {
                v1: 0.0,
                v2: 1.0,
                td1: 1.0,
                tau1,
                td2,
                tau2: 1.0,
                timing_rule,
            };
            let clocks = breakpoints_between(&spec, timing, 0.0, 2.0, 2);
            assert_eq!(clocks.times, [1.0, 1.0_f64.next_up()]);
            assert_eq!(evaluate_at(&spec, clocks.times[0], timing), 0.0);
            assert!((evaluate_at(&spec, clocks.times[1], timing) - outgoing).abs() < 1e-14);
        }
    }

    #[test]
    fn exp_preview_uses_the_card_profile_for_the_first_edge_and_guides() {
        use rspice_core::netlist::ExpTimingRule::{Ltspice, Qspice};
        let source = |timing_rule| SourceSpec::Exp {
            v1: 0.0,
            v2: 1.0,
            td1: 10.0,
            tau1: 1.0,
            td2: 2.0,
            tau2: 1.0,
            timing_rule,
        };
        let timing = timing(20.0);
        let lt = source(Ltspice);
        assert_eq!(onset(&lt, timing), 2.0);
        assert_eq!(
            breakpoints_between(&lt, timing, 0.0, 20.0, 2).times,
            [2.0, 10.0]
        );
        let q = source(Qspice);
        assert_eq!(
            breakpoints_between(&q, timing, 0.0, 20.0, 2).times,
            [10.0, 12.0]
        );
        assert!(
            guides(&q, timing)
                .iter()
                .any(|guide| guide.time == 12.0 && guide.label == "TD1+TD2")
        );
    }

    /// A zero time constant is TSTEP under the ngspice dialect and an ideal
    /// step under RSpice's own rules; the strip states whichever ran.
    #[test]
    fn an_exponential_reads_the_time_constants_the_engine_substitutes() {
        let record = definition(
            ComponentType::VoltageSourceExp,
            "0",
            "v2=1 tau1=0 td2=5u tau2=0",
        );
        let ngspice = StimulusRealization::of(
            &record,
            SpanChoice::Fit,
            ngspice_timing(1e-3),
            &PreviewVariables::none(),
            None,
        );
        assert_eq!(readout(&ngspice, "τ rise"), "1 µs");
        assert_eq!(readout(&ngspice, "τ fall"), "1 µs");

        let own = StimulusRealization::of(
            &record,
            SpanChoice::Fit,
            timing(1e-3),
            &PreviewVariables::none(),
            None,
        );
        assert_eq!(readout(&own, "τ rise"), "0 s");
        assert_eq!(readout(&own, "τ fall"), "0 s");
    }

    #[test]
    fn a_pwl_table_reads_its_points_span_and_steepest_segment() {
        let record = definition(ComponentType::VoltageSourcePwl, "0 0 1m 5 6m 5", "");
        let realization = StimulusRealization::of(
            &record,
            SpanChoice::Fit,
            timing(1e-2),
            &PreviewVariables::none(),
            None,
        );

        assert_eq!(readout(&realization, "rows"), "3");
        assert_eq!(readout(&realization, "span"), "6 ms");
        assert_eq!(readout(&realization, "max slew"), "5 kV/s");
        assert_eq!(readout(&realization, "repeats"), "never");
        assert_eq!(realization.markers.len(), 3);
        assert_eq!(realization.markers[1].index, 1);
    }

    /// The points a new list plays are its own to drag, though none is
    /// written yet.
    #[test]
    fn a_new_point_list_marks_the_points_it_plays() {
        for kind in [
            ComponentType::VoltageSourcePwl,
            ComponentType::CurrentSourcePwl,
        ] {
            let realization = StimulusRealization::of(
                &definition(kind, "", ""),
                SpanChoice::Fit,
                timing(1e-2),
                &PreviewVariables::none(),
                None,
            );
            let times = realization.markers.iter().map(|marker| marker.time);
            assert_eq!(times.collect::<Vec<_>>(), [0.0, 1e-6, 2e-6], "{kind:?}");
        }
    }

    #[test]
    fn a_repeat_reads_its_time_in_the_readers_digits() {
        let repeat = repeat_reading(Some(1.234_567e-3));
        assert_eq!(repeat.text(3), "from 1.23 ms");
        assert_eq!(repeat.text(6), "from 1.23457 ms");
        assert_eq!(repeat_reading(Some(2e-6)).text(6), "from 2 µs");
    }

    #[test]
    fn a_pattern_reads_its_bit_count_rate_and_repeat() {
        let record = definition(
            ComponentType::VoltageSourcePat,
            "5",
            "vlo=0 data=B00111 tsample=200u",
        );
        let realization = StimulusRealization::of(
            &record,
            SpanChoice::Fit,
            timing(1e-2),
            &PreviewVariables::none(),
            None,
        );

        assert_eq!(readout(&realization, "bits"), "5");
        assert_eq!(readout(&realization, "rate"), "5 kb/s");
        assert_eq!(readout(&realization, "pattern"), "1 ms");
    }

    /// A noise source draws one realisation of the engine's own train, with
    /// the seed and the source name a run of it uses, and a band three times
    /// its white RMS either side of its level.
    #[test]
    fn a_noise_source_draws_one_realisation_of_its_train() {
        let record = definition(ComponentType::VoltageSourceNoise, "20u", "nt=1u");
        let realization = StimulusRealization::of(
            &record,
            SpanChoice::Fit,
            timing(1e-3),
            &PreviewVariables::none(),
            None,
        );

        assert_eq!(realization.defect, None);
        let WaveformTrace::Curve(points) = &realization.trace else {
            panic!("a 240-sample draw is a curve: {:?}", realization.trace);
        };
        assert!(points.len() > 100, "{} points", points.len());
        let (low, high) = points.iter().fold(
            (f64::INFINITY, f64::NEG_INFINITY),
            |(low, high), (_, value)| (low.min(*value), high.max(*value)),
        );
        assert!(high > low, "a drawn train is not a flat line");
        assert!(high.abs() < 20e-6 * 6.0 && low.abs() < 20e-6 * 6.0);
        let realisation = realization.realisation.clone().expect("one realisation");
        let (below, above) = realisation.band.expect("a noise band");
        assert!((below + 60e-6).abs() < 1e-15 && (above - 60e-6).abs() < 1e-15);
        assert_eq!(readout(&realization, "white RMS"), "20 µV");
        assert_eq!(readout(&realization, "NT"), "1 µs");
    }

    #[test]
    fn a_random_source_names_its_distribution_and_that_parameters_meaning() {
        let record = definition(
            ComponentType::VoltageSourceRandom,
            "500u",
            "type=gaussian param1=2m param2=0",
        );
        let realization = StimulusRealization::of(
            &record,
            SpanChoice::Fit,
            timing(1e-3),
            &PreviewVariables::none(),
            None,
        );

        assert_eq!(readout(&realization, "type"), "Gaussian");
        assert_eq!(readout(&realization, "TS"), "500 µs");
        assert_eq!(readout(&realization, "σ"), "2 mV");
    }

    /// A level held by a design variable the active test does not define is
    /// not drawn as a flat zero: the realization names the variable.
    #[test]
    fn a_design_variable_the_test_does_not_define_is_named_in_a_sentence() {
        let record = definition(ComponentType::VoltageSource, "{VSUP}", "");
        let realization = StimulusRealization::of(
            &record,
            SpanChoice::Fit,
            timing(1e-3),
            &PreviewVariables::none(),
            None,
        );

        assert_eq!(
            realization.defect.as_deref(),
            Some("VSUP is not defined in the active test.")
        );
        assert!(realization.variables.is_empty());
    }

    #[test]
    fn a_dc_level_reads_its_operating_point_and_is_stated_not_drawn() {
        let record = definition(ComponentType::VoltageSource, "1.8", "");
        let realization = StimulusRealization::of(
            &record,
            SpanChoice::Fit,
            timing(1e-3),
            &PreviewVariables::none(),
            None,
        );

        assert_eq!(readout(&realization, "OP"), "1.8 V");
        assert!(realization.level_only);
        assert_eq!(realization.window.stop, 1e-3);
    }

    /// A transient window holding hundreds of cycles is measured, and the rules
    /// that label a family's breakpoints collapse to the ones the window can
    /// still tell apart: TD, TR, PW, TF and PER all land inside the first
    /// column of a five-hundred-cycle band, and five labels on one column is
    /// five labels on top of each other.
    #[test]
    fn a_many_cycle_transient_window_bands_the_curve_and_keeps_one_guide() {
        let record = definition(
            ComponentType::VoltageSourcePulse,
            "1",
            "v2=5 td=100u tr=1n tf=1n pw=1u per=2u",
        );
        let realization = StimulusRealization::of(
            &record,
            SpanChoice::Transient,
            timing(1e-3),
            &PreviewVariables::none(),
            None,
        );

        assert_eq!(
            realization.trace.caption().as_deref(),
            Some("500 cycles \u{b7} envelope")
        );
        assert_eq!(realization.guides.len(), 1);
        // `100u` is a hundred times a millionth, which is not the same float as
        // `1e-4`; the guide is the engine's own resolved delay, so it is read
        // to within a picosecond rather than bit for bit.
        assert!(
            guide(&realization, "TD").is_some_and(|time| (time - 1e-4).abs() < 1e-12),
            "{:?}",
            realization.guides
        );
        let readouts = realization.readouts.expect("a band has readouts");
        assert_eq!((readouts.minimum, readouts.maximum), (1.0, 5.0));
    }

    /// The same definition over a typed window of one period is a curve, and
    /// says nothing about cycles because there is one.
    #[test]
    fn one_period_of_the_same_train_is_a_curve() {
        let record = definition(
            ComponentType::VoltageSourcePulse,
            "1",
            "v2=5 td=100u tr=1n tf=1n pw=1u per=2u",
        );
        let realization = StimulusRealization::of(
            &record,
            SpanChoice::Window {
                start: 100e-6,
                stop: 102e-6,
            },
            timing(1e-3),
            &PreviewVariables::none(),
            None,
        );

        assert_eq!(
            (realization.window.start, realization.window.stop),
            (100e-6, 102e-6)
        );
        assert_eq!(realization.trace.caption(), None);
    }

    fn spec_of(kind: ComponentType, value: &str, params: &str) -> SourceSpec {
        let record = definition(kind, value, params);
        StimulusSource::of(&record)
            .spec(None, &PreviewVariables::none())
            .expect("the card parses")
    }

    fn spans(window: PreviewWindow) -> (f64, f64) {
        (window.start, window.stop)
    }

    fn close(actual: (f64, f64), expected: (f64, f64)) -> bool {
        (actual.0 - expected.0).abs() < 1e-12 && (actual.1 - expected.1).abs() < 1e-12
    }

    /// A 1 MHz sine over a 1 ms run is a thousand cycles, which a preview can
    /// only paint as a solid band. It is drawn over its first three periods
    /// instead, as a line that swings its whole amplitude.
    #[test]
    fn a_sine_the_run_holds_a_thousand_cycles_of_is_drawn_over_three_periods() {
        let spec = spec_of(ComponentType::VoltageSourceSin, "0", "va=1 freq=1Meg");
        let window = legible_window(&[&spec], timing(1e-3), 96);

        assert!(close(spans(window), (0.0, 3e-6)), "{window:?}");
        let trace = sample_trace(&spec, window, timing(1e-3));
        assert!(matches!(trace, WaveformTrace::Curve(_)), "{trace:?}");
        let readouts = trace.readouts().expect("readouts");
        assert!((readouts.maximum - 1.0).abs() < 1e-2, "{readouts:?}");
        assert!((readouts.minimum + 1.0).abs() < 1e-2, "{readouts:?}");
    }

    /// A delay that would squeeze three periods into a sliver of the window
    /// starts the window just before the delay ends.
    #[test]
    fn a_long_delay_starts_the_window_just_before_the_waveform() {
        let spec = spec_of(
            ComponentType::VoltageSourceSin,
            "0",
            "va=1 freq=1Meg td=500u",
        );
        let window = legible_window(&[&spec], timing(1e-3), 96);

        assert!(close(spans(window), (499.7e-6, 503e-6)), "{window:?}");
        let trace = sample_trace(&spec, window, timing(1e-3));
        assert!(matches!(trace, WaveformTrace::Curve(_)), "{trace:?}");
    }

    /// A short delay is part of the window: the periods are counted from the
    /// start of the run, after it.
    #[test]
    fn a_pulse_trains_window_runs_two_periods_past_a_short_delay() {
        let spec = spec_of(
            ComponentType::VoltageSourcePulse,
            "0",
            "v2=5 td=1u tr=1n tf=1n pw=1u per=2u",
        );
        let window = legible_window(&[&spec], timing(1e-3), 96);

        assert!(close(spans(window), (0.0, 5e-6)), "{window:?}");
    }

    /// Two waveforms drawn one over the other share one window, the union of
    /// their own, over which both still read as lines.
    #[test]
    fn two_fast_waveforms_share_the_union_of_their_windows() {
        let pulse = spec_of(
            ComponentType::VoltageSourcePulse,
            "5",
            "v2=1 tr=1n tf=1n pw=1u per=2u",
        );
        let sine = spec_of(ComponentType::VoltageSourceSin, "0", "va=1 freq=1Meg");
        let window = legible_window(&[&pulse, &sine], timing(1e-3), 96);

        assert!(close(spans(window), (0.0, 4e-6)), "{window:?}");
        for spec in [&pulse, &sine] {
            let trace = sample_trace(spec, window, timing(1e-3));
            assert!(matches!(trace, WaveformTrace::Curve(_)), "{trace:?}");
        }
    }

    /// A repeating table delayed by 100 µs is drawn from just before its
    /// delay over two and a half passes, not from zero, where its hundred and
    /// fifty passes were squeezed into the end of the plot; a table that
    /// plays once is drawn over its span and a twentieth more.
    #[test]
    fn a_delayed_repeating_table_is_drawn_over_two_and_a_half_passes_at_its_delay() {
        let repeating = spec_of(
            ComponentType::VoltageSourcePwl,
            "0 0 0.5u 1 1u 0",
            "td=100u r=0",
        );
        let window = legible_window(&[&repeating], timing(1e-3), 96);
        assert!(close(spans(window), (99.75e-6, 102.5e-6)), "{window:?}");
        let trace = sample_trace(&repeating, window, timing(1e-3));
        assert!(matches!(trace, WaveformTrace::Curve(_)), "{trace:?}");

        let once = spec_of(ComponentType::VoltageSourcePwl, "0 0 1m 5 2m 5", "");
        let window = legible_window(&[&once], timing(1e-3), 96);
        assert!(close(spans(window), (0.0, 2.1e-3)), "{window:?}");
    }

    /// Each point of a table marks the times a drag may move it between: its
    /// neighbours' times, never before the delay; and the last point of a
    /// repeating table must stay after the time it repeats from.
    #[test]
    fn a_table_point_is_held_between_its_neighbours_and_after_the_repeat() {
        let table = spec_of(
            ComponentType::VoltageSourcePwl,
            "0 0 1m 5 3m 0",
            "td=2m r=0",
        );
        let marked = markers(&table, "0 0 1m 5 3m 0");
        let near =
            |found: f64, expected: f64| found == expected || (found - expected).abs() < 1e-12;
        let expected = [
            ((2e-3, 3e-3), None),
            ((2e-3, 5e-3), None),
            ((3e-3, f64::INFINITY), Some(2e-3)),
        ];
        assert_eq!(marked.len(), expected.len(), "{marked:?}");
        for (marker, ((earliest, latest), after)) in marked.iter().zip(expected) {
            assert!(
                near(marker.reach.0, earliest)
                    && near(marker.reach.1, latest)
                    && marker.after.is_some() == after.is_some()
                    && marker
                        .after
                        .zip(after)
                        .is_none_or(|(found, at)| near(found, at)),
                "{marker:?}"
            );
        }
    }

    /// Every table the engine reads one token per value offers its points as
    /// handles, however it is separated. A cell that holds an expression
    /// keeps it, so its point has no handle on that axis.
    #[test]
    fn a_table_offers_a_handle_on_each_number_it_writes() {
        let table = spec_of(ComponentType::VoltageSourcePwl, "0 0 1m 5 6m 5", "");
        let moves = |written: &str| {
            markers(&table, written)
                .iter()
                .map(|marker| (marker.time_moves, marker.level_moves))
                .collect::<Vec<_>>()
        };
        let numbers = vec![(true, true); 3];
        assert_eq!(moves("0 0 1m 5 6m 5"), numbers);
        assert_eq!(moves("0,0 1m,5 (6m 5)"), numbers);
        assert_eq!(
            moves("0 0 {0.5m + 0.5m} 5 6m vdd"),
            [(true, true), (false, true), (true, false)]
        );
        assert_eq!(moves("0 0 1m 5"), [], "a token is missing");
    }

    /// A 10 Gbit/s pattern is drawn over a few dozen bits, not over the whole
    /// run, where its ten million bits fill the plot as one solid block.
    #[test]
    fn a_fast_bit_pattern_is_drawn_over_a_legible_number_of_bits() {
        let prbs = rspice_core::netlist::parse_source_spec_text(
            "LFSR (0 1 0 10p 10p 10g 3 [7, 6])",
            0,
            &rspice_core::netlist::ParamContext::new(),
        )
        .expect("a PRBS7 the engine reads");
        let window = legible_window(&[&prbs], timing(1e-3), 480);
        let bits = (window.stop - window.start) / 100e-12;
        assert!(
            (LEGIBLE_BITS as f64..=LEGIBLE_BITS as f64 * 1.2).contains(&bits),
            "{window:?}"
        );
        let trace = sample_trace(&prbs, window, timing(1e-3));
        assert!(matches!(trace, WaveformTrace::Curve(_)), "{trace:?}");
    }

    /// A clock that keeps running beside one delayed by 100 µs is drawn at the
    /// delay, where both read as clocks: a window from zero would hold fifty
    /// cycles of the first and paint it as a band.
    #[test]
    fn a_running_clock_beside_a_delayed_one_shares_the_delayed_window() {
        let running = spec_of(
            ComponentType::VoltageSourcePulse,
            "5",
            "v2=1 tr=1n tf=1n pw=1u per=2u",
        );
        let delayed = spec_of(
            ComponentType::VoltageSourcePulse,
            "0",
            "v2=1.8 td=100u tr=1n tf=1n pw=1u per=2u",
        );
        let window = legible_window(&[&running, &delayed], timing(1e-3), 96);

        assert!(close(spans(window), (99.6e-6, 104e-6)), "{window:?}");
        for spec in [&running, &delayed] {
            let trace = sample_trace(spec, window, timing(1e-3));
            assert!(matches!(trace, WaveformTrace::Curve(_)), "{trace:?}");
        }
    }

    /// A single step does not repeat, so beside a delayed clock the window
    /// still starts at zero, where the step is.
    #[test]
    fn a_one_shot_step_beside_a_delayed_clock_keeps_the_window_from_zero() {
        let step = spec_of(ComponentType::VoltageSourcePwl, "0 0 1u 1 2u 1", "");
        let delayed = spec_of(
            ComponentType::VoltageSourcePulse,
            "0",
            "v2=1.8 td=100u tr=1n tf=1n pw=1u per=2u",
        );
        let window = legible_window(&[&step, &delayed], timing(1e-3), 96);

        assert!(close(spans(window), (0.0, 104e-6)), "{window:?}");
    }

    /// A pulse whose period is longer than the run, delayed by 100 µs, is
    /// drawn through one whole period after its delay, in the editor's Fit
    /// and in every surface that uses the legible window.
    #[test]
    fn a_pulse_delayed_by_100_us_is_drawn_through_one_full_period() {
        let record = definition(
            ComponentType::VoltageSourcePulse,
            "0",
            "v2=5 td=100u tr=1u tf=1u pw=500u per=2m",
        );
        let realization = StimulusRealization::of(
            &record,
            SpanChoice::Fit,
            timing(1e-3),
            &PreviewVariables::none(),
            None,
        );
        assert!(
            realization.window.start <= 100e-6,
            "{:?}",
            realization.window
        );
        assert!(
            realization.window.stop >= 100e-6 + 2e-3,
            "{:?}",
            realization.window
        );
        assert_eq!(realization.run_end, Some(1e-3));

        let spec = spec_of(
            ComponentType::VoltageSourcePulse,
            "-10m",
            "v2=10m td=100u tr=1u tf=1u pw=500u per=1m",
        );
        let window = legible_window(&[&spec], timing(1e-3), 96);
        assert!(
            window.start <= 100e-6 && window.stop >= 1.1e-3,
            "{window:?}"
        );
    }

    /// A field holding a design variable is read at the active test's value,
    /// and the realization lists the value it used.
    #[test]
    fn a_design_variable_is_read_at_the_test_value_and_listed() {
        use rspice_simulation_contract::design_variable::DesignVariable;
        use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;
        use rspice_simulation_contract::effective_variables::EffectiveDesignVariables;

        let record = definition(
            ComponentType::VoltageSourcePulse,
            "0",
            "v2={vdd} tr=1u tf=1u pw=500u per=1m",
        );
        let variables =
            PreviewVariables::of(&EffectiveDesignVariables::own(&[DesignVariable::new(
                "VDD",
                "3.3",
                DesignVariableQuantity::Dimensionless,
                "",
                None,
                false,
            )
            .expect("a variable")]));
        let realization =
            StimulusRealization::of(&record, SpanChoice::Fit, timing(1e-3), &variables, None);

        assert_eq!(realization.defect, None);
        let readouts = realization.readouts.expect("a curve");
        assert!((readouts.maximum - 3.3).abs() < 1e-12, "{readouts:?}");
        assert_eq!(
            realization.variables,
            vec![VariableUsed {
                name: "VDD".to_owned(),
                value: 3.3,
            }]
        );
    }
}
