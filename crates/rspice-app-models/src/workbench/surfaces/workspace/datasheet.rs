//! The Datasheet tab: the points read off the part's datasheet, for the
//! bench chosen over the plot. Each curve of the bench is a band of rows,
//! its biases typed in the band and its points in the rows, with what the
//! model gives at each and how far off it is. The keys are a spreadsheet's:
//! Enter goes down and Tab across, the empty row a band ends with takes a
//! new point, Delete takes out the rows selected, and Ctrl+C and Ctrl+V copy
//! and paste rows. A table pasted or opened from a CSV file goes to the
//! curves its headings name; where they do not tell its columns apart, a
//! dialog asks what each one holds.

mod choose;
mod columns;
mod fit;
mod grid;
mod heading;
mod sheet;
mod table;

use std::sync::Arc;

use egui::{Context, Id, Key, Modifiers, Pos2, Ui};
use rspice_model_library::DatasheetCurve;
use rspice_simulation::model_curves::{
    BiasValue, CurveDevice, DatasheetPoints, Fixture, curve_at, fit_error_percent, relative_error,
};
use rspice_ui_kit::plot::TraceMarkerShape;

use crate::ui::widgets::menu_popup_at;
use crate::ui::widgets::table::{EditOutcome, Selection, TableResponse, TableState};
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;
use rspice_app_services::io::file_exchange::{self, FileKind};

use super::super::model_curves::panes::{curve_under, point_marks};
use super::super::model_curves::{Answer, BenchShown, PointPlace};
use super::editor::ModelEdit;
use choose::{Choose, Chosen};
use columns::{Bench, Columns, Given, well};
pub(crate) use fit::FitCard;
use fit::FitView;
pub use sheet::Sheet;
use sheet::{Band, BandRead, BenchSheet};

const TABLE_ID: &str = "workbench.models.datasheet.points";

/// The largest table of points read: what the machine's memory holds, or
/// the browser page's reach. A datasheet's plot is a few hundred rows; an
/// instrument's sweep is as long as it was taken.
fn most_bytes() -> usize {
    let bytes = rspice_simulation::execution::run_memory::machine_memory()
        .map_or(file_exchange::BROWSER_PAGE_BYTES, |memory| {
            memory.installed_bytes
        });
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

/// What the tab keeps between frames.
#[derive(Debug, Clone, Default)]
pub struct DatasheetView {
    /// The bench beside the tab; while the text has a problem, the last one
    /// there was.
    shown: Option<BenchShown>,
    /// The sheet made of the model's points, with what it was made of.
    made: Option<Made>,
    /// What the bands come to, with what they were read from.
    readings: Option<Readings>,
    table: TableState,
    /// The cell being typed into.
    open: Option<Open>,
    /// The bias being typed, and the one that takes the keyboard next.
    typing: Option<(Well, String)>,
    focus: Option<Well>,
    /// A curve with nothing in it yet, after the others: the one Add curve
    /// asked for, or the first of a bench with no points.
    added: Option<Band>,
    /// The points the rows selected hold, in order.
    marked: Vec<PointPlace>,
    reveal: bool,
    /// The table held the keyboard last frame.
    focused: bool,
    menu: Option<(Menu, Pos2)>,
    /// The frame the menu's Paste asked for the clipboard in.
    paste_asked: Option<u64>,
    /// A file was asked for, and its answer is this model's.
    picking: bool,
    /// Add curve was pressed: the curve is added on the next frame, where no
    /// press elsewhere takes the keyboard from its first well.
    adding: bool,
    choosing: Option<Choose>,
    fit: FitView,
    /// How wide the tab stands whole, with what it was measured from.
    wanted: Option<(WantedOf, f32)>,
}

/// What the tab's width was measured from: the text, the points, what they
/// come to on the curves and the curve added after them.
#[derive(Debug, Clone)]
struct WantedOf {
    text: u64,
    sheet: Arc<Sheet>,
    bands: Arc<Vec<BandShown>>,
    added: Option<Band>,
}

impl WantedOf {
    fn is(&self, other: &Self) -> bool {
        self.text == other.text
            && Arc::ptr_eq(&self.sheet, &other.sheet)
            && Arc::ptr_eq(&self.bands, &other.bands)
            && self.added == other.added
    }
}

#[derive(Debug, Clone)]
struct Made {
    points: Arc<[DatasheetCurve]>,
    held: Option<Arc<Sheet>>,
    sheet: Arc<Sheet>,
}

#[derive(Debug, Clone)]
struct Readings {
    sheet: Arc<Sheet>,
    fixture: Fixture,
    drawn: Option<Arc<Answer>>,
    bands: Arc<Vec<BandShown>>,
}

/// What a band's points come to on the curve drawn.
#[derive(Debug, Clone, Default)]
struct BandShown {
    read: BandRead,
    /// What the curve gives at each point, and the error there.
    model: Vec<Option<f64>>,
    error: Vec<Option<f64>>,
    fit: Option<f64>,
    /// The palette slot of the curve they are of; none where none is drawn.
    slot: Option<usize>,
    mark: Option<TraceMarkerShape>,
    /// The curve's place among those of the bench.
    curve: Option<usize>,
}

/// A row of the table: its band, and its place there. The place after the
/// band's last point is its empty row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    band: usize,
    row: usize,
}

