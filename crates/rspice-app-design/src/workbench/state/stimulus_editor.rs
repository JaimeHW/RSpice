//! What the Stimulus Library instrument is in the middle of editing.
//!
//! There is no copy of a stimulus here. A committed field changes the
//! stimulus in the project, as one step of the project's Undo; what is kept
//! here is only what is not yet a commit, and the reading the instrument has
//! of the library.
//!
//! The one thing typed and not yet committed is the field being typed into.
//! A keystroke is not an edit: a pulse width typed digit by digit would bury
//! the previous state under six undo steps. So the text is held here, beside
//! the stimulus it belongs to, and committed once: when the field loses
//! focus, Enter closes it, another stimulus is selected, or any command,
//! workspace change, Save, Close or Exit comes first. Escape drops it.
//!
//! None of this is the project, so it is cleared whenever the project
//! changes: opened, created, closed or reverted.
//!
//! The preview cache lives here for the same reason: the proof surface is the
//! engine's own evaluator, and asking it for a window's worth of a modulated
//! carrier on every frame is real work — a window drawn as measured extremes
//! sweeps each of its columns, so it is tens of thousands of evaluations
//! rather than hundreds. It is keyed on the things that can change what the
//! engine would answer — the record, the window the surface is looking
//! through, the transient the test resolves omitted fields against, and the
//! test's variables — so a frame that changed none of them repaints the trace
//! it already had.
//!
//! The record itself is read the same way. A PWL table can hold a hundred
//! thousand points, and the generator's line, the contract's findings and
//! the table's rows each read every one of them; read every frame, a frame
//! that changed nothing would do a keystroke's work. So the record on
//! screen, with the field being typed laid over it, is read once for each
//! record the project holds and each text typed into it.

use std::collections::HashMap;
use std::sync::Arc;

use crate::simulation::stimulus_realize::{PreviewTiming, PreviewVariables, StimulusRealization};
use crate::state::SourceContractFinding;
use crate::state::stimulus_library::definition::{StimulusDefinition, StimulusId};
use crate::workbench::localization::MessageCatalog;
use rspice_core::netlist::SourceRules;
use rspice_design::properties::value::stated_unit;
use rspice_design::stimulus_library::defaults::played_value;
use rspice_simulation_contract::design_variable_quantity::typed_quantity;
use rspice_vocabulary::quantity::{QuantityPresentationPolicy, UiNumberLocale};

/// Which window the proof surface looks through.
///
/// Two named windows, because a waveform answers two questions: what shape is
/// this, and what will the run see. Any other window is one the reader chose,
/// by typing it, zooming or panning.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum PreviewSpan {
    /// The shape's own window, derived from its own resolved timing.
    #[default]
    Fit,
    /// The test's own transient window, which is what a run would show.
    Transient,
    /// A window the reader chose.
    Window {
        /// Where it starts, in seconds.
        start: f64,
        /// Where it stops, in seconds.
        stop: f64,
    },
}

impl PreviewSpan {
    /// The named windows, in the order the strip offers them.
    pub const ALL: [Self; 2] = [Self::Fit, Self::Transient];

    /// The word on the button, from the catalogue.
    #[must_use]
    pub const fn message(self) -> crate::workbench::MessageId {
        match self {
            Self::Fit => crate::workbench::MessageId::StimulusSpanFit,
            Self::Transient => crate::workbench::MessageId::StimulusSpanTransient,
            Self::Window { .. } => crate::workbench::MessageId::StimulusSpanWindow,
        }
    }
}

/// What the preview was last asked, and what the engine answered.
#[derive(Debug, Clone)]
struct PreviewCache {
    /// The record as it was last handed in: a frame handed the same record
    /// compares it as it stands, without normalizing it again.
    handed: Arc<StimulusDefinition>,
    record: StimulusDefinition,
    span: PreviewSpan,
    timing: PreviewTiming,
    variables: PreviewVariables,
    /// The project's data folder the record's file was read from.
    data_root: Option<std::path::PathBuf>,
    realization: Arc<StimulusRealization>,
}

/// What the instrument reads off the record on screen, once per change.
#[derive(Debug, Clone)]
pub struct LiveReading {
    /// The record as the project holds it.
    pub held: Arc<StimulusDefinition>,
    /// The record with the field being typed laid over it.
    pub record: Arc<StimulusDefinition>,
    /// The record a run reads: [`Self::record`], unless the text typed into
    /// it is text its field refuses, which is never written, and then the
    /// record as the project holds it.
    pub run: Arc<StimulusDefinition>,
    /// The record's parameters by name, read out of their text once.
    pub params: Arc<HashMap<String, String>>,
    /// The specification the generator writes for the record a run reads,
    /// or its refusals.
    pub spec: Arc<Result<String, Vec<String>>>,
    /// What the source contract says about the record.
    pub contract: Arc<Vec<SourceContractFinding>>,
    /// What the engine's parser says when it refuses the record's card.
    pub engine_refusal: Arc<Option<String>>,
}

/// The field a reader is typing into, before it becomes an edit, and the
/// stimulus it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldEdit {
    /// The stimulus the field belongs to, whichever is selected now.
    pub stimulus: StimulusId,
    /// The field's name, in the instance's own spelling.
    pub field: String,
    /// The text as it stands.
    pub text: String,
}

/// The field in progress, the preview the instrument last drew, and its
/// per-stimulus reading.
#[derive(Debug, Clone, Default)]
pub struct StimulusEditorState {
    /// How the reader writes numbers.
    pub numbers: TypedNumbers,
    /// Which PWL row each stimulus's table and plot have selected. The plot's
    /// markers and the table's rows read the same slot, so clicking either
    /// one selects in both.
    selected_points: HashMap<StimulusId, usize>,
    /// Which span the proof surface is looking through, for the stimulus it
    /// was chosen on: [`Self::span_for`] puts it back to Fit for another.
    pub span: PreviewSpan,
    /// The stimulus the span was chosen on, once one has been drawn.
    span_of: Option<StimulusId>,
    /// The plot's two measurement cursors, in seconds of source time. They
    /// stay where the reader put them while the window or the stimulus
    /// changes, as a waveform viewer's do.
    pub cursors: rspice_ui_kit::plot::CursorPair,
    cache: Option<PreviewCache>,
    /// The last reading of the record on screen, the field that was being
    /// typed into it, and the rules the contract was read by.
    reading: Option<(Option<FieldEdit>, SourceRules, LiveReading)>,
    field: Option<FieldEdit>,
    /// The field a followed finding asked to take the keyboard.
    focus_field: Option<String>,
    pending_delete: Vec<StimulusId>,
    /// The last name checked, and what was wrong with it.
    name_check: Option<NameCheck>,
    /// How many times the engine has been asked to evaluate a waveform for
    /// this instrument. The cache is a claim about per-frame cost, and this
    /// is what lets a test hold it to that claim.
    evaluations: u64,
}

