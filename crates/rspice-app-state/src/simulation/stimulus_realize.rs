//! One route from a source to its card, its spec and its waveform.
//!
//! Three implementations of the source families used to exist: the engine's,
//! the Component Properties preview's hand-rolled sampler, and the mockup's.
//! Two of them could be — and were — wrong: an omitted pulse width with
//! authored edges resolves to zero in the engine and to the whole stop time in
//! the other two, so a card that draws one triangle in a run drew a square wave
//! in the dialog and nobody could see the disagreement.
//!
//! This module is the only bridge, and it deliberately owns no semantics:
//!
//! - the card comes from the netlist generator, through the same positional
//!   lists a deck is written with;
//! - the spec comes from `rspice_core::netlist::parse_source_spec_text`, the
//!   parser the engine reads decks with;
//! - the samples come from `VoltageSources::evaluate_source_spec_at_time_with_dialect`,
//!   the evaluator a transient steps with.
//!
//! Everything here is plumbing between those three. The judgements it does make
//! are where to *look* — the window, the sample count, and whether that many
//! samples can carry the shape at all ([`trace`]) — and those are choices of
//! x-range and of how the range is measured, never of value.

use rspice_core::circuit::{PreparedSourceSpec, VoltageSources};
use rspice_core::netlist::{SourceRules, SourceSpec};

use std::path::Path;

use crate::state::stimulus_library::definition::StimulusDefinition;
use crate::state::stimulus_library::library::StimulusLibrary;
use crate::state::{Component, ComponentType};
use rspice_design::stimulus_library::definition::StoredDataFile;
use rspice_simulation::netlist_gen::{NetlistSourceData, NetlistSourceHost, TableRoute};

/// The two nets a source is realized against when nobody is asking about a
/// particular sheet.
///
/// A preview cares about the waveform, not the topology, so the nets are named
/// rather than resolved. They appear in the card text and nowhere else.
pub const DETACHED_NETS: [&str; 2] = ["p", "n"];

/// The card this placed source emits, between these two nets.
///
/// The generator writes it from the project's source data, so this is the
/// same text the deck carries for the same instance — a follower as its
/// stimulus drives it, a data file read from where the run reads it — minus
/// only the companion elements a source's parasitics add beside it, which are
/// separate devices.
pub fn source_card_text(
    component: &Component,
    nets: [&str; 2],
    source_data: NetlistSourceData<'_>,
) -> Result<String, Vec<String>> {
    #[cfg(any(test, feature = "test-support"))]
    rspice_simulation_contract::cost_probe::record(
        rspice_simulation_contract::cost_probe::Derivation::SourceLine,
    );
    rspice_simulation::netlist_gen::independent_source_card(
        component,
        nets,
        &component.spice_instance_name(),
        source_data,
    )
}

/// The card a placed source states, between these two nets: a follower as
/// its stimulus drives it, a data file named as the source names it.
///
/// What a surface shows beside a source. The run's deck reads the file the
/// project resolves, and may name a stored copy's cache path instead, which is
/// not the source's to state.
pub fn stated_card_text(
    component: &Component,
    nets: [&str; 2],
    stimulus_library: &StimulusLibrary,
) -> Result<String, Vec<String>> {
    source_card_text(
        component,
        nets,
        NetlistSourceData::project(&StatedFiles, None, stimulus_library),
    )
}

/// One stimulus as a source that follows it is written.
///
/// A stimulus is previewed through exactly the route a follower takes: a
/// source following it, in a library holding it, with the project's data
/// folder. So the library's preview reads the project's data file and the
/// stimulus's stored copy the way a run does, and a stimulus being edited is
/// previewed as it stands rather than as the project last stored it.
pub struct StimulusSource {
    library: StimulusLibrary,
    source: Component,
}

impl StimulusSource {
    /// `definition` with one source following it.
    #[must_use]
    pub fn of(definition: &StimulusDefinition) -> Self {
        let mut library = StimulusLibrary::default();
        let mut source = definition.transient_component();
        // A library of one cannot hold a second record under the same name
        // or id, so this insert cannot be refused.
        if library.insert(definition.clone()).is_ok() {
            source.follows = Some(definition.id());
        }
        Self { library, source }
    }

