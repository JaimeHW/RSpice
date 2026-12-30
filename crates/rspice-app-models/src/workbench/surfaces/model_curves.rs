//! The Curves view: a part's characteristic curves, solved by the engine.
//!
//! [`show_model_curves`] draws one model's curves: the benches its device is
//! measured on, the chosen bench's biases in a strip the reader edits, and a
//! pane per plot the bench draws, each with its legend on a row of its own.
//! Every curve is a solve of the model's own text; a curve the engine could
//! not solve shows the engine's message where it would have been drawn.
//!
//! Solving happens off the page thread: on the pool of task threads every
//! run shares on desktop, in a worker of its own in the browser. Each answer
//! is kept by its request — the model's text, the bench and the biases — so
//! going back to a bench or a bias set already drawn draws it at once. The
//! answers kept are the ones the reader asked for in this session; nothing
//! else is solved.

pub(crate) mod fitting;
pub(super) mod panes;
mod size;
mod solving;
pub(super) mod strip;
mod subject;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use egui::{Align, Layout, RichText, Ui, vec2};
use rspice_model_library::{BindableModel, DatasheetCurve};
use rspice_simulation::model_curves::{
    Biases, CurveDevice, CurveKey, CurveModel, CurveRequest, CurveRunError, CurveSet,
    DatasheetBiases, DatasheetPoints, Fixture,
};
use rspice_ui_kit::icons::Icon;

use crate::state::model_library::{LibraryPartKind, ModelLibrary};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Button, IconButton, busy_mark, narrow_select, select_value_width};

pub use size::DeviceSize;
use size::{GivenSize, InDesign, family_of};
use solving::Solving;
pub use subject::{EditedText, NoBench, RunReads, curve_model_of_part};

/// What the Curves view measures: a model, the model as it was last saved
/// where it has changed since, and points read off its datasheet to lay over
/// the curves they plot.
#[derive(Debug, Clone)]
pub struct CurveSubject {
    /// Which part it is, the same while its text is edited.
    part: u64,
    model: Arc<CurveModel>,
    /// The size a transistor's curves are those of.
    size: Option<DeviceSize>,
    /// Which part the reader's own size is kept for: the transistor, where
    /// this is a size bin of one.
    sized_as: u64,
    digest: [u8; 32],
    original: Option<(Arc<CurveModel>, [u8; 32])>,
    datasheet: Arc<[DatasheetPoints]>,
}

impl CurveSubject {
    /// `model`, the part `part`, with no datasheet points.
    #[must_use]
    pub fn new(part: u64, model: CurveModel) -> Self {
        Self {
            part,
            digest: model.digest(),
            model: Arc::new(model),
            size: None,
            sized_as: part,
            original: None,
            datasheet: Arc::default(),
        }
    }

    /// The model, whose instance has the size `size`, kept for the part
    /// `sized_as` once the reader sets another.
    fn at_size(mut self, sized_as: u64, size: Option<DeviceSize>) -> Self {
        self.sized_as = sized_as;
        self.size = size;
        self
    }

    /// The model with `datasheet` laid over the curves each of its curves
    /// plots.
    #[must_use]
    pub fn with_datasheet(mut self, datasheet: &[DatasheetCurve]) -> Self {
        self.datasheet = datasheet
            .iter()
            .filter_map(|curve| DatasheetPoints::of(self.model.device, curve))
            .collect();
        self
    }

    /// The model with the curves of `original`, the same device as it was
    /// last saved, under its own.
    #[must_use]
    pub fn over(mut self, original: CurveModel) -> Self {
        let digest = original.digest();
        self.original = (original.device == self.model.device && digest != self.digest)
            .then(|| (Arc::new(original), digest));
        self
    }
}

/// `model`, its instance `size` large.
fn sized(mut model: CurveModel, size: Option<DeviceSize>) -> CurveModel {
    if let Some(size) = size {
        model.instance_parameters = size.on_instance();
    }
    model
}

/// What a bench drew of a model, or why it drew nothing.
pub type Answer = Result<CurveSet, CurveRunError>;

/// Which model and bench a set of biases is for.
type BenchOf = ([u8; 32], Fixture);

/// Which part and bench the reader's own biases are for: they stay as the
/// part is edited.
type PartBench = (u64, Fixture);