/// A cell being typed into.
#[derive(Debug, Clone)]
struct Open {
    place: Place,
    /// Its place among the row's two values.
    cell: usize,
    text: String,
    focus: bool,
}

/// A bias the tab has a well for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Well {
    /// One every curve of the bench was taken at.
    Condition(usize),
    /// The family value of a band's curve, and its temperature.
    Step(usize),
    Temperature(usize),
}

impl Well {
    const fn band(self) -> Option<usize> {
        match self {
            Self::Condition(_) => None,
            Self::Step(band) | Self::Temperature(band) => Some(band),
        }
    }

    fn id(self) -> Id {
        Id::new((TABLE_ID, self))
    }
}

/// What a context menu is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Menu {
    Row(Place),
    Band(usize),
}

/// What a menu or a key asks of the rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowAction {
    Copy,
    Cut,
    Paste,
    Delete,
    DeleteCurve(usize),
}

#[derive(Debug, Clone, Copy)]
enum BarAction {
    AddCurve,
    OpenFile,
}

/// What the tab asks of the page around it.
#[derive(Debug, Clone, Default)]
pub(super) struct Outcome {
    /// What the status line says.
    said: Option<String>,
    /// The bench to show, where its points were taken.
    turn_to: Option<Fixture>,
}

impl Outcome {
    fn say(said: impl Into<String>) -> Self {
        Self {
            said: Some(said.into()),
            turn_to: None,
        }
    }

    pub(super) fn apply(self, cx: &mut Cx<'_, ModelsFeature>) {
        if let Some(fixture) = self.turn_to {
            cx.state.model_curves.show_at_points(fixture);
        }
        if let Some(said) = self.said {
            cx.wb.prompt(said);
        }
    }
}

fn exchange_id() -> Id {
    Id::new("workbench.models.datasheet.file")
}

/// Take in the file opened for the points, and ask what the columns of a
/// table hold while that is asked.
pub(super) fn show_dialog(ctx: &Context, cx: &mut Cx<'_, ModelsFeature>) {
    let Some(edit) = cx.state.workspace.editing.as_mut() else {
        return;
    };
    let mut view = std::mem::take(&mut edit.datasheet);
    let mut outcome = Outcome::default();
    // An answer another model's editor asked for is no longer wanted.
    if let Some(answer) = file_exchange::take_opened(ctx, exchange_id())
        && std::mem::take(&mut view.picking)
    {
        match answer {
            Ok(Some(file)) => outcome = view.offer(edit, &file.text, Some(file.name)),
            Err(refusal) => outcome = Outcome::say(refusal),
            Ok(None) => {}
        }
    }
    if let Some(mut choose) = view.choosing.take() {
        match choose.show(ctx) {
            Chosen::Open => view.choosing = Some(choose),
            Chosen::Cancelled => {}
            Chosen::Given(given) => outcome = view.take(edit, &choose.bench, given, None),
        }
    }
    edit.datasheet = view;
    outcome.apply(cx);
}

/// Follow Fit for a frame, whichever tab is open: what the bar asked of it,
/// which parameters the points decide, and how a fit stands. `make` builds
/// the model a text writes.
pub(super) fn follow_fit(
    ctx: &Context,
    edit: &mut ModelEdit,
    card: &FitCard<'_>,
    make: &dyn Fn(&str) -> Result<rspice_simulation::model_curves::CurveModel, String>,
) -> Outcome {
    let mut view = std::mem::take(&mut edit.datasheet);
    let bench = view
        .shown
        .as_ref()
        .map(|shown| (shown.device, shown.fixture));
    let said = view.fit.follow(ctx, edit, card, bench, make);
    edit.datasheet = view;
    Outcome {
        said,
        turn_to: None,
    }
}

/// The tab, in all of `ui`'s room.
pub(super) fn show(ui: &mut Ui, edit: &mut ModelEdit, card: &FitCard<'_>) -> Outcome {
    if let Some(refusal) = edit.points_refusal() {
        crate::workbench::design_system::empty_state(
            ui,
            crate::workbench::design_system::WorkbenchIcon::Results,
            "No datasheet points",
            refusal,
        );
        return Outcome::default();
    }
    let mut view = std::mem::take(&mut edit.datasheet);
    let outcome = view.show(ui, edit, card);
    edit.datasheet = view;
    outcome
}

impl DatasheetView {
    /// Show the points of `bench` from now on; nothing where no bench draws
    /// the part, and the last one there was while its text has a problem.
    pub(super) fn turn_to(&mut self, bench: Option<BenchShown>, problem: bool) {
        if bench.is_none() && problem {
            return;
        }
        let of = |bench: &BenchShown| (bench.device, bench.fixture);
        if self.shown.as_ref().map(of) != bench.as_ref().map(of) {
            self.open = None;
            self.typing = None;
            self.added = None;
            self.menu = None;
            self.table = TableState::default();
        }
        self.shown = bench;
    }