/// A name checked against the library, and what was wrong with it.
#[derive(Debug, Clone)]
struct NameCheck {
    /// The library's stamp when the name was checked against it.
    library: u64,
    name: String,
    /// The stimulus selected, whose own name the check let pass.
    selected: Option<String>,
    /// The words the answer was said in.
    messages: MessageCatalog,
    problem: Option<String>,
}

impl StimulusEditorState {
    /// Forget everything. The project changed, or its library was reverted.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// What is wrong with `name` as the name of the stimulus selected as
    /// `selected`, in the library standing at `library`, said in `messages`:
    /// `check`'s answer, asked again only once one of those has changed, so a
    /// frame that changed none of them compares no name in the library.
    pub fn name_problem(
        &mut self,
        library: u64,
        name: &str,
        selected: Option<&str>,
        messages: MessageCatalog,
        check: impl FnOnce() -> Option<String>,
    ) -> Option<String> {
        if let Some(held) = &self.name_check
            && held.library == library
            && held.name == name
            && held.selected.as_deref() == selected
            && held.messages == messages
        {
            return held.problem.clone();
        }
        let problem = check();
        self.name_check = Some(NameCheck {
            library,
            name: name.to_owned(),
            selected: selected.map(str::to_owned),
            messages,
            problem: problem.clone(),
        });
        problem
    }

    /// Which PWL point this stimulus's table and plot have selected.
    #[must_use]
    pub fn selected_point(&self, stimulus: StimulusId) -> Option<usize> {
        self.selected_points.get(&stimulus).copied()
    }

    /// Whether `stimulus` is another than the one drawn on the last frame.
    #[must_use]
    pub fn opens(&self, stimulus: StimulusId) -> bool {
        self.span_of != Some(stimulus)
    }

    /// The span the proof surface draws `stimulus` through. A span chosen
    /// on another stimulus goes back to Fit: a window zoomed onto one
    /// waveform would draw the next at a scale nobody chose for it, a sine
    /// selected after a 2 µs window drawn flat.
    pub fn span_for(&mut self, stimulus: StimulusId) -> PreviewSpan {
        if self.span_of.is_some_and(|chosen_on| chosen_on != stimulus) {
            self.span = PreviewSpan::Fit;
        }
        self.span_of = Some(stimulus);
        self.span
    }

    /// Select a PWL point, by row index, for this stimulus.
    pub fn select_point(&mut self, stimulus: StimulusId, point: Option<usize>) {
        match point {
            Some(point) => self.selected_points.insert(stimulus, point),
            None => self.selected_points.remove(&stimulus),
        };
    }

    /// The engine's reading of this record over this span, with the active
    /// test's `variables`, evaluated only when one of the things it depends on
    /// has changed.
    ///
    /// The record handed in on the frame before is compared as it stands; only
    /// a record that differs from it is normalized, so a record whose keys
    /// merely sit in another order is not evaluated again.
    pub fn realization(
        &mut self,
        record: &Arc<StimulusDefinition>,
        span: PreviewSpan,
        timing: PreviewTiming,
        variables: &PreviewVariables,
        data_root: Option<&std::path::Path>,
    ) -> Arc<StimulusRealization> {
        // A realization whose noise train was still being drawn is asked
        // again until the train is ready.
        let window = |cache: &PreviewCache| {
            !cache
                .realization
                .defect
                .as_deref()
                .is_some_and(crate::simulation::stimulus_realize::is_being_drawn)
                && cache.span == span
                && cache.timing == timing
                && &cache.variables == variables
                && cache.data_root.as_deref() == data_root
        };
        if let Some(cache) = &self.cache
            && window(cache)
            && (Arc::ptr_eq(&cache.handed, record) || *cache.handed == **record)
        {
            return Arc::clone(&cache.realization);
        }
        let normalized = record.normalized();
        if let Some(cache) = &mut self.cache
            && window(cache)
            && cache.record == normalized
        {
            cache.handed = Arc::clone(record);
            return Arc::clone(&cache.realization);
        }
        self.evaluations = self.evaluations.saturating_add(1);
        let mut realization =
            StimulusRealization::of(record, span_seconds(span), timing, variables, data_root);
        realization.defect = realization
            .defect
            .map(|defect| stated_in_editor(record.name(), &defect));
        let realization = Arc::new(realization);
        self.cache = Some(PreviewCache {
            handed: Arc::clone(record),
            record: normalized,
            span,
            timing,
            variables: variables.clone(),
            data_root: data_root.map(std::path::Path::to_path_buf),
            realization: Arc::clone(&realization),
        });
        realization
    }

    /// The record on screen and what is read off it, read again only when
    /// the record the project holds or the text typed into it has changed.
    ///
    /// `held` is the library's own shared record, and the reading keeps it,
    /// so a frame handed the same record knows the reading current without
    /// comparing a field: a record the library changed is another record.
    /// With nothing typed into it, the record on screen and the record a run
    /// reads are `held` itself, never a copy.
    ///
    /// `read` is asked once per change, with the record on screen and the
    /// record a run reads, for the generator's line, the contract's findings
    /// and the engine parser's refusal; every frame in between shares what
    /// it said.
    pub fn live_reading(
        &mut self,
        held: &Arc<StimulusDefinition>,
        rules: SourceRules,
        read: impl FnOnce(
            &Arc<StimulusDefinition>,
            &Arc<StimulusDefinition>,
        ) -> (
            Arc<Result<String, Vec<String>>>,
            Arc<Vec<SourceContractFinding>>,
            Arc<Option<String>>,
        ),
    ) -> LiveReading {
        let field = self
            .field
            .as_ref()
            .filter(|edit| edit.stimulus == held.id())
            .cloned();
        if let Some((typed, read_by, reading)) = &self.reading
            && *typed == field
            && *read_by == rules
            && Arc::ptr_eq(&reading.held, held)
        {
            return reading.clone();
        }
        let held = Arc::clone(held);
        let record = if field.is_some() {
            Arc::new(self.live_record(&held))
        } else {
            Arc::clone(&held)
        };
        let params = crate::state::parse_params_string(&record.params);
        // Text its field refuses stays in the field with the reason under
        // it, and committing it writes nothing: the line and the waveform
        // are the run's, so they keep what the project holds.
        let refused = field
            .as_ref()
            .is_some_and(|edit| typed_text(&held, &edit.field, &edit.text, self.numbers).is_err());
        let run = if refused {
            Arc::clone(&held)
        } else {
            Arc::clone(&record)
        };
        let (spec, contract, engine_refusal) = read(&record, &run);
        let reading = LiveReading {
            held,
            record,
            run,
            params: Arc::new(params),
            spec,
            contract,
            engine_refusal,
        };
        self.reading = Some((field, rules, reading.clone()));
        reading
    }

