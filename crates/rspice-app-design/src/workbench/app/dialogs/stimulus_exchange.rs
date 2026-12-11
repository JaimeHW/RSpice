//! Stimuli brought into the project from elsewhere, and written out for
//! another project to read.
//!
//! Import reads a stimulus file and brings every stimulus in it. Copy from
//! another project reads that project's file and lists its stimuli to pick
//! from. A source copied in another project and pasted here brings the
//! stimuli it follows. Whichever the route, when a stimulus's name is one
//! this project already uses for another stimulus, the exchange is asked
//! about once, as one table of every stimulus that comes: what each is,
//! what this project holds of its name, and what happens to it. A name in
//! use offers the three answers the exchange has, as an Action select:
//! bring it under a free name, Replace, or Skip. Everything that comes in is
//! one step of Undo.
//!
//! Export writes the chosen stimuli to a stimulus file. Every file goes
//! through the file exchange, so the browser build reads and writes the same
//! way and a test answers the picker with a path of its own.

use egui::Context;
use rspice_app_services::io::file_exchange::{self, FileKind, OpenedFile};
use rspice_design::stimulus_library::exchange::{Arrival, ClashChoice};
use rspice_ui_kit::widgets::table::{
    CELL_PAD, Cell, Column, DataTable, RowKey, TABLE_EDGE_INSET, TableState, TextRun,
    fitted_standard_width, scroll_room,
};

use crate::state::Point;
use crate::state::stimulus_library::definition::{
    StimulusDefinition, StimulusFamily, StimulusId, StimulusKind,
};
use crate::ui::icons::Icon;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens;
use crate::ui::widgets::{CheckState, Dialog, DialogChoice, DialogSize, DialogTransactionTone};
use crate::workbench::app::actions::stimulus::exchange::{self as carry, EXCHANGE_EXTENSION};
use crate::workbench::app_state::Model;
use crate::workbench::localization::{MessageCatalog, MessageId};
use crate::workbench::state::WorkbenchSession;

/// What the picker offers a stimulus file as.
pub const STIMULUS_FILE: FileKind = FileKind {
    label: "RSpice stimuli",
    extensions: &[EXCHANGE_EXTENSION, "json"],
    subject: "The stimulus file",
    fallback_name: "stimuli.rspicestim",
};

/// What the picker offers another project as.
pub const PROJECT_FILE: FileKind = FileKind {
    label: "RSpice Project",
    extensions: &["rspiceproj", "json"],
    subject: "The project",
    fallback_name: "project.rspiceproj",
};

/// The frame-context slot a stimulus file's read posts to.
fn import_id() -> egui::Id {
    egui::Id::new("design.stimulus_exchange.import")
}

/// The frame-context slot another project's read posts to.
fn project_id() -> egui::Id {
    egui::Id::new("design.stimulus_exchange.project")
}

/// The frame-context slot an export's save posts to.
fn export_id() -> egui::Id {
    egui::Id::new("design.stimulus_exchange.export")
}

/// The largest file read: what a page can hold, the bound every read through
/// the file exchange shares.
fn file_bytes() -> usize {
    usize::try_from(file_exchange::BROWSER_PAGE_BYTES).unwrap_or(usize::MAX)
}

/// A file exchange a command asked for, started on the dialog's next frame,
/// which has the frame context a picker posts to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Read a stimulus file.
    Import,
    /// Read another project's file.
    CopyFromProject,
    /// Write `text` to a stimulus file the picker opens on `file_name`.
    Export { file_name: String, text: String },
}

/// Where the stimuli on the dialog came from.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// A stimulus file, by its name.
    File(String),
    /// Another project's file, by its name.
    Project(String),
    /// A paste of sources copied in another project, landing at the point.
    Paste(Point),
}

/// Which question the dialog is asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Stage {
    /// Which of another project's stimuli to copy.
    #[default]
    Pick,
    /// What happens to each stimulus that comes, those whose names are in
    /// use asked about.
    Clashes,
}

