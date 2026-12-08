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
use rspice_core::netlist::SourceRules;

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

    /// The word on the button.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fit => "Fit",
            Self::Transient => "Transient",
            Self::Window { .. } => "Window",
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
    /// The record's parameters by name, read out of their text once.
    pub params: Arc<HashMap<String, String>>,
    /// The specification the generator writes for the record, or its
    /// refusals.
    pub spec: Arc<Result<String, Vec<String>>>,
    /// What the source contract says about the record.
    pub contract: Arc<Vec<SourceContractFinding>>,
    /// What the engine's parser says when it refuses the record's card.
    pub engine_refusal: Arc<Option<String>>,
}

/// The line a run writes for a file-backed stimulus, kept until the record or
/// the project's data folder changes: resolving the file asks the disk.
#[derive(Debug, Clone)]
struct RunLineCache {
    record: StimulusDefinition,
    data_root: Option<std::path::PathBuf>,
    line: Option<String>,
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
    run_line: Option<RunLineCache>,
    field: Option<FieldEdit>,
    focus_name: bool,
    pending_delete: Option<StimulusId>,
    /// How many times the engine has been asked to evaluate a waveform for
    /// this instrument. The cache is a claim about per-frame cost, and this
    /// is what lets a test hold it to that claim.
    evaluations: u64,
}