    /// How many times this editor has asked the engine for a waveform.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn evaluations(&self) -> u64 {
        self.evaluations
    }

    /// Which field of this stimulus is being typed into, if any.
    #[must_use]
    pub fn editing_field(&self, stimulus: StimulusId) -> Option<&str> {
        self.field
            .as_ref()
            .filter(|edit| edit.stimulus == stimulus)
            .map(|edit| edit.field.as_str())
    }

    /// The in-progress text of one field, if that field is the one being
    /// typed into.
    #[must_use]
    pub fn field_text(&self, stimulus: StimulusId, field: &str) -> Option<&str> {
        self.field
            .as_ref()
            .filter(|edit| edit.stimulus == stimulus && edit.field == field)
            .map(|edit| edit.text.as_str())
    }

    /// The field being typed into, whichever stimulus it belongs to.
    #[must_use]
    pub const fn pending_field(&self) -> Option<&FieldEdit> {
        self.field.as_ref()
    }

    /// Start, or continue, typing into one field.
    pub fn set_field_text(&mut self, stimulus: StimulusId, field: &str, text: String) {
        self.field = Some(FieldEdit {
            stimulus,
            field: field.to_owned(),
            text,
        });
    }

    /// Take the field being typed into, to commit it.
    pub fn take_field(&mut self) -> Option<FieldEdit> {
        self.field.take()
    }

    /// Abandon the field being typed into without committing it.
    pub fn clear_field(&mut self) {
        self.field = None;
    }

    /// Which stimuli a delete is waiting on an answer about, none while no
    /// question is asked.
    #[must_use]
    pub fn pending_delete(&self) -> &[StimulusId] {
        &self.pending_delete
    }

    /// Ask once before deleting these stimuli.
    pub fn ask_before_deleting(&mut self, stimuli: Vec<StimulusId>) {
        self.pending_delete = stimuli;
    }

    /// Take the stimuli a delete was waiting on, answered either way.
    pub fn take_pending_delete(&mut self) -> Vec<StimulusId> {
        std::mem::take(&mut self.pending_delete)
    }

    /// Ask the field `field` of the stimulus on screen to take the keyboard
    /// on the next frame: a finding followed from the Problems page lands
    /// on the field it is about.
    pub fn focus_field(&mut self, field: impl Into<String>) {
        self.focus_field = Some(field.into());
    }

    /// The field asked to take the keyboard, taken for the frame that gives
    /// it, where it is one the caller `draws`: the name stands on the page
    /// and every other field in the panel beside it.
    pub fn take_focus_field(&mut self, draws: impl FnOnce(&str) -> bool) -> Option<String> {
        self.focus_field.take_if(|field| draws(field))
    }

    /// The record with the in-progress field laid over it.
    ///
    /// This is what the proof surface, the realization band and the audit
    /// strip all read, so a half-typed frequency is previewed, realized and
    /// audited as one record rather than three.
    #[must_use]
    pub fn live_record(&self, record: &StimulusDefinition) -> StimulusDefinition {
        let mut live = record.clone();
        if let Some(edit) = self
            .field
            .as_ref()
            .filter(|edit| edit.stimulus == record.id())
            // A field with nothing typed in it previews what is held.
            .filter(|edit| edit.text != read_field(record, &edit.field))
        {
            let text = typed_text(record, &edit.field, &edit.text, self.numbers)
                .unwrap_or_else(|_| edit.text.clone());
            write_field(&mut live, &edit.field, &text);
        }
        live
    }
}

/// The field name a stimulus's own name is filed under while it is being
/// typed. It is not a property of the sheet, and `name` is the spelling every
/// source sheet already uses for an instance's own name.
pub const NAME_FIELD: &str = "name";

/// The field the author's note about a stimulus is filed under.
///
/// Like the name, it is a property of the library record rather than of the
/// source sheet — no independent source carries a `purpose` parameter — and it
/// goes through the same in-progress slot so typing a sentence is one undo step
/// rather than one per keystroke.
pub const PURPOSE_FIELD: &str = "purpose";

/// The field a PWL table's points are filed under. One cell of the table is
/// typed as `pwl_data.<slot>`, the slot counting times and levels alike.
pub const POINTS_FIELD: &str = "pwl_data";

/// The field a multi-tone sine's added tones are filed under. One cell of the
/// tones table is typed as `tones.<slot>`, three slots to a tone: amplitude,
/// frequency and phase.
pub const TONES_FIELD: &str = "tones";

/// A pulse's repetition rate, `1 / PER`, typed as a frequency.
///
/// Not a field of the card, and never written into the record: typing it
/// writes PER, and PW with it so the duty cycle holds. The line the netlister
/// writes is the line a period typed directly would have written.
pub const PULSE_FREQUENCY_FIELD: &str = "pulse_frequency";

/// A pulse's duty cycle, `PW / PER` as a percentage. Typing it writes PW.
pub const PULSE_DUTY_FIELD: &str = "pulse_duty";

/// The fields an editor offers beside a family's sheet that are another way
/// of typing the sheet's own: a pulse's frequency and duty cycle.
#[must_use]
pub fn derived_fields(
    family: crate::state::stimulus_library::definition::StimulusFamily,
) -> &'static [crate::state::PropertyDefinition] {
    use crate::state::stimulus_library::definition::StimulusFamily;
    use crate::state::{PropertyDefinition, PropertyType, PropertyValue};

    static PULSE: std::sync::LazyLock<[PropertyDefinition; 2]> = std::sync::LazyLock::new(|| {
        [
            PropertyDefinition::new(PULSE_FREQUENCY_FIELD)
                .with_display_name("Frequency (1/PER)")
                .with_description(
                    "How often the pulse repeats; typing it sets PER, and PW with it so the duty cycle holds",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::string(""))
                .with_unit("Hz")
                .with_min(0.0, true),
            PropertyDefinition::new(PULSE_DUTY_FIELD)
                .with_display_name("Duty cycle (PW/PER)")
                .with_description("The share of each period the pulse holds its pulsed value; typing it sets PW")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::string(""))
                .with_unit("%")
                .with_range(0.0, 100.0),
        ]
    });
    match family {
        StimulusFamily::Pulse => PULSE.as_slice(),
        _ => &[],
    }
}