/// The exchange in progress.
#[derive(Debug, Clone, Default)]
pub struct StimulusExchangeState {
    /// A file exchange waiting for the next frame to start.
    pub request: Option<Request>,
    /// Whether the dialog is on screen.
    pub open: bool,
    pub stage: Stage,
    pub source: Option<Source>,
    /// Every stimulus that came, as this project's library meets it.
    pub arrivals: Vec<Arrival>,
    /// Which of them come in.
    pub picked: Vec<bool>,
    /// What each one whose name is in use does.
    pub choices: Vec<ClashChoice>,
    pub table: TableState,
    /// Why the last answer was refused.
    pub refusal: Option<String>,
    /// The arrival whose Action list is open, and where it hangs.
    action: Option<(usize, egui::Pos2)>,
}

/// What a frame of the dialog asks of the feature around it.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Nothing.
    Nothing,
    /// Stimuli came in; the library shows the first, by this name.
    Brought(String),
    /// Float the clipboard at `anchor`, bringing its stimuli as chosen.
    Paste {
        anchor: Point,
        bringing: Vec<(Arrival, ClashChoice)>,
    },
}

impl StimulusExchangeState {
    /// Ask for a stimulus file to import.
    pub fn request_import(&mut self) {
        self.request = Some(Request::Import);
    }

    /// Ask for another project to copy stimuli from.
    pub fn request_copy_from_project(&mut self) {
        self.request = Some(Request::CopyFromProject);
    }

    /// Ask where to write the stimuli `chosen` names. Refused, saying why,
    /// when the library holds none of them, or when one reads a file that
    /// is not in the project.
    pub fn request_export(&mut self, model: &Model, chosen: &[StimulusId]) -> Result<(), String> {
        let text = carry::stimulus_file_text(model, chosen)?
            .ok_or_else(|| "Select a stimulus to export.".to_owned())?;
        let library = &model.workspace.content.stimulus_library;
        let stem = match chosen {
            [one] => library
                .get(*one)
                .map_or_else(|| "stimuli".to_owned(), |held| held.name().to_owned()),
            _ => "stimuli".to_owned(),
        };
        self.request = Some(Request::Export {
            file_name: format!("{stem}.{EXCHANGE_EXTENSION}"),
            text,
        });
        Ok(())
    }

    /// Ask what a paste landing at `anchor` does with the stimuli it
    /// brings, `arrivals`, some of whose names are in use.
    pub fn ask_for_paste(&mut self, arrivals: Vec<Arrival>, anchor: Point) {
        self.show(Source::Paste(anchor), Stage::Clashes, arrivals);
    }

    /// Take stimuli that came from `source`. A file whose stimuli ask
    /// nothing comes in at once, and the name of the first is returned;
    /// otherwise the dialog opens on what it asks.
    pub fn receive(
        &mut self,
        model: &mut Model,
        source: Source,
        incoming: &[StimulusDefinition],
    ) -> Result<Option<String>, String> {
        if let Some(refusal) = model.stimuli_refusal() {
            return Err(refusal.to_owned());
        }
        let arrivals = carry::arrivals(model, incoming);
        match source {
            Source::Project(ref name) if arrivals.is_empty() => {
                Err(format!("{name} has no stimuli to copy."))
            }
            Source::File(_) if arrivals.is_empty() => {
                Err("The stimulus file holds no stimuli.".to_owned())
            }
            Source::Project(_) => {
                self.show(source, Stage::Pick, arrivals);
                Ok(None)
            }
            _ if arrivals.iter().any(Arrival::asks) => {
                self.show(source, Stage::Clashes, arrivals);
                Ok(None)
            }
            _ => {
                let chosen: Vec<_> = arrivals
                    .into_iter()
                    .map(|arrival| (arrival, ClashChoice::Rename))
                    .collect();
                bring(model, &source, &chosen)
            }
        }
    }

    fn show(&mut self, source: Source, stage: Stage, arrivals: Vec<Arrival>) {
        let picked = vec![!matches!(source, Source::Project(_)); arrivals.len()];
        // A stimulus already here is followed where it is unless the reader
        // asks for another copy.
        let choices = arrivals
            .iter()
            .map(|arrival| {
                if arrival.already_here.is_some() {
                    ClashChoice::Skip
                } else {
                    ClashChoice::Rename
                }
            })
            .collect();
        *self = Self {
            request: self.request.take(),
            open: true,
            stage,
            source: Some(source),
            choices,
            picked,
            arrivals,
            table: TableState::default(),
            refusal: None,
            action: None,
        };
    }