/// How long the reader's typing rests, in seconds, before the curves are
/// solved for what they typed: a solve begun at each key would be stopped
/// at the next.
const TYPING_PAUSE: f64 = 0.25;

/// A part as the benches measure it, by the text it was read from and what
/// stands beside that text: reading a part is done once, not every frame.
#[derive(Debug, Clone)]
struct ReadPart {
    beside: u64,
    text: u64,
    subject: Result<CurveSubject, NoBench>,
}

/// What the Curves view keeps between frames.
#[derive(Debug, Clone, Default)]
pub struct ModelCurvesState {
    /// Whether the panes draw the minor grid between the labelled ticks, as
    /// a new Results waveform view does by the same preference.
    pub(crate) minor_grid: bool,
    /// The bench the reader chose, kept as they move between parts of the
    /// same kind.
    fixture: Option<Fixture>,
    /// Biases the reader set, by part and bench. A bench they have not
    /// touched runs at its defaults.
    chosen: HashMap<PartBench, Biases>,
    /// Every answer drawn this session, by its request.
    answers: HashMap<CurveKey, Arc<Answer>>,
    /// The request last drawn for each part and bench, still shown while
    /// another set of its biases, or the part as it was just edited, solves.
    last_drawn: HashMap<PartBench, CurveKey>,
    /// The request solving now. Dropping the last handle stops it.
    solving: Option<Arc<Solving>>,
    /// The request for the curves of the model as last saved, solving now.
    solving_original: Option<Arc<Solving>>,
    /// What the reader is typing into the bias strip.
    drafts: strip::Drafts,
    /// Each bench's defaults for a model, read off its card, shown in the
    /// strip before the first answer is in.
    defaults: HashMap<BenchOf, Option<Biases>>,
    /// The part last shown, as its file or the text being edited writes it.
    part: Option<ReadPart>,
    /// The part as a fit under way last left it, drawn in place of the text
    /// while the page still reads the text.
    fitted: Option<ReadPart>,
    /// The sizes the reader set, by part. A transistor they set none for has
    /// the size the design gives it, or its card.
    sizes: HashMap<u64, DeviceSize>,
    /// The size the design gives the transistor last shown.
    in_design: Option<InDesign>,
    /// The text the reader typed last, which `part` does not read yet, and
    /// when they typed it.
    typed: Option<(u64, f64)>,
}

impl ModelCurvesState {
    /// Whether a request is solving now, or will be once the reader's typing
    /// rests.
    #[must_use]
    pub fn is_solving(&self) -> bool {
        self.solving.is_some() || self.solving_original.is_some() || self.typed.is_some()
    }

    /// Whether the reader typed `text` so lately that they may still be
    /// typing; a frame is asked for when they no longer can be.
    fn is_typing(&mut self, ctx: &egui::Context, text: u64) -> bool {
        let now = ctx.input(|input| input.time);
        let since = match self.typed {
            Some((typed, since)) if typed == text => since,
            _ => now,
        };
        let left = since + TYPING_PAUSE - now;
        self.typed = (left > 0.0).then_some((text, since));
        if left > 0.0 {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
        }
        left > 0.0
    }

    /// Choose `fixture` for `subject`, at `biases` where they are given and
    /// at the bench's defaults where not, as a reader does through the bench
    /// band and the strip.
    pub fn choose(&mut self, subject: &CurveSubject, fixture: Fixture, biases: Option<Biases>) {
        self.fixture = Some(fixture);
        let bench = (subject.part, fixture);
        match biases {
            Some(biases) => {
                self.chosen.insert(bench, biases);
            }
            None => {
                self.chosen.remove(&bench);
            }
        }
    }

    /// Show `fixture` of the part last shown where its datasheet points
    /// were taken, letting go biases the reader set there.
    pub fn show_at_points(&mut self, fixture: Fixture) {
        self.fixture = Some(fixture);
        if let Some(Ok(subject)) = self.part.as_ref().map(|part| &part.subject) {
            self.chosen.remove(&(subject.part, fixture));
        }
    }