    /// The model as a fit under way last stood, which the curve beside the
    /// tab draws in place of the text.
    pub(super) fn fit_shown(&self) -> Option<&str> {
        self.fit.shown()
    }

    /// Whether the part has a bench to give points to.
    pub(super) const fn has_bench(&self) -> bool {
        self.shown.is_some()
    }

    /// Whether the dialog that asks about a table's columns is up.
    pub(super) const fn is_asking(&self) -> bool {
        self.choosing.is_some()
    }

    /// How many points the bench shown has.
    pub(super) fn count(&mut self, edit: &ModelEdit) -> usize {
        let bands = self.bands_shown(edit);
        let curves = bands.iter().filter_map(|band| band.read.curve.as_ref());
        curves.map(|curve| curve.points.len()).sum()
    }

    /// The points selected in the table, for the plot to pick out.
    pub(super) fn marked(&self) -> &[PointPlace] {
        &self.marked
    }

    /// Whether the plot drew something else than the tab last read.
    pub(super) fn is_behind(&self, now: &BenchShown) -> bool {
        let of = |bench: &BenchShown| (bench.fixture, bench.drawn.as_ref().map(Arc::as_ptr));
        self.shown.as_ref().map(of) != Some(of(now))
    }

    /// Select the row of the point pressed in the plot.
    pub(super) fn pick(&mut self, edit: &ModelEdit, pressed: PointPlace) {
        let bands = self.bands_shown(edit);
        let place = bands.iter().enumerate().find_map(|(band, shown)| {
            let row = *shown.read.rows.get(pressed.point)?;
            (shown.curve == Some(pressed.curve)).then_some(Place { band, row })
        });
        if let Some(place) = place
            && let Some(bench) = self.listed(edit)
        {
            self.select(&places(&bench), place, None);
        }
    }

    /// The tab closes: what is being typed is taken as it stands.
    pub(super) fn leave(&mut self, edit: &mut ModelEdit) {
        if let Some(open) = self.open.take() {
            self.commit_cell(edit, &open);
        }
        if let Some((well, text)) = self.typing.take() {
            self.commit_well(edit, well, &text);
        }
        self.added = None;
        self.menu = None;
        self.marked.clear();
    }

    /// The sheet of the model's points for `device`: as the reader left it,
    /// or made of the points.
    fn sheet(&mut self, edit: &ModelEdit, device: CurveDevice) -> Arc<Sheet> {
        if let Some(held) = &edit.sheet
            && held.device() == device
        {
            return Arc::clone(held);
        }
        let of = |sheet: &Option<Arc<Sheet>>| sheet.as_ref().map(Arc::as_ptr);
        if let Some(made) = &self.made
            && made.sheet.device() == device
            && Arc::ptr_eq(&made.points, &edit.points)
            && of(&made.held) == of(&edit.sheet)
        {
            return Arc::clone(&made.sheet);
        }
        let turned = edit.sheet.as_ref().and_then(|held| held.for_device(device));
        let sheet = Arc::new(turned.unwrap_or_else(|| Sheet::of(device, &edit.points)));
        self.made = Some(Made {
            points: Arc::clone(&edit.points),
            held: edit.sheet.clone(),
            sheet: Arc::clone(&sheet),
        });
        sheet
    }

    /// The sheet, and what it holds for the bench shown.
    fn stored(&mut self, edit: &ModelEdit) -> Option<(Arc<Sheet>, BenchSheet)> {
        let shown = self.shown.clone()?;
        let sheet = self.sheet(edit, shown.device);
        let bench = sheet.bench(shown.fixture).cloned().unwrap_or_else(|| {
            // Points not given yet would be taken at what the bench runs at.
            let bench = Bench::new(shown.device, shown.fixture);
            let runs_at = |name: &str| {
                let mut fields = shown.fixture.fields().iter();
                let at = fields.position(|field| field.name == name)?;
                match shown.biases.as_ref()?.values.get(at)? {
                    BiasValue::Value(value) => Some(*value),
                    _ => None,
                }
            };
            let conditions = bench.plots.conditions.iter();
            let conditions = conditions
                .map(|quantity| runs_at(quantity.name).map(well).unwrap_or_default())
                .collect();
            BenchSheet::new(bench, conditions)
        });
        Some((sheet, bench))
    }

    /// The bench's bands as the table lists them, the one added after the
    /// rest.
    fn listed(&mut self, edit: &ModelEdit) -> Option<BenchSheet> {
        let (_, mut bench) = self.stored(edit)?;
        bench.bands.extend(self.added.clone());
        Some(bench)
    }