    /// The follower, as its stimulus drives it.
    #[must_use]
    pub const fn component(&self) -> &Component {
        &self.source
    }

    /// The engine's own reading of the follower's card, a data file read from
    /// the project's folder `data_root` and else from the stimulus's stored
    /// copy, with the active test's `variables`, as the run reads it.
    pub fn spec(
        &self,
        data_root: Option<&Path>,
        variables: &PreviewVariables,
    ) -> Result<SourceSpec, String> {
        source_spec(
            &self.source,
            crate::simulation::table_route::project_source_data(data_root, &self.library),
            variables,
        )
    }

    /// The card the follower states, between these two nets: a data file
    /// named as the stimulus names it.
    pub fn stated_card_text(&self, nets: [&str; 2]) -> Result<String, Vec<String>> {
        stated_card_text(&self.source, nets, &self.library)
    }
}

/// The card this stimulus states, between these two nets.
///
/// The generator writes it, through a source that follows the stimulus, so a
/// library's realization line and a placed follower's deck line cannot spell
/// the same stimulus differently. A data file is named the way the stimulus
/// names it: where a run reads the stored copy instead, its deck names the
/// copy's cache path, which is not the stimulus's to state.
pub fn definition_card_text(
    definition: &StimulusDefinition,
    nets: [&str; 2],
) -> Result<String, Vec<String>> {
    StimulusSource::of(definition).stated_card_text(nets)
}

/// The engine's own reading of this stimulus, as a follower reads it in the
/// test whose variables are `variables`.
pub fn definition_spec(
    definition: &StimulusDefinition,
    data_root: Option<&Path>,
    variables: &PreviewVariables,
) -> Result<SourceSpec, String> {
    StimulusSource::of(definition).spec(data_root, variables)
}

/// The file host a stimulus's stated line is written through: every file is
/// named as written and nothing is read, so the line says what the stimulus
/// says rather than where this machine finds it.
struct StatedFiles;

impl NetlistSourceHost for StatedFiles {
    fn route_retaining(
        &self,
        stored: &str,
        _: Option<&Path>,
        _: Option<&StoredDataFile>,
    ) -> (TableRoute, Option<String>) {
        (TableRoute::Named(stored.trim().to_owned()), None)
    }
    fn is_file(&self, _: &str) -> std::io::Result<bool> {
        Ok(true)
    }
    fn engine_refusal(&self, _: &str, _: Option<u16>) -> Option<String> {
        None
    }
    fn named_file_matches(&self, _: &str, _: &StoredDataFile) -> Option<bool> {
        None
    }
    fn subcircuits_in(&self, _: &str) -> std::collections::BTreeSet<String> {
        std::collections::BTreeSet::new()
    }
    fn reads_named_files(&self) -> bool {
        true
    }
}

/// The data file a file-backed source's card names, as stored.
pub fn data_file_reference(component: &Component) -> Option<String> {
    named_data_file(component.kind, &component.value, &component.params)
}

/// The data file a card of `kind` names in `value` or `params`, as stored.
pub(crate) fn named_data_file(
    kind: crate::state::ComponentType,
    value: &str,
    params: &str,
) -> Option<String> {
    if !kind.is_pwl_file_source() {
        return None;
    }
    let params = crate::state::parse_params_string(params);
    let named = params.get("file").map_or(value, String::as_str);
    Some(named.trim().to_owned())
}

/// The engine's own reading of this source's card.
///
/// The card is written first and then read back, rather than the spec being
/// assembled from the property sheet: a preview that agreed with the sheet but
/// not with the text would be exactly the class of disagreement this module
/// exists to close. The card is written from the project's source data, so a
/// data file is read from the file the run reads: the named file resolved
/// against the project's folder, else the copy its stimulus stores.
///
/// The parse reads a field holding a design variable at the value the active
/// test gives it, `variables`, as the test's run reads it. A name the test
/// does not define is refused in a sentence that names it, rather than in the
/// parser's words.
pub fn source_spec(
    component: &Component,
    source_data: NetlistSourceData<'_>,
    variables: &PreviewVariables,
) -> Result<SourceSpec, String> {
    read_source(component, source_data, variables).map(|read| read.spec)
}