    /// Let the dialog go, bringing nothing.
    pub fn close(&mut self) {
        let request = self.request.take();
        *self = Self {
            request,
            ..Self::default()
        };
    }

    /// The indices of the picked stimuli whose names are in use: the rows
    /// the clash question asks about.
    #[must_use]
    pub fn asked(&self) -> Vec<usize> {
        self.arrivals
            .iter()
            .enumerate()
            .filter(|(index, arrival)| self.picked[*index] && arrival.asks())
            .map(|(index, _)| index)
            .collect()
    }

    /// The indices of the picked stimuli: the rows the clash question lists,
    /// so its table is the whole exchange.
    #[must_use]
    pub fn listed(&self) -> Vec<usize> {
        (0..self.arrivals.len())
            .filter(|index| self.picked[*index])
            .collect()
    }

    /// Answer the dialog's question. Picking stimuli that ask something
    /// moves on to the clash question; otherwise what was chosen comes in,
    /// or, for a paste, floats with what it brings.
    pub fn confirm(&mut self, model: &mut Model) -> Result<Outcome, String> {
        let Some(source) = self.source.clone() else {
            return Ok(Outcome::Nothing);
        };
        if self.stage == Stage::Pick && !self.asked().is_empty() {
            self.stage = Stage::Clashes;
            self.refusal = None;
            return Ok(Outcome::Nothing);
        }
        let chosen: Vec<(Arrival, ClashChoice)> = self
            .arrivals
            .iter()
            .zip(&self.choices)
            .zip(&self.picked)
            .filter(|(_, picked)| **picked)
            .map(|((arrival, choice), _)| (arrival.clone(), *choice))
            .collect();
        let outcome = match source {
            // Every refusal the answers meet is said here, before anything
            // floats; the click that lands the paste writes the stimuli.
            Source::Paste(anchor) => match carry::paste_refusal(model, &chosen) {
                Some(refusal) => return Err(refusal),
                None => Outcome::Paste {
                    anchor,
                    bringing: chosen,
                },
            },
            source => bring(model, &source, &chosen)?.map_or(Outcome::Nothing, Outcome::Brought),
        };
        self.close();
        Ok(outcome)
    }
}

/// Bring `chosen` in as one step, and name the first stimulus brought; none
/// when every one was skipped.
fn bring(
    model: &mut Model,
    source: &Source,
    chosen: &[(Arrival, ClashChoice)],
) -> Result<Option<String>, String> {
    let description = match source {
        Source::File(name) => format!("import stimuli from {name}"),
        Source::Project(name) => format!("copy stimuli from {name}"),
        Source::Paste(_) => "bring stimuli with a paste".to_owned(),
    };
    let admitted = carry::bring_in(model, chosen, &description)?;
    Ok(chosen
        .iter()
        .find_map(|(arrival, _)| admitted.ids.get(&arrival.stimulus.id()))
        .and_then(|id| admitted.library.get(*id))
        .map(|held| held.name().to_owned()))
}

/// Start the file exchange `request` asks for. A picker that cannot open
/// raises a notice.
fn start(ctx: &Context, request: Request, model: &mut Model) {
    let started = match request {
        Request::Import => file_exchange::open_file(ctx, import_id(), STIMULUS_FILE, file_bytes()),
        Request::CopyFromProject => {
            file_exchange::open_file(ctx, project_id(), PROJECT_FILE, file_bytes())
        }
        Request::Export { file_name, text } => file_exchange::save_file(
            ctx,
            export_id(),
            STIMULUS_FILE,
            file_name,
            text.into_bytes(),
        ),
    };
    if let Err(refusal) = started {
        model.report_failure("No file chosen", refusal);
    }
}