    /// Change the bench's points as one step of the model's history. A curve
    /// added stands beside them until something is put in it.
    fn change<R>(
        &mut self,
        edit: &mut ModelEdit,
        change: impl FnOnce(&mut BenchSheet) -> R,
    ) -> Option<R> {
        let (sheet, stored) = self.stored(edit)?;
        let mut bench = stored.clone();
        let added = self.added.take();
        let adding = added.is_some();
        bench.bands.extend(added);
        let result = change(&mut bench);
        let last = bench.bands.len().checked_sub(1);
        if adding && last.is_some_and(|last| bench.is_blank(last)) {
            self.added = bench.bands.pop();
        }
        bench.tidy();
        if bench != stored {
            edit.set_sheet(sheet.with(bench));
        }
        Some(result)
    }

    /// What each stored band comes to on the curves last drawn.
    fn bands_shown(&mut self, edit: &ModelEdit) -> Arc<Vec<BandShown>> {
        let Some((sheet, bench)) = self.stored(edit) else {
            return Arc::default();
        };
        let drawn = self.shown.as_ref().and_then(|shown| shown.drawn.clone());
        let fixture = bench.bench.fixture;
        if let Some(held) = &self.readings
            && Arc::ptr_eq(&held.sheet, &sheet)
            && held.fixture == fixture
            && held.drawn.as_ref().map(Arc::as_ptr) == drawn.as_ref().map(Arc::as_ptr)
        {
            return Arc::clone(&held.bands);
        }
        let bands = Arc::new(bands_on(&bench, drawn.as_deref()));
        self.readings = Some(Readings {
            sheet,
            fixture,
            drawn,
            bands: Arc::clone(&bands),
        });
        bands
    }

    /// Let go what stood open of rows that are no more, as after an undo,
    /// and a curve added that the reader turned away from with nothing in it.
    fn settle(&mut self, edit: &ModelEdit) {
        let Some((_, mut bench)) = self.stored(edit) else {
            return;
        };
        let after = bench.bands.len();
        if after == 0 {
            self.added.get_or_insert_with(|| bench.blank(true));
        }
        bench.bands.extend(self.added.clone());
        let mut listed = places(&bench);
        if after > 0 && self.added.is_some() {
            let selected = self.table.selected_row().and_then(|row| listed.get(row));
            let typed = self.typing.as_ref().and_then(|(well, _)| well.band());
            let held = self.focus.and_then(Well::band) == Some(after)
                || typed == Some(after)
                || self
                    .open
                    .as_ref()
                    .is_some_and(|open| open.place.band == after)
                || selected.is_some_and(|place| place.band == after);
            if !held {
                self.added = None;
                listed.retain(|place| place.band < after);
            }
        }
        let rows = listed.len();
        let bands = after + usize::from(self.added.is_some());
        self.table.selection = self.table.selection.take().filter(|held| held.row < rows);
        self.table.others.retain(|held| held.row < rows);
        self.open = self.open.take().filter(|open| listed.contains(&open.place));
        self.typing = self
            .typing
            .take()
            .filter(|(well, _)| well.band().is_none_or(|band| band < bands));
    }

    fn select(&mut self, places: &[Place], place: Place, cell: Option<usize>) {
        let Some(row) = places.iter().position(|held| *held == place) else {
            return;
        };
        self.table.select(row, None);
        if let Some(selection) = self.table.selection.as_mut() {
            selection.column = cell.map(grid::column_of);
        }
        self.table.others.clear();
        self.reveal = true;
    }

    fn show(&mut self, ui: &mut Ui, edit: &mut ModelEdit, card: &FitCard<'_>) -> Outcome {
        let mut outcome = Outcome::default();
        self.settle(edit);
        if std::mem::take(&mut self.adding) {
            self.add_curve(edit);
        }
        if let Some(text) = self.pasted(ui) {
            outcome = self.offer(edit, &text, None);
            self.settle(edit);
        }
        match self.bar(ui, edit, card) {
            Some(BarAction::AddCurve) => {
                self.adding = true;
                ui.ctx().request_repaint();
            }
            Some(BarAction::OpenFile) => {
                let kind = FileKind {
                    label: "Table of points",
                    extensions: &["csv", "tsv", "txt", "dat"],
                    subject: "The table",
                    fallback_name: "points.csv",
                };
                match file_exchange::open_file(ui.ctx(), exchange_id(), kind, most_bytes()) {
                    Ok(()) => self.picking = true,
                    Err(refusal) => outcome = Outcome::say(refusal),
                }
            }
            None => {}
        }
        if self.focused && self.open.is_none() && self.typing.is_none() {
            self.take_clipboard_keys(ui, edit);
        }
        if let Some(said) = self.table(ui, edit) {
            outcome.said = Some(said);
        }
        self.row_menu(ui, edit);
        self.mark_selected(edit);
        outcome
    }

    /// Whether the bench has no curve of the reader's yet.
    fn is_empty(&mut self, edit: &ModelEdit) -> bool {
        self.stored(edit)
            .is_none_or(|(_, bench)| bench.bands.is_empty())
    }

    fn commit_well(&mut self, edit: &mut ModelEdit, well: Well, text: &str) {
        let text = text.trim().to_owned();
        self.change(edit, |bench| match well {
            Well::Condition(at) => bench.conditions[at] = text,
            Well::Step(band) => bench.bands[band].step = text,
            Well::Temperature(band) => bench.bands[band].temperature = text,
        });
    }