/// A source as the engine reads it, and the active test's variables it read.
#[derive(Debug, Clone)]
pub struct ReadSource {
    /// The specification the engine parses from the source's card.
    pub spec: SourceSpec,
    /// The variables the card reads that the test gives a value, at that
    /// value. A follower's fields are the stimulus's, so they are read off
    /// the card rather than the part.
    pub used: Vec<VariableUsed>,
}

/// [`source_spec`], with the variables the source's card read.
///
/// # Errors
///
/// Why the card cannot be written or parsed, naming a variable the active
/// test leaves without a value where that is why.
pub fn read_source(
    component: &Component,
    source_data: NetlistSourceData<'_>,
    variables: &PreviewVariables,
) -> Result<ReadSource, String> {
    let card = source_card_text(component, DETACHED_NETS, source_data)
        .map_err(|errors| errors.join("; "))?;
    let specification = specification_of(&card).ok_or_else(|| {
        format!(
            "{} '{}' wrote a netlist line that names no waveform",
            component.kind_name(),
            component.name
        )
    })?;
    let spec = rspice_core::netlist::parse_source_spec_text(specification, 0, &variables.context())
        .map_err(|error| {
            variables
                .refusal_in(specification)
                .unwrap_or_else(|| plain_refusal(error))
        })?;
    Ok(ReadSource {
        spec,
        used: variables.used_in(specification),
    })
}

/// The parser's refusal of a card, as a sentence for the reader.
///
/// The preview parses one card on its own, so the parser's `Syntax error at
/// line 0:` points at nothing and is dropped. The parser counts a multi-tone
/// sine's own tone as tone 1, while the editor lists the tones added to it
/// from 1, so a tone is named the way the editor names it.
fn plain_refusal(error: rspice_core::netlist::ParseError) -> String {
    let rspice_core::netlist::ParseError::Syntax { message, .. } = error else {
        return error.to_string();
    };
    let mut words = String::with_capacity(message.len());
    let mut rest = message.as_str();
    while let Some(at) = rest.find("tone ") {
        let (before, after) = rest.split_at(at);
        let digits = after["tone ".len()..]
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        let number = after["tone ".len()..][..digits].parse::<usize>().ok();
        let tail = &after["tone ".len() + digits..];
        let starts_word = !before.ends_with(|character: char| character.is_alphanumeric());
        match number {
            Some(number) if starts_word && tail.starts_with("'s ") => {
                words.push_str(before);
                if number <= 1 {
                    words.push_str("the sine's");
                } else {
                    words.push_str(&format!("added tone {}'s", number - 1));
                }
                rest = &tail["'s".len()..];
            }
            _ => {
                words.push_str(before);
                words.push_str("tone ");
                rest = &after["tone ".len()..];
            }
        }
    }
    words.push_str(rest);
    let mut characters = words.trim().chars();
    let mut sentence = characters
        .next()
        .map(|first| first.to_uppercase().chain(characters).collect::<String>())
        .unwrap_or_default();
    if !sentence.ends_with(['.', '!', '?']) {
        sentence.push('.');
    }
    sentence
}

/// The specification part of a card: everything after the instance name and its
/// two node names, which is what the engine's parser expects.
fn specification_of(card: &str) -> Option<&str> {
    let mut rest = card.trim_start();
    for _ in 0..3 {
        let (_, tail) = rest.split_once(char::is_whitespace)?;
        rest = tail.trim_start();
    }
    (!rest.is_empty()).then_some(rest)
}

/// Where a preview looks, and how finely.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreviewWindow {
    /// First sample time, in seconds.
    pub start: f64,
    /// Last sample time, in seconds.
    pub stop: f64,
    /// How many samples, inclusive of both ends. Fewer than two is no curve.
    pub samples: usize,
}