/// Take what a picker has read, and say why a save failed.
fn collect(
    state: &mut StimulusExchangeState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    ctx: &Context,
) -> Outcome {
    let mut outcome = Outcome::Nothing;
    let mut take = |id: egui::Id,
                    read: fn(&OpenedFile) -> Result<Vec<StimulusDefinition>, String>,
                    source: fn(String) -> Source,
                    state: &mut StimulusExchangeState,
                    model: &mut Model| {
        let Some(answer) = file_exchange::take_opened(ctx, id) else {
            return;
        };
        let received = answer.and_then(|file| match file {
            Some(file) => {
                read(&file).and_then(|incoming| state.receive(model, source(file.name), &incoming))
            }
            // A cancelled pick is a choice, and there is nothing to report.
            None => Ok(None),
        });
        match received {
            Ok(Some(name)) => outcome = Outcome::Brought(name),
            Ok(None) => {}
            // A file that cannot be read, or stimuli it cannot bring, are
            // found only once it is read.
            Err(refusal) => model.report_failure(
                wb.messages()
                    .text(MessageId::StimulusExchangeNothingBroughtTitle),
                refusal,
            ),
        }
    };
    take(
        import_id(),
        |file| carry::stimuli_in_file(&file.text),
        Source::File,
        state,
        model,
    );
    // Another project's tables are read from its own folder.
    take(
        project_id(),
        |file| carry::stimuli_in_project(&file.text, file.folder.as_deref()),
        Source::Project,
        state,
        model,
    );
    if let Some(Err(refusal)) = file_exchange::take_saved(ctx, export_id()) {
        model.report_failure("Stimuli not exported", refusal);
    }
    outcome
}

/// Draw the dialog and carry out what its reader chose; start and collect
/// the file exchanges commands asked for.
pub fn render(
    state: &mut StimulusExchangeState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    ctx: &Context,
) -> Outcome {
    if let Some(request) = state.request.take() {
        start(ctx, request, model);
    }
    let collected = collect(state, model, wb, ctx);
    if !state.open {
        return collected;
    }
    let Some(source) = state.source.clone() else {
        state.close();
        return collected;
    };
    let messages = wb.messages();
    let choice = match state.stage {
        Stage::Pick => show_pick(messages, state, model, &source, ctx),
        Stage::Clashes => show_clashes(messages, state, model, &source, ctx),
    };
    match choice {
        DialogChoice::Primary => match state.confirm(model) {
            Ok(outcome) => outcome,
            Err(refusal) => {
                state.refusal = Some(refusal);
                Outcome::Nothing
            }
        },
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            state.close();
            collected
        }
        DialogChoice::Secondary | DialogChoice::None => collected,
    }
}

/// A stimulus's type as the type menu lists it: the plain name, and the
/// keyword its line is written with beside it in the muted tone.
fn type_cell(family: StimulusFamily) -> Cell {
    let mut runs = vec![TextRun::Value(family.plain_name().to_owned())];
    if let Some(keyword) = family.keyword() {
        runs.push(TextRun::Muted(format!("  {keyword}")));
    }
    Cell::runs(runs)
}

/// The word a stimulus's quantity is listed by.
fn quantity(messages: MessageCatalog, kind: StimulusKind) -> String {
    messages.text(match kind {
        StimulusKind::Voltage => MessageId::StimulusQuantityVoltage,
        StimulusKind::Current => MessageId::StimulusQuantityCurrent,
    })
}

/// The verb the primary button and the title use for `source`.
fn verb(messages: MessageCatalog, source: &Source) -> String {
    messages.text(match source {
        Source::File(_) => MessageId::StimulusExchangeImport,
        Source::Project(_) => MessageId::StimulusExchangeCopy,
        Source::Paste(_) => MessageId::StimulusExchangePaste,
    })
}

fn title(messages: MessageCatalog, source: &Source) -> String {
    match source {
        Source::File(name) => {
            messages.format(MessageId::StimulusExchangeImportTitle, &[("name", name)])
        }
        Source::Project(name) => {
            messages.format(MessageId::StimulusExchangeCopyTitle, &[("name", name)])
        }
        Source::Paste(_) => messages.text(MessageId::StimulusExchangePasteTitle),
    }
}