    /// Take the bias typed into a band's well; from the last well of a curve
    /// with no points, the keyboard goes on to its first cell. Returns what
    /// the status line says when the bias was what the band's points waited
    /// for, so that they now stand over the curves.
    fn finish_well(
        &mut self,
        edit: &mut ModelEdit,
        well: Well,
        text: &str,
        onward: bool,
    ) -> Option<String> {
        let waited = well.band().filter(|band| self.waits(edit, *band));
        self.commit_well(edit, well, text);
        let stood = waited.is_some_and(|band| {
            let shown = self.bands_shown(edit);
            shown
                .get(band)
                .is_some_and(|band| band.read.curve.is_some())
        });
        let said = stood.then(|| self.over_the_curves(edit));
        let bench = self.listed(edit)?;
        let Some(band) = well.band().filter(|band| *band < bench.bands.len()) else {
            return said;
        };
        if !onward || !bench.bands[band].rows.is_empty() {
            return said;
        }
        let temperature = Well::Temperature(band);
        if well != temperature && bench.bench.fixture.temperature_family() {
            self.focus = Some(temperature);
        } else {
            self.open_cell(edit, Place { band, row: 0 }, 0);
        }
        said
    }

    /// Whether band `at` holds points that no curve stands on yet.
    fn waits(&mut self, edit: &ModelEdit, at: usize) -> bool {
        let held = self.listed(edit).is_some_and(|sheet| {
            sheet
                .bands
                .get(at)
                .is_some_and(|band| !band.rows.is_empty())
        });
        let shown = self.bands_shown(edit);
        held && shown
            .get(at)
            .is_some_and(|band| band.read.curve.is_none() && band.read.refusal.is_some())
    }

    /// What the status line says once the points are over the curves, and
    /// of the rows that could not be read.
    fn over_the_curves(&mut self, edit: &ModelEdit) -> String {
        let bands = self.bands_shown(edit);
        let unread = bands.iter().map(|band| band.read.refused.len());
        let over = format!("The points are over the curves of {}.", edit.name);
        match unread.sum::<usize>() {
            0 => format!("{over} Save the model to keep them."),
            1 => format!("{over} One row could not be read, and says why."),
            count => format!("{over} {count} rows could not be read, and say why."),
        }
    }

    /// Write what was typed into a cell. Returns whether its row went, left
    /// with nothing in it.
    fn commit_cell(&mut self, edit: &mut ModelEdit, open: &Open) -> bool {
        let Place { band, row } = open.place;
        self.change(edit, |bench| {
            let before = bench.bands[band].rows.len();
            if row >= before && open.text.trim().is_empty() {
                return false;
            }
            bench.set_cell(band, row, open.cell, &open.text);
            bench.bands[band].rows.len() < before
        })
        .unwrap_or_default()
    }

    /// Add a curve after the others, the keyboard in its first well.
    fn add_curve(&mut self, edit: &ModelEdit) {
        let Some((_, mut bench)) = self.stored(edit) else {
            return;
        };
        let band = bench.bands.len();
        let blank = bench.blank(false);
        bench.bands.push(self.added.get_or_insert(blank).clone());
        let place = Place { band, row: 0 };
        self.select(&places(&bench), place, None);
        if bench.bench.plots.step.is_some() {
            self.focus = Some(Well::Step(band));
        } else if bench.bench.fixture.temperature_family() {
            self.focus = Some(Well::Temperature(band));
        } else {
            self.open_cell(edit, place, 0);
        }
    }

    /// Open a cell for typing, on what it holds.
    fn open_cell(&mut self, edit: &ModelEdit, place: Place, cell: usize) {
        let Some(bench) = self.listed(edit) else {
            return;
        };
        let places = places(&bench);
        if !places.contains(&place) {
            return;
        }
        let held = bench.bands[place.band].rows.get(place.row);
        self.open = Some(Open {
            place,
            cell,
            text: held.map(|row| row[cell].clone()).unwrap_or_default(),
            focus: true,
        });
        self.select(&places, place, Some(cell));
    }