/// The definition `field` is edited by: the sheet's own, or one of the
/// family's [`derived_fields`].
#[must_use]
pub fn field_definition(
    sheet: &crate::state::PropertySheet,
    record: &StimulusDefinition,
    field: &str,
) -> Option<crate::state::PropertyDefinition> {
    sheet
        .get(field)
        .cloned()
        .or_else(|| {
            derived_fields(record.family())
                .iter()
                .find(|definition| definition.name == field)
                .cloned()
        })
        .or_else(|| tone_slot(field).map(|slot| tone_cell(record, slot)))
}

/// The definitions of every cell of a multi-tone sine's tones table: three
/// per added tone, whether or not the tone states its phase.
#[must_use]
pub fn tone_cells(record: &StimulusDefinition) -> Vec<crate::state::PropertyDefinition> {
    let tones = tone_table(record).len();
    (0..tones * 3).map(|slot| tone_cell(record, slot)).collect()
}

/// A multi-tone sine's added tones as the table shows them: one row of
/// amplitude, frequency and phase per tone, a value the tone leaves out
/// empty. [`crate::state::property_types::tone_rows`] reads the field, so a
/// braced value stays one value and a tone with no phase keeps the next
/// tone whole.
#[must_use]
pub fn tone_table(record: &StimulusDefinition) -> Vec<[String; 3]> {
    crate::state::property_types::tones_table(&read_field(record, TONES_FIELD))
}

/// The definition one cell of the tones table is checked by: the amplitude
/// in the source's own unit, the frequency in hertz, the phase in degrees.
fn tone_cell(record: &StimulusDefinition, slot: usize) -> crate::state::PropertyDefinition {
    let unit = match record.kind() {
        crate::state::stimulus_library::definition::StimulusKind::Voltage => "V",
        crate::state::stimulus_library::definition::StimulusKind::Current => "A",
    };
    crate::state::property_types::tone_cell_definition(slot, unit)
}

/// A number typed into a field measured in `unit`, as the field reads it:
/// one SPICE number, optionally followed by the unit.
fn typed_number(text: &str, unit: &str) -> Option<f64> {
    let complete = rspice_core::netlist::lexer::parse_spice_value_complete;
    let text = text.trim();
    complete(text)
        .ok()
        .or_else(|| {
            let split = text.len().checked_sub(unit.len())?;
            text.get(split..)?
                .eq_ignore_ascii_case(unit)
                .then(|| complete(text.get(..split)?).ok())
                .flatten()
        })
        .filter(|value| value.is_finite())
}

/// What a pulse's field holds, typed or else the netlister's default.
fn pulse_text(record: &StimulusDefinition, field: &str) -> String {
    let typed = read_field(record, field);
    if typed.trim().is_empty() {
        rspice_design::stimulus_library::defaults::field_default_or_empty(
            record.component_type(),
            field,
        )
        .to_owned()
    } else {
        typed.trim().to_owned()
    }
}

/// What a pulse's field reads as, typed or else the netlister's default,
/// when that is a plain number.
fn pulse_timing(record: &StimulusDefinition, field: &str) -> Option<f64> {
    typed_number(&pulse_text(record, field), "s")
}

/// The shortest engineering spelling of a number near `estimate` that `reads`
/// accepts, with at most `most_decimals` decimals on its mantissa.
fn engineering_reading(
    estimate: f64,
    most_decimals: usize,
    reads: impl Fn(f64) -> bool,
) -> Option<String> {
    const PREFIXES: [(i32, &str); 9] = [
        (-15, "f"),
        (-12, "p"),
        (-9, "n"),
        (-6, "u"),
        (-3, "m"),
        (0, ""),
        (3, "k"),
        (6, "Meg"),
        (9, "G"),
    ];
    let parse = rspice_core::netlist::lexer::parse_spice_value_complete;
    if estimate == 0.0 {
        return reads(0.0).then(|| "0".to_owned());
    }
    if !estimate.is_finite() {
        return None;
    }
    let magnitude = estimate.abs().log10().floor() as i32;
    let (exponent, prefix) = PREFIXES
        .iter()
        .rev()
        .find(|(exponent, _)| magnitude >= *exponent)
        .copied()
        .unwrap_or(PREFIXES[0]);
    let mantissa = estimate / 10_f64.powi(exponent);
    (0..=most_decimals).find_map(|decimals| {
        let digits = format!("{mantissa:.decimals$}");
        let digits = if digits.contains('.') {
            digits.trim_end_matches('0').trim_end_matches('.')
        } else {
            digits.as_str()
        };
        let text = format!("{digits}{prefix}");
        parse(&text).ok().is_some_and(&reads).then_some(text)
    })
}

/// The shortest engineering spelling of `value` that reads back as exactly
/// `value`: how a typed number is carried into an expression.
fn exact_engineering(value: f64) -> String {
    engineering_reading(value, 17, |read| read.to_bits() == value.to_bits())
        // Rust's own spelling is the shortest that round-trips.
        .unwrap_or_else(|| format!("{value:e}"))
}

/// The significant figures a period or width derived from a frequency or a
/// duty cycle is written to.
const WRITTEN_FIGURES: usize = 12;

/// `value` at [`WRITTEN_FIGURES`] significant figures.
fn at_written_figures(value: f64) -> String {
    format!("{value:.precision$e}", precision = WRITTEN_FIGURES - 1)
}

/// How a period or width derived from a frequency or a duty cycle is written:
/// twelve significant figures, trailing zeros trimmed, so that 900k typed as
/// a frequency writes `1.11111111111u` and not the binary fraction's
/// `1.111111111111111u`, and a width of exactly 370 ns is written `370n`
/// and not `369.99999999999994n`. Twelve figures keep the written time
/// within five parts in 10^12 of the one typed.
fn written_timing(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    let figures = at_written_figures(value);
    let rounded = figures.parse::<f64>().unwrap_or(value);
    engineering_reading(rounded, WRITTEN_FIGURES - 1, |read| {
        at_written_figures(read) == figures
    })
    .unwrap_or_else(|| format!("{rounded:e}"))
}

/// How a derived field shows a number: the shortest spelling, at up to nine
/// significant figures, that writes back exactly what is stored (`reads`),
/// so the field reads back what was typed; else the nearest at the usual
/// display precision.
fn derived_reading(estimate: f64, reads: impl Fn(f64) -> bool) -> String {
    engineering_reading(estimate, 6, reads)
        .unwrap_or_else(|| crate::state::format_engineering(estimate))
}

