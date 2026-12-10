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

mod panes;
mod solving;
mod strip;
mod subject;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Align, Layout, RichText, Ui, vec2};
use rspice_simulation::model_curves::{
    Biases, CurveKey, CurveModel, CurveRequest, CurveRunError, DatasheetPoints, Fixture,
};

use crate::state::model_library::{LibraryPartKind, ModelLibrary};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{
    Button, SegmentedWidth, busy_mark, segmented, segmented_natural_width, select, select_width,
};

use solving::{Answer, Solving};
pub use subject::{NoBench, curve_model_of_part};

/// What the Curves view measures: a model, and points read off its
/// datasheet to lay over the curves they plot.
#[derive(Debug, Clone)]
pub struct CurveSubject {
    model: Arc<CurveModel>,
    digest: [u8; 32],
    datasheet: Arc<[DatasheetPoints]>,
}

impl CurveSubject {
    /// `model`, with no datasheet points.
    #[must_use]
    pub fn new(model: CurveModel) -> Self {
        Self::with_datasheet(model, Vec::new())
    }

    /// `model`, with `datasheet` laid over the curves each set of points
    /// plots.
    #[must_use]
    pub fn with_datasheet(model: CurveModel, datasheet: Vec<DatasheetPoints>) -> Self {
        Self {
            digest: model.digest(),
            model: Arc::new(model),
            datasheet: datasheet.into(),
        }
    }
}

/// Which model and bench a set of biases belongs to.
type BenchOf = ([u8; 32], Fixture);

/// What the Curves view keeps between frames.
#[derive(Debug, Clone, Default)]
pub struct ModelCurvesState {
    /// The bench the reader chose, kept as they move between parts of the
    /// same kind.
    fixture: Option<Fixture>,
    /// Biases the reader set, by model and bench. A bench they have not
    /// touched runs at its defaults.
    chosen: HashMap<BenchOf, Biases>,
    /// Every answer drawn this session, by its request.
    answers: HashMap<CurveKey, Arc<Answer>>,
    /// The request last drawn for each model and bench, still shown while
    /// another set of its biases solves.
    last_drawn: HashMap<BenchOf, CurveKey>,
    /// The request solving now. Dropping the last handle stops it.
    solving: Option<Arc<Solving>>,
    /// What the reader is typing into the bias strip.
    drafts: strip::Drafts,
    /// Each bench's defaults for a model, read off its card, shown in the
    /// strip before the first answer is in.
    defaults: HashMap<BenchOf, Option<Biases>>,
    /// The part last shown, as the benches measure it, by the library text
    /// and part it was built from: reading a library's text into a model is
    /// done once, not every frame.
    part: Option<(u64, Result<CurveSubject, NoBench>)>,
}

impl ModelCurvesState {
    /// Whether a request is solving now.
    #[must_use]
    pub fn is_solving(&self) -> bool {
        self.solving.is_some()
    }

    /// Choose `fixture` for `model`, at `biases` where they are given and at
    /// the bench's defaults where not, as a reader does through the bench
    /// band and the strip.
    pub fn choose(&mut self, model: &CurveModel, fixture: Fixture, biases: Option<Biases>) {
        self.fixture = Some(fixture);
        let bench = (model.digest(), fixture);
        match biases {
            Some(biases) => {
                self.chosen.insert(bench, biases);
            }
            None => {
                self.chosen.remove(&bench);
            }
        }
    }

    /// Take in an answer that came in since the last frame.
    fn collect(&mut self) {
        let Some(solving) = self.solving.as_ref() else {
            return;
        };
        if let Some(answer) = solving.take() {
            let key = solving.key().clone();
            self.answers.insert(key, Arc::new(answer));
            self.solving = None;
        }
    }
}

/// The curves of `part_id` in `library` in all of `ui`'s room; where the part
/// has no bench, why.
pub fn show_part_curves(
    ui: &mut Ui,
    library: &ModelLibrary,
    part_id: &str,
    kind: LibraryPartKind,
    state: &mut ModelCurvesState,
) {
    let key = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        library.name.hash(&mut hasher);
        library.source_closure.hash(&mut hasher);
        library.source_contents.len().hash(&mut hasher);
        part_id.hash(&mut hasher);
        matches!(kind, LibraryPartKind::Subcircuit).hash(&mut hasher);
        hasher.finish()
    };
    if state.part.as_ref().is_none_or(|(held, _)| *held != key) {
        let subject = curve_model_of_part(library, part_id, kind).map(CurveSubject::new);
        state.part = Some((key, subject));
    }
    match state.part.as_ref().map(|(_, subject)| subject.clone()) {
        Some(Ok(subject)) => show_model_curves(ui, &subject, state),
        Some(Err(NoBench(why))) => {
            rspice_ui_kit::panels::empty_state(
                ui,
                rspice_ui_kit::panels::WorkbenchIcon::Results,
                "No curves for this part",
                &why,
            );
        }
        None => {}
    }
}