    /// Carry out what the table reported: a cell left or opened, rows
    /// deleted, a menu asked for.
    fn answer(
        &mut self,
        ctx: &Context,
        edit: &mut ModelEdit,
        before: &[Place],
        response: &TableResponse,
    ) {
        let mut next = None;
        let mut went = None;
        if let Some(outcome) = response.edited
            && let Some(open) = self.open.take()
            && outcome != EditOutcome::Cancel
        {
            let Place { band, row } = open.place;
            went = self.commit_cell(edit, &open).then_some(open.place);
            let on = usize::from(went.is_none());
            if outcome == EditOutcome::Commit && response.edit.is_none() {
                let now = self.listed(edit).map(|bench| places(&bench));
                let now = now.unwrap_or_default();
                let at = now.iter().position(|place| *place == open.place);
                let held = |at: Option<usize>| at.and_then(|at| now.get(at)).copied();
                next = match response.tabbed_past {
                    Some((_, 1)) => held(at.map(|at| at + on)).map(|place| (place, 0)),
                    Some(_) => held(at.and_then(|at| at.checked_sub(1))).map(|place| (place, 1)),
                    None => {
                        let below = Place {
                            band,
                            row: row + on,
                        };
                        Some((below, open.cell))
                    }
                };
            }
        }
        if let Some((row, column)) = response.edit
            && let Some(cell) = grid::cell_of(column)
            && let Some(mut place) = before.get(row).copied()
        {
            // The row before it may just have gone, left with nothing in it.
            if went.is_some_and(|went| went.band == place.band && went.row < place.row) {
                place.row -= 1;
            }
            next = Some((place, cell));
        }
        if let Some((place, cell)) = next {
            self.open_cell(edit, place, cell);
        }
        if response.delete && self.open.is_none() {
            self.act(ctx, edit, RowAction::Delete);
        }
        if let Some(request) = response.context_menu
            && let Some(place) = before.get(request.cell.row).copied()
        {
            if !self.table.is_selected(request.cell.row) {
                self.select(before, place, None);
            }
            self.menu = Some((Menu::Row(place), request.position));
        }
    }

    /// Ctrl+C and Ctrl+X on the rows selected, read before the table takes
    /// them as its own.
    fn take_clipboard_keys(&mut self, ui: &Ui, edit: &mut ModelEdit) {
        let (copy, cut) = ui.input_mut(|input| {
            let mut take = |event: &egui::Event, key: Key| {
                let held = input.events.len();
                input.events.retain(|other| other != event);
                held != input.events.len() || input.consume_key(Modifiers::COMMAND, key)
            };
            (
                take(&egui::Event::Copy, Key::C),
                take(&egui::Event::Cut, Key::X),
            )
        });
        if copy {
            self.act(ui.ctx(), edit, RowAction::Copy);
        } else if cut {
            self.act(ui.ctx(), edit, RowAction::Cut);
        }
    }

    /// The rows selected, in order.
    fn selected(&self, places: &[Place]) -> Vec<Place> {
        let mut rows = self.table.selected_rows();
        rows.sort_unstable();
        rows.dedup();
        rows.into_iter()
            .filter_map(|row| places.get(row).copied())
            .collect()
    }

    fn act(&mut self, ctx: &Context, edit: &mut ModelEdit, action: RowAction) {
        let Some(bench) = self.listed(edit) else {
            return;
        };
        let selected = self.selected(&places(&bench));
        if matches!(action, RowAction::Copy | RowAction::Cut) {
            let rows = selected
                .iter()
                .filter_map(|place| bench.bands[place.band].rows.get(place.row))
                .map(|row| row.join("\t"))
                .collect::<Vec<_>>();
            if rows.is_empty() {
                return;
            }
            ctx.copy_text(rows.join("\n"));
        }
        match action {
            RowAction::Copy => {}
            RowAction::Cut | RowAction::Delete => {
                let rows = selected
                    .iter()
                    .map(|place| (place.band, place.row))
                    .collect::<Vec<_>>();
                self.change(edit, |bench| bench.remove(&rows));
                // The row that stands where the first of them stood is next.
                let left = self.listed(edit).map(|bench| places(&bench));
                let left = left.unwrap_or_default();
                match selected.first().filter(|place| left.contains(place)) {
                    Some(place) => self.select(&left, *place, None),
                    None => self.table.selection = None,
                }
                self.table.others.clear();
            }
            RowAction::DeleteCurve(band) => {
                self.change(edit, |bench| {
                    if band < bench.bands.len() {
                        bench.bands.remove(band);
                    }
                });
                self.table.selection = None;
                self.table.others.clear();
            }
            RowAction::Paste => {
                self.paste_asked = Some(ctx.cumulative_frame_nr());
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            }
        }
    }

