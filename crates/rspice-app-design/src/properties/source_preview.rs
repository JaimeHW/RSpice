//! The one painter of an independent source's engine-evaluated waveform.
//!
//! Three surfaces draw this curve — the component editor's evidence pane, the
//! stimulus link dialog's stacked before/after strips, and the 44 point minis
//! in that dialog's definition list — and they have to agree down to the tick
//! labels. Three implementations of the source families used to exist, which is
//! the defect `simulation::stimulus_realize` closed for the values; this closes
//! the same class for the drawing.
//!
//! It owns no semantics. The component becomes a card, the card becomes a
//! `SourceSpec` through the engine's own parser, and the curve is the transient
//! evaluator stepped over the window; everything here is geometry and type.
//!
//! The axes read in the kit plot's one grammar: plain SI-prefixed numbers on
//! the ticks, the time axis' unit in its gutter caption and a row's unit on its
//! top label, as every results plot states them. They used to be `{:.2e}`, so
//! a 3 mV sine was labelled `3.00e-3` on a surface whose whole job is to say
//! what a source does, and later carried the unit on every tick.

use std::sync::Arc;

use egui::{Align2, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};
use rspice_core::netlist::SourceSpec;

use crate::simulation::stimulus_realize::{
    self, PreviewTiming, PreviewVariables, PreviewWindow, VariableUsed, WaveformReadouts,
    WaveformTrace,
};
use crate::state::Component;
use crate::state::stimulus_library::definition::{StimulusDefinition, StimulusFamily, StimulusId};
use crate::ui::plot::{
    Axis, X_CAPTION_GAP, XAxisRow, XScale, paint_x_axis_row, si_tick_label, tick_with_unit,
    x_axis_caption,
};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use rspice_simulation::netlist_gen::NetlistSourceData;
use rspice_ui_kit::panels::measured_text_width;

/// How many points a preview asks the engine for.
///
/// Finer than the stroke at the card's widest, and the density the card has
/// always drawn at.
const PREVIEW_SAMPLES: usize = 96;

/// How many columns a list mini resolves: more than one per point of its
/// width, so a shape repeating faster than the slot can show is drawn as the
/// band it covers rather than as a scribble.
pub(crate) const MINI_SAMPLES: usize = 64;

/// The inset well a list mini is drawn in.
pub(crate) const MINI_SIZE: Vec2 = Vec2::new(44.0, 20.0);

/// How a stimulus surface spells a number beside its unit.
///
/// The display form every axis label, tick and readout on these surfaces uses,
/// with a space before its unit: the deck's own `2us` belongs in a netlist
/// column, not two lines under a plot whose axis says `2 µs`. Two significant
/// figures is what a list row can carry and what separates two definitions of a
/// family.
///
/// Here rather than in one of the three surfaces that spell numbers this way,
/// because the link dialog's row and the library browser's row state the same
/// figure about the same definition and a reader moving between them must not
/// meet two spellings of it.
pub(crate) fn display_spelling(value: f64, unit: &str) -> String {
    si_tick_label(value, unit, 2)
}

/// One definition's evaluated mini, keyed by what draws it.
///
/// Every list that draws a library beside its names holds one of these: the
/// link dialog's pick list and the Stimulus Library's browser. Evaluating per
/// frame is one engine parse and [`MINI_SAMPLES`] steps per definition per
/// frame — for a twenty-four row library, 1,536 sample steps for every pointer
/// move, and nothing about the drawing would show it.
///
/// The key is the stimulus and everything its waveform is drawn from, so a
/// stimulus edited in another surface while the list is up redraws rather
/// than showing the picture it had. The plot timing the minis were drawn at
/// is held beside them: a field a stimulus leaves out resolves against the
/// test's transient, and a field holding a design variable reads the test's
/// value, so a changed transient or variable redraws every mini. A stimulus
/// the library no longer holds has its mini dropped, so a list held for a
/// whole session keeps only the pictures it can still show.
#[derive(Debug, Clone, Default)]
pub struct MiniCache {
    timing: Option<PreviewTiming>,
    variables: Option<PreviewVariables>,
    /// Each stimulus's mini, beside the record it was drawn from and what
    /// draws it. The record is the library's own shared record, so a frame
    /// handed the same record knows the mini current without comparing a
    /// field of it.
    minis: std::collections::HashMap<StimulusId, Mini>,
    /// The library, by its stamp, every mini of which is held and drawn: a
    /// frame on that library evaluates nothing and compares nothing.
    settled: Option<u64>,
}

/// One stimulus's mini.
#[derive(Debug, Clone)]
struct Mini {
    record: Arc<StimulusDefinition>,
    key: MiniKey,
    trace: Result<WaveformTrace, String>,
}

impl MiniCache {
    /// A cache holding nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The mini held under `key`, if it has been evaluated.
    #[must_use]
    pub fn get(&self, key: &MiniKey) -> Option<&Result<WaveformTrace, String>> {
        self.minis
            .get(&key.id)
            .filter(|mini| mini.key == *key)
            .map(|mini| &mini.trace)
    }

    /// The mini of `record`, if it has been evaluated. The library's own
    /// record is known by where it is, which the cache keeps alive; any other
    /// is compared with what drew the mini.
    #[must_use]
    pub fn of(&self, record: &StimulusDefinition) -> Option<&Result<WaveformTrace, String>> {
        self.minis
            .get(&record.id())
            .filter(|mini| {
                std::ptr::eq(Arc::as_ptr(&mini.record), record) || mini.key.describes(record)
            })
            .map(|mini| &mini.trace)
    }

    /// How many minis are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.minis.len()
    }

    /// Whether no mini is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.minis.is_empty()
    }

    /// Forget every mini.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// What one stimulus's mini is drawn from: the stimulus, its type, its line
/// and its stored data.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MiniKey {
    id: StimulusId,
    kind: crate::state::ComponentType,
    value: String,
    params: String,
    stored: Option<rspice_vocabulary::product::ContentDigest>,
}

impl MiniKey {
    /// The key `definition`'s mini is held under.
    #[must_use]
    pub fn of(definition: &StimulusDefinition) -> Self {
        Self {
            id: definition.id(),
            kind: definition.component_type(),
            value: definition.value.clone(),
            params: definition.params.clone(),
            stored: definition
                .data_file
                .as_ref()
                .map(|stored| stored.fingerprint()),
        }
    }

    /// Whether `definition` draws the mini held under this key, compared in
    /// place.
    fn describes(&self, definition: &StimulusDefinition) -> bool {
        self.id == definition.id()
            && self.kind == definition.component_type()
            && self.value == definition.value
            && self.params == definition.params
            && self.stored
                == definition
                    .data_file
                    .as_ref()
                    .map(|stored| stored.fingerprint())
    }
}