/// Whether a bench draws curves of `part_id` as `text` writes it: a
/// subcircuit whose pins name no op-amp has none, so its editor gives the
/// curves no room.
pub fn text_has_bench(
    library: Option<&ModelLibrary>,
    part_id: &str,
    kind: LibraryPartKind,
    spice_type: Option<&str>,
    text: &str,
    state: &mut ModelCurvesState,
) -> bool {
    matches!(
        text_subject(library, part_id, kind, spice_type, text, state),
        Some(Ok(_))
    )
}

/// The curves of `part_id` as `text` writes it, read in place of what its
/// file holds, so they follow the text as it is edited.
pub fn show_text_curves(
    ui: &mut Ui,
    library: Option<&ModelLibrary>,
    part_id: &str,
    kind: LibraryPartKind,
    spice_type: Option<&str>,
    text: &str,
    state: &mut ModelCurvesState,
) {
    match text_subject(library, part_id, kind, spice_type, text, state) {
        Some(Ok(subject)) => show_model_curves(ui, &subject, state),
        Some(Err(NoBench(why))) => {
            rspice_ui_kit::panels::empty_state(
                ui,
                rspice_ui_kit::panels::WorkbenchIcon::Results,
                "No curves for this part",
                &why,
            );
        }
        None => {}
    }
}

/// What the bench reads of `part_id` as `text` writes it, read again only
/// when the text or the part changed.
fn text_subject(
    library: Option<&ModelLibrary>,
    part_id: &str,
    kind: LibraryPartKind,
    spice_type: Option<&str>,
    text: &str,
    state: &mut ModelCurvesState,
) -> Option<Result<CurveSubject, NoBench>> {
    let key = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        library.map(|library| &library.name).hash(&mut hasher);
        part_id.hash(&mut hasher);
        matches!(kind, LibraryPartKind::Subcircuit).hash(&mut hasher);
        spice_type.hash(&mut hasher);
        text.hash(&mut hasher);
        hasher.finish()
    };
    if state.part.as_ref().is_none_or(|(held, _)| *held != key) {
        let subject = subject::curve_model_of_text(library, part_id, kind, spice_type, text)
            .map(CurveSubject::new);
        state.part = Some((key, subject));
    }
    state.part.as_ref().map(|(_, subject)| subject.clone())
}

/// Whether a subcircuit's pins name an op-amp's inputs, supplies and output.
pub(crate) fn is_op_amp(ports: &[String], description: Option<&str>) -> bool {
    subject::op_amp_pins(ports, description).is_some()
}