    fn row_menu(&mut self, ui: &Ui, edit: &mut ModelEdit) {
        let Some((of, position)) = self.menu else {
            return;
        };
        let Some(bench) = self.listed(edit) else {
            return;
        };
        let points = self
            .selected(&places(&bench))
            .iter()
            .any(|place| place.row < bench.bands[place.band].rows.len());
        let (band, row) = match of {
            Menu::Row(place) => (place.band, true),
            Menu::Band(band) => (band, false),
        };
        let blank = band >= bench.bands.len() || bench.is_blank(band);
        let mut open = true;
        let mut chosen = None;
        menu_popup_at(
            Id::new((TABLE_ID, "menu")),
            ui.ctx().clone(),
            egui::PopupAnchor::Position(position),
            // The layer it opens from, so a greyed row's reason shows on
            // hover.
            ui.layer_id(),
        )
        .open_bool(&mut open)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            let mut entry = |label: &str, keys: &str, refusal: Option<&str>, action: RowAction| {
                let button = egui::Button::new(label).shortcut_text(keys.to_owned());
                let response = ui.add_enabled(refusal.is_none(), button);
                match refusal {
                    Some(refusal) => {
                        response.on_disabled_hover_text(refusal);
                    }
                    None if response.clicked() => chosen = Some(action),
                    None => {}
                }
            };
            let none = (!points).then_some("The row has no point yet.");
            if row {
                entry("Copy", "Ctrl+C", none, RowAction::Copy);
            }
            entry("Paste", "Ctrl+V", None, RowAction::Paste);
            if row {
                entry("Delete points", "Del", none, RowAction::Delete);
            }
            let nothing = blank.then_some("The curve has nothing in it yet.");
            entry("Delete curve", "", nothing, RowAction::DeleteCurve(band));
        });
        if !open || chosen.is_some() {
            self.menu = None;
        }
        if let Some(action) = chosen {
            self.act(ui.ctx(), edit, action);
        }
    }

    fn mark_selected(&mut self, edit: &ModelEdit) {
        let bands = self.bands_shown(edit);
        let listed = self.listed(edit).map(|bench| places(&bench));
        self.marked = self
            .selected(&listed.unwrap_or_default())
            .iter()
            .filter_map(|place| {
                let shown = bands.get(place.band)?;
                Some(PointPlace {
                    curve: shown.curve?,
                    point: shown.read.rows.binary_search(&place.row).ok()?,
                })
            })
            .collect();
        self.marked.sort_unstable();
    }

    /// What was pasted into the tab, taken from whatever else would have it:
    /// one value alone is the open cell's.
    fn pasted(&mut self, ui: &Ui) -> Option<String> {
        let frame = ui.ctx().cumulative_frame_nr();
        let asked = self.paste_asked.is_some_and(|asked| frame <= asked + 2);
        if !asked {
            self.paste_asked = None;
        }
        let typing = self.open.is_some() || self.typing.is_some();
        let elsewhere = ui.ctx().text_edit_focused() && !typing;
        let covered = ui.memory(|memory| memory.top_modal_layer().is_some());
        if !asked && (elsewhere || covered || self.choosing.is_some()) {
            return None;
        }
        let several = |text: &str| {
            table::read(text).is_ok_and(|table| {
                let mut blocks = table.blocks.iter();
                blocks.any(|block| block.headings.len() > 1 || block.rows.len() > 1)
            })
        };
        let text = ui.input_mut(|input| {
            let at = input.events.iter().position(|event| {
                matches!(event, egui::Event::Paste(text) if asked || !typing || several(text))
            })?;
            match input.events.remove(at) {
                egui::Event::Paste(text) => Some(text),
                _ => None,
            }
        });
        if text.is_some() {
            self.paste_asked = None;
        }
        text
    }

    /// Take a table of points: straight in where its headings, or its being
    /// two columns, say what it holds; else its columns are asked about.
    fn offer(&mut self, edit: &mut ModelEdit, text: &str, file: Option<String>) -> Outcome {
        let Some(shown) = self.shown.clone() else {
            return Outcome::default();
        };
        let table = match table::read(text) {
            Ok(table) => table,
            Err(refusal) => return Outcome::say(refusal),
        };
        let fixture = columns::bench_for(&table, shown.device, shown.fixture);
        let sheet = self.sheet(edit, shown.device);
        let held = sheet.bench(fixture).map(|held| held.bench.clone());
        let bench = held.unwrap_or_else(|| Bench::new(shown.device, fixture));
        let mut columns = Columns::read(&table, &bench);
        let narrow = table.blocks.iter().any(|block| block.headings.len() < 2);
        if !narrow && !columns.stand() {
            columns.settle(&bench);
            self.choosing = Some(Choose {
                table,
                columns,
                bench,
                file,
            });
            return Outcome::default();
        }
        let into = if columns.are_bare() {
            self.place_to_paste(edit)
        } else {
            None
        };
        match columns.given(&table, &bench) {
            Ok(given) => self.take(edit, &bench, given, into),
            Err(refusal) => Outcome::say(refusal),
        }
    }

    /// Where rows with nothing said of them go: after the row the reader is
    /// on, else at the end of the first curve.
    fn place_to_paste(&mut self, edit: &ModelEdit) -> Option<Place> {
        let bench = self.listed(edit)?;
        let typed = self.typing.as_ref().and_then(|(well, _)| well.band());
        let on = match (&self.open, typed) {
            (Some(open), _) => Some(open.place),
            (None, Some(_)) => None,
            (None, None) => self.selected(&places(&bench)).last().copied(),
        };
        let band = on.map_or(typed.unwrap_or(0), |place| place.band);
        let end = bench.bands.get(band)?.rows.len();
        let row = on.map_or(end, |place| (place.row + 1).min(end));
        Some(Place { band, row })
    }

    /// Put the curves of a table over those of `bench`.
    fn take(
        &mut self,
        edit: &mut ModelEdit,
        bench: &Bench,
        given: Given,
        into: Option<Place>,
    ) -> Outcome {
        if given.curves.iter().all(|curve| curve.rows.is_empty()) {
            return Outcome::say("The columns hold no points.");
        }
        self.open = None;
        self.typing = None;
        if self
            .shown
            .as_ref()
            .is_some_and(|shown| shown.fixture != bench.fixture)
        {
            // What that bench runs at is not known until it is shown.
            self.turn_to(
                Some(BenchShown {
                    device: bench.device,
                    fixture: bench.fixture,
                    biases: None,
                    drawn: None,
                }),
                false,
            );
        }
        // Each band as it was, so the line can tell those the paste filled.
        let before = self
            .listed(edit)
            .map(|sheet| sheet.bands)
            .unwrap_or_default();
        let after = into.map(|place| (place.band, place.row));
        let took = match self.change(edit, |bench| bench.take(given, after)) {
            Some(Ok(took)) => took,
            Some(Err(refusal)) => return Outcome::say(refusal),
            None => return Outcome::default(),
        };
        if let Some((place, took)) = into.zip(took)
            && let Some(bench) = self.listed(edit)
        {
            let first = Place {
                row: took.start,
                ..place
            };
            self.select(&places(&bench), first, None);
            if let Some(first) = self.table.selected_row() {
                let rest = (first + 1..first + took.len()).map(|row| Selection {
                    row,
                    key: None,
                    column: None,
                });
                self.table.others = rest.collect();
            }
        }
        let bands = self.bands_shown(edit);
        // Rows no curve stands on yet, as those of a family's curve with no
        // step given, are in the table and drawn nowhere: the line says what
        // they wait for, and the keyboard goes where it is given.
        let sheet = self.listed(edit);
        let held = |at: usize| sheet.as_ref().and_then(|sheet| sheet.bands.get(at));
        let filled = |band: &Band| {
            !band.rows.is_empty()
                && !before.iter().any(|was| {
                    was.quantity == band.quantity
                        && was.step == band.step
                        && was.temperature == band.temperature
                        && was.rows.len() >= band.rows.len()
                })
        };
        let waiting = bands.iter().enumerate().find(|(at, band)| {
            band.read.curve.is_none()
                && band.read.refusal.is_some()
                && held(*at).is_some_and(filled)
        });
        if let Some((at, band)) = waiting {
            let stepped = sheet
                .as_ref()
                .is_some_and(|sheet| sheet.bench.plots.step.is_some());
            if stepped && held(at).is_some_and(|band| band.step.trim().is_empty()) {
                self.focus = Some(Well::Step(at));
            }
            let why = band.read.refusal.as_deref().unwrap_or_default();
            return Outcome {
                said: Some(format!(
                    "The points are in the table but not yet over the curves. {why}"
                )),
                turn_to: into.is_none().then_some(bench.fixture),
            };
        }
        Outcome {
            said: Some(self.over_the_curves(edit)),
            turn_to: into.is_none().then_some(bench.fixture),
        }
    }
}

