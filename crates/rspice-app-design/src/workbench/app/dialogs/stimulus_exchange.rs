//! Stimuli brought into the project from elsewhere, and written out for
//! another project to read.
//!
//! Import reads a stimulus file and brings every stimulus in it. Copy from
//! another project reads that project's file and lists its stimuli to pick
//! from. A source copied in another project and pasted here brings the
//! stimuli it follows. Whichever the route, a stimulus whose name this
//! project already uses for another stimulus is asked about, once, with the
//! three answers the exchange offers: Rename, Replace or Skip. Everything
//! that comes in is one step of Undo.
//!
//! Export writes the chosen stimuli to a stimulus file. Every file goes
//! through the file exchange, so the browser build reads and writes the same
//! way and a test answers the picker with a path of its own.

use egui::Context;
use rspice_app_services::io::file_exchange::{self, FileKind, OpenedFile};
use rspice_design::stimulus_library::exchange::{Arrival, ClashChoice};
use rspice_ui_kit::widgets::table::{Cell, Column, DataTable, RowKey, TableState, TextRun};

use crate::state::Point;
use crate::state::stimulus_library::definition::{
    StimulusDefinition, StimulusFamily, StimulusId, StimulusKind,
};
use crate::ui::widgets::{
    CheckState, Dialog, DialogChoice, DialogSize, DialogTransactionTone, FormRows,
};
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
    /// What each stimulus whose name is in use does.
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

/// Start the file exchange `request` asks for.
fn start(ctx: &Context, request: Request, wb: &mut WorkbenchSession) {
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
        wb.prompt(refusal);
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
            Err(refusal) => {
                let said = wb.messages().format(
                    MessageId::StimulusExchangeNothingBrought,
                    &[("refusal", &refusal)],
                );
                wb.prompt(said);
            }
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
        wb.prompt(refusal);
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
        start(ctx, request, wb);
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
    let library = &model.workspace.content.stimulus_library;
    let here: Vec<Cell> = state
        .arrivals
        .iter()
        .map(
            |arrival| match arrival.already_here.and_then(|held| library.get(held)) {
                Some(held) if held.name().eq_ignore_ascii_case(arrival.stimulus.name()) => {
                    Cell::faint(messages.text(MessageId::StimulusExchangeAlreadyHere))
                }
                Some(held) => Cell::faint(messages.format(
                    MessageId::StimulusExchangeAlreadyHereAs,
                    &[("name", held.name())],
                )),
                None if arrival.clashes_with.is_some() => {
                    Cell::text(messages.text(MessageId::StimulusExchangeNameInUse))
                }
                None => Cell::empty(),
            },
        )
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

/// What each stimulus whose name is in use does: one row each, its name and
/// the three answers.
fn show_clashes(
    messages: MessageCatalog,
    state: &mut StimulusExchangeState,
    model: &Model,
    source: &Source,
    ctx: &Context,
) -> DialogChoice {
    let asked = state.asked();
    let description = messages.text(match source {
        Source::Paste(_) => MessageId::StimulusExchangeClashesPasted,
        _ => MessageId::StimulusExchangeClashes,
    });
    // What the reader sees beside the buttons: why the rows are asked
    // about, and, for a paste, what Skip leaves on the pasted sources.
    let used = messages.text(if asked.len() == 1 {
        MessageId::StimulusExchangeNameUsed
    } else {
        MessageId::StimulusExchangeNamesUsed
    });
    let hint = match source {
        Source::Paste(_) => {
            messages.format(MessageId::StimulusExchangeSkippedStay, &[("used", &used)])
        }
        _ => used,
    };
    let mut dialog = Dialog::new(title(messages, source), verb(messages, source))
        .description(description)
        .size(DialogSize::Transaction)
        .overlay_scrollbar()
        .ghost(messages.text(MessageId::CommonCancel))
        .hint(hint);
    if let Some(refusal) = state.refusal.as_deref() {
        dialog = dialog.transaction_state(
            DialogTransactionTone::Error,
            messages.text(MessageId::StimulusExchangeNothingBroughtTitle),
            refusal,
        );
    }
    let library = &model.workspace.content.stimulus_library;
    let rows: Vec<(usize, String, [String; 3])> = asked
        .iter()
        .map(|index| {
            let arrival = &state.arrivals[*index];
            let uses = arrival
                .clashes_with
                .filter(|held| library.get(*held).is_some())
                .map_or(0, |held| model.stimulus_uses(held).count());
            let replace = match uses {
                0 => messages.text(MessageId::StimulusExchangeReplace),
                1 => messages.text(MessageId::StimulusExchangeReplaceOne),
                count => messages.format(
                    MessageId::StimulusExchangeReplaceSeveral,
                    &[("count", &count.to_string())],
                ),
            };
            // A copy an earlier exchange brought under another name is what
            // leaving this one out follows.
            let skip = arrival
                .already_here
                .and_then(|held| library.get(held))
                .map_or_else(
                    || messages.text(MessageId::StimulusExchangeSkip),
                    |held| {
                        messages.format(
                            MessageId::StimulusExchangeAlreadyHereAs,
                            &[("name", held.name())],
                        )
                    },
                );
            let rename = messages.format(
                MessageId::StimulusExchangeRenameTo,
                &[("name", &arrival.renamed)],
            );
            (
                *index,
                arrival.stimulus.name().to_owned(),
                [rename, replace, skip],
            )
        })
        .collect();
    let choices = &mut state.choices;
    dialog.show(ctx, |ui| {
        // Each row's answers sit together, as wide as the widest answer,
        // rather than spread across the dialog.
        let options: Vec<&str> = rows
            .iter()
            .flat_map(|(_, _, options)| options.iter().map(String::as_str))
            .collect();
        ui.set_max_width(FormRows::choice_width(ui, ClashChoice::ALL.len(), &options));
        let mut form = FormRows::in_ui(ui);
        for (index, name, options) in &rows {
            let options: Vec<&str> = options.iter().map(String::as_str).collect();
            let mut selected = ClashChoice::ALL
                .iter()
                .position(|choice| *choice == choices[*index])
                .unwrap_or(0);
            if form.choice(name, &options, &mut selected) {
                choices[*index] = ClashChoice::ALL[selected];
            }
        }
    })
}