    /// The size the reader set for the part `part`, where a device that is
    /// measured at `first` before they set one can have it.
    fn size_set(&self, part: u64, first: DeviceSize) -> DeviceSize {
        let set = self.sizes.get(&part).copied();
        set.filter(|set| set.fins == first.fins).unwrap_or(first)
    }

    /// The size the design gives the transistor `part`, as it was last
    /// looked up.
    fn given(&self, part: u64) -> Option<GivenSize> {
        let held = self.in_design.as_ref().filter(|held| held.part == part);
        held.and_then(|held| held.given)
    }

    /// The size the design `reads` belong to gives the transistor `part` of
    /// `library`, which it runs as `runs`.
    fn look_up<'a>(
        &mut self,
        part: u64,
        reads: &RunReads<'_>,
        library: &ModelLibrary,
        runs: impl FnOnce() -> Option<BindableModel<'a>>,
    ) -> Option<GivenSize> {
        let model = reads.model?;
        let held = self.in_design.take();
        let looked_up = InDesign::looked_up(held, part, model, &library.name, runs);
        self.in_design.insert(looked_up).given
    }

    /// The answer last drawn for the part `part` on `fixture`.
    fn drawn(&self, part: u64, fixture: Fixture) -> Option<Arc<Answer>> {
        let key = self.last_drawn.get(&(part, fixture))?;
        self.answers.get(key).cloned()
    }

    /// Take in the answers that came in since the last frame.
    fn collect(&mut self) {
        for solving in [&mut self.solving, &mut self.solving_original] {
            if let Some((key, answer)) = solving
                .as_ref()
                .and_then(|solving| Some((solving.key().clone(), solving.take()?)))
            {
                self.answers.insert(key, Arc::new(answer));
                *solving = None;
            }
        }
    }

    /// The answer `slot` is for, started where nothing has it or solves it
    /// yet; a request of the slot the reader has moved away from stops.
    fn ask(
        &mut self,
        slot: Slot,
        key: &CurveKey,
        request: impl FnOnce() -> CurveRequest,
        ctx: &egui::Context,
    ) -> Option<Arc<Answer>> {
        let solving = match slot {
            Slot::Now => &mut self.solving,
            Slot::Original => &mut self.solving_original,
        };
        if solving.as_ref().is_some_and(|solving| solving.key() != key) {
            *solving = None;
        }
        let answer = self.answers.get(key).cloned();
        if answer.is_none() && solving.is_none() {
            *solving = Some(Arc::new(Solving::start(request(), ctx)));
        }
        answer
    }

    /// The biases `fixture` runs at for `subject`: those of what was last
    /// drawn of it, else the ones the reader set, else the bench's defaults,
    /// read off the card where it is read on its own. A model read among
    /// other files waits for its first answer, which says the defaults it
    /// ran at: reading a kit's files is the solve's work, never a frame's.
    fn biases_of(&mut self, subject: &CurveSubject, fixture: Fixture) -> Option<Biases> {
        let held = (subject.part, fixture);
        let chosen = self.chosen.get(&held).cloned();
        self.last_drawn
            .get(&held)
            .and_then(|key| self.answers.get(key))
            .and_then(|answer| answer.as_ref().as_ref().ok())
            .filter(|set| set.fixture == fixture)
            .map(|set| set.biases.clone())
            .or(chosen)
            .or_else(|| {
                self.defaults
                    .entry((subject.digest, fixture))
                    .or_insert_with(|| {
                        let card = card_alone(&subject.model)?;
                        rspice_simulation::model_curves::default_biases(
                            &card,
                            fixture,
                            &rspice_core::NoAbort,
                        )
                        .ok()
                    })
                    .clone()
            })
    }
}

/// Whose curves a request draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// The model as it stands.
    Now,
    /// The model as it was last saved.
    Original,
}

/// A datasheet point on the bench shown: which of the bench's datasheet
/// curves it is of, and its place on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PointPlace {
    pub curve: usize,
    pub point: usize,
}

/// The bench a part's curves are shown on, the biases it runs at where they
/// are known, and what was last drawn there.
#[derive(Debug, Clone)]
pub struct BenchShown {
    pub device: CurveDevice,
    pub fixture: Fixture,
    pub biases: Option<Biases>,
    pub drawn: Option<Arc<Answer>>,
}