/// Which of another project's stimuli to copy: a table with a box per
/// stimulus, its type and quantity, and whether this project has it.
fn show_pick(
    messages: MessageCatalog,
    state: &mut StimulusExchangeState,
    model: &Model,
    source: &Source,
    ctx: &Context,
) -> DialogChoice {
    let count = state.picked.iter().filter(|picked| **picked).count();
    let mut dialog = Dialog::new(title(messages, source), verb(messages, source))
        .description(messages.text(MessageId::StimulusExchangeTick))
        .size(DialogSize::Manager)
        .flush_body()
        .overlay_scrollbar()
        .ghost(messages.text(MessageId::CommonCancel))
        .primary_enabled(count > 0);
    if let Some(refusal) = state.refusal.as_deref() {
        dialog = dialog.transaction_state(
            DialogTransactionTone::Error,
            messages.text(MessageId::StimulusExchangeNothingCopied),
            refusal,
        );
    }
    let columns = [
        Column::words(messages.text(MessageId::StimulusExchangeCopy), 64.0)
            .checks(CheckState::of(count, state.arrivals.len()))
            .unsortable(),
        Column::name(messages.text(MessageId::StimulusFieldName), 140.0).unsortable(),
        Column::name(messages.text(MessageId::StimulusFieldFamily), 130.0).unsortable(),
        Column::name(messages.text(MessageId::StimulusFieldQuantity), 80.0).unsortable(),
        Column::name(
            messages.text(MessageId::StimulusExchangeInThisProject),
            170.0,
        )
        .unsortable(),
    ];
    let here: Vec<Cell> = state
        .arrivals
        .iter()
        .map(|arrival| here_cell(messages, model, arrival))
        .collect();
    let keys: Vec<RowKey> = state
        .arrivals
        .iter()
        .map(|arrival| RowKey::Text(arrival.stimulus.name().to_owned()))
        .collect();
    let (arrivals, picked, table) = (&state.arrivals, &mut state.picked, &mut state.table);
    let mut flipped = None;
    let mut all = None;
    let choice = dialog.show(ctx, |ui| {
        let response = DataTable::new("design.stimulus-exchange.pick", &columns, arrivals.len())
            .state(table)
            .keys(&keys)
            .max_height(ui.available_height())
            .show(ui, |index| {
                let arrival = &arrivals[index];
                vec![
                    Cell::text("").check(picked[index]),
                    Cell::text(arrival.stimulus.name()),
                    type_cell(arrival.stimulus.family()),
                    Cell::text(quantity(messages, arrival.stimulus.kind())),
                    here[index].clone(),
                ]
            });
        flipped = response.checked;
        all = response.checked_all.map(|(_, on)| on);
    });
    if let Some((row, on)) = flipped
        && let Some(slot) = picked.get_mut(row)
    {
        *slot = on;
    }
    if let Some(on) = all {
        picked.iter_mut().for_each(|slot| *slot = on);
    }
    choice
}

/// What this project holds of an arriving stimulus's name, in a few words:
/// nothing, the same stimulus ("identical", or "identical to" the copy an
/// earlier exchange renamed), or another one ("a different Pulse", and how
/// many sources use it, which a Replace changes).
fn here_cell(messages: MessageCatalog, model: &Model, arrival: &Arrival) -> Cell {
    let library = &model.workspace.content.stimulus_library;
    let held = arrival.clashes_with.and_then(|held| library.get(held));
    let copy = arrival.already_here.and_then(|copy| library.get(copy));
    match (held, copy) {
        (_, Some(copy)) if copy.name() == arrival.stimulus.name() => {
            Cell::faint(messages.text(MessageId::StimulusExchangeIdentical))
        }
        (_, Some(copy)) => Cell::faint(messages.format(
            MessageId::StimulusExchangeIdenticalTo,
            &[("name", copy.name())],
        )),
        (Some(held), None) => {
            let kind = held.family().plain_name();
            Cell::text(match model.stimulus_uses(held.id()).count() {
                0 => messages.format(MessageId::StimulusExchangeDifferent, &[("type", kind)]),
                1 => messages.format(
                    MessageId::StimulusExchangeDifferentUsedOnce,
                    &[("type", kind)],
                ),
                uses => messages.format(
                    MessageId::StimulusExchangeDifferentUsed,
                    &[("type", kind), ("count", &uses.to_string())],
                ),
            })
        }
        (None, None) => Cell::absent(),
    }
}