/// Whether every bracket in `text` closes, and closes in order.
fn balanced(text: &str) -> bool {
    let mut depth = 0_i32;
    for character in text.chars() {
        match character {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return false;
        }
    }
    depth == 0
}

/// What an expression field's text stands for inside another expression: a
/// plain number at full precision, or the expression without its braces.
fn expression_body(text: &str, unit: &str) -> String {
    let text = text.trim();
    typed_number(text, unit).map_or_else(
        || {
            text.strip_prefix('{')
                .and_then(|inner| inner.strip_suffix('}'))
                .unwrap_or(text)
                .trim()
                .to_owned()
        },
        exact_engineering,
    )
}

/// A pulse's frequency, from its PER: its reading and the number it stands
/// for when PER is a number, else the expression it stands for (without
/// braces). None when the pulse has no period.
///
/// The reading is the shortest that writes the period PER holds, so 900k
/// typed reads back as 900k. The number is that reading's whenever it does,
/// so a duty cycle is taken of the frequency that was typed and not of the
/// period's rounding; else it is the period's own reciprocal.
fn pulse_frequency(record: &StimulusDefinition) -> Option<Result<(String, f64), String>> {
    let period_text = pulse_text(record, "per");
    if period_text.is_empty() {
        return None;
    }
    let Some(period) = typed_number(&period_text, "s") else {
        let body = expression_body(&period_text, "s");
        let frequency = body
            .strip_prefix("1/(")
            .and_then(|rest| rest.strip_suffix(')'))
            .filter(|inner| balanced(inner))
            .map_or_else(|| format!("1/({body})"), str::to_owned);
        return Some(Err(frequency));
    };
    if period <= 0.0 {
        return None;
    }
    let held = written_timing(period);
    let writes_the_period = |frequency: f64| written_timing(1.0 / frequency) == held;
    let reading = derived_reading(1.0 / period, writes_the_period);
    let frequency = typed_number(&reading, "Hz")
        .filter(|frequency| writes_the_period(*frequency))
        .unwrap_or(1.0 / period);
    Some(Ok((reading, frequency)))
}

/// A pulse's duty cycle in percent, from its PER and PW: a number when both
/// are numbers, else the expression it stands for (without braces), read
/// back out of the `(D)/100*(P)` a typed duty cycle writes. None when the
/// pulse has no period or no width.
fn pulse_duty(record: &StimulusDefinition) -> Option<Result<f64, String>> {
    let (period_text, width_text) = (pulse_text(record, "per"), pulse_text(record, "pw"));
    if period_text.is_empty() || width_text.is_empty() {
        return None;
    }
    match (pulse_frequency(record)?, typed_number(&width_text, "s")) {
        (Ok((_, frequency)), Some(width)) => {
            let held = written_timing(width);
            let estimate = width * frequency * 100.0;
            let reading = derived_reading(estimate, |duty| {
                written_timing(duty / 100.0 / frequency) == held
            });
            Some(Ok(typed_number(&reading, "%").unwrap_or(estimate)))
        }
        _ => {
            let (width, period) = (
                expression_body(&width_text, "s"),
                expression_body(&period_text, "s"),
            );
            let written = width
                .strip_prefix('(')
                .and_then(|rest| rest.strip_suffix(&format!(")/100*({period})")))
                .filter(|duty| balanced(duty));
            Some(written.map_or_else(
                || Err(format!("({width})/({period})*100")),
                |duty| typed_number(duty, "%").ok_or_else(|| duty.to_owned()),
            ))
        }
    }
}

/// Why `value` cannot be written as a pulse's frequency or duty cycle, if it
/// cannot: a duty cycle is a share of a period, so it needs one. Whether the
/// text is a number in the field's range is
/// [`crate::state::property_types::field_text_problem`]'s to say.
#[must_use]
pub fn pulse_rate_problem(record: &StimulusDefinition, field: &str, value: &str) -> Option<String> {
    if field != PULSE_DUTY_FIELD || value.trim().is_empty() {
        return None;
    }
    let no_period = pulse_text(record, "per").is_empty()
        || pulse_timing(record, "per").is_some_and(|period| period <= 0.0);
    no_period.then(|| {
        "A duty cycle is a share of the period, and this pulse has no period. Set Period (PER) \
         first."
            .to_owned()
    })
}

/// How a reader writes numbers: the units and suffixes they chose, and their
/// decimal mark.
pub type TypedNumbers = (QuantityPresentationPolicy, UiNumberLocale);

/// What `field` of `record` holds once `text` is typed into it: a number as a
/// netlist spells it, `10Meg` for `10 MHz`, and any other text as it stands.
/// A name is the library's to refuse, when it is renamed.
///
/// # Errors
///
/// Why the text is not written when the field is left: the field cannot read
/// or hold it, or it is a duty cycle with no period. Such text stays in the
/// field with this reason under it, and the record keeps its value.
pub fn typed_text(
    record: &StimulusDefinition,
    field: &str,
    text: &str,
    (policy, locale): TypedNumbers,
) -> Result<String, String> {
    use crate::state::property_types::{PropertyCatalog, PropertyType, field_text_problem};

    if field == NAME_FIELD {
        return Ok(text.to_owned());
    }
    let definition = PropertyCatalog::shared()
        .get(record.component_type())
        .and_then(|sheet| field_definition(sheet, record, field));
    let number = definition.as_ref().filter(|definition| {
        matches!(
            definition.prop_type,
            PropertyType::Number | PropertyType::Expression
        )
    });
    let written = match number {
        Some(definition) => typed_quantity(text, stated_unit(definition), policy, locale)?,
        None => text.to_owned(),
    };
    let problem = definition
        .and_then(|definition| field_text_problem(&definition, &written))
        .or_else(|| pulse_rate_problem(record, field, &written));
    problem.map_or(Ok(written), Err)
}