/// What the Curves view holds, for a test that reads what it drew.
#[cfg(any(test, feature = "test-support"))]
impl crate::workbench::slots::ModelsState {
    /// Whether the Curves view is solving a request now.
    #[must_use]
    pub fn curves_solving(&self) -> bool {
        self.model_curves.is_solving()
    }

    /// Every answer the Curves view drew this session.
    #[must_use]
    pub fn curve_answers(&self) -> Vec<Answer> {
        self.model_curves
            .answers
            .values()
            .map(|answer| (**answer).clone())
            .collect()
    }

    /// The model the Curves view measures for the part last shown, or why
    /// that part has no curves.
    #[must_use]
    pub fn curve_model_shown(&self) -> Option<Result<CurveModel, String>> {
        self.model_curves.part.as_ref().map(|part| {
            part.subject
                .as_ref()
                .map(|subject| (*subject.model).clone())
                .map_err(|none| none.why.clone())
        })
    }
}

/// The curves of `part_id` in `library` in all of `ui`'s room, read among
/// what a run of the open test `reads`, with the points the project keeps of
/// its `datasheet`; where the part has no bench, why.
pub fn show_part_curves(
    ui: &mut Ui,
    reads: &RunReads<'_>,
    library: &ModelLibrary,
    part_id: &str,
    kind: LibraryPartKind,
    datasheet: &[DatasheetCurve],
    state: &mut ModelCurvesState,
) {
    let part = part_identity(Some(library), part_id, kind);
    // The page shows a transistor written as size bins as one part, so its
    // curves are those of the bin its size falls in.
    let family = (kind == LibraryPartKind::Model)
        .then(|| family_of(library, part_id))
        .flatten();
    let sized_as = family.as_ref().map_or(part, |family| {
        part_identity(Some(library), family.name(), kind)
    });
    let card = || subject::sized_card(reads, library, part_id, kind);
    let given = state.look_up(part, reads, library, || {
        family.clone().or_else(|| card().map(BindableModel::Card))
    });
    let key = {
        let mut hasher = DefaultHasher::new();
        part.hash(&mut hasher);
        library.source_closure.hash(&mut hasher);
        library.source_contents.len().hash(&mut hasher);
        datasheet.hash(&mut hasher);
        reads.hash_into(&mut hasher);
        given.map(GivenSize::bits).hash(&mut hasher);
        state
            .sizes
            .get(&sized_as)
            .map(|size| size.bits())
            .hash(&mut hasher);
        hasher.finish()
    };
    // Text no reader types reads as it stands.
    state.typed = None;
    if (state.part.as_ref()).is_none_or(|held| (held.beside, held.text) != (key, 0)) {
        let size = card().map(|card| {
            let first = DeviceSize::at_first(card, given);
            state.size_set(sized_as, first)
        });
        let subject = curve_model_of_part(reads, library, part_id, kind).map(|mut model| {
            if let (Some(family), Some(_)) = (&family, size) {
                family.name().clone_into(&mut model.name);
            }
            CurveSubject::new(part, sized(model, size))
                .at_size(sized_as, size)
                .with_datasheet(datasheet)
        });
        state.part = Some(ReadPart {
            beside: key,
            text: 0,
            subject,
        });
    }
    let subject = state.part.as_ref().map(|held| held.subject.clone());
    show_subject(ui, subject, state, None);
}

/// The curves of `subject`, or why it has none.
fn show_subject(
    ui: &mut Ui,
    subject: Option<Result<CurveSubject, NoBench>>,
    state: &mut ModelCurvesState,
    marked: Option<&[PointPlace]>,
) -> Option<PointPlace> {
    match subject? {
        Ok(subject) => show_model_curves(ui, &subject, state, marked),
        Err(NoBench { why, .. }) => {
            rspice_ui_kit::panels::empty_state(
                ui,
                rspice_ui_kit::panels::WorkbenchIcon::Results,
                "No curves for this part",
                &why,
            );
            None
        }
    }
}

/// Which part `part_id` of `library` is, whatever its text says.
fn part_identity(library: Option<&ModelLibrary>, part_id: &str, kind: LibraryPartKind) -> u64 {
    let mut hasher = DefaultHasher::new();
    library.map(|library| &library.name).hash(&mut hasher);
    part_id.hash(&mut hasher);
    matches!(kind, LibraryPartKind::Subcircuit).hash(&mut hasher);
    hasher.finish()
}