/// The transient the preview evaluates against.
///
/// Omitted waveform fields resolve against a stop time — an omitted pulse
/// period becomes TSTOP, an omitted SIN frequency 1/TSTOP under the ngspice
/// dialect — so a preview cannot show a source without naming which transient
/// it is showing it under, and the card states this in its title.
///
/// The engine's own fallbacks when it is handed neither
/// (`evaluate_source_spec_at_time_with_dialect`: TSTEP 1e-12, TSTOP 1e99) are
/// fail-safes for an evaluator, not a window anyone can draw: a hundred
/// picoseconds of a 1e99-second sweep is a flat line for every family there is.
/// So a caller with no transient analysis in the plan passes the plan's own
/// default transient instead and says so, which is what a run would use if the
/// user added one without changing a field.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreviewTiming {
    /// TSTEP, in seconds.
    pub tstep: f64,
    /// TSTOP, in seconds.
    pub tstop: f64,
    /// Explicit TMAX in seconds. An automatic ceiling is left to the source.
    pub tmax: Option<f64>,
    /// The card explicitly selected automatic TSTEP with a zero. Most previews
    /// still use the positive fallback in `tstep`, but LTspice EXP uses zero.
    pub automatic_step: bool,
    /// Whether these came from a transient analysis the plan actually holds.
    pub from_analysis: bool,
    /// Whether that transient's stop gave no number the preview could read
    /// (`{tstop}` where the test has no `tstop`), so [`Self::tstop`] is the
    /// default's and is never named as the test's.
    pub unread_stop: bool,
    /// The same for the transient's step.
    pub unread_step: bool,
    /// How the plan's run reads its sources: its compatibility dialect and
    /// the simulator a drawing came from, whose defaults fill the fields a
    /// card leaves out.
    pub rules: SourceRules,
    /// The seed the test's transient noise draws with, or `None` for the
    /// engine's own default seed: what a noise or random source's one drawn
    /// realisation is drawn with.
    pub noise_seed: Option<u64>,
    /// Moves when a data file a source or a stimulus names was found changed
    /// on disk, so that what was drawn from the old one is drawn again.
    pub data_files: u64,
}

impl Default for PreviewTiming {
    /// The plan's own default transient: `TranSetup::default()`'s `1m` stop and
    /// `10n` step, which is what a run would use if someone added a transient
    /// without changing a field. Named here rather than imported because the
    /// setup type lives in the application shell, above this layer; the two are
    /// pinned together by a test beside the shell's own copy.
    fn default() -> Self {
        Self {
            tstep: 1e-8,
            tstop: 1e-3,
            tmax: None,
            automatic_step: false,
            from_analysis: false,
            unread_stop: false,
            unread_step: false,
            rules: SourceRules::default(),
            noise_seed: None,
            data_files: 0,
        }
    }
}

impl PreviewTiming {
    /// The window a preview of this timing looks through.
    #[must_use]
    pub fn window(&self, samples: usize) -> PreviewWindow {
        PreviewWindow {
            start: 0.0,
            stop: if self.tstop.is_finite() && self.tstop > 0.0 {
                self.tstop
            } else {
                1.0
            },
            samples,
        }
    }

    /// How the preview names the transient it is showing, for the card's
    /// title. A transient the test does not hold is called the default, never
    /// the test's, and a field of the test's the preview could not read is
    /// not named at all: the caption says what was drawn instead.
    #[must_use]
    pub fn caption(&self) -> String {
        if self.from_analysis && self.automatic_step {
            let mut caption = format!("{} · TSTEP auto", self.short_caption());
            if let Some(max) = self.tmax {
                caption.push_str(" · TMAX ");
                caption.push_str(&spelled_time(max));
            }
            return caption;
        }
        let (stop, step) = (spelled_time(self.tstop), spelled_time(self.tstep));
        if !self.from_analysis {
            return format!("Default TRAN {stop} · TSTEP {step}: the active test has no transient");
        }
        match (self.unread_stop, self.unread_step) {
            (false, false) => format!("TRAN {stop} · TSTEP {step}"),
            (true, false) => {
                format!("TSTEP {step} · drawn to {stop}: the preview cannot read the test's stop")
            }
            (false, true) => format!(
                "TRAN {stop} · drawn at {step} steps: the preview cannot read the test's step"
            ),
            (true, true) => format!(
                "Drawn to {stop} at {step} steps: the preview cannot read the test's stop or step"
            ),
        }
    }