/// Write a pulse's frequency or duty cycle as the PER and PW it stands for.
///
/// Plain numbers are written as numbers, at [`written_timing`]'s twelve
/// significant figures, and the width is taken of the frequency and duty
/// cycle as typed, never of the period's rounding: 900k at 33.3 % writes
/// `PER=1.11111111111u PW=370n`. A frequency or a duty cycle that is an
/// expression, or one taken of a period that is one, is written as the
/// expression it stands for: `{fclk}` as a frequency writes
/// `PER={1/(fclk)}`, and a duty cycle `D` of a period `P` writes
/// `PW={(D)/100*(P)}`. A new frequency keeps the duty cycle. Emptying the
/// field empties the field it stands for.
fn write_pulse_rate(record: &mut StimulusDefinition, field: &str, value: &str) {
    let value = value.trim();
    let target = if field == PULSE_FREQUENCY_FIELD {
        "per"
    } else {
        "pw"
    };
    if value.is_empty() {
        write_field(record, target, "");
        return;
    }
    let (frequency, duty) = if field == PULSE_FREQUENCY_FIELD {
        let frequency = typed_number(value, "Hz").ok_or_else(|| expression_body(value, "Hz"));
        let period = frequency.as_ref().map_or_else(
            |expression| format!("{{1/({expression})}}"),
            |frequency| written_timing(1.0 / frequency),
        );
        // The duty cycle the pulse has, read before its period changes.
        let duty = pulse_duty(record);
        write_field(record, "per", &period);
        let Some(duty) = duty else {
            return;
        };
        (frequency, duty)
    } else {
        let Some(frequency) = pulse_frequency(record) else {
            return;
        };
        let duty = typed_number(value, "%").ok_or_else(|| expression_body(value, "%"));
        (frequency.map(|(_, frequency)| frequency), duty)
    };
    let width = match (duty, frequency) {
        (Ok(duty), Ok(frequency)) => written_timing(duty / 100.0 / frequency),
        (duty, _) => format!(
            "{{({})/100*({})}}",
            duty.map_or_else(|expression| expression, exact_engineering),
            expression_body(&pulse_text(record, "per"), "s")
        ),
    };
    write_field(record, "pw", &width);
}

/// What a pulse's frequency or duty cycle reads as, from its PER and PW: a
/// number when both are numbers, and otherwise the expression that was
/// typed, read back out of what it wrote.
fn read_pulse_rate(record: &StimulusDefinition, field: &str) -> String {
    if field != PULSE_FREQUENCY_FIELD {
        return match pulse_duty(record) {
            None => String::new(),
            Some(Ok(duty)) => derived_reading(duty, |read| read.to_bits() == duty.to_bits()),
            Some(Err(expression)) => format!("{{{expression}}}"),
        };
    }
    match pulse_frequency(record) {
        None => String::new(),
        Some(Ok((reading, _))) => reading,
        Some(Err(expression)) => format!("{{{expression}}}"),
    }
}

/// The slot of the PWL table cell `field` names, `pwl_data.<slot>`, or
/// `None` for any other field.
#[must_use]
pub fn point_slot(field: &str) -> Option<usize> {
    field
        .strip_prefix(POINTS_FIELD)
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|slot| slot.parse::<usize>().ok())
}

/// The slot of the tones table cell `field` names, `tones.<slot>`, or `None`
/// for any other field.
#[must_use]
pub fn tone_slot(field: &str) -> Option<usize> {
    field
        .strip_prefix(TONES_FIELD)
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|slot| slot.parse::<usize>().ok())
}

/// Write one field into a record, in the instance's own spelling.
///
/// The primary field is what `Component::value` carries and everything else
/// lives in the parameter string, so which of the two a field belongs to is
/// the property bridge's answer and not this module's. A name that is not an
/// identifier is left unwritten: the audit strip is where a reader learns
/// that, and a record that refused the name still previews the waveform. A
/// PWL cell writes its one cell of the table; an emptied cell leaves the
/// point as it was, since a point list has no spelling for an empty cell and
/// a `0` in its place would be a value nobody typed.
pub fn write_field(record: &mut StimulusDefinition, field: &str, value: &str) {
    if field == NAME_FIELD {
        let _ = record.rename(value.trim());
        return;
    }
    if field == PURPOSE_FIELD {
        record.purpose = value.trim().to_owned();
        return;
    }
    if field == PULSE_FREQUENCY_FIELD || field == PULSE_DUTY_FIELD {
        write_pulse_rate(record, field, value);
        return;
    }
    if let Some(slot) = point_slot(field) {
        use rspice_design::properties::pwl_table::{PointCell, PwlTable};

        let held = PwlTable::parse(&read_field(record, POINTS_FIELD));
        let mut table = held.clone();
        let cell = if slot.is_multiple_of(2) {
            PointCell::Time
        } else {
            PointCell::Level
        };
        table.set(slot / 2, cell, value);
        // A cell the table does not take leaves the text as it was spelled:
        // respelled, it would read as a change to every row.
        if table != held {
            write_field(record, POINTS_FIELD, &table.text());
        }
        return;
    }
    if let Some(slot) = tone_slot(field) {
        let mut rows = tone_table(record);
        if let Some(row) = rows.get_mut(slot / 3) {
            row[slot % 3] = value.trim().to_owned();
        }
        write_field(
            record,
            TONES_FIELD,
            &crate::state::property_types::tones_text(&rows),
        );
        return;
    }
    let primary =
        crate::properties::property_bridge::get_primary_property_name(record.component_type());
    if field == primary {
        record.value = value.trim().to_owned();
        return;
    }
    let mut params = crate::state::parse_params_string(&record.params);
    let value = value.trim();
    if value.is_empty() {
        params.remove(field);
    } else {
        params.insert(field.to_owned(), value.to_owned());
    }
    record.params = crate::state::format_params_string(&params);
}

/// A generator refusal about `name` as the instrument states it: the line
/// names the source first ("vdd_ramp: point 4's time, ..."), and a reader
/// looking at that very stimulus is told only the sentences after it.
#[must_use]
pub fn stated_in_editor(name: &str, message: &str) -> String {
    match message
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix(": "))
    {
        Some(rest) => {
            let mut characters = rest.chars();
            characters
                .next()
                .map(|first| first.to_uppercase().chain(characters).collect())
                .unwrap_or_default()
        }
        None => message.to_owned(),
    }
}

/// What a record currently says for one field, in its own spelling.
#[must_use]
pub fn read_field(record: &StimulusDefinition, field: &str) -> String {
    own_field(record, field).unwrap_or_else(|| {
        crate::state::parse_params_string(&record.params)
            .get(field)
            .cloned()
            .unwrap_or_default()
    })
}

/// What a record says for one field, as [`read_field`] reads it, from its
/// parameters already read out of their text.
#[must_use]
pub fn read_field_from(
    record: &StimulusDefinition,
    params: &HashMap<String, String>,
    field: &str,
) -> String {
    own_field(record, field).unwrap_or_else(|| params.get(field).cloned().unwrap_or_default())
}