/// A part as the text being edited writes it, with what stands beside it.
pub struct TextPart<'a> {
    pub edited: EditedText<'a>,
    /// Whether the text is what a fit under way last tried, not what the
    /// reader wrote.
    pub fitting: bool,
    /// The points read off the part's datasheet.
    pub datasheet: &'a [DatasheetCurve],
}

impl TextPart<'_> {
    /// The model as the text writes it, among what a run of the open test
    /// `reads`, at the size `state` last drew it: what a fit of its
    /// parameters measures.
    pub fn curve_model(
        &self,
        reads: &RunReads<'_>,
        state: &ModelCurvesState,
    ) -> Result<CurveModel, NoBench> {
        let EditedText {
            library,
            part_id,
            kind,
            ..
        } = self.edited;
        let part = part_identity(library, part_id, kind);
        let size = self.size(part, state.given(part), state);
        subject::curve_model_of_text(reads, self.edited).map(|model| sized(model, size))
    }

    /// The size the curves of the part, `part`, are those of, where the
    /// design gives it `given`.
    fn size(
        &self,
        part: u64,
        given: Option<GivenSize>,
        state: &ModelCurvesState,
    ) -> Option<DeviceSize> {
        let card = subject::sized_card_of_text(&self.edited)?;
        Some(state.size_set(part, DeviceSize::at_first(&card, given)))
    }

    /// Whether the part's curves are missing because its file no longer
    /// holds it as it was opened, which the curves' room then says.
    pub fn is_lost(
        &self,
        ctx: &egui::Context,
        reads: &RunReads<'_>,
        state: &mut ModelCurvesState,
    ) -> bool {
        matches!(self.subject(ctx, reads, state), Some(Err(none)) if none.lost)
    }

    /// Draw the part's curves in all of `ui`'s room, its text read in place
    /// of what its file holds among what a run of the open test `reads`, so
    /// they follow the text as it is edited, with the datasheet points
    /// `marked` picked out. Returns the point the reader pressed.
    pub fn show(
        &self,
        ui: &mut Ui,
        reads: &RunReads<'_>,
        state: &mut ModelCurvesState,
        marked: &[PointPlace],
    ) -> Option<PointPlace> {
        let subject = self.subject(ui.ctx(), reads, state);
        show_subject(ui, subject, state, Some(marked))
    }

    /// The bench the part's curves are shown on. None where no bench draws
    /// any: a subcircuit whose pins name no op-amp has none, so its editor
    /// gives the curves no room.
    pub fn bench(
        &self,
        ctx: &egui::Context,
        reads: &RunReads<'_>,
        state: &mut ModelCurvesState,
    ) -> Option<BenchShown> {
        let subject = self.subject(ctx, reads, state)?.ok()?;
        let device = subject.model.device;
        let fixture = bench_shown(device, state.fixture);
        Some(BenchShown {
            device,
            fixture,
            biases: state.biases_of(&subject, fixture),
            drawn: state.drawn(subject.part, fixture),
        })
    }

    /// What the bench reads of the part, read again only when its text, its
    /// points or what the test reads changed, and after a key once the
    /// typing rests.
    fn subject(
        &self,
        ctx: &egui::Context,
        reads: &RunReads<'_>,
        state: &mut ModelCurvesState,
    ) -> Option<Result<CurveSubject, NoBench>> {
        let EditedText {
            library,
            part_id,
            kind,
            site,
            saved,
            text,
        } = self.edited;
        let part = part_identity(library, part_id, kind);
        let given = library.and_then(|library| {
            state.look_up(part, reads, library, || {
                subject::sized_card(reads, library, part_id, kind).map(BindableModel::Card)
            })
        });
        let beside = {
            let mut hasher = DefaultHasher::new();
            part.hash(&mut hasher);
            site.hash(&mut hasher);
            saved.hash(&mut hasher);
            self.datasheet.hash(&mut hasher);
            reads.hash_into(&mut hasher);
            given.map(GivenSize::bits).hash(&mut hasher);
            state
                .sizes
                .get(&part)
                .map(|size| size.bits())
                .hash(&mut hasher);
            hasher.finish()
        };
        let written = {
            let mut hasher = DefaultHasher::new();
            text.hash(&mut hasher);
            hasher.finish()
        };
        let slot = |state: &mut ModelCurvesState| {
            if self.fitting {
                state.fitted.take()
            } else {
                state.part.take()
            }
        };
        let held = slot(state).filter(|held| held.beside == beside);
        let stands = match &held {
            Some(held) if held.text == written => {
                if !self.fitting {
                    state.typed = None;
                }
                true
            }
            Some(_) => !self.fitting && state.is_typing(ctx, written),
            None => {
                state.typed = None;
                false
            }
        };
        let read = if stands { held } else { None }.unwrap_or_else(|| {
            let size = self.size(part, given, state);
            let read = |text: &str| {
                let edited = EditedText {
                    text,
                    ..self.edited
                };
                subject::curve_model_of_text(reads, edited).map(|model| sized(model, size))
            };
            let subject = read(text).map(|model| {
                let subject = CurveSubject::new(part, model)
                    .at_size(part, size)
                    .with_datasheet(self.datasheet);
                let changed = !saved.is_empty() && saved != text;
                match changed.then(|| read(saved)) {
                    Some(Ok(original)) => subject.over(original),
                    _ => subject,
                }
            });
            ReadPart {
                beside,
                text: written,
                subject,
            }
        });
        let subject = read.subject.clone();
        *(if self.fitting {
            &mut state.fitted
        } else {
            &mut state.part
        }) = Some(read);
        Some(subject)
    }
}