/// The verb a stimulus the exchange adds is brought in by, in the words of
/// where it came from: imported from a file, copied from another project,
/// added by a paste.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Adding {
    Import,
    Copy,
    Add,
}

impl Adding {
    const fn of(source: &Source) -> Self {
        match source {
            Source::File(_) => Self::Import,
            Source::Project(_) => Self::Copy,
            Source::Paste(_) => Self::Add,
        }
    }

    /// The action of a stimulus whose name is free: "Import".
    const fn bare(self) -> MessageId {
        match self {
            Self::Import => MessageId::StimulusExchangeImport,
            Self::Copy => MessageId::StimulusExchangeCopy,
            Self::Add => MessageId::StimulusExchangeAdd,
        }
    }

    /// The action that brings a stimulus under a free name: "Import as
    /// {name}".
    const fn under(self) -> MessageId {
        match self {
            Self::Import => MessageId::StimulusExchangeImportAs,
            Self::Copy => MessageId::StimulusExchangeCopyAs,
            Self::Add => MessageId::StimulusExchangeAddAs,
        }
    }

    /// The footer's count of those it adds: "{count} to import".
    const fn count(self) -> MessageId {
        match self {
            Self::Import => MessageId::StimulusExchangeToImport,
            Self::Copy => MessageId::StimulusExchangeToCopy,
            Self::Add => MessageId::StimulusExchangeToAdd,
        }
    }
}

/// One stimulus as the clash table lists it: what it is, what this project
/// holds of its name, and the actions it may take, each with the choice it
/// makes. A stimulus nothing is asked about has one action.
struct ClashRow {
    /// Its index among the arrivals.
    index: usize,
    stimulus: Cell,
    here: Cell,
    actions: Vec<(ClashChoice, String)>,
}

impl ClashRow {
    fn of(
        messages: MessageCatalog,
        model: &Model,
        source: &Source,
        arrival: &Arrival,
        index: usize,
    ) -> Self {
        let adding = Adding::of(source);
        let family = arrival.stimulus.family();
        let stimulus = Cell::text(arrival.stimulus.name())
            .mark(move |painter, square, ink| {
                crate::properties::source_preview::paint_family_mark(painter, square, family, ink);
            })
            .suffix(family.plain_name());
        let skip_here = || messages.text(MessageId::StimulusExchangeSkipHere);
        let actions = if arrival.asks() {
            let held = arrival
                .clashes_with
                .and_then(|held| model.workspace.content.stimulus_library.get(held))
                .map_or_else(|| arrival.stimulus.name(), |held| held.name());
            // Skip follows a copy already here; a paste's skipped stimulus
            // leaves its values on the sources pasted.
            let skip = if arrival.already_here.is_some() {
                skip_here()
            } else if matches!(source, Source::Paste(_)) {
                messages.text(MessageId::StimulusExchangeSkipKeep)
            } else {
                messages.text(MessageId::StimulusExchangeSkip)
            };
            ClashChoice::ALL
                .into_iter()
                .zip([
                    messages.format(adding.under(), &[("name", &arrival.renamed)]),
                    messages.format(MessageId::StimulusExchangeReplaceName, &[("name", held)]),
                    skip,
                ])
                .collect()
        } else if arrival.already_here.is_some() {
            vec![(ClashChoice::Skip, skip_here())]
        } else {
            vec![(ClashChoice::Rename, messages.text(adding.bare()))]
        };
        Self {
            index,
            stimulus,
            here: here_cell(messages, model, arrival),
            actions,
        }
    }

    /// The Action cell for `choice`: a select where there is a choice to
    /// make, and the one action, as words, where there is none.
    fn action(&self, choice: ClashChoice) -> Cell {
        match self.actions.as_slice() {
            [(ClashChoice::Skip, only)] => Cell::faint(only),
            [(_, only)] => Cell::text(only),
            actions => {
                let chosen = actions
                    .iter()
                    .find(|(offered, _)| *offered == choice)
                    .or_else(|| actions.first())
                    .map_or("", |(_, words)| words.as_str());
                Cell::text(chosen).trailing(Icon::ChevronDown).editable()
            }
        }
    }
}