    /// [`Self::caption`] without the step, for a title with no room for it.
    #[must_use]
    pub fn short_caption(&self) -> String {
        let stop = spelled_time(self.tstop);
        if !self.from_analysis {
            format!("Default TRAN {stop}")
        } else if self.unread_stop {
            format!("Drawn to {stop}")
        } else {
            format!("TRAN {stop}")
        }
    }

    /// Whether the window's stop is the active test's own, read from its
    /// transient.
    #[must_use]
    pub const fn stop_is_the_tests(&self) -> bool {
        self.from_analysis && !self.unread_stop
    }
}

/// A transient time the way the plot under it spells time: `1 ms`, `10 ns`,
/// with the space before the unit and the digits the field was given.
fn spelled_time(seconds: f64) -> String {
    rspice_results::number_format::fmt_reading(seconds, "s", 6)
}

/// This spec's value at one instant, as the engine steps it.
///
/// Evaluated by the transient's own evaluator — including every substitution it
/// makes for an omitted field, so `PULSE(0 5 0 1n 1n 0)` shows the single
/// zero-width pulse its TSTOP period produces rather than the square wave its
/// labels suggest, and an `SFFM` authored with `FC=0` shows the engine's
/// `1 / TSTOP` carrier.
///
/// The transient and the rules the substitutions resolve against are the
/// plan's, never the window's: a preview looking at one period of a pulse train
/// is still looking at the train a run would produce over its whole stop time,
/// with the defaults of the simulator the plan follows.
fn evaluate_at(spec: &SourceSpec, time: f64, timing: PreviewTiming) -> f64 {
    if matches!(
        transient_part(spec),
        SourceSpec::Exp { .. } | SourceSpec::ExpTrain(_)
    ) {
        return prepared(spec, timing).value_at(time);
    }
    VoltageSources::evaluate_source_spec_at_time_with_dialect(
        spec,
        time,
        timing.tstep,
        timing.tstop,
        timing.rules,
    )
}

/// [`evaluate_at`] made ready for the many instants of one preview: a data
/// file's table is looked up once, not at every instant.
fn prepared(spec: &SourceSpec, timing: PreviewTiming) -> PreparedSourceSpec<'_> {
    VoltageSources::prepare_source_spec_with_max_step(
        spec,
        timing.step_for(spec),
        timing.tstop,
        timing.tmax,
        timing.rules,
    )
}

impl PreviewTiming {
    fn step_for(self, spec: &SourceSpec) -> f64 {
        if !self.automatic_step {
            return self.tstep;
        }
        match transient_part(spec) {
            SourceSpec::Exp {
                timing_rule: rspice_core::netlist::ExpTimingRule::Ltspice,
                ..
            } => 0.0,
            SourceSpec::ExpTrain(train) if train.needs_initial_step() => 0.0,
            _ => self.tstep,
        }
    }
}

/// The numbers the preview card reads off its own curve.
///
/// Derived from the samples the engine produced, never from a second reading of
/// the card: an axis label that disagreed with the line above it would be the
/// same defect in miniature.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaveformReadouts {
    /// Lowest sampled value.
    pub minimum: f64,
    /// Highest sampled value.
    pub maximum: f64,
    /// Halfway between them, which is where the middle gridline sits.
    pub midpoint: f64,
}

impl WaveformReadouts {
    /// Read the curve, or `None` when there is no curve to read.
    #[must_use]
    pub fn of(samples: &[(f64, f64)]) -> Option<Self> {
        if samples.len() < 2 {
            return None;
        }
        let (minimum, maximum) = samples.iter().fold(
            (f64::INFINITY, f64::NEG_INFINITY),
            |(minimum, maximum), (_, value)| (minimum.min(*value), maximum.max(*value)),
        );
        Self::spanning(minimum, maximum)
    }