/// The bench shown of `device`: the one the reader `chose` where the device
/// is measured on it, else its first.
fn bench_shown(device: CurveDevice, chose: Option<Fixture>) -> Fixture {
    let fixtures = device.fixtures();
    chose
        .filter(|fixture| fixtures.contains(fixture))
        .unwrap_or(fixtures[0])
}

/// Draw `subject`'s curves in all of `ui`'s room: the bench choice and the
/// strip of its size and biases on top, the panes under them. Where the page
/// lists the datasheet points, those `marked` are picked out, and the one
/// the reader pressed is returned.
pub fn show_model_curves(
    ui: &mut Ui,
    subject: &CurveSubject,
    state: &mut ModelCurvesState,
    marked: Option<&[PointPlace]>,
) -> Option<PointPlace> {
    let fixtures = subject.model.device.fixtures();
    let fixture = bench_shown(subject.model.device, state.fixture);
    state.fixture = Some(fixture);
    state.collect();
    let bench_of = (subject.digest, fixture);
    let held = (subject.part, fixture);
    let chosen = state.chosen.get(&held).cloned();
    let datasheet = DatasheetBiases::of(fixture, &subject.datasheet);
    let request = |model: &CurveModel, biases: Option<Biases>| CurveRequest {
        model: model.clone(),
        fixture,
        biases,
        datasheet: datasheet.clone(),
    };
    let key = CurveKey::of(subject.digest, fixture, chosen.as_ref(), datasheet.as_ref());
    let answer = state.ask(
        Slot::Now,
        &key,
        || request(&subject.model, chosen.clone()),
        ui.ctx(),
    );
    if answer
        .as_deref()
        .is_some_and(|answer| !matches!(answer, Err(CurveRunError::Cancelled)))
    {
        state.last_drawn.insert(held, key.clone());
    }
    // What the panes draw: this request's answer, or while it solves the
    // last one drawn for this part and bench.
    let drawn = answer.clone().or_else(|| {
        state
            .last_drawn
            .get(&held)
            .and_then(|key| state.answers.get(key))
            .cloned()
    });
    // The model as it was last saved, at the biases of the curves drawn over
    // it.
    let original = match (&subject.original, drawn.as_deref()) {
        (Some((model, digest)), Some(Ok(set))) => {
            let key = CurveKey::of(*digest, fixture, Some(&set.biases), None);
            let biases = Some(set.biases.clone());
            state.ask(Slot::Original, &key, || request(model, biases), ui.ctx())
        }
        _ => {
            state.solving_original = None;
            None
        }
    };

    let solving = state.is_solving();
    let shown_biases = state.biases_of(subject, fixture);
    let strip = strip::BiasStrip::of(
        ui,
        &mut state.drafts,
        bench_of,
        subject.model.device,
        fixture,
        subject.size,
        shown_biases.as_ref(),
    );
    let (actions, beside) = bench_band(
        ui,
        fixtures,
        fixture,
        solving,
        chosen.is_some() || state.sizes.contains_key(&subject.sized_as),
        strip.as_ref(),
    );
    let set = strip.map_or_else(strip::Set::default, |strip| strip.show(ui, beside));
    if let Some(choice) = actions.fixture {
        state.fixture = Some(choice);
        return None;
    }
    if actions.cancel {
        for solving in [&state.solving, &state.solving_original]
            .into_iter()
            .flatten()
        {
            solving.cancel();
        }
    }
    if actions.defaults {
        state.choose(subject, fixture, None);
        state.sizes.remove(&subject.sized_as);
        return None;
    }
    if let Some(biases) = set.biases {
        state.choose(subject, fixture, Some(biases));
    }
    if let Some(size) = set.size {
        state.sizes.insert(subject.sized_as, size);
        ui.ctx().request_repaint();
    }
    let cancelled = matches!(answer.as_deref(), Some(Err(CurveRunError::Cancelled)));
    if cancelled {
        if cancelled_row(ui) {
            state.answers.remove(&key);
        }
        return None;
    }
    // The panes run to the column's edges and down to the dock under it,
    // as a Results plot does, on the ground every plot in Results stands on;
    // where no curve drew there is no plot, and the reason stands on the
    // pane's own ground.
    let plotted = drawn.as_deref().is_some_and(|answer| {
        answer.as_ref().is_ok_and(|set| {
            set.panes
                .iter()
                .flat_map(|pane| &pane.curves)
                .any(|curve| curve.outcome.is_ok())
        })
    });
    if plotted {
        let t = rspice_ui_kit::tokens::Tokens::get(ui.ctx());
        ui.painter()
            .rect_filled(ui.available_rect_before_wrap(), 0.0, t.color.canvas_bg);
    }
    ui.scope(|ui| {
        ui.set_min_size(ui.available_size());
        match drawn.as_deref() {
            Some(Ok(set)) => panes::show_panes(
                ui,
                &panes::Shown {
                    device: subject.model.device,
                    set,
                    original: original
                        .as_deref()
                        .and_then(|original| original.as_ref().ok()),
                    datasheet: &subject.datasheet,
                    marked,
                    minor_grid: state.minor_grid,
                },
            ),
            Some(Err(error)) => {
                panes::message(ui, &error.to_string(), false);
                None
            }
            None => {
                panes::message(ui, "Solving the curves.", false);
                None
            }
        }
    })
    .inner
}