/// Evaluate every definition's mini that is not already held at `timing`
/// with the active test's `variables`, drop the minis of stimuli `library` no
/// longer holds as it stands, and report how many were evaluated.
///
/// The count is what the tests read: a claim about per-frame cost is only worth
/// making if something can hold the surface to it.
pub fn ensure_minis(
    cache: &mut MiniCache,
    library: &crate::state::StimulusLibrary,
    data_root: Option<&std::path::Path>,
    timing: PreviewTiming,
    variables: &PreviewVariables,
) -> usize {
    if cache.timing != Some(timing) || cache.variables.as_ref() != Some(variables) {
        cache.minis.clear();
        cache.settled = None;
        cache.timing = Some(timing);
        cache.variables = Some(variables.clone());
    }
    if cache.settled == Some(library.stamp()) {
        return 0;
    }
    let held = library
        .definitions()
        .iter()
        .map(|record| record.id())
        .collect::<std::collections::HashSet<_>>();
    cache.minis.retain(|id, _| held.contains(id));
    let mut evaluated = 0;
    let mut drawing = false;
    for record in library.definitions() {
        if let Some(mini) = cache.minis.get_mut(&record.id())
            // A mini whose noise train is still being drawn is asked again
            // until it is ready.
            && !mini
                .trace
                .as_ref()
                .is_err_and(|reason| stimulus_realize::is_being_drawn(reason))
        {
            if Arc::ptr_eq(&mini.record, record) {
                continue;
            }
            // Another record drawing the same picture, a purpose typed, keeps
            // its mini.
            if mini.key.describes(record) {
                mini.record = Arc::clone(record);
                continue;
            }
        }
        // In the shape's own window, which is the window the instrument
        // opens a definition in: a list row says what a definition is, and a
        // forty millisecond brownout drawn over a one millisecond transient is
        // a flat line that says nothing.
        let trace =
            stimulus_realize::definition_trace(record, data_root, variables, MINI_SAMPLES, timing);
        drawing |= trace
            .as_ref()
            .is_err_and(|reason| stimulus_realize::is_being_drawn(reason));
        cache.minis.insert(
            record.id(),
            Mini {
                record: Arc::clone(record),
                key: MiniKey::of(record),
                trace,
            },
        );
        evaluated += 1;
    }
    // A train still being drawn is asked for again on the next frame.
    cache.settled = (!drawing).then(|| library.stamp());
    evaluated
}

/// What a row shows before its mini has been evaluated, which is only ever the
/// frame a definition is added on.
pub(crate) static NO_MINI: std::sync::LazyLock<Result<WaveformTrace, String>> =
    std::sync::LazyLock::new(|| Ok(WaveformTrace::Curve(Vec::new())));

/// The waveforms one instrument draws, and the part of the run they share.
pub(crate) struct SourceCurves {
    /// The part of the run every row is drawn over: the whole run, or a short
    /// span of it where a waveform repeats too often to read over the run.
    pub span: PreviewWindow,
    /// Each source's waveform over the span, or why the engine cannot draw
    /// one, in the order the sources were given.
    pub curves: Vec<Result<WaveformTrace, String>>,
    /// The active test's variables the sources read, at the values they were
    /// drawn with, each named once.
    pub used: Vec<VariableUsed>,
    /// For each curve, whether it is one realisation of a noise or random
    /// train rather than the source's one waveform.
    pub realisations: Vec<bool>,
    /// The run seed the realisations were drawn from: the test's noise seed,
    /// or `None` for the engine's own default.
    pub seed: Option<u64>,
}

impl SourceCurves {
    /// What the curve at `index` is, in a row caption's words: one
    /// realisation and its seed for a noise or random train, else `plain`.
    pub(crate) fn caption(&self, index: usize, plain: &str) -> String {
        if !self.realisations.get(index).copied().unwrap_or(false) {
            return plain.to_owned();
        }
        let seed = self
            .seed
            .map_or_else(|| "default seed".to_owned(), |seed| format!("seed {seed}"));
        format!("{plain} \u{b7} one realisation \u{b7} {seed}")
    }
}

/// A source the engine can draw: its specification, the name a run of it
/// draws a noise train for, and the variables it reads.
pub(crate) struct PreviewSource {
    spec: SourceSpec,
    /// The name a run draws the source's noise under, which seeds it.
    name: String,
    used: Vec<VariableUsed>,
}

impl PreviewSource {
    /// This source as a run of the design reaches it at `occurrence`: below
    /// the top cell the run flattens its element name under the instance
    /// path, and draws its noise under that name.
    #[must_use]
    pub(crate) fn under(mut self, occurrence: &crate::state::InstancePath) -> Self {
        if let Ok(name) = occurrence.engine_name_for(&self.name) {
            self.name = name;
        }
        self
    }
}

/// This source's specification as the engine reads it, or why it cannot.
///
/// The generator's and the parser's refusals already name the component and
/// the field, so they are carried through unrewritten: a preview that reworded
/// them would be a second voice saying the same thing differently.
///
/// `source_data` is the project's, so a follower reads its stimulus and a
/// data file is read from the file the run would; `variables` are the active
/// test's, so a field holding one reads the value the test's run reads.
pub(crate) fn preview_spec(
    component: &Component,
    source_data: NetlistSourceData<'_>,
    variables: &PreviewVariables,
) -> Result<PreviewSource, String> {
    let read = stimulus_realize::read_source(component, source_data, variables)?;
    match stimulus_realize::preview_defect(&read.spec) {
        Some(defect) => Err(defect),
        // The element the deck writes, which is what the run seeds a noise
        // train by: a source drawn `src` is written `Vsrc`.
        None => Ok(PreviewSource {
            spec: read.spec,
            name: component.engine_element_name(),
            used: read.used,
        }),
    }
}

/// Each of these sources' waveforms over one window that shows every one of
/// them: the union of their own windows.
pub(crate) fn source_curves(
    sources: &[Result<PreviewSource, String>],
    timing: PreviewTiming,
) -> SourceCurves {
    let drawable = sources
        .iter()
        .filter_map(|source| source.as_ref().ok().map(|source| &source.spec))
        .collect::<Vec<_>>();
    let span = stimulus_realize::legible_window(&drawable, timing, PREVIEW_SAMPLES);
    let mut used: Vec<VariableUsed> = Vec::new();
    for variable in sources
        .iter()
        .filter_map(|source| source.as_ref().ok())
        .flat_map(|source| source.used.iter())
    {
        if !used.iter().any(|held| held.name == variable.name) {
            used.push(variable.clone());
        }
    }
    SourceCurves {
        span,
        curves: sources
            .iter()
            .map(|source| {
                let source = source.as_ref().map_err(Clone::clone)?;
                stimulus_realize::draw_trace(&source.spec, &source.name, span, timing)
            })
            .collect(),
        used,
        realisations: sources
            .iter()
            .map(|source| {
                source
                    .as_ref()
                    .is_ok_and(|source| stimulus_realize::draws_a_train(&source.spec))
            })
            .collect(),
        seed: timing.noise_seed,
    }
}