/// Every row of the table: each band's points, then its empty row.
fn places(bench: &BenchSheet) -> Vec<Place> {
    let bands = bench.bands.iter().enumerate();
    bands
        .flat_map(|(band, held)| (0..=held.rows.len()).map(move |row| Place { band, row }))
        .collect()
}

/// What each band of `bench` comes to on the curves `drawn`.
fn bands_on(bench: &BenchSheet, drawn: Option<&Answer>) -> Vec<BandShown> {
    let mut bands = bench
        .bands
        .iter()
        .map(|band| BandShown {
            read: bench.read(band),
            ..BandShown::default()
        })
        .collect::<Vec<_>>();
    let points = bands
        .iter()
        .map(|band| DatasheetPoints::of(bench.bench.device, band.read.curve.as_ref()?))
        .collect::<Vec<_>>();
    let set = drawn
        .and_then(|drawn| drawn.as_ref().ok())
        .filter(|set| set.fixture == bench.bench.fixture);
    let held = bands.iter_mut().zip(&points);
    let held = held.filter_map(|(band, points)| Some((band, points.as_ref()?)));
    for (at, (shown, points)) in held.enumerate() {
        shown.curve = Some(at);
        let Some((data, pane, slot)) = set.and_then(|set| curve_under(set, points)) else {
            continue;
        };
        shown.slot = Some(slot);
        shown.model = curve_at(data, &points.x, pane.x.log);
        let errors = shown.model.iter().zip(&points.y);
        shown.error = errors
            .map(|(model, point)| relative_error((*model)?, *point))
            .collect();
        shown.fit = fit_error_percent([(data, &points.x[..], &points.y[..])], pane.x.log);
    }
    // Each pane tells its own temperatures apart.
    for pane in 0..bench.bench.plots.curves.len() {
        let held = || {
            let points = points.iter().enumerate();
            points.filter_map(|(at, points)| Some((at, points.as_ref()?)))
        };
        let held = || held().filter(|(_, points)| points.pane == pane);
        let marks = point_marks(held().map(|(_, points)| points.temperature));
        for ((at, _), mark) in held().zip(marks) {
            bands[at].mark = Some(mark);
        }
    }
    bands
}