/// The fields a record holds outside its parameter text: its name, its
/// purpose and its primary value. A point list with no points of its own
/// reads as the points its line plays, which the table shows and edits.
fn own_field(record: &StimulusDefinition, field: &str) -> Option<String> {
    if field == NAME_FIELD {
        return Some(record.name().to_owned());
    }
    if field == PURPOSE_FIELD {
        return Some(record.purpose.clone());
    }
    if field == PULSE_FREQUENCY_FIELD || field == PULSE_DUTY_FIELD {
        return Some(read_pulse_rate(record, field));
    }
    if let Some(slot) = tone_slot(field) {
        return Some(
            tone_table(record)
                .get(slot / 3)
                .map(|row| row[slot % 3].clone())
                .unwrap_or_default(),
        );
    }
    let primary =
        crate::properties::property_bridge::get_primary_property_name(record.component_type());
    (field == primary).then(|| {
        if field == POINTS_FIELD {
            played_value(record.component_type(), field, &record.value).to_owned()
        } else {
            record.value.clone()
        }
    })
}

/// Which span the realization is asked for.
///
/// The span choice is the instrument's, and the arithmetic that turns it into
/// seconds is the engine bridge's; this is the one word that crosses between
/// them, so the two never grow separate notions of a window.
const fn span_seconds(span: PreviewSpan) -> crate::simulation::stimulus_realize::SpanChoice {
    use crate::simulation::stimulus_realize::SpanChoice;

    match span {
        PreviewSpan::Fit => SpanChoice::Fit,
        PreviewSpan::Transient => SpanChoice::Transient,
        PreviewSpan::Window { start, stop } => SpanChoice::Window { start, stop },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ComponentType;

    fn sine(name: &str) -> StimulusDefinition {
        let mut definition = StimulusDefinition::new(name, ComponentType::VoltageSourceSin)
            .expect("a sine source is placeable");
        definition.value = "0".to_owned();
        definition.params = "va=3m freq=1k".to_owned();
        definition
    }

    /// A pulse's frequency is read before the period is worked out from it:
    /// `10 MHz` and `10MHz` write the same period, and a number that can be
    /// read in two ways is refused at the field.
    #[test]
    fn a_frequency_is_read_before_the_period_is_worked_out() {
        let mut pulse = StimulusDefinition::new("clock", ComponentType::VoltageSourcePulse)
            .expect("a pulse source is placeable");
        pulse.params = "per=1u pw=500n".to_owned();
        let period = |typed: &str| {
            let text = typed_text(&pulse, PULSE_FREQUENCY_FIELD, typed, Default::default())?;
            let mut written = pulse.clone();
            write_field(&mut written, PULSE_FREQUENCY_FIELD, &text);
            Ok::<_, String>(read_field(&written, "per"))
        };
        assert_eq!(period("10 MHz"), Ok("100n".to_owned()));
        assert_eq!(period("10M"), period("10 MHz"));
        assert_eq!(
            period("3,3k"),
            Err("Decimals take a point: 3.3k.".to_owned())
        );
    }

    /// The text typed belongs to the stimulus it was typed into: selecting
    /// another one neither shows it there nor loses it.
    #[test]
    fn a_typed_field_belongs_to_its_stimulus() {
        let mut editor = StimulusEditorState::default();
        let first = sine("sensor_diff_1k");
        let second = sine("bridge_drive");
        editor.set_field_text(first.id(), "va", "6m".to_owned());

        assert_eq!(editor.field_text(first.id(), "va"), Some("6m"));
        assert_eq!(editor.field_text(second.id(), "va"), None);
        assert_eq!(editor.live_record(&second), second);
        assert_eq!(read_field(&editor.live_record(&first), "va"), "6m");
        assert_eq!(
            editor.take_field().map(|edit| edit.stimulus),
            Some(first.id())
        );
        assert_eq!(editor.pending_field(), None);
    }

    /// A PWL cell writes its one cell of the table rather than a parameter
    /// of its own name, and an emptied cell is not a silent 0.
    #[test]
    fn a_pwl_cell_writes_its_token_of_the_table() {
        let mut ramp = StimulusDefinition::new("ramp", ComponentType::VoltageSourcePwl)
            .expect("a PWL source is placeable");
        write_field(&mut ramp, POINTS_FIELD, "0 0 1u 1 2u 0");
        write_field(&mut ramp, "pwl_data.3", "3.3");
        write_field(&mut ramp, "pwl_data.4", "");
        assert_eq!(read_field(&ramp, POINTS_FIELD), "0 0 1u 3.3 2u 0");
        assert!(!ramp.params.contains("pwl_data."));
    }

    /// A new point list shows the points it plays, and a change to one of
    /// them keeps the others.
    #[test]
    fn a_new_point_list_shows_the_points_it_plays() {
        for (kind, points, changed) in [
            (
                ComponentType::VoltageSourcePwl,
                "0 0 1u 1 2u 0",
                "0 0 1u 5 2u 0",
            ),
            (
                ComponentType::CurrentSourcePwl,
                "0 0 1u 1m 2u 0",
                "0 0 1u 5 2u 0",
            ),
        ] {
            let mut list = StimulusDefinition::new("list", kind).expect("a PWL source");
            assert_eq!(read_field(&list, POINTS_FIELD), points);
            write_field(&mut list, "pwl_data.3", "5");
            assert_eq!(list.value, changed);
            assert_eq!(read_field(&list, POINTS_FIELD), changed);
        }
    }

    /// A window chosen on one stimulus goes back to Fit when another is drawn,
    /// and stays while the same one is.
    #[test]
    fn a_span_chosen_on_one_stimulus_goes_back_to_fit_on_another() {
        let mut editor = StimulusEditorState::default();
        let (one, two) = (sine("one"), sine("two"));
        let zoomed = PreviewSpan::Window {
            start: 0.0,
            stop: 2e-6,
        };
        editor.span = zoomed;
        assert_eq!(editor.span_for(one.id()), zoomed);
        assert_eq!(editor.span_for(one.id()), zoomed);
        assert_eq!(editor.span_for(two.id()), PreviewSpan::Fit);

        editor.span = PreviewSpan::Transient;
        assert_eq!(editor.span_for(two.id()), PreviewSpan::Transient);
        assert_eq!(editor.span_for(one.id()), PreviewSpan::Fit);
    }

    fn clock() -> StimulusDefinition {
        let mut clock = StimulusDefinition::new("clock", ComponentType::VoltageSourcePulse)
            .expect("a pulse source is placeable");
        write_field(&mut clock, "per", "1u");
        write_field(&mut clock, "pw", "500n");
        clock
    }

    /// A frequency or duty cycle reads back what was typed, through the
    /// period and width it writes, and a new frequency keeps the duty cycle.
    #[test]
    fn a_typed_frequency_and_duty_cycle_read_back_as_typed() {
        let mut clock = clock();
        write_field(&mut clock, PULSE_FREQUENCY_FIELD, "900k");
        assert_eq!(read_field(&clock, PULSE_FREQUENCY_FIELD), "900k");
        assert_eq!(read_field(&clock, PULSE_DUTY_FIELD), "50");
        write_field(&mut clock, PULSE_DUTY_FIELD, "33.3");
        assert_eq!(read_field(&clock, PULSE_DUTY_FIELD), "33.3");
        assert_eq!(read_field(&clock, PULSE_FREQUENCY_FIELD), "900k");
        write_field(&mut clock, PULSE_FREQUENCY_FIELD, "2Meg");
        assert_eq!(read_field(&clock, "per"), "500n");
        assert_eq!(read_field(&clock, PULSE_DUTY_FIELD), "33.3");
    }

    /// The period and width a frequency and duty cycle write are twelve
    /// significant figures with no binary-fraction noise, and the width is
    /// taken of what was typed, not of the period's rounding.
    #[test]
    fn a_typed_rate_writes_its_period_and_width_to_twelve_figures() {
        let mut clock = clock();
        write_field(&mut clock, PULSE_FREQUENCY_FIELD, "900k");
        write_field(&mut clock, PULSE_DUTY_FIELD, "33.3");
        assert_eq!(read_field(&clock, "per"), "1.11111111111u");
        assert_eq!(read_field(&clock, "pw"), "370n");
        assert_eq!(read_field(&clock, PULSE_FREQUENCY_FIELD), "900k");
        assert_eq!(read_field(&clock, PULSE_DUTY_FIELD), "33.3");
    }

    /// An expression typed as a frequency or a duty cycle is written as the
    /// period and width it stands for, and reads back as it was typed.
    #[test]
    fn an_expression_frequency_or_duty_cycle_is_written_not_dropped() {
        let mut clock = clock();
        write_field(&mut clock, PULSE_FREQUENCY_FIELD, "{fclk}");
        assert_eq!(read_field(&clock, "per"), "{1/(fclk)}");
        assert_eq!(read_field(&clock, "pw"), "{(50)/100*(1/(fclk))}");
        assert_eq!(read_field(&clock, PULSE_FREQUENCY_FIELD), "{fclk}");
        assert_eq!(read_field(&clock, PULSE_DUTY_FIELD), "50");

        write_field(&mut clock, PULSE_DUTY_FIELD, "{duty}");
        assert_eq!(read_field(&clock, "pw"), "{(duty)/100*(1/(fclk))}");
        assert_eq!(read_field(&clock, PULSE_DUTY_FIELD), "{duty}");

        write_field(&mut clock, PULSE_FREQUENCY_FIELD, "2Meg");
        assert_eq!(read_field(&clock, "per"), "500n");
        assert_eq!(read_field(&clock, "pw"), "{(duty)/100*(500n)}");
        assert_eq!(read_field(&clock, PULSE_DUTY_FIELD), "{duty}");
    }

    /// A duty cycle is a share of a period: with no period there is nothing
    /// to write it as, and the reason is given instead of the text dropped.
    #[test]
    fn a_duty_cycle_without_a_period_is_refused() {
        let mut clock = clock();
        assert_eq!(pulse_rate_problem(&clock, PULSE_DUTY_FIELD, "50"), None);
        write_field(&mut clock, "per", "0");
        assert!(pulse_rate_problem(&clock, PULSE_DUTY_FIELD, "50").is_some());
        assert_eq!(pulse_rate_problem(&clock, PULSE_DUTY_FIELD, ""), None);
        assert_eq!(
            pulse_rate_problem(&clock, PULSE_FREQUENCY_FIELD, "1k"),
            None
        );
    }

    /// Each added tone is a row of the table, whatever its cells hold, and a
    /// tone with no phase does not take the next tone's amplitude.
    #[test]
    fn added_tones_stay_whole_through_the_table() {
        let mut tones = StimulusDefinition::new("tones", ComponentType::VoltageSourceMultiTone)
            .expect("a multi-tone source is placeable");
        write_field(&mut tones, "tones", "{a, b} 2Meg; 250m {3 * f0} 90");
        assert_eq!(tone_cells(&tones).len(), 6);
        assert_eq!(read_field(&tones, "tones.0"), "{a, b}");
        assert_eq!(read_field(&tones, "tones.2"), "");
        assert_eq!(read_field(&tones, "tones.4"), "{3 * f0}");
        write_field(&mut tones, "tones.2", "45");
        assert_eq!(
            read_field(&tones, "tones"),
            "{a, b} 2Meg 45; 250m {3 * f0} 90"
        );
    }

    #[test]
    fn clearing_the_editor_forgets_every_reading() {
        let mut editor = StimulusEditorState::default();
        let one = sine("one");
        editor.span = PreviewSpan::Transient;
        editor.select_point(one.id(), Some(2));
        editor.set_field_text(one.id(), "va", "1".to_owned());
        editor.ask_before_deleting(vec![one.id()]);
        editor.clear();

        assert_eq!(editor.selected_point(one.id()), None);
        assert_eq!(editor.pending_field(), None);
        assert!(editor.pending_delete().is_empty());
        assert_eq!(editor.span, PreviewSpan::Fit);
    }

    #[test]
    fn the_engine_is_asked_once_for_a_frame_that_changed_nothing() {
        let mut editor = StimulusEditorState::default();
        let definition = Arc::new(sine("sensor_diff_1k"));
        let timing = PreviewTiming::default();

        editor.realization(
            &definition,
            PreviewSpan::Fit,
            timing,
            &PreviewVariables::none(),
            None,
        );
        let after_first = editor.evaluations();
        editor.realization(
            &definition,
            PreviewSpan::Fit,
            timing,
            &PreviewVariables::none(),
            None,
        );
        editor.realization(
            &definition,
            PreviewSpan::Fit,
            timing,
            &PreviewVariables::none(),
            None,
        );
        assert_eq!(editor.evaluations(), after_first, "nothing changed");

        editor.realization(
            &definition,
            PreviewSpan::Transient,
            timing,
            &PreviewVariables::none(),
            None,
        );
        assert_eq!(editor.evaluations(), after_first + 1, "the span changed");

        let mut edited = (*definition).clone();
        edited.params = "va=6m freq=1k".to_owned();
        editor.realization(
            &Arc::new(edited),
            PreviewSpan::Transient,
            timing,
            &PreviewVariables::none(),
            None,
        );
        assert_eq!(editor.evaluations(), after_first + 2, "the record changed");
    }
}