/// This source's waveform over `timing`, as a one-row instrument draws it.
pub(crate) fn source_curve(
    component: &Component,
    timing: PreviewTiming,
    source_data: NetlistSourceData<'_>,
    variables: &PreviewVariables,
) -> SourceCurves {
    source_curves(&[preview_spec(component, source_data, variables)], timing)
}

/// The values a preview was drawn with, as one line in the reader's
/// significant digits: `VDD = 3.3, IBIAS = 0.0001`.
pub(crate) fn values_used(used: &[VariableUsed], digits: usize) -> Option<String> {
    (!used.is_empty()).then(|| {
        used.iter()
            .map(|variable| {
                format!(
                    "{} = {}",
                    variable.name,
                    rspice_results::number_format::fmt_reading(variable.value, "", digits)
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    })
}

/// One row of a stacked waveform instrument.
///
/// A row carries no geometry of its own. Two waveforms a reader is comparing
/// have to be read across as well as along — is this edge above that one, does
/// this level sit where that one did — and a row that chose its own height or
/// its own left edge is a row that cannot be read across. The stack owns every
/// dimension; a row owns only what it draws.
pub(crate) struct Strip<'a> {
    /// The engine's samples, or its refusal.
    pub curve: &'a Result<WaveformTrace, String>,
    /// The quantity the value labels carry: `V` for a voltage source, `A` for
    /// a current source.
    pub unit: &'a str,
    /// The trace ink for the card a transaction would leave behind, neutral
    /// for the card that is there now.
    pub accent: bool,
    /// What this row shows, in its own caption row above its plot.
    pub caption: &'a str,
    /// What a screen reader is told this row is.
    pub label: &'a str,
}

/// A stack of waveforms drawn as one instrument.
pub(crate) struct Instrument<'a> {
    /// The rows, top to bottom.
    pub strips: &'a [Strip<'a>],
    /// How tall each plotted area is. One number for every row: a taller
    /// "after" over a shorter "now" reads as two unrelated pictures.
    pub row_height: f32,
    /// The part of the run every row was drawn over, which the shared time
    /// axis is spread across.
    pub span: PreviewWindow,
    /// The transient every row was drawn over, stated once and right-aligned
    /// in the first caption row, because it is a fact about the instrument
    /// rather than about any one row of it.
    pub window: Option<PreviewTiming>,
}

/// One row's caption row and plotted area.
pub(crate) struct StripRow {
    /// The caption's own row, above the plot and never overlapping it.
    pub caption: Rect,
    /// The plotted area. Every row's is the same size and the same x range,
    /// and nothing but the grid and the trace is ever drawn inside it.
    pub plot: Rect,
}

/// The height one plotted row claims.
pub(crate) const STRIP_ROW: f32 = 64.0;
/// The row a caption sits in, inside the frame and above its plot.
const CAPTION_ROW: f32 = 14.0;
/// Air between a caption and the plot it names.
const CAPTION_GAP: f32 = 2.0;
/// Air either side of the divider between two rows.
///
/// A divider laid straight onto the plot above it and the caption below it
/// reads as no gap at all: the eye takes the whole frame for one crowded
/// picture instead of two rows it can compare.
const DIVIDER_PAD: f32 = 8.0;
/// Air inside a plot, above its top tick and below its bottom tick, so a trace
/// at either extreme never touches the divider or a caption row.
const PLOT_PAD: f32 = 6.0;
/// How far a row's message keeps from the plot's sides.
const MESSAGE_INSET: f32 = 12.0;
/// Room under the frame for the shared time axis.
const X_AXIS_HEIGHT: f32 = 18.0;
/// The least air the kit's time row keeps between its gutter caption and the
/// stack's left edge.
const TIME_CAPTION_EDGE: f32 = 2.0;
/// Air between a value label and the plot it labels.
const GUTTER_GAP: f32 = 6.0;
/// Air between a caption row's words and the frame's sides.
const CAPTION_INSET: f32 = 6.0;
/// The least air between a row's caption and the window beside it.
const WINDOW_GAP: f32 = 12.0;

/// The vertical track a stack claims, its time axis included.
///
/// A surface has to reserve this before it paints, and a second arithmetic for
/// it elsewhere is how a reserved height and a painted height come to differ.
pub(crate) fn instrument_height(rows: usize, row_height: f32) -> f32 {
    let dividers = rows.saturating_sub(1) as f32;
    2.0 + rows as f32 * (CAPTION_ROW + CAPTION_GAP + row_height)
        + dividers * (2.0 * DIVIDER_PAD + 1.0)
        + X_AXIS_HEIGHT
}

/// Where each row sits inside one frame.
///
/// Stated as its own function because it is the claim the stack is for: every
/// plot has the same width, the same left and right edges and the same height,
/// so a time on one row is directly above the same time on the next; and every
/// caption sits in a row of its own, clear of the data, because a caption drawn
/// over a plot is a line the curve passes through.
pub(crate) fn strip_rows(frame: Rect, row_height: f32, rows: usize) -> Vec<StripRow> {
    let inside = frame.shrink(1.0);
    let block = CAPTION_ROW + CAPTION_GAP + row_height + 2.0 * DIVIDER_PAD + 1.0;
    (0..rows)
        .map(|index| {
            let top = inside.top() + index as f32 * block;
            let plot_top = top + CAPTION_ROW + CAPTION_GAP;
            StripRow {
                caption: Rect::from_min_max(
                    pos2(inside.left(), top),
                    pos2(inside.right(), top + CAPTION_ROW),
                ),
                plot: Rect::from_min_max(
                    pos2(inside.left(), plot_top),
                    pos2(inside.right(), plot_top + row_height),
                ),
            }
        })
        .collect()
}