/// What each stimulus comes to, as the footer counts them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Tally {
    added: usize,
    replaced: usize,
    skipped: usize,
}

impl Tally {
    fn of(state: &StimulusExchangeState, listed: &[usize]) -> Self {
        let mut tally = Self::default();
        for index in listed {
            let (arrival, choice) = (&state.arrivals[*index], state.choices[*index]);
            if !arrival.comes_in(choice) {
                tally.skipped += 1;
            } else if choice == ClashChoice::Replace && arrival.asks() {
                tally.replaced += 1;
            } else {
                tally.added += 1;
            }
        }
        tally
    }

    /// "3 to import, 1 to replace, 2 skipped": each count that is not
    /// nothing.
    fn words(self, messages: MessageCatalog, adding: Adding) -> String {
        [
            (self.added, adding.count()),
            (self.replaced, MessageId::StimulusExchangeToReplace),
            (self.skipped, MessageId::StimulusExchangeSkipped),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, id)| messages.format(id, &[("count", &count.to_string())]))
        .collect::<Vec<_>>()
        .join(", ")
    }
}

/// The clash table's Action column, in its order.
const ACTION: usize = 2;

/// The clash table's columns, each as wide as its widest words: the Action
/// column as its widest action, so a pick never widens it. The outer
/// columns keep the table's edge inset. Returns them and the table's width,
/// which holds the room the table gives its last column for the scroll bar
/// that floats over it.
fn clash_columns(messages: MessageCatalog, ui: &egui::Ui, rows: &[ClashRow]) -> (Vec<Column>, f32) {
    let edge = TABLE_EDGE_INSET - CELL_PAD;
    let stimulus_head = messages.text(MessageId::StimulusExchangeStimulus);
    let here_head = messages.text(MessageId::StimulusExchangeInThisProject);
    let action_head = messages.text(MessageId::StimulusExchangeAction);
    let stimulus =
        fitted_standard_width(ui, &stimulus_head, rows.iter().map(|row| &row.stimulus)) + edge;
    let here = fitted_standard_width(ui, &here_head, rows.iter().map(|row| &row.here));
    let offered: Vec<Cell> = rows
        .iter()
        .flat_map(|row| row.actions.iter().map(|(choice, _)| row.action(*choice)))
        .collect();
    let action = fitted_standard_width(ui, &action_head, &offered) + edge;
    (
        vec![
            Column::name(stimulus_head, stimulus).unsortable(),
            // The reading column takes what a title wider than the table
            // leaves, so no width stands empty after the last column.
            Column::reading(here_head, here).unsortable(),
            Column::words(action_head, action).unsortable(),
        ],
        stimulus + here + action + scroll_room(ui),
    )
}

/// The least width the clash dialog's header and footer hold `title` and
/// `hint` beside their controls in.
fn clash_frame_width(ui: &egui::Ui, title: &str, hint: &str, verbs: &[&str]) -> f32 {
    let width = |words: &str, font: egui::FontId| {
        ui.painter()
            .layout_no_wrap(words.to_owned(), font, egui::Color32::PLACEHOLDER)
            .size()
            .x
    };
    // The header's side insets, the close target and the gap before it.
    let header = width(title, theme::sans(tokens::FS_3, FontWeight::SemiBold)) + 2.0 * 12.0 + 38.0;
    // The footer's side insets, the hint, and each button with its pads.
    let buttons: f32 = verbs
        .iter()
        .map(|verb| width(verb, theme::sans(tokens::FS_1, FontWeight::Medium)) + 2.0 * 12.0 + 8.0)
        .sum();
    let footer =
        2.0 * 12.0 + width(hint, theme::sans(tokens::FS_0, FontWeight::Regular)) + 16.0 + buttons;
    header.max(footer)
}