impl StimulusEditorState {
    /// Forget everything. The project changed, or its library was reverted.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Which PWL point this stimulus's table and plot have selected.
    #[must_use]
    pub fn selected_point(&self, stimulus: StimulusId) -> Option<usize> {
        self.selected_points.get(&stimulus).copied()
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
    /// `read` is asked once per change for the generator's line and the
    /// contract's findings; every frame in between shares what it said.
    pub fn live_reading(
        &mut self,
        held: &StimulusDefinition,
        rules: SourceRules,
        read: impl FnOnce(
            &StimulusDefinition,
        ) -> (
            Result<String, Vec<String>>,
            Vec<SourceContractFinding>,
            Option<String>,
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
            && *reading.held == *held
        {
            return reading.clone();
        }
        let record = self.live_record(held);
        let params = crate::state::parse_params_string(&record.params);
        let (spec, contract, engine_refusal) = read(&record);
        let reading = LiveReading {
            held: Arc::new(held.clone()),
            record: Arc::new(record),
            params: Arc::new(params),
            spec: Arc::new(spec),
            contract: Arc::new(contract),
            engine_refusal: Arc::new(engine_refusal),
        };
        self.reading = Some((field, rules, reading.clone()));
        reading
    }

    /// The specification a run's deck carries for a file-backed stimulus,
    /// naming the file where the run reads it; `None` for every other type,
    /// whose run line is the line the stimulus states.
    pub fn run_line(
        &mut self,
        record: &StimulusDefinition,
        data_root: Option<&std::path::Path>,
    ) -> Option<String> {
        use crate::state::stimulus_library::definition::StimulusFamily;
        if !matches!(
            record.family(),
            StimulusFamily::PwlFile | StimulusFamily::WaveFile
        ) {
            return None;
        }
        let normalized = record.normalized();
        let reusable = self.run_line.as_ref().is_some_and(|cache| {
            cache.record == normalized && cache.data_root.as_deref() == data_root
        });
        if !reusable {
            self.run_line = Some(RunLineCache {
                record: normalized,
                data_root: data_root.map(std::path::Path::to_path_buf),
                line: crate::simulation::stimulus_realize::definition_run_spec(record, data_root)
                    .ok(),
            });
        }
        self.run_line.as_ref().and_then(|cache| cache.line.clone())
    }

    /// How many times this editor has asked the engine for a waveform.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn evaluations(&self) -> u64 {
        self.evaluations
    }

    /// Ask the identity band to put the caret in the name field.
    ///
    /// A stimulus created from a verb opens under a generated name, and the
    /// first thing anyone does with it is give it a real one.
    pub fn focus_name(&mut self) {
        self.focus_name = true;
    }

    /// Whether this frame is the one that should take the caret.
    pub fn take_focus_name(&mut self) -> bool {
        std::mem::take(&mut self.focus_name)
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

    /// Which stimulus a delete is waiting on an answer about.
    #[must_use]
    pub const fn pending_delete(&self) -> Option<StimulusId> {
        self.pending_delete
    }

    /// Ask before deleting this stimulus.
    pub fn ask_before_deleting(&mut self, stimulus: StimulusId) {
        self.pending_delete = Some(stimulus);
    }

    /// Take the stimulus a delete was waiting on, answered either way.
    pub fn take_pending_delete(&mut self) -> Option<StimulusId> {
        self.pending_delete.take()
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
        {
            write_field(&mut live, &edit.field, &edit.text);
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

/// The definitions of every cell of a multi-tone sine's tones table, one per
/// word its added tones hold, a last tone short of a word included.
#[must_use]
pub fn tone_cells(record: &StimulusDefinition) -> Vec<crate::state::PropertyDefinition> {
    let words = read_field(record, TONES_FIELD)
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|word| !word.is_empty())
        .count();
    (0..words.div_ceil(3) * 3)
        .map(|slot| tone_cell(record, slot))
        .collect()
}

/// The definition one cell of the tones table is checked by: the amplitude
/// in the source's own unit, the frequency in hertz, the phase in degrees.
fn tone_cell(record: &StimulusDefinition, slot: usize) -> crate::state::PropertyDefinition {
    use crate::state::{PropertyDefinition, PropertyType};

    let field = format!("{TONES_FIELD}.{slot}");

    let (name, unit) = match slot % 3 {
        0 => (
            "Amplitude",
            match record.kind() {
                crate::state::stimulus_library::definition::StimulusKind::Voltage => "V",
                crate::state::stimulus_library::definition::StimulusKind::Current => "A",
            },
        ),
        1 => ("Frequency", "Hz"),
        _ => ("Phase", "deg"),
    };
    PropertyDefinition::new(field)
        .with_display_name(format!("{name} of added tone {}", slot / 3 + 1))
        .with_type(PropertyType::Number)
        .with_unit(unit)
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

/// What a pulse's field reads as, typed or else the netlister's default.
fn pulse_timing(record: &StimulusDefinition, field: &str) -> Option<f64> {
    let typed = read_field(record, field);
    let text = if typed.trim().is_empty() {
        rspice_design::stimulus_library::defaults::field_default_or_empty(
            record.component_type(),
            field,
        )
        .to_owned()
    } else {
        typed
    };
    typed_number(&text, "s")
}

/// Write a pulse's frequency or duty cycle as the PER and PW it stands for.
/// Text that is not such a number writes nothing.
fn write_pulse_rate(record: &mut StimulusDefinition, field: &str, value: &str) {
    let period = pulse_timing(record, "per").filter(|period| *period > 0.0);
    let width = pulse_timing(record, "pw");
    let format = crate::state::format_engineering;
    if field == PULSE_FREQUENCY_FIELD {
        let Some(frequency) = typed_number(value, "Hz").filter(|frequency| *frequency > 0.0) else {
            return;
        };
        let new_period = 1.0 / frequency;
        write_field(record, "per", &format(new_period));
        if let (Some(period), Some(width)) = (period, width) {
            write_field(record, "pw", &format(width / period * new_period));
        }
    } else if let (Some(percent), Some(period)) = (
        typed_number(value, "%").filter(|percent| (0.0..=100.0).contains(percent)),
        period,
    ) {
        write_field(record, "pw", &format(percent / 100.0 * period));
    }
}

/// What a pulse's frequency or duty cycle reads as, from its PER and PW.
fn read_pulse_rate(record: &StimulusDefinition, field: &str) -> String {
    let format = crate::state::format_engineering;
    let Some(period) = pulse_timing(record, "per").filter(|period| *period > 0.0) else {
        return String::new();
    };
    if field == PULSE_FREQUENCY_FIELD {
        return format(1.0 / period);
    }
    pulse_timing(record, "pw").map_or_else(String::new, |width| format(width / period * 100.0))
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
        let mut words = read_field(record, TONES_FIELD)
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if slot < words.len().div_ceil(3) * 3 {
            words.resize(words.len().div_ceil(3) * 3, "0".to_owned());
            let typed = value.trim();
            words[slot] = if typed.is_empty() { "0" } else { typed }.to_owned();
        }
        write_field(record, TONES_FIELD, &words.join(" "));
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
/// purpose and its primary value.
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
            read_field(record, TONES_FIELD)
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|word| !word.is_empty())
                .nth(slot)
                .unwrap_or_default()
                .to_owned(),
        );
    }
    let primary =
        crate::properties::property_bridge::get_primary_property_name(record.component_type());
    (field == primary).then(|| record.value.clone())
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
        let mut definition = StimulusDefinition::new(
            name,
            ComponentType::VoltageSourceSin,
            crate::state::stimulus_library::now_unix_ms,
        )
        .expect("a sine source is placeable");
        definition.value = "0".to_owned();
        definition.params = "va=3m freq=1k".to_owned();
        definition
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
        let mut ramp = StimulusDefinition::new(
            "ramp",
            ComponentType::VoltageSourcePwl,
            crate::state::stimulus_library::now_unix_ms,
        )
        .expect("a PWL source is placeable");
        write_field(&mut ramp, POINTS_FIELD, "0 0 1u 1 2u 0");
        write_field(&mut ramp, "pwl_data.3", "3.3");
        write_field(&mut ramp, "pwl_data.4", "");
        assert_eq!(read_field(&ramp, POINTS_FIELD), "0 0 1u 3.3 2u 0");
        assert!(!ramp.params.contains("pwl_data."));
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

    #[test]
    fn clearing_the_editor_forgets_every_reading() {
        let mut editor = StimulusEditorState::default();
        let one = sine("one");
        editor.span = PreviewSpan::Transient;
        editor.select_point(one.id(), Some(2));
        editor.set_field_text(one.id(), "va", "1".to_owned());
        editor.ask_before_deleting(one.id());
        editor.clear();

        assert_eq!(editor.selected_point(one.id()), None);
        assert_eq!(editor.pending_field(), None);
        assert_eq!(editor.pending_delete(), None);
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