/// Paint a stack of waveforms as one instrument: one frame, one value gutter,
/// one time axis, and every plot the same size.
///
/// The gutter is measured from the widest label *any* row will print and is
/// then used by all of them, so the labels are right-aligned against a plot
/// edge the rows share and the widest of them starts exactly at the left edge
/// the rest of the pane uses. A per-row gutter puts the two time axes out of
/// register; a fixed one leaves a band of nothing between the pane's edge and
/// the numbers.
pub(crate) fn paint_instrument(ui: &mut Ui, instrument: &Instrument<'_>) {
    let t = Tokens::get(ui.ctx());
    let strips = instrument.strips;
    let plans: Vec<RowPlan> = strips.iter().map(RowPlan::of).collect();
    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let caption_font = theme::sans(tokens::FS_MICRO, FontWeight::Regular);
    let window_font = theme::mono(tokens::FS_MICRO, FontWeight::Regular);
    let time_caption = x_axis_caption("", "s");
    let caption_gutter = measured_text_width(ui, &time_caption, window_font.clone())
        + X_CAPTION_GAP
        + TIME_CAPTION_EDGE;
    // Wide enough for every row's labels and for the time axis' caption on
    // one line, so the gutter states the unit beside the values it is for.
    let gutter = plans
        .iter()
        .flat_map(|plan| {
            plan.labels
                .iter()
                .map(|(_, label)| label)
                .chain(plan.anchor.as_ref())
        })
        .map(|label| measured_text_width(ui, label, font.clone()) + GUTTER_GAP)
        .fold(caption_gutter, f32::max);

    let height = instrument_height(strips.len(), instrument.row_height);
    let part = part_of_run(instrument);
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let announcement = strips
        .iter()
        .zip(&plans)
        .enumerate()
        .map(|(index, (strip, plan))| {
            plan.announcement(strip, part.as_deref().filter(|_| index == 0))
        })
        .collect::<Vec<_>>()
        .join(". ");
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Image, true, &announcement));

    let frame = Rect::from_min_max(
        pos2(rect.left() + gutter, rect.top()),
        pos2(rect.right(), rect.bottom() - X_AXIS_HEIGHT),
    );
    ui.painter().rect_filled(frame, t.radius, t.color.canvas_bg);
    for (index, (row, strip)) in strip_rows(frame, instrument.row_height, strips.len())
        .into_iter()
        .zip(strips)
        .enumerate()
    {
        if index > 0 {
            ui.painter().hline(
                frame.x_range(),
                row.caption.top() - DIVIDER_PAD - 0.5,
                Stroke::new(1.0, t.color.border),
            );
        }
        // A caption row stands on the canvas ground, not on the pane's, and the
        // light palette's canvas is a mid grey that swallows both quiet text
        // registers. These captions therefore take the full-strength colour and
        // stay quiet by being micro-sized; the row caption and the window are
        // told apart by their faces and their alignment, never by one of them
        // being harder to read.
        //
        // The two share one row, so each is measured before either is drawn.
        // The caption is what the trace is, and keeps its words; the window
        // takes the room left beside it, whole, then without its step, then
        // not at all, as the time axis under the frame still spans it. A
        // caption the row cannot hold is cut short with an ellipsis. Drawn
        // from the two ends unmeasured, a sine's "1000 cycles · envelope" ran
        // under its window.
        let middle = row.caption.center().y;
        let room = row.caption.width() - 2.0 * CAPTION_INSET;
        let caption = row_caption(strip, part.as_deref().filter(|_| index == 0));
        let caption_width = measured_text_width(ui, &caption, caption_font.clone());
        let window = instrument
            .window
            .filter(|_| index == 0)
            .into_iter()
            .flat_map(|timing| [timing.caption(), timing.short_caption()])
            .map(|text| {
                let width = measured_text_width(ui, &text, window_font.clone());
                (text, width)
            })
            .find(|(_, width)| caption_width + WINDOW_GAP + width <= room);
        let caption_room = match window {
            Some((window, width)) => {
                ui.painter().text(
                    pos2(row.caption.right() - CAPTION_INSET, middle),
                    Align2::RIGHT_CENTER,
                    window,
                    window_font.clone(),
                    t.color.text,
                );
                room - WINDOW_GAP - width
            }
            None => room,
        };
        let mut job =
            egui::text::LayoutJob::simple_singleline(caption, caption_font.clone(), t.color.text);
        job.wrap.max_width = caption_room.max(1.0);
        job.wrap.max_rows = 1;
        job.wrap.overflow_character = Some('\u{2026}');
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        ui.painter().galley(
            pos2(
                row.caption.left() + CAPTION_INSET,
                middle - galley.size().y * 0.5,
            ),
            galley,
            t.color.text,
        );
        if let Some(anchor) = &plans[index].anchor {
            ui.painter().text(
                pos2(frame.left() - GUTTER_GAP, middle),
                Align2::RIGHT_CENTER,
                anchor,
                font.clone(),
                t.color.text,
            );
        }
        let window = (instrument.span.start, instrument.span.stop);
        paint_row(ui, &t, row.plot, window, strip, &plans[index], font.clone());
    }
    // The border last, so no gridline or trace lies on top of the frame.
    ui.painter().rect_stroke(
        frame,
        t.radius,
        Stroke::new(1.0, t.color.border),
        egui::StrokeKind::Inside,
    );
    paint_time_axis(ui, rect, frame, instrument.span, &time_caption);
}

/// What part of the run the rows show, where it is not the whole of it: the
/// first few microseconds of a fast source, or the stretch around a long
/// delay's end. The run itself is the window stated beside it.
fn part_of_run(instrument: &Instrument<'_>) -> Option<String> {
    let span = instrument.span;
    let run = instrument.window?.window(span.samples);
    if span.start <= run.start && span.stop >= run.stop {
        return None;
    }
    Some(if span.start <= 0.0 {
        format!(
            "first {}",
            axis_label(span.stop, "s", tick_digits(span.stop))
        )
    } else {
        interval_label(span.start, span.stop, "s")
    })
}

/// What one row will print, worked out before anything is painted so the stack
/// can size its gutter from every row at once.
struct RowPlan {
    readouts: Option<WaveformReadouts>,
    flat: bool,
    /// The value gridlines, each with its label: round values on the 1-2-5
    /// ladder the stimulus editor's plot steps by, inside the curve's range,
    /// in the kit plot's grammar: plain numbers, the top one carrying the
    /// unit. A flat row prints only its level, because a band of nothing has
    /// no top and no bottom.
    labels: Vec<(f64, String)>,
    /// The value the labels are offsets from, with its unit, where the curve
    /// moves too little for whole values to tell its ticks apart. Stated once
    /// at the head of the column, as the kit plot states it.
    anchor: Option<String>,
}

/// How many steps a row's value gridlines aim for: a row is a strip a few
/// lines of text tall, with room for about three labels.
const ROW_TICK_STEPS: usize = 3;