/// What happens to each stimulus that comes: a table of every one, its
/// type, what this project holds of its name, and its action, a select on
/// each row whose name is in use. The footer counts what the actions come
/// to.
fn show_clashes(
    messages: MessageCatalog,
    state: &mut StimulusExchangeState,
    model: &Model,
    source: &Source,
    ctx: &Context,
) -> DialogChoice {
    let listed = state.listed();
    let rows: Vec<ClashRow> = listed
        .iter()
        .map(|index| ClashRow::of(messages, model, source, &state.arrivals[*index], *index))
        .collect();
    let description = messages.text(match source {
        Source::Paste(_) => MessageId::StimulusExchangeClashesPasted,
        _ => MessageId::StimulusExchangeClashes,
    });
    let title = title(messages, source);
    let verb = verb(messages, source);
    let cancel = messages.text(MessageId::CommonCancel);
    let hint = Tally::of(state, &listed).words(messages, Adding::of(source));
    // Measured in a `Ui` of its own that draws nothing, so the surface is
    // as wide as the table, and the table no wider than its words.
    let probe = egui::Ui::new(
        ctx.clone(),
        egui::Id::new("design.stimulus-exchange.measure"),
        egui::UiBuilder::new()
            .max_rect(ctx.content_rect())
            .invisible(),
    );
    let (columns, table_width) = clash_columns(messages, &probe, &rows);
    let width = table_width.max(clash_frame_width(&probe, &title, &hint, &[&cancel, &verb]));
    let mut dialog = Dialog::new(title, verb)
        .description(description)
        .size(DialogSize::Transaction)
        .width_from_content(width + 2.0 * SURFACE_BORDER)
        .flush_body()
        .overlay_scrollbar()
        .ghost(cancel)
        .hint(hint);
    if let Some(refusal) = state.refusal.as_deref() {
        dialog = dialog.transaction_state(
            DialogTransactionTone::Error,
            messages.text(MessageId::StimulusExchangeNothingBroughtTitle),
            refusal,
        );
    }
    let keys: Vec<RowKey> = rows
        .iter()
        .map(|row| RowKey::Text(state.arrivals[row.index].stimulus.name().to_owned()))
        .collect();
    let list = egui::Id::new("design.stimulus-exchange.action");
    let (choices, table, open) = (&mut state.choices, &mut state.table, &mut state.action);
    let mut picked = None;
    let choice = dialog.show(ctx, |ui| {
        let response = DataTable::new("design.stimulus-exchange.clashes", &columns, rows.len())
            .state(table)
            .keys(&keys)
            .standard_rows()
            .max_height(ui.available_height())
            .show(ui, |at| {
                let row = &rows[at];
                vec![
                    row.stimulus.clone(),
                    row.here.clone(),
                    row.action(choices[row.index]),
                ]
            });
        // The Action select opens its list under the cell, its left edge on
        // the cell's, as the Stimuli page's Driven by select does.
        if let Some((at, column)) = response.edit
            && column == ACTION
            && rows.get(at).is_some_and(|row| row.actions.len() > 1)
        {
            let under = response
                .edit_rect
                .map_or_else(|| ui.min_rect().left_top(), |cell| cell.left_bottom());
            *open = Some((rows[at].index, under));
            egui::Popup::open_id(ui.ctx(), list);
        }
        let Some((index, under)) = *open else {
            return;
        };
        let Some(row) = rows.iter().find(|row| row.index == index) else {
            *open = None;
            return;
        };
        if !egui::Popup::is_id_open(ui.ctx(), list) {
            *open = None;
            return;
        }
        let current = choices[index];
        crate::ui::widgets::menu_popup_at(
            list,
            ui.ctx().clone(),
            egui::PopupAnchor::Position(under),
            ui.layer_id(),
        )
        .open_memory(None)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
        .show(|ui| {
            for (offered, words) in &row.actions {
                if ui.selectable_label(*offered == current, words).clicked() {
                    picked = Some((index, *offered));
                }
            }
        });
    });
    if let Some((index, chosen)) = picked {
        state.choices[index] = chosen;
        state.action = None;
        state.refusal = None;
    }
    choice
}

/// The surface's own border, on each side of what the dialog holds.
const SURFACE_BORDER: f32 = 1.0;