/// Draw `subject`'s curves in all of `ui`'s room: the bench choice and the
/// strip of its biases on top, the panes under them.
pub fn show_model_curves(ui: &mut Ui, subject: &CurveSubject, state: &mut ModelCurvesState) {
    let fixtures = subject.model.device.fixtures();
    let fixture = state
        .fixture
        .filter(|fixture| fixtures.contains(fixture))
        .unwrap_or(fixtures[0]);
    state.fixture = Some(fixture);
    state.collect();
    let bench_of = (subject.digest, fixture);
    let chosen = state.chosen.get(&bench_of).cloned();
    let key = CurveKey::of(subject.digest, fixture, chosen.as_ref());
    // A request the reader has moved away from stops solving.
    if state
        .solving
        .as_ref()
        .is_some_and(|solving| solving.key() != &key)
    {
        state.solving = None;
    }
    if !state.answers.contains_key(&key) && state.solving.is_none() {
        state.solving = Some(Arc::new(Solving::start(
            CurveRequest {
                model: (*subject.model).clone(),
                fixture,
                biases: chosen.clone(),
            },
            ui.ctx(),
        )));
    }
    let answer = state.answers.get(&key).cloned();
    if answer
        .as_deref()
        .is_some_and(|answer| !matches!(answer, Err(CurveRunError::Cancelled)))
    {
        state.last_drawn.insert(bench_of, key.clone());
    }
    // What the panes draw: this request's answer, or while it solves the
    // last one drawn for this model and bench.
    let drawn = answer.clone().or_else(|| {
        state
            .last_drawn
            .get(&bench_of)
            .and_then(|key| state.answers.get(key))
            .cloned()
    });

    let actions = bench_band(ui, fixtures, fixture, state.is_solving(), chosen.is_some());
    if let Some(choice) = actions.fixture {
        state.fixture = Some(choice);
        return;
    }
    if actions.cancel
        && let Some(solving) = state.solving.as_ref()
    {
        solving.cancel();
    }
    if actions.defaults {
        state.choose(&subject.model, fixture, None);
        return;
    }
    // The strip shows the biases of what is drawn; before anything is, the
    // ones the reader set, else the bench's defaults.
    let shown_biases = drawn
        .as_deref()
        .and_then(|answer| answer.as_ref().ok())
        .filter(|set| set.fixture == fixture)
        .map(|set| set.biases.clone())
        .or(chosen)
        .or_else(|| {
            state
                .defaults
                .entry(bench_of)
                .or_insert_with(|| {
                    rspice_simulation::model_curves::default_biases(
                        &subject.model,
                        fixture,
                        &rspice_core::NoAbort,
                    )
                    .ok()
                })
                .clone()
        });
    if let Some(biases) = strip::bias_strip(
        ui,
        &mut state.drafts,
        bench_of,
        fixture,
        shown_biases.as_ref(),
    ) {
        state.choose(&subject.model, fixture, Some(biases));
    }
    let cancelled = matches!(answer.as_deref(), Some(Err(CurveRunError::Cancelled)));
    if cancelled {
        if cancelled_row(ui) {
            state.answers.remove(&key);
        }
        return;
    }
    // The panes stand clear of the pane's edges, on the ground every plot
    // in Results stands on; where no curve drew there is no plot, and the
    // reason stands on the pane's own ground.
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
    egui::Frame::NONE
        .inner_margin(egui::Margin {
            left: 0,
            right: 12,
            top: 4,
            bottom: 8,
        })
        .show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            match drawn.as_deref() {
                Some(Ok(set)) => panes::show_panes(ui, set, &subject.datasheet),
                Some(Err(error)) => panes::message(ui, &error.to_string(), false),
                None => panes::message(ui, "Solving the curves.", false),
            }
        });
}

/// What the reader did in the bench band.
struct BandActions {
    fixture: Option<Fixture>,
    cancel: bool,
    defaults: bool,
}

/// The band on top: the benches as a choice on the left; on the right, while
/// a request solves, a busy mark and the Cancel button, and once the reader
/// has set biases of their own, the button that restores the defaults.
fn bench_band(
    ui: &mut Ui,
    fixtures: &[Fixture],
    fixture: Fixture,
    solving: bool,
    chosen: bool,
) -> BandActions {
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
    ui.painter().rect_filled(band, 0.0, t.color.bg_panel_2);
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
    let mut index = fixtures
        .iter()
        .position(|candidate| *candidate == fixture)
        .unwrap_or_default();
    // The benches side by side where they fit beside the band's buttons, else
    // a list that opens.
    let buttons = if solving {
        Button::new("Cancel").measured_width(&row) + 80.0
    } else {
        Button::new("Restore defaults").measured_width(&row)
    };
    if segmented_natural_width(&row, &titles) + buttons + 8.0 <= row.available_width() {
        if segmented(
            &mut row,
            "model-curves-bench",
            &titles,
            &mut index,
            SegmentedWidth::Natural,
        ) {
            actions.fixture = fixtures.get(index).copied();
        }
    } else {
        let options = titles
            .iter()
            .map(|title| (*title).to_owned())
            .collect::<Vec<_>>();
        let width = select_width(&row, &options).min(row.available_width() - buttons - 8.0);
        if let Some(picked) = select(
            &mut row,
            "model-curves-bench-list",
            "Bench",
            titles[index],
            &options,
            width.max(80.0),
        ) {
            actions.fixture = fixtures.get(picked).copied();
        }
    }
    row.with_layout(Layout::right_to_left(Align::Center), |row| {
        row.spacing_mut().item_spacing.x = 4.0;
        if solving {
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
    actions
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