impl RowPlan {
    fn of(strip: &Strip<'_>) -> Self {
        let readouts = strip.curve.as_ref().ok().and_then(WaveformTrace::readouts);
        let Some(readouts) = readouts else {
            return Self {
                readouts: None,
                flat: true,
                labels: Vec::new(),
                anchor: None,
            };
        };
        let flat = flat_trace(readouts);
        if flat {
            let level = readouts.maximum;
            let label = axis_label(level, strip.unit, tick_digits(level.abs()));
            return Self {
                readouts: Some(readouts),
                flat,
                labels: vec![(level, label)],
                anchor: None,
            };
        }
        let axis = Axis::linear_with(
            readouts.minimum,
            readouts.maximum,
            strip.unit,
            ROW_TICK_STEPS,
        );
        let anchor = axis.offset_anchor().map(str::to_owned);
        let mut labels: Vec<(f64, String)> = axis.ticks.into_iter().rev().collect();
        if labels.is_empty() {
            for level in [readouts.maximum, readouts.minimum] {
                labels.push((level, rspice_results::number_format::tick_label(level)));
            }
        }
        // The unit rides on the top label, as it does on every framed plot's
        // Y axis; an anchor at the column's head carries it instead.
        if anchor.is_none()
            && let Some((_, top)) = labels.first_mut()
        {
            *top = tick_with_unit(top, strip.unit);
        }
        Self {
            readouts: Some(readouts),
            flat,
            labels,
            anchor,
        }
    }

    fn announcement(&self, strip: &Strip<'_>, part: Option<&str>) -> String {
        match (strip.curve, self.readouts) {
            (Ok(_), Some(_)) => format!("{}: {}", row_caption(strip, part), strip.label),
            (Ok(_), None) => format!("{}: no curve", strip.caption),
            (Err(reason), _) => format!("{}: {reason}", strip.caption),
        }
    }
}

/// One row's gridlines, value labels and trace.
///
/// Nothing else is ever drawn between these edges: a caption, a note or a
/// legend inside a plot is a run of text the trace passes through, and the
/// reader cannot tell which of the two they are looking at.
fn paint_row(
    ui: &mut Ui,
    t: &Tokens,
    plot: Rect,
    window: (f64, f64),
    strip: &Strip<'_>,
    plan: &RowPlan,
    font: egui::FontId,
) {
    let Some(readouts) = plan.readouts else {
        let message = match strip.curve {
            Err(reason) => reason.as_str(),
            Ok(_) => "No curve over this window",
        };
        redraw_while_being_drawn(ui.ctx(), message);
        // Wrapped inside the plot, clear of its border: a refusal naming a
        // file's path runs wider than a dialog's preview.
        let mut job = egui::text::LayoutJob::simple(
            message.to_owned(),
            theme::sans(tokens::FS_0, FontWeight::Regular),
            t.color.text_dim,
            (plot.width() - 2.0 * MESSAGE_INSET).max(1.0),
        );
        job.halign = egui::Align::Center;
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        let at = pos2(plot.center().x, plot.center().y - galley.size().y / 2.0);
        ui.painter().galley(at, galley, t.color.text_dim);
        return;
    };
    // The value range maps to the padded band, never to the whole plot: a
    // trace at its own maximum otherwise runs along the edge of the row above
    // it and the reader cannot tell the waveform from the frame.
    let band = Rect::from_min_max(
        pos2(plot.left(), plot.top() + PLOT_PAD),
        pos2(plot.right(), plot.bottom() - PLOT_PAD),
    );
    let placement = Placement {
        band,
        window,
        readouts,
        flat: plan.flat,
    };
    for (value, label) in &plan.labels {
        let y = placement.point(window.0, *value).y;
        ui.painter()
            .hline(band.x_range(), y, Stroke::new(0.5, t.color.canvas_grid));
        ui.painter().text(
            pos2(band.left() - GUTTER_GAP, y),
            Align2::RIGHT_CENTER,
            label,
            font.clone(),
            t.color.text_faint,
        );
    }
    let Ok(trace) = strip.curve else { return };
    let ink = if strip.accent {
        t.color.traces[0]
    } else {
        t.color.text_dim
    };
    paint_trace(ui.painter(), trace, &placement, ink, 1.5);
}

/// A row's caption, with the part of the run it shows where that is not the
/// whole run, and what its trace calls itself where that is not simply a
/// curve.
///
/// A band says it is one in the row that draws it: read as a curve, it is a
/// waveform with a period nobody authored.
fn row_caption(strip: &Strip<'_>, part: Option<&str>) -> String {
    let kind = strip.curve.as_ref().ok().and_then(WaveformTrace::caption);
    std::iter::once(strip.caption)
        .chain(part)
        .chain(kind.as_deref())
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
}

/// Where a trace's times and values land on screen.
struct Placement {
    /// The band the value range maps to.
    band: Rect,
    /// The times the band's left and right edges stand for.
    window: (f64, f64),
    readouts: WaveformReadouts,
    /// A flat trace runs along the middle: a band of nothing has no top and no
    /// bottom to be drawn against.
    flat: bool,
}