    /// The readouts of a range someone else measured.
    ///
    /// An envelope's extremes are measured over each column's own interval
    /// rather than read off a grid, and they reach the axis through here so
    /// that the middle gridline is halfway between the two numbers beside it
    /// in both modes, rather than halfway in one and something else in the
    /// other.
    #[must_use]
    pub fn spanning(minimum: f64, maximum: f64) -> Option<Self> {
        if !minimum.is_finite() || !maximum.is_finite() {
            return None;
        }
        Some(Self {
            minimum,
            maximum,
            midpoint: maximum.midpoint(minimum),
        })
    }

    /// The vertical distance the curve covers.
    #[must_use]
    pub fn span(&self) -> f64 {
        (self.maximum - self.minimum).abs()
    }
}

/// Why the engine cannot draw this spec, or `None` when it can.
///
/// A data file is the one shape with no waveform at this boundary, and that is
/// the engine's own answer rather than a limitation of the preview: `PWL
/// FILE=` is read from the path the card names, and when that read fails the
/// evaluator logs and returns the value offset, a flat line that looks like a
/// waveform and is not one. The card was written from the project's source
/// data, so it already names the copy a stimulus stores when the named file is
/// not there ([`source_spec`]); what is refused is a table nobody has, or a
/// file that is there and that the engine's loader will not read, which is
/// refused in the loader's own words.
///
/// `TRNOISE` and `TRRANDOM` evaluate to their level alone here, because the
/// engine expands them into seeded sample trains when a transient's circuit is
/// built. They are not refused: [`draw_trace`] draws them through that same
/// expansion, as one realisation.
pub fn preview_defect(spec: &SourceSpec) -> Option<String> {
    match transient_part(spec) {
        SourceSpec::PwlFile { path, .. }
            if !crate::simulation::table_route::table_is_there(path) =>
        {
            Some(format!(
                "This preview needs the data file '{path}', which is not readable here."
            ))
        }
        // There, and not a table: the evaluator would log the load failure and
        // return the offset, which is the same flat line a missing file draws.
        SourceSpec::PwlFile {
            path,
            wav_channel,
            data_rule,
            ..
        } => crate::simulation::table_route::source_table_refusal(path, *wav_channel, *data_rule)
            .map(|refusal| format!("The engine cannot read the table in '{path}': {refusal}.")),
        _ => None,
    }
}

/// The time-domain half of a spec, past the DC, AC, port and distortion
/// annotations that wrap it.
fn transient_part(spec: &SourceSpec) -> &SourceSpec {
    match spec {
        SourceSpec::Distortion { inner, .. } | SourceSpec::RfPort { inner, .. } => {
            transient_part(inner)
        }
        SourceSpec::DcTransient { transient, .. }
        | SourceSpec::AcTransient { transient, .. }
        | SourceSpec::DcAcTransient { transient, .. } => transient_part(transient),
        other => other,
    }
}

/// Whether this component type is one the bridge can realize at all.
///
/// Every independent source is, and nothing else on the sheet has a waveform:
/// a behavioural source's expression and a controlled source's gain are not
/// `SourceSpec`s and the engine does not read them through this parser.
#[must_use]
pub fn is_independent_source(kind: ComponentType) -> bool {
    crate::state::stimulus_library::definition::StimulusFamily::of(kind).is_some()
}

mod derived;
mod drawn;
mod table;
mod trace;
mod variables;

pub(crate) use derived::design_variable;
pub use derived::{
    Guide, PwlMarker, Reading, Readout, SpanChoice, StimulusRealization, definition_trace,
    draw_trace, legible_window, shape_trace,
};
pub use drawn::{BEING_DRAWN, Realisation, draws_a_train, is_being_drawn};
pub use trace::{EnvelopeColumn, TraceReading, WaveformTrace, sample_trace};
pub use variables::{PreviewVariables, VariableUsed};

#[cfg(test)]
mod tests;