/// `model` reading its own card alone, where its own library is one file
/// read whole: what a frame can read the card's ratings from without
/// reading any other file.
fn card_alone(model: &CurveModel) -> Option<CurveModel> {
    let own = model.own_library()?;
    (own.sources.len() == 1 && own.sections.is_empty()).then(|| CurveModel {
        name: model.name.clone(),
        device: model.device,
        form: model.form.clone(),
        libraries: vec![own.clone()],
        own: 0,
        instance_parameters: model.instance_parameters.clone(),
    })
}

/// What the reader did in the bench band.
struct BandActions {
    fixture: Option<Fixture>,
    cancel: bool,
    defaults: bool,
}

/// The band on top: on the left the list the bench is chosen from, only as
/// wide as the name in it; on the right, while a request solves, a busy mark
/// and the Cancel button, and once the reader has set biases of their own,
/// the button that restores the defaults. Between the two stand the biases of
/// `strip`, where that saves a row under the band: all of them, or as many of
/// the first as fit where the others then need fewer rows. The room for them
/// is the second value returned. Where it is short the buttons give up their
/// words first, and then the biases some of the air between them. The
/// buttons' room is kept while there is none to press, so no value moves when
/// one is set.
fn bench_band(
    ui: &mut Ui,
    fixtures: &[Fixture],
    fixture: Fixture,
    solving: bool,
    chosen: bool,
    strip: Option<&strip::BiasStrip>,
) -> (BandActions, Option<strip::Beside>) {
    let t = Tokens::get(ui.ctx());
    let mut actions = BandActions {
        fixture: None,
        cancel: false,
        defaults: false,
    };
    // One row tall, as every bar on the Models page is, its choices and
    // buttons at the compact height.
    let height = rspice_ui_kit::widgets::compact_page_bar_height(ui);
    let (band, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
    // It stands on its pane's ground, as the pane's tab strip does, so the
    // two read as one band.
    ui.painter().hline(
        band.x_range(),
        band.bottom() - 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(egui::Rect::from_min_max(
                band.min + vec2(8.0, 0.0),
                band.max - vec2(8.0, 1.0),
            ))
            .layout(Layout::left_to_right(Align::Center)),
    );
    row.spacing_mut().item_spacing.x = 4.0;
    row.spacing_mut().interact_size.y = crate::ui::widgets::compact_height(&t.metrics);
    let titles = fixtures
        .iter()
        .map(|fixture| fixture.title())
        .collect::<Vec<_>>();
    let index = fixtures
        .iter()
        .position(|candidate| *candidate == fixture)
        .unwrap_or_default();
    let options = titles
        .iter()
        .map(|title| (*title).to_owned())
        .collect::<Vec<_>>();
    let list = select_value_width(&row, titles[index]);
    let buttons = (Button::new("Cancel").measured_width(&row) + 80.0)
        .max(Button::new("Restore defaults").measured_width(&row));
    let icon = if t.metrics.is_touch() {
        t.metrics.touch_target()
    } else {
        crate::ui::widgets::compact_height(&t.metrics)
    };
    let room = row.available_width() - list - 8.0;
    let ways = [
        (true, strip::GROUP_GAP),
        (false, strip::GROUP_GAP),
        (false, strip::TIGHT_GAP),
    ];
    let way = strip.and_then(|strip| {
        let under = |count| strip.rows_after(count, row.available_width());
        let rows = under(0);
        let saving = (1..=strip.len()).rev().filter(|&count| under(count) < rows);
        saving
            .flat_map(|count| ways.map(|(words, gap)| (words, gap, count)))
            .map(|(words, gap, count)| (words, gap, count, strip.row_width(count, gap)))
            .find(|(words, gap, _, wide)| gap + wide + if *words { buttons } else { icon } <= room)
    });
    let words = way.map_or(buttons <= room, |(words, ..)| words);
    let beside = way.map(|(_, gap, count, wide)| {
        let left = row.max_rect().left() + list + gap;
        strip::Beside {
            count,
            room: egui::Rect::from_min_size(egui::pos2(left, band.top()), vec2(wide, height)),
            gap,
        }
    });
    if let Some(picked) = narrow_select(
        &mut row,
        "model-curves-bench-list",
        "Bench",
        titles[index],
        &options,
    ) {
        actions.fixture = fixtures.get(picked).copied();
    }
    row.with_layout(Layout::right_to_left(Align::Center), |row| {
        row.spacing_mut().item_spacing.x = 4.0;
        if !words {
            let button = |icon_drawn, name| IconButton::new(icon_drawn).side(icon).tooltip(name);
            if solving {
                actions.cancel = button(Icon::Stop, "Cancel").show(row).clicked();
            } else if chosen {
                actions.defaults = button(Icon::Refresh, "Restore defaults")
                    .show(row)
                    .clicked();
            }
        } else if solving {
            actions.cancel = Button::new("Cancel").show(row).clicked();
            row.label(
                RichText::new("Solving")
                    .font(theme::sans(tokens::FS_1, FontWeight::Regular))
                    .color(t.color.text_dim),
            );
            busy_mark(row, 12.0);
        } else if chosen {
            actions.defaults = Button::new("Restore defaults").show(row).clicked();
        }
    });
    (actions, beside)
}

/// The row a cancelled request leaves, with the button that solves it
/// again; whether that button was pressed.
fn cancelled_row(ui: &mut Ui) -> bool {
    let t = Tokens::get(ui.ctx());
    let mut again = false;
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.add_space(8.0);
        ui.label(
            RichText::new("The curves were cancelled before they were drawn.")
                .color(t.color.text_dim),
        );
        again = Button::new("Solve again").show(ui).clicked();
    });
    again
}