impl Placement {
    /// Placed by time, not by index: a trace carries the waveform's own
    /// breakpoints between its grid samples, so its points are not evenly
    /// spaced.
    fn point(&self, time: f64, value: f64) -> egui::Pos2 {
        let (start, stop) = self.window;
        let along = if stop > start {
            ((time - start) / (stop - start)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let up = if self.flat {
            0.5
        } else {
            let span = self.readouts.span();
            let low = self.readouts.minimum;
            if span.is_finite() {
                ((value - low) / span) as f32
            } else {
                // Two finite rails can be more than f64::MAX apart.
                ((value * 0.5 - low * 0.5) / (self.readouts.maximum * 0.5 - low * 0.5)) as f32
            }
        };
        pos2(
            egui::lerp(self.band.left()..=self.band.right(), along as f32),
            egui::lerp(self.band.bottom()..=self.band.top(), up),
        )
    }
}

/// A trace in whichever mode the engine measured it: a polyline through its
/// samples, or the band its columns cover.
fn paint_trace(
    painter: &egui::Painter,
    trace: &WaveformTrace,
    placement: &Placement,
    ink: egui::Color32,
    width: f32,
) {
    match trace {
        WaveformTrace::Curve(samples) => {
            let points = samples
                .iter()
                .map(|(time, value)| placement.point(*time, *value))
                .collect::<Vec<_>>();
            painter.add(egui::Shape::line(points, Stroke::new(width, ink)));
        }
        WaveformTrace::Envelope { columns, .. } => {
            let band = columns
                .iter()
                .map(|column| {
                    (
                        placement.point(column.time, column.minimum),
                        placement.point(column.time, column.maximum),
                    )
                })
                .collect::<Vec<_>>();
            crate::ui::plot::paint_min_max_band(painter, &band, ink, width);
        }
    }
}

/// The first and last time a trace holds, which is the window a mini with no
/// axis of its own is spread across.
fn extent(trace: &WaveformTrace) -> (f64, f64) {
    let ends = match trace {
        WaveformTrace::Curve(samples) => {
            samples.first().zip(samples.last()).map(|(a, b)| (a.0, b.0))
        }
        WaveformTrace::Envelope { columns, .. } => columns
            .first()
            .zip(columns.last())
            .map(|(a, b)| (a.time, b.time)),
    };
    ends.unwrap_or((0.0, 1.0))
}

/// The shared time axis under the whole frame, in the kit plot's own row:
/// plain values under their ticks and `TIME · s` in the gutter beside them.
fn paint_time_axis(ui: &Ui, rect: Rect, frame: Rect, span: PreviewWindow, caption: &str) {
    let t = Tokens::get(ui.ctx());
    let axis = Axis::linear(span.start, span.stop, "s");
    paint_x_axis_row(
        ui.painter(),
        Rect::from_min_max(pos2(rect.left(), frame.bottom()), rect.max),
        XAxisRow {
            axis: &axis,
            scale: XScale::Linear,
            plot: frame.x_range(),
            caption,
            keep_clear: &[],
        },
        &t,
    );
}

/// The two levels a curve runs between, for a row that has no room for a plot
/// axis: `0 to 3.3 V`, or the one level a flat curve holds.
///
/// Read off the evaluated samples through [`WaveformReadouts`], never off the
/// parameter string: a row that parsed `V2=` itself would disagree with the
/// mini beside it the moment the engine substituted a field.
pub(crate) fn level_span_label(readouts: WaveformReadouts, unit: &str) -> String {
    if flat_trace(readouts) {
        axis_label(readouts.maximum, unit, tick_digits(readouts.maximum.abs()))
    } else {
        interval_label(readouts.minimum, readouts.maximum, unit)
    }
}

// Resolve the displayed span in each endpoint's own SI prefix. A window
// measured in picoseconds can have both endpoints several nanoseconds in.
fn interval_label(low: f64, high: f64, unit: &str) -> String {
    let span = high - low;
    let digits = tick_digits(span);
    let label = |value: f64| {
        if value.abs() <= span {
            axis_label(value, unit, digits)
        } else {
            let label = rspice_results::number_format::tick_label_with_step(value, span / 1000.0);
            tick_with_unit(&label, unit)
        }
    };
    format!("{} to {}", label(low), label(high))
}

fn flat_trace(readouts: WaveformReadouts) -> bool {
    readouts.span() <= f64::EPSILON * readouts.maximum.abs().max(readouts.minimum.abs())
}

/// One axis tick, through the product's engineering formatter.
///
/// Zero is `0` with no prefix and no unit: `0 V` and `0 s` are noise on an axis
/// whose other labels already carry the quantity, and the formatter's own
/// zero-handling would print exactly that.
fn axis_label(value: f64, unit: &str, digits: usize) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    si_tick_label(value, unit, digits)
}

/// How many decimals an axis asks for to separate its ticks.
///
/// Derived from the span the ticks divide rather than fixed, and read after the
/// formatter has trimmed the zeros it did not need: two places resolve a 3 mV
/// sine into `3 mV` and `1.5 mV`, and the same two places print a 1 ms window's
/// ticks as `1 ms` and `500 µs` rather than as three labels agreeing on
/// everything but their leading digit.
fn tick_digits(span: f64) -> usize {
    if !span.is_finite() || span <= 0.0 {
        return 0;
    }
    // `si_tick_label` scales into the 1..1000 decade, so the mantissa of the
    // span is what decides: 500 needs none, 1.5 needs one.
    let mantissa = span / 10f64.powi(((span.abs().log10() / 3.0).floor() * 3.0) as i32);
    if mantissa >= 100.0 {
        0
    } else if mantissa >= 10.0 {
        1
    } else {
        2
    }
}

/// A 44 x 20 point mini of one stored waveform, in an inset well.
///
/// Painted rather than added as a widget so a clickable list row can place it
/// inside its own rect: a label or an image widget over a click rect eats the
/// press that was meant for the row.
pub(crate) fn paint_mini(
    painter: &egui::Painter,
    t: &Tokens,
    rect: Rect,
    curve: &Result<WaveformTrace, String>,
    gap: MiniGap,
    enabled: bool,
) {
    painter.rect(
        rect,
        3.0,
        t.color.bg_inset,
        Stroke::new(1.0, t.color.border),
        egui::StrokeKind::Inside,
    );
    let ink = if enabled {
        t.color.traces[0]
    } else {
        t.color.text_faint
    };
    let plot = rect.shrink(3.0);
    let readouts = curve.as_ref().ok().and_then(WaveformTrace::readouts);
    match (curve, readouts) {
        (Ok(trace), Some(readouts)) => {
            let placement = Placement {
                band: plot,
                window: extent(trace),
                readouts,
                flat: flat_trace(readouts),
            };
            paint_trace(painter, trace, &placement, ink, 1.0);
        }
        _ => match gap.stand_in(curve.as_ref().err().inspect(|reason| {
            redraw_while_being_drawn(painter.ctx(), reason);
        })) {
            StandIn::FamilyMark => {
                paint_family_mark(painter, plot, gap.family, t.color.text_faint);
            }
            StandIn::Warning => crate::ui::widgets::paint_status_mark(
                painter,
                Rect::from_center_size(plot.center(), Vec2::splat(plot.height())),
                crate::ui::widgets::StatusMark::Warning,
                t.color.warn,
            ),
            StandIn::Unread => paint_unread_table(painter, plot, t.color.text_faint),
        },
    }
}

/// Ask for another frame shortly while `message` says a noise train is
/// being drawn, so the curve appears once it is ready.
pub(crate) fn redraw_while_being_drawn(ctx: &egui::Context, message: &str) {
    if stimulus_realize::is_being_drawn(message) {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

/// What a mini draws where its curve would be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StandIn {
    /// The type's own mark, faint: the definition is fine, and the active
    /// test leaves a variable it reads without a value.
    FamilyMark,
    /// The warning mark: the engine refused a card that should have drawn,
    /// the one case a mark must not read as data.
    Warning,
    /// The unread table: nothing was refused, or having no curve is ordinary.
    Unread,
}

/// What a mini draws in the slot a curve would have filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MiniGap {
    /// The family whose mark stands in for the curve.
    family: StimulusFamily,
    /// Whether having no curve is ordinary for this definition, so the mark is
    /// not a warning: a `PWL FILE` table or a wave file is read from a path
    /// this process may not be able to reach.
    ordinary: bool,
}

impl MiniGap {
    /// What a definition with no curve shows.
    pub(crate) fn of(definition: &StimulusDefinition) -> Self {
        let family = definition.family();
        Self {
            family,
            ordinary: matches!(family, StimulusFamily::PwlFile | StimulusFamily::WaveFile),
        }
    }

    /// What stands where the curve would be, for a definition the engine
    /// refused with `refusal`, or drew nothing for. Only the refusal that
    /// names a variable the active test leaves without a value is calm: a
    /// definition that reads a variable and is refused for another reason is
    /// still refused.
    fn stand_in(self, refusal: Option<&String>) -> StandIn {
        match refusal {
            Some(message)
                if PreviewVariables::is_refusal(message)
                    || stimulus_realize::is_being_drawn(message) =>
            {
                StandIn::FamilyMark
            }
            Some(_) if !self.ordinary => StandIn::Warning,
            _ => StandIn::Unread,
        }
    }
}

/// The family's own mark, drawn as geometry.
///
/// Vectors rather than glyphs: the bundled text faces carry no sine wave, pulse
/// train or noise band, and a missing glyph is a tofu box in the one place a
/// reader looks first to know what they are looking at. Three surfaces show it
/// — the instrument's identity band, the library browser's group headings, and
/// any list that names a family without room for a curve — so it is painted
/// once, at whatever size the caller's rectangle states.
pub(crate) fn paint_family_mark(
    painter: &egui::Painter,
    rect: Rect,
    family: StimulusFamily,
    color: egui::Color32,
) {
    let stroke = Stroke::new(1.3, color);
    let box_rect = rect.shrink(2.0);
    let x = |fraction: f32| egui::lerp(box_rect.left()..=box_rect.right(), fraction);
    let y = |fraction: f32| egui::lerp(box_rect.bottom()..=box_rect.top(), fraction);
    let line = |points: Vec<egui::Pos2>| painter.add(egui::Shape::line(points, stroke));
    match family {
        // DC / AC: a level with the small signal riding on it.
        StimulusFamily::Dc => {
            line(vec![pos2(x(0.0), y(0.5)), pos2(x(1.0), y(0.5))]);
            line(family_sine(&x, &y, 1.0, 0.18));
        }
        StimulusFamily::Sin => {
            line(family_sine(&x, &y, 1.0, 0.42));
        }
        StimulusFamily::Pulse => {
            line(vec![
                pos2(x(0.0), y(0.15)),
                pos2(x(0.2), y(0.15)),
                pos2(x(0.2), y(0.85)),
                pos2(x(0.6), y(0.85)),
                pos2(x(0.6), y(0.15)),
                pos2(x(1.0), y(0.15)),
            ]);
        }
        StimulusFamily::Pwl | StimulusFamily::PwlFile | StimulusFamily::WaveFile => {
            line(vec![
                pos2(x(0.0), y(0.2)),
                pos2(x(0.3), y(0.85)),
                pos2(x(0.6), y(0.4)),
                pos2(x(1.0), y(0.6)),
            ]);
        }
        StimulusFamily::Exp => {
            line(
                (0..=12_u8)
                    .map(|step| {
                        let fraction = f32::from(step) / 12.0;
                        pos2(x(fraction), y(0.15 + 0.7 * (1.0 - (-3.0 * fraction).exp())))
                    })
                    .collect(),
            );
        }
        StimulusFamily::Sffm => {
            line(family_sine(&x, &y, 3.0, 0.35));
        }
        StimulusFamily::Am => {
            line(family_sine(&x, &y, 4.0, 0.42));
            line(vec![
                pos2(x(0.0), y(0.6)),
                pos2(x(0.5), y(0.95)),
                pos2(x(1.0), y(0.6)),
            ]);
        }
        StimulusFamily::Pat => {
            line(vec![
                pos2(x(0.0), y(0.15)),
                pos2(x(0.25), y(0.15)),
                pos2(x(0.25), y(0.85)),
                pos2(x(0.5), y(0.85)),
                pos2(x(0.5), y(0.15)),
                pos2(x(0.75), y(0.15)),
                pos2(x(0.75), y(0.85)),
                pos2(x(1.0), y(0.85)),
            ]);
        }
        StimulusFamily::Trnoise => {
            line(
                (0..=16_u8)
                    .map(|step| {
                        let fraction = f32::from(step) / 16.0;
                        let jitter =
                            [0.5, 0.8, 0.3, 0.65, 0.2, 0.75, 0.45, 0.6][usize::from(step) % 8];
                        pos2(x(fraction), y(jitter))
                    })
                    .collect(),
            );
        }
        StimulusFamily::Trrandom => {
            line(vec![
                pos2(x(0.0), y(0.4)),
                pos2(x(0.25), y(0.4)),
                pos2(x(0.25), y(0.8)),
                pos2(x(0.5), y(0.8)),
                pos2(x(0.5), y(0.25)),
                pos2(x(0.75), y(0.25)),
                pos2(x(0.75), y(0.6)),
                pos2(x(1.0), y(0.6)),
            ]);
        }
        // Runs of unequal length between sloped edges: a sequence, where a
        // pattern's mark is square bits.
        StimulusFamily::Prbs => {
            line(vec![
                pos2(x(0.0), y(0.15)),
                pos2(x(0.1), y(0.15)),
                pos2(x(0.16), y(0.85)),
                pos2(x(0.28), y(0.85)),
                pos2(x(0.34), y(0.15)),
                pos2(x(0.58), y(0.15)),
                pos2(x(0.64), y(0.85)),
                pos2(x(0.76), y(0.85)),
                pos2(x(0.82), y(0.15)),
                pos2(x(1.0), y(0.15)),
            ]);
        }
        // Two tones summed, which beat: more than one sine.
        StimulusFamily::MultiTone => {
            line(
                (0..=32_u8)
                    .map(|step| {
                        let fraction = f32::from(step) / 32.0;
                        let turn = fraction * std::f32::consts::TAU;
                        pos2(
                            x(fraction),
                            y(0.5 + 0.24 * (2.0 * turn).sin() + 0.16 * (5.0 * turn).sin()),
                        )
                    })
                    .collect(),
            );
        }
    }
}

/// `cycles` periods of a sine across a family mark, at `amplitude` of its
/// height.
fn family_sine(
    x: &impl Fn(f32) -> f32,
    y: &impl Fn(f32) -> f32,
    cycles: f32,
    amplitude: f32,
) -> Vec<egui::Pos2> {
    (0..=24_u8)
        .map(|step| {
            let fraction = f32::from(step) / 24.0;
            pos2(
                x(fraction),
                y(0.5 + amplitude * (fraction * cycles * std::f32::consts::TAU).sin()),
            )
        })
        .collect()
}

/// What a mini shows for a table the engine could not read: a flat line, the
/// level a missing table leaves the source at, in the faint ink.
fn paint_unread_table(painter: &egui::Painter, plot: Rect, ink: egui::Color32) {
    painter.hline(plot.x_range(), plot.center().y, Stroke::new(1.0, ink));
}

/// The component editor's preview card: one waveform row in its own frame.
///
/// Kept beside the stack painter because the card is a one-row stack, and the
/// link dialog composes the same painter into a two-row one.
pub(crate) fn paint_preview_card(
    ui: &mut Ui,
    curves: &SourceCurves,
    timing: PreviewTiming,
    unit: &str,
    digits: usize,
) {
    let Some(curve) = curves.curves.first() else {
        return;
    };
    // The values a variable-held field was drawn with, said where the curve
    // is, so a reader knows which test's numbers they are looking at.
    let caption = match values_used(&curves.used, digits) {
        Some(values) => curves.caption(0, &format!("Waveform with {values}")),
        None => curves.caption(0, "Waveform"),
    };
    paint_instrument(
        ui,
        &Instrument {
            strips: &[Strip {
                curve,
                unit,
                accent: true,
                caption: &caption,
                label: "the waveform this source produces",
            }],
            row_height: 104.0,
            span: curves.span,
            window: Some(timing),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A preview draws a source's noise under the name the run seeds it by:
    /// the element the deck writes, under the instance path of the
    /// occurrence being edited, not the name as drawn.
    #[test]
    fn a_preview_seeds_noise_by_the_name_the_run_writes() {
        let mut component = Component::new(
            1,
            crate::state::ComponentType::VoltageSource,
            crate::state::Point::origin(),
        );
        component.name = "src".to_owned();
        component.value = "0".to_owned();
        let source = preview_spec(
            &component,
            crate::simulation::table_route::fixture_source_data(),
            &PreviewVariables::none(),
        )
        .expect("a level the engine reads");
        assert_eq!(source.name, "Vsrc");
        let below = crate::state::InstancePath::parse("/X1").expect("a path");
        assert_eq!(source.under(&below).name.to_ascii_uppercase(), "X1.VSRC");
    }

    /// A definition refused because the active test leaves a variable it
    /// reads without a value draws its type's calm mark; one that reads a
    /// variable and is refused for any other reason draws the warning.
    #[test]
    fn only_a_variable_without_a_value_draws_the_calm_type_mark() {
        let mut braced =
            StimulusDefinition::new("braced", crate::state::ComponentType::VoltageSourceSin)
                .expect("a sine source is placeable");
        braced.value = "0".to_owned();
        braced.params = "va={amp} freq=0".to_owned();
        let gap = MiniGap::of(&braced);

        let missing = PreviewVariables::none()
            .refusal_in("SIN(0 {amp} 1k)")
            .expect("amp has no value");
        assert_eq!(gap.stand_in(Some(&missing)), StandIn::FamilyMark);
        let refused = "The frequency must be greater than zero.".to_owned();
        assert_eq!(gap.stand_in(Some(&refused)), StandIn::Warning);
        assert_eq!(gap.stand_in(None), StandIn::Unread);
    }

    /// Every tick this surface publishes goes through the engineering
    /// formatter. `3.00e-3` on a card whose whole job is to say what a source
    /// does was the defect that closed this class.
    #[test]
    fn axis_labels_are_engineering_and_never_exponent_notation() {
        for (value, unit, digits, expected) in [
            (0.0, "V", 2, "0"),
            (3.3, "V", 2, "3.3 V"),
            (3e-3, "V", 2, "3 mV"),
            (-3e-3, "V", 2, "−3 mV"),
            (1e-6, "A", 2, "1 µA"),
            (5e-4, "s", 2, "500 µs"),
            (1e-3, "s", 2, "1 ms"),
        ] {
            assert_eq!(axis_label(value, unit, digits), expected);
        }
        for span in [1e-12, 3e-3, 1.0, 5e5, 1e9] {
            for fraction in [0.0, 0.5, 1.0] {
                let label = axis_label(span * fraction, "V", tick_digits(span));
                assert!(
                    !label.contains('e') && !label.contains('E'),
                    "{label} is exponent notation"
                );
            }
        }
    }

    /// The decimal count follows the span, so three ticks over one span read
    /// as three different numbers.
    #[test]
    fn tick_decimals_separate_the_ticks_they_label() {
        for span in [1e-3, 2e-6, 3.3, 5e5] {
            let digits = tick_digits(span);
            let labels = [0.5, 0.75, 1.0]
                .map(|fraction| axis_label(span * fraction, "V", digits))
                .to_vec();
            let unique: std::collections::BTreeSet<&String> = labels.iter().collect();
            assert_eq!(unique.len(), labels.len(), "{span}: {labels:?}");
        }
    }

    /// A row with no plot axis states the pair of levels the curve runs
    /// between, read off the samples rather than off the card.
    #[test]
    fn a_level_span_states_both_rails_in_engineering_units() {
        let pulse = WaveformReadouts::of(&[(0.0, 0.0), (1.0, 3.3), (2.0, 0.0)]).expect("readouts");
        assert_eq!(level_span_label(pulse, "V"), "0 to 3.3 V");
        let bias = WaveformReadouts::of(&[(0.0, 1.8), (1.0, 1.8)]).expect("readouts");
        assert_eq!(level_span_label(bias, "V"), "1.8 V");
        let sine =
            WaveformReadouts::of(&[(0.0, -3e-3), (1.0, 3e-3), (2.0, -3e-3)]).expect("readouts");
        assert_eq!(level_span_label(sine, "V"), "−3 mV to 3 mV");
    }

    #[test]
    fn narrow_windows_keep_the_endpoint_precision_of_the_axis() {
        assert_eq!(
            interval_label(5.998e-9, 6.016e-9, "s"),
            "5.998 ns to 6.016 ns"
        );
        assert_eq!(interval_label(998e-12, 1.016e-9, "s"), "998 ps to 1.016 ns");
        assert_eq!(interval_label(5.0, 5.000001, "V"), "5 V to 5.000001 V");
    }

    #[test]
    fn finite_rails_fill_the_band_even_at_extreme_scales() {
        for (low, high) in [(0.0, 1e-18), (0.0, 1e-40), (-f64::MAX, f64::MAX)] {
            let readouts = WaveformReadouts::spanning(low, high).unwrap();
            assert!(!flat_trace(readouts));
            let band = Rect::from_min_max(pos2(0., 0.), pos2(1., 100.));
            let placement = Placement {
                band,
                window: (0., 1.),
                readouts,
                flat: false,
            };
            assert_eq!(placement.point(0., low).y, band.bottom());
            assert_eq!(placement.point(1., high).y, band.top());
        }
    }
}
