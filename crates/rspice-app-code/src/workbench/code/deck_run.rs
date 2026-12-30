//! Run and Check and netlist while a deck is what Run runs: on the Netlist
//! workspace, the deck tab Run runs; on every other, the project's deck,
//! while the deck is the project's simulation.
//!
//! Away from the Netlist workspace the press first opens the project's deck
//! as the Netlist workspace does and makes it what Run runs there; a deck
//! whose file cannot be read holds the press, and the notice says why.
//!
//! Either press takes the deck as it stands, its text shared rather than
//! copied, and has it prepared away from the frame as a run reads it: its
//! files holding edits saved, includes read where they are, the deck parsed,
//! flattened and sealed. The status bar says it is preparing meanwhile, Stop
//! drops it, and an edit made meanwhile is not what is prepared. A save that
//! fails holds the press, and the notice says why.
//!
//! The press looks at the deck's files on disk first, by their length and
//! time. A file whose length or time moved since it was read is read away
//! from the frame, and the press waits for it where a deck being prepared
//! waits: a file changed on disk whose tab holds no edits is read again
//! into its tab, and the deck is taken as it then stands. A file changed on
//! disk while its tab held edits holds the press there, the notice saying
//! so, until the reader reloads it or keeps theirs above the deck, and the
//! press then goes on with the text they chose; Stop drops it.
//!
//! Run starts the run once it is prepared. A deck its preparation stops does
//! not run: the file that wrote the card it stopped on comes to the front,
//! the deck or a file it includes, where the editor marks its errors, the
//! caret on that card's line, and the notice names the deck, the file and
//! line, and why. A preparation that would read a
//! Verilog-A source still compiling on another thread waits for that compile
//! beside the frame instead of holding it: the status bar says so, the frame
//! loop runs the deck once the compile ends, and Stop drops it.
//!
//! Check and netlist starts nothing: the notice says that nothing stops the
//! deck running, or names the deck, the line and why, with the file that
//! wrote the line in front.
//!
//! Why a deck was refused is listed in Problems, at its file and line, until
//! the deck is pressed again, and what earlier runs of a deck reported goes.
//!
//! Both request current findings for Problems. The desktop accepts them
//! on a later frame even if the netlist editor is no longer in front.
//!
//! A run that needs more memory than the machine has free, and fits the
//! memory it has, waits once prepared where a run being prepared waits:
//! nothing dispatches, the status line and the band above the deck say what
//! it needs and what is free, and the band offers Run anyway and Stop. Run
//! anyway keeps the project's unsaved work as an autosave first, then starts
//! the run prepared; Stop drops it as it drops a run being prepared. Where
//! no autosave keeps that work, the band says to save first. A run that
//! needs more than the machine has is refused before it runs: the status
//! line says it in short, and the band above the deck says what it needs
//! against what the machine has until the deck is edited or pressed again.

use crate::diagnostics::{LogSeverity, LogSource};
use crate::simulation::controller::{BeforePreparing, DeckAction, DeckRunVerdict};
use crate::workbench::MessageId;
use crate::workbench::code::SourceFeature;
use crate::workbench::documents::deck_files;
use crate::workbench::documents::deck_files::utf8_question::AfterUtf8;
use crate::workbench::documents::netlist_document::MemoryRefusal;
use crate::workbench::documents::netlist_document::diagnostics::finding_in_words;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::run_view::{RunCodeFacts, RunView};
use crate::workbench::slots::{manual_deck_in, veriloga_compilation_in};
use crate::workbench::state::Workspace;
use crate::workbench::workflows::netlist_workflow::record_include_resolutions;
use rspice_app_runs::simulation::ManualDeckCopy;
use rspice_app_runs::workbench::slots::runs::{DiskWait, PreparingDeck};
use rspice_app_runs::workbench::waiting;
use rspice_app_state::state::notices::NoticeSubject;
use rspice_simulation::execution::run_memory::{MemoryWarning, RunOf};
use rspice_simulation::preparation::PreparationError;

/// Take the deck Run runs as it stands for `action`: its files looked at on
/// disk when `look`, and those holding edits as the press took them, to be
/// saved before the deck is prepared. `None` when there is no deck to take,
/// or its files held the press, which the notices have said, or the press
/// waits for them on disk; an empty deck is not taken either, and the
/// notice says it is empty.
fn take_deck(
    cx: &mut Cx<'_, SourceFeature>,
    action: DeckAction,
    look: bool,
) -> Option<(ManualDeckCopy, Vec<deck_files::EditedFile>)> {
    #[cfg(not(target_arch = "wasm32"))]
    if action == DeckAction::Run
        && (cx.state.file_save.is_some() || cx.state.save_as_task.is_some())
    {
        cx.wb
            .prompt_warning(cx.wb.messages().text(MessageId::NetlistRunWaitsForSave));
        return None;
    }
    // A deck still being read is the deck Run runs once it is read.
    if let Some(refusal) = land_deck_read(cx) {
        report_unread_deck(cx, refusal);
        return None;
    }
    if awaiting_open(cx, action)
        || (cx.wb.workspace != Workspace::Netlist && !bring_project_deck(cx, action))
    {
        return None;
    }
    // The deck's text is shared with the deck, not copied.
    let deck = manual_deck_in(&cx.state.netlist).map(ManualDeckCopy::of)?;
    // An empty deck has nothing to read: it comes to the front and the
    // notice says it is empty, and nothing more.
    if is_blank(&deck.text) {
        show_run_deck(cx);
        let notice = cx
            .wb
            .messages()
            .format(MessageId::NetlistDeckEmpty, &[("name", &deck.name)]);
        cx.model
            .record(LogSeverity::Error, LogSource::Netlist, notice.clone());
        cx.wb.prompt_error(notice);
        bring_findings_current(cx);
        return None;
    }
    if action == DeckAction::Check {
        return Some((snapshot(cx)?, Vec::new()));
    }
    // A file whose length or time moved since it was read holds the press
    // until it is read, and one changed on disk under edits until the reader
    // answers for it.
    let edited = match deck_files::sync_before_run(
        cx.model,
        &mut cx.state.netlist,
        &mut cx.state.disk_looks,
        look,
        cx.wb.messages(),
    ) {
        Ok(deck_files::BeforeRun {
            notices,
            edited,
            waits,
            unfit,
        }) => {
            say_disk_looks(cx, notices);
            if cx
                .state
                .ask_for_utf8(unfit, AfterUtf8::Command(ids::RUN_SIMULATION))
            {
                return None;
            }
            if let Some(waits) = waits {
                wait_on_disk(cx, action, waits);
                return None;
            }
            edited
        }
        Err(why) => {
            cx.wb.prompt_warning(why);
            return None;
        }
    };
    let deck = snapshot(cx)?;
    Some((deck, edited))
}

/// The root and all open dependency buffers at one point in time. Use
/// their written line endings for retained execution dependency digests.
fn snapshot(cx: &Cx<'_, SourceFeature>) -> Option<ManualDeckCopy> {
    let mut copy = ManualDeckCopy::of(manual_deck_in(&cx.state.netlist)?);
    let open = cx.state.netlist.run_deck()?;
    if !open.is_stored() {
        copy.editor_sources = cx
            .state
            .netlist
            .decks
            .shared()
            .filter(|held| {
                matches!(
                    held.key,
                    crate::workbench::documents::open_decks::FileKey::Disk(_)
                )
            })
            .map(|held| {
                let file = &held.file;
                let text = match file.line_ending {
                    deck_files::LineEnding::CrLf | deck_files::LineEnding::Cr => {
                        file.line_ending.write(&file.text).into_owned().into()
                    }
                    _ => file.text.clone(),
                };
                (file.path.clone(), text)
            })
            .collect();
    }
    Some(copy)
}

/// Hold the press of `action` on the deck Run runs until what it waits for
/// on the deck's files on disk is answered: it waits where a deck being
/// prepared waits, nothing of it prepared and Stop dropping it, and
/// [`poll_deck_run`] presses again once the reads are taken in or the reader
/// has answered. A file changed on disk under edits says so now.
fn wait_on_disk(
    cx: &mut Cx<'_, SourceFeature>,
    action: DeckAction,
    waits: deck_files::WaitsOnDisk,
) {
    let Some(id) = cx.state.netlist.run_deck().map(|deck| deck.id) else {
        return;
    };
    let Some(ManualDeckCopy { name, text, .. }) =
        manual_deck_in(&cx.state.netlist).map(ManualDeckCopy::of)
    else {
        return;
    };
    let disk = match waits {
        deck_files::WaitsOnDisk::Reading => DiskWait::Reading(id),
        deck_files::WaitsOnDisk::Answer(why, path) => {
            reveal_conflict(cx, Some(&path));
            cx.wb.prompt_warning(why);
            DiskWait::Answer(id, path.into())
        }
    };
    cx.runs.preparing_deck = Some(Box::new(PreparingDeck {
        name,
        text,
        action,
        memory: None,
        disk: Some(disk),
    }));
    if action == DeckAction::Run {
        cx.wb.run_press_route = Some(cx.wb.current_route());
    }
}

/// [`is_blank`], read once for each revision of the text: the answer for the
/// last revision asked about is kept, so the greyed Run and Check and
/// netlist ask on every frame without reading the deck again.
pub(super) fn is_blank_at_revision(text: &crate::state::RevisedText) -> bool {
    thread_local! {
        static LAST: std::cell::Cell<Option<(u64, bool)>> = const { std::cell::Cell::new(None) };
    }
    let revision = text.revision();
    LAST.with(|last| match last.get() {
        Some((seen, blank)) if seen == revision => blank,
        _ => {
            let blank = is_blank(text);
            last.set(Some((revision, blank)));
            blank
        }
    })
}

/// Whether `text` holds nothing but blanks, read a line at a time from its
/// start, so a text an editor holds in pieces is not put in one piece on
/// the frame to find its first word.
fn is_blank(text: &crate::state::RevisedText) -> bool {
    let mut at = 0;
    while at < text.len() {
        let end = text.line_end_at(at);
        if !text.slice(at..end).trim().is_empty() {
            return false;
        }
        at = end + 1;
    }
    true
}

/// Make the project's deck what Run runs, as Run away from the Netlist
/// workspace runs it: opened as the Netlist workspace opens it and brought
/// to the front there. Whether it is open; a deck whose file cannot be read
/// is not, and the notice says why, in the words Run's own reason uses.
fn bring_project_deck(cx: &mut Cx<'_, SourceFeature>, action: DeckAction) -> bool {
    deck_files::show_project_deck(
        cx.model,
        &mut cx.state.netlist,
        &mut cx.state.netlist_open_documents,
        cx.runs,
        cx.wb.messages(),
    );
    let unread = land_deck_read(cx);
    if awaiting_open(cx, action) {
        return false;
    }
    let reported = unread.is_some();
    if let Some(refusal) = unread {
        report_unread_deck(cx, refusal);
    }
    if cx.state.netlist.run_deck().is_some() {
        return true;
    }
    // One notice for the press: the read's own reason is it.
    if reported {
        return false;
    }
    let messages = cx.wb.messages();
    let netlist = &cx.state.netlist;
    let said = |id: MessageId, deck: deck_files::MissingDeck| {
        messages.format(
            id,
            &[
                ("name", &deck.name),
                ("path", &deck.path.display().to_string()),
            ],
        )
    };
    let notice = deck_files::missing_deck_in_front(cx.model, netlist)
        .map(|deck| said(MessageId::NetlistDeckMissing, deck))
        .or_else(|| {
            deck_files::desktop_deck_in_front(cx.model, netlist)
                .map(|deck| said(MessageId::NetlistDeckOnTheDesktop, deck))
        })
        .or_else(|| {
            let id = match netlist.front {
                crate::workbench::documents::netlist_document::NetlistTab::Deck(id)
                    if netlist.unreadable_decks.contains(&id) =>
                {
                    id
                }
                _ => return None,
            };
            let deck = cx
                .model
                .workspace
                .content
                .decks
                .iter()
                .find(|deck| deck.id == id)?;
            Some(messages.format(MessageId::NetlistDeckUnreadable, &[("name", &deck.name())]))
        });
    if let Some(notice) = notice {
        let title = messages.text(MessageId::NetlistDeckNotOpenedTitle);
        let refused = refused_deck(cx);
        cx.model.report_failure_about(refused, title, notice);
    }
    false
}

/// What a notice that a press of Run or Check stopped is about: the deck Run
/// runs, or the one in front that has not opened.
fn refused_deck(cx: &Cx<'_, SourceFeature>) -> Option<NoticeSubject> {
    let netlist = &cx.state.netlist;
    let deck = netlist.run_deck().map(|deck| deck.id);
    deck.or_else(|| netlist.front_deck_id())
        .map(NoticeSubject::DeckRefused)
}

/// Say that the deck Run runs did not read, and why, as a failure notice.
fn report_unread_deck(cx: &mut Cx<'_, SourceFeature>, refusal: String) {
    let title = cx.wb.messages().text(MessageId::NetlistDeckNotReadTitle);
    let refused = refused_deck(cx);
    cx.model.report_failure_about(refused, title, refusal);
}

/// Keep the press cancellable without blocking the frame on a slow open.
fn awaiting_open(cx: &mut Cx<'_, SourceFeature>, action: DeckAction) -> bool {
    let Some((id, name)) = deck_files::deck_being_read_in_front(cx.model, &cx.state.netlist) else {
        return false;
    };
    cx.runs.preparing_deck = Some(Box::new(PreparingDeck {
        name,
        text: Default::default(),
        action,
        memory: None,
        disk: Some(DiskWait::Opening(id)),
    }));
    if action == DeckAction::Run {
        cx.wb.run_press_route = Some(cx.wb.current_route());
    }
    true
}

/// Poll a pending open. A later frame can resume a waiting Run or Check.
fn land_deck_read(cx: &mut Cx<'_, SourceFeature>) -> Option<String> {
    match deck_files::land_deck_read(
        cx.model,
        &mut cx.state.netlist,
        &mut cx.state.netlist_open_documents,
        cx.runs,
        false,
        cx.wb.messages(),
    )? {
        Ok(said) => {
            cx.wb.prompt(said);
            None
        }
        Err(refusal) => Some(refusal),
    }
}

/// Make Problems say what the text the check read holds, whichever
/// workspace the press leaves in front.
fn bring_findings_current(cx: &mut Cx<'_, SourceFeature>) {
    crate::workbench::documents::netlist_document::bring_findings_current(
        cx.model,
        &mut cx.state.netlist,
        &cx.state.source_editing.include_resolutions,
        cx.wb.messages(),
    );
}

/// What the worker does before it prepares the deck: save `edited`, the
/// deck's files a press took with edits, whose save the frame loop takes in
/// ([`land_deck_saves`]) whether or not the preparation goes on. The
/// preparation goes on once every file is written.
fn save_before_preparing(
    cx: &mut Cx<'_, SourceFeature>,
    edited: Vec<deck_files::EditedFile>,
) -> BeforePreparing {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (cx, edited);
        Box::new(|_| true)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let messages = cx.wb.messages();
        let (sender, saves) = std::sync::mpsc::channel();
        if !edited.is_empty() {
            let paths = edited
                .iter()
                .map(|file| file.path().display().to_string())
                .collect::<Vec<_>>()
                .join("\n");
            cx.model.record(
                LogSeverity::Info,
                LogSource::Netlist,
                messages.format(MessageId::NetlistSavingBeforeRun, &[("paths", &paths)]),
            );
            cx.state.deck_saves.push(saves);
        }
        // A deck with no edits still waits for a save in flight, so it reads
        // its files once they are written.
        Box::new(move |cancelled| {
            if cancelled {
                let _ = sender.send(deck_files::SavedBeforeRun::canceled(edited));
                return false;
            }
            let saved = deck_files::save_edited_files(edited, messages);
            let written = saved.refusal().is_none();
            let _ = sender.send(saved);
            written
        })
    }
}

fn reveal_conflict(cx: &mut Cx<'_, SourceFeature>, path: Option<&std::path::Path>) {
    if deck_files::show_conflict_at(
        cx.model,
        &mut cx.state.netlist,
        &mut cx.state.netlist_open_documents,
        cx.wb.messages(),
        path,
    ) && cx.wb.workspace != Workspace::Netlist
    {
        cx.execute(crate::workbench::framework::command_registry::ids::NETLIST_WORKSPACE);
    }
}

/// Take in the looks at the deck's files on disk that have ended: a file
/// changed on disk is read again into a tab with no edits, or shown on one
/// holding edits, as when the page is shown, and the notice says so.
fn land_disk_looks(cx: &mut Cx<'_, SourceFeature>) {
    let notices = deck_files::land_disk_looks(
        cx.model,
        &mut cx.state.netlist,
        &mut cx.state.disk_looks,
        cx.wb.messages(),
    );
    say_disk_looks(cx, notices);
}

/// Say what looks at the disk found: `notices` as done, and each file that
/// could not be checked as a warning.
pub fn say_disk_looks(cx: &mut Cx<'_, SourceFeature>, notices: Vec<String>) {
    for notice in notices {
        cx.wb.prompt(notice);
    }
    for warning in cx.state.disk_looks.take_warnings() {
        cx.wb.prompt_warning(warning);
    }
}

/// Take in what the saves of decks' files made before their preparation
/// came to: the status bar and Console say which files were saved, the
/// files are held to what was written, and a save that failed says why, as
/// a save does.
fn land_deck_saves(cx: &mut Cx<'_, SourceFeature>) {
    for saved in cx.state.deck_saves.take_landed() {
        let names = saved
            .written_paths()
            .map(|path| {
                path.file_name().map_or_else(
                    || path.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                )
            })
            .collect::<Vec<_>>();
        if !names.is_empty() {
            let said = cx.wb.messages().format(
                MessageId::NetlistSavedBeforeRun,
                &[("names", &names.join(", "))],
            );
            cx.model
                .record(LogSeverity::Info, LogSource::Netlist, said.clone());
            cx.wb.prompt(said);
        }
        if let Some(why) = deck_files::land_saved_before_run(&mut cx.state.netlist, saved) {
            reveal_conflict(cx, None);
            let title = cx.wb.messages().text(MessageId::NetlistDeckNotSavedTitle);
            let refused = refused_deck(cx);
            cx.model.report_failure_about(refused, title, why);
        }
    }
}

/// The press of Run or of Check and netlist: take the deck Run runs and have
/// it prepared for `action` away from the frame; [`poll_deck_run`] acts on
/// how its preparation ends. Where the deck is prepared in the press, that
/// is now.
fn press(cx: &mut Cx<'_, SourceFeature>, action: DeckAction) {
    // A refusal stands until the deck is pressed again.
    cx.state.netlist.memory_refusal = None;
    cx.state.netlist.withdraw_run_refusal();
    press_looking(cx, action, true);
}

/// [`press`], the deck's files looked at on disk when `look`; else a file
/// whose length or time moved since it was read is taken as its tab holds
/// it.
fn press_looking(cx: &mut Cx<'_, SourceFeature>, action: DeckAction, look: bool) {
    let Some((deck, edited)) = take_deck(cx, action, look) else {
        return;
    };
    // What an earlier press of the deck was refused for is this one's to
    // answer.
    cx.model
        .withdraw_notices(NoticeSubject::DeckRefused(deck.id));
    let before: BeforePreparing = match action {
        DeckAction::Check => Box::new(|cancelled| !cancelled),
        DeckAction::Run => save_before_preparing(cx, edited),
    };
    {
        let code = RunCodeFacts {
            veriloga_compilation: veriloga_compilation_in(&cx.state.source_editing),
            manual_deck: Some(deck.deck()),
        };
        let host = RunView::new(
            &mut *cx.model,
            &mut *cx.runs,
            &mut *cx.wb,
            &*cx.platform,
            &mut cx.peers,
            code,
            cx.commands,
        );
        cx.handles
            .run_controller
            .start_deck_preparation(&host, deck.clone(), action, before);
    }
    let ManualDeckCopy { name, text, .. } = deck;
    cx.runs.preparing_deck = Some(Box::new(PreparingDeck {
        name,
        text,
        action,
        memory: None,
        disk: None,
    }));
    if action == DeckAction::Run {
        cx.wb.run_press_route = Some(cx.wb.current_route());
    }
    poll_deck_run(cx);
}

/// Take the deck Run runs and have its run prepared away from the frame
/// from it; [`poll_deck_run`] runs it once it is prepared, or says why it
/// did not run. Where the run is prepared in the press, that is now.
pub fn request_deck_run(cx: &mut Cx<'_, SourceFeature>) {
    cx.runs.waiting.deck_run = None;
    if waiting::compiling() {
        if let Some(refusal) = land_deck_read(cx) {
            report_unread_deck(cx, refusal);
            return;
        }
        if awaiting_open(cx, DeckAction::Run)
            || (cx.wb.workspace != Workspace::Netlist && !bring_project_deck(cx, DeckAction::Run))
        {
            return;
        }
        queue(cx);
        return;
    }
    press(cx, DeckAction::Run);
}

/// Check and netlist while a deck is what Run runs: check the deck as Run
/// would and start nothing. The notice says the deck has nothing that stops
/// it running, or names the line and why, with the deck in front.
pub fn check_deck(cx: &mut Cx<'_, SourceFeature>) {
    press(cx, DeckAction::Check);
}

/// Take how the deck's preparation ended, once it has: Run's run starts,
/// Check says what it found, or the deck comes to the front and the notice
/// says why it cannot run, as when the press prepared it. Called once per
/// frame; takes in the saves made before preparations and the looks at the
/// disk that ended, presses again for a press that waited on disk once it
/// is answered, and does nothing more while nothing is prepared or the
/// preparation goes on, or while a run prepared waits for the reader to run
/// it anyway.
pub fn poll_deck_run(cx: &mut Cx<'_, SourceFeature>) {
    crate::workbench::documents::netlist_document::poll_findings(cx.model, &mut cx.state.netlist);
    land_deck_saves(cx);
    land_disk_looks(cx);
    if let Some(disk) = cx
        .runs
        .preparing_deck
        .as_ref()
        .and_then(|deck| deck.disk.clone())
    {
        answer_disk_wait(cx, disk);
        return;
    }
    if cx
        .runs
        .preparing_deck
        .as_ref()
        .is_none_or(|deck| deck.memory.is_some())
    {
        return;
    }
    let controller = &mut *cx.handles.run_controller;
    // A preparation the controller dropped, as a replaced design drops it,
    // has no verdict to wait for.
    let verdict = if controller.deck_run_preparing() {
        match controller.poll_deck_run_preparation() {
            Some(verdict) => Some(verdict),
            None => return,
        }
    } else {
        None
    };
    let Some(PreparingDeck {
        name, text, action, ..
    }) = cx.runs.preparing_deck.take().map(|deck| *deck)
    else {
        return;
    };
    match verdict {
        // A save that held the preparation said why as it was taken in.
        None | Some(DeckRunVerdict::Held) => return,
        Some(DeckRunVerdict::Compiling) => {
            match action {
                DeckAction::Run => queue(cx),
                DeckAction::Check => cx.wb.prompt(
                    cx.wb
                        .messages()
                        .text(MessageId::NetlistDeckCheckWaitsForCompile),
                ),
            }
            return;
        }
        Some(DeckRunVerdict::Prepared(metadata)) => {
            record_include_resolutions(
                &mut cx.state.source_editing.include_resolutions,
                &metadata.sealed_source_dependencies,
            );
            cx.model.simulation.execution.request_manual_deck_run();
        }
        Some(DeckRunVerdict::NeedsMemory { metadata, warning }) => {
            record_include_resolutions(
                &mut cx.state.source_editing.include_resolutions,
                &metadata.sealed_source_dependencies,
            );
            hold_for_memory(cx, name, text, warning);
        }
        Some(DeckRunVerdict::Checked(metadata)) => {
            record_include_resolutions(
                &mut cx.state.source_editing.include_resolutions,
                &metadata.sealed_source_dependencies,
            );
            let messages = cx.wb.messages();
            let warnings = messages.counted(
                metadata.advisories.len(),
                MessageId::NetlistDeckCheckedWarning,
                MessageId::NetlistDeckCheckedWarnings,
            );
            let tasks = messages.counted(
                metadata.task_count,
                MessageId::NetlistDeckCheckedTask,
                MessageId::NetlistDeckCheckedTasks,
            );
            let notice = messages.format(
                MessageId::NetlistDeckChecked,
                &[("name", &name), ("warnings", &warnings), ("tasks", &tasks)],
            );
            cx.model
                .record(LogSeverity::Info, LogSource::Netlist, notice.clone());
            cx.wb.prompt(notice);
        }
        Some(DeckRunVerdict::Refused(error)) => {
            let verdict = match action {
                DeckAction::Run => Verdict::DidNotRun,
                DeckAction::Check => Verdict::CannotRun,
            };
            refuse(cx, &name, verdict, &text, &error);
        }
    }
    bring_findings_current(cx);
}

/// Press again for the press that waits on the deck's files on disk
/// (`disk`) once it is answered: the reads were taken in, a file that did
/// not read taken as its tab holds it, or the reader reloaded the file or
/// kept theirs, and the disk is looked at again. A press whose deck is no
/// longer open is dropped.
fn answer_disk_wait(cx: &mut Cx<'_, SourceFeature>, disk: DiskWait) {
    let (deck, answered, look) = match disk {
        DiskWait::Opening(id) => {
            if let Some(refusal) = land_deck_read(cx) {
                cx.runs.preparing_deck = None;
                report_unread_deck(cx, refusal);
                return;
            }
            if cx
                .state
                .netlist
                .reading_decks
                .iter()
                .any(|read| read.id == id)
            {
                return;
            }
            if let Some(waiting) = cx.runs.preparing_deck.take()
                && cx.state.netlist.decks.contains(id)
            {
                match waiting.action {
                    DeckAction::Run => request_deck_run(cx),
                    DeckAction::Check => check_deck(cx),
                }
            }
            return;
        }
        DiskWait::Reading(deck) => (deck, cx.state.disk_looks.is_empty(), false),
        DiskWait::Answer(deck, path) => (
            deck,
            !deck_files::waits_for_answer(&cx.state.netlist, &path),
            true,
        ),
    };
    let open = cx.state.netlist.decks.contains(deck);
    if open && !answered {
        return;
    }
    let Some(PreparingDeck { action, .. }) = cx.runs.preparing_deck.take().map(|deck| *deck) else {
        return;
    };
    if open {
        press_looking(cx, action, look);
    }
}

/// Hold the run of the deck `name`, prepared from `text` and retained, which
/// needs more memory than the machine has free (`warning`): it waits where a
/// run being prepared waits, and nothing of it dispatches until the reader
/// answers. The Netlist workspace comes to the front, where the band above
/// the deck asks; the log keeps what it said.
fn hold_for_memory(
    cx: &mut Cx<'_, SourceFeature>,
    name: String,
    text: crate::state::RevisedText,
    warning: MemoryWarning,
) {
    cx.model.record(
        LogSeverity::Warning,
        LogSource::Run,
        format!("{name}: {}", warning.message_of(RunOf::Deck)),
    );
    cx.runs.preparing_deck = Some(Box::new(PreparingDeck {
        name,
        text,
        action: DeckAction::Run,
        memory: Some(warning),
        disk: None,
    }));
    if cx.wb.workspace != Workspace::Netlist {
        cx.execute(crate::workbench::framework::command_registry::ids::NETLIST_WORKSPACE);
    }
}

/// Run anyway: start the run held for memory, the run its press prepared,
/// as Run starts a run. The shell keeps the project's unsaved work as an
/// autosave as this returns, before the run dispatches. Whether a run was
/// held.
pub fn run_anyway(cx: &mut Cx<'_, SourceFeature>) -> bool {
    let Some(PreparingDeck { name, .. }) = cx
        .runs
        .preparing_deck
        .take_if(|deck| deck.memory.is_some())
        .map(|deck| *deck)
    else {
        return false;
    };
    let said = cx
        .wb
        .messages()
        .format(MessageId::NetlistMemoryRunningAnyway, &[("name", &name)]);
    cx.model.record(LogSeverity::Info, LogSource::Run, said);
    cx.model.simulation.execution.request_manual_deck_run();
    true
}

/// What a deck the check stopped is said to have done.
#[derive(Clone, Copy)]
enum Verdict {
    /// Run was pressed: the deck did not run.
    DidNotRun,
    /// Check and netlist was pressed: the deck cannot run.
    CannotRun,
}

/// Bring the file the check stopped on to the front, where the editor marks
/// its errors, the caret on the line of the card it stopped on, and say what
/// came of the deck `name` (`verdict`), on which line and why: once the line
/// is named, why is what the line's finding says, as its Problems row says
/// it. A card a file the deck includes wrote is named by that file and its
/// own line; any other by the deck's line, `text` holding the deck.
fn refuse(
    cx: &mut Cx<'_, SourceFeature>,
    name: &str,
    verdict: Verdict,
    text: &crate::state::RevisedText,
    error: &PreparationError,
) {
    let messages = cx.wb.messages();
    let (whole, title) = match verdict {
        Verdict::DidNotRun => (
            MessageId::NetlistDeckDidNotRun,
            MessageId::NetlistDeckDidNotRunTitle,
        ),
        Verdict::CannotRun => (
            MessageId::NetlistDeckCannotRun,
            MessageId::NetlistDeckCannotRunTitle,
        ),
    };
    // A run that needs more memory than the machine has is said of the deck:
    // whole in the log, and in the band above the deck until it is edited or
    // pressed again.
    if let Some(&shortfall) = error.memory_shortfall() {
        show_run_deck(cx);
        let whole = messages.format(
            whole,
            &[
                ("name", name),
                ("error", &shortfall.message_of(RunOf::Deck)),
            ],
        );
        list_refusal(cx, None, whole.clone());
        cx.model
            .record(LogSeverity::Error, LogSource::Netlist, whole);
        cx.state.netlist.memory_refusal = Some(MemoryRefusal {
            revision: text.revision(),
            shortfall,
        });
        return;
    }
    // A deck past one of the engine's limits is said to be, in the words
    // its finding says it in; past one sized to the machine, in the words
    // the preparation said it in.
    let refusal = error
        .catalogued_limit()
        .map(|refusal| messages.resource_refusal(refusal));
    let reason = refusal.as_deref().unwrap_or(error.message());
    let place = failure_place(&cx.state.netlist, error, text);
    // On a line, what the parser wanted is said as the editor says it there.
    let in_words = place.as_ref().and_then(|FailurePlace { include, line }| {
        let written = match include {
            None => text.as_str(),
            Some(path) => {
                let read = &cx.state.netlist.run_deck()?.read_includes;
                read.iter().find(|read| read.path == *path)?.text.as_str()
            }
        };
        finding_in_words(error.finding(), written, *line, messages)
    });
    let finding = refusal
        .as_deref()
        .or(in_words.as_deref())
        .unwrap_or(error.finding());
    let (finding, names_deck) = with_reader(cx, finding, place.as_ref());
    let finding = finding.as_str();
    // The notice's title says the deck did not run, so its words do not.
    let notice = match show_failure(cx, place.as_ref()) {
        Some((Some(file), line)) if names_deck => messages.format(
            MessageId::NetlistDeckRefusedAt,
            &[
                ("name", &file),
                ("line", &line.to_string()),
                ("error", finding),
            ],
        ),
        Some((Some(file), line)) => messages.format(
            MessageId::NetlistDeckRefusedInFile,
            &[
                ("name", name),
                ("file", &file),
                ("line", &line.to_string()),
                ("error", finding),
            ],
        ),
        Some((None, line)) => messages.format(
            MessageId::NetlistDeckRefusedAt,
            &[
                ("name", name),
                ("line", &line.to_string()),
                ("error", finding),
            ],
        ),
        None => messages.format(
            MessageId::NetlistDeckRefused,
            &[("name", name), ("error", reason)],
        ),
    };
    // On a line, the row says what the line's finding says; with none, a
    // sentence that names the deck.
    let said = if place.is_some() {
        finding.to_owned()
    } else {
        messages.format(whole, &[("name", name), ("error", reason)])
    };
    list_refusal(cx, place, said);
    let title = messages.text(title);
    let refused = refused_deck(cx);
    cx.model.report_listed_failure(refused, title, notice);
}

/// Where a failure is: the line, from 1, and the file the deck includes that
/// it is in, `None` for the deck's own.
struct FailurePlace {
    include: Option<std::path::PathBuf>,
    line: usize,
}

/// Where `error`, which refused the deck Run runs, is: the place it names,
/// or else the card of the instance it names, in the deck's own file, which
/// `text` holds, or in one its include lines read.
fn failure_place(
    netlist: &crate::workbench::documents::netlist_document::NetlistDocumentState,
    error: &PreparationError,
    text: &str,
) -> Option<FailurePlace> {
    let Some(source) = error.source_location() else {
        if let Some(line) = failure_line(error, text) {
            return Some(FailurePlace {
                include: None,
                line,
            });
        }
        return netlist.run_deck()?.read_includes.iter().find_map(|read| {
            Some(FailurePlace {
                line: instance_card(error.message(), read.text.as_str())?,
                include: Some(read.path.clone()),
            })
        });
    };
    let include = source.path.clone().filter(|path| {
        netlist
            .run_deck()
            .is_some_and(|deck| !is_deck_file(deck, path))
    });
    (source.line > 0).then_some(FailurePlace {
        include,
        line: source.line,
    })
}

/// `finding`, what is wrong at `place`, with the card that reads the one there
/// named as the page names a line: by its line in the same file, by its file
/// and line in another. And whether that names the deck.
fn with_reader(
    cx: &Cx<'_, SourceFeature>,
    finding: &str,
    place: Option<&FailurePlace>,
) -> (String, bool) {
    let (Some(place), Some((words, reader, card)), Some(deck)) = (
        place,
        rspice_core::netlist::CardPlace::read_by(finding),
        cx.state.netlist.run_deck(),
    ) else {
        return (finding.to_owned(), false);
    };
    // The part at `place` is one of the reader's, so its line and the reader
    // name it.
    let words = words
        .split_once(": ")
        .filter(|(part, _)| {
            part.rsplit_once('.')
                .is_some_and(|(within, _)| within.eq_ignore_ascii_case(reader))
        })
        .map_or(words, |(_, words)| words);
    let include = card.path.filter(|path| !is_deck_file(deck, path));
    let same_file = match (&place.include, &include) {
        (Some(place), Some(include)) => {
            deck_files::file_identity(place) == deck_files::file_identity(include)
        }
        (None, None) => true,
        _ => false,
    };
    let messages = cx.wb.messages();
    let line = card.line.to_string();
    let error = words.trim_end_matches('.');
    let said = if same_file {
        messages.format(
            MessageId::NetlistRefusalUsedOnLine,
            &[("error", error), ("name", reader), ("line", &line)],
        )
    } else {
        let file = include.as_deref().unwrap_or(&deck.root.path).file_name();
        let file = file.unwrap_or_default().to_string_lossy();
        messages.format(
            MessageId::NetlistRefusalUsedIn,
            &[
                ("error", error),
                ("name", reader),
                ("file", &file),
                ("line", &line),
            ],
        )
    };
    (said, !same_file && include.is_none())
}

/// List in Problems that the deck Run runs was refused at `place`, in the
/// words `said`, in place of what earlier runs of a deck reported.
fn list_refusal(cx: &mut Cx<'_, SourceFeature>, place: Option<FailurePlace>, said: String) {
    use crate::state::netlist_diagnostics::Diagnostic;
    use rspice_core::netlist::NetlistSourceLocation;
    use rspice_vocabulary::diagnostics::DiagnosticSeverity;

    cx.model.supersede_deck_run_diagnostics();
    cx.runs.manual_run.stopped_at = None;
    let Some((deck, root)) = cx
        .state
        .netlist
        .run_deck()
        .map(|deck| (deck.id, deck.root.path.clone()))
    else {
        return;
    };
    let mut finding = Diagnostic::current(
        "rspice.simulation.run",
        "RUN-REFUSED",
        DiagnosticSeverity::Error,
        said,
    );
    if let Some(FailurePlace { include, line }) = place {
        let file = include.unwrap_or_else(|| root.clone());
        finding =
            finding.with_source_location(&NetlistSourceLocation::in_file(file, line), Some(&root));
    }
    cx.state.netlist.keep_run_refusal(deck, finding);
}

/// Bring the file a failure at `place` is in to the front, the caret on its
/// line, and say where that is: a file the deck includes by its name and its
/// own line, or the deck's line, `None` for the file. An include that cannot
/// be shown is still named, with the deck in front.
fn show_failure(
    cx: &mut Cx<'_, SourceFeature>,
    place: Option<&FailurePlace>,
) -> Option<(Option<String>, usize)> {
    let deck = cx.state.netlist.run_deck().map(|deck| deck.id);
    if let Some(FailurePlace {
        include: Some(path),
        line,
    }) = place
        && let Some(deck) = deck
    {
        let file = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let shown = deck_files::show_include(
            cx.model,
            &mut cx.state.netlist,
            &mut cx.state.netlist_open_documents,
            deck,
            path,
            cx.wb.messages(),
        );
        if shown.is_ok() {
            put_caret(cx, *line);
        } else {
            show_run_deck(cx);
        }
        return Some((Some(file), *line));
    }
    show_run_deck(cx);
    let line = place?.line;
    put_caret(cx, line);
    Some((None, line))
}

/// Bring the deck Run runs to the front, when it is open.
fn show_run_deck(cx: &mut Cx<'_, SourceFeature>) {
    if let Some(id) = cx.state.netlist.run_deck().map(|deck| deck.id) {
        deck_files::show_deck(cx.model, &mut cx.state.netlist, id);
    }
}

/// The editor's caret on `line` of the file in front, scrolled to it.
fn put_caret(cx: &mut Cx<'_, SourceFeature>, line: usize) {
    cx.state.netlist.cursor_line = line.saturating_sub(1);
    cx.state.netlist.requested_line = Some(line);
}

/// Whether `path`, where the run read a card, is the open deck's own file
/// rather than one it includes.
fn is_deck_file(deck: &deck_files::OpenDeck, path: &std::path::Path) -> bool {
    if deck.is_stored() {
        rspice_design::deck::stored_file_path(path)
            == rspice_design::deck::stored_file_path(&deck.root.path)
    } else {
        deck_files::file_identity(path) == deck_files::file_identity(&deck.root.path)
    }
}

/// The deck's line a failure that names no file is on: the line it names,
/// or else the card of the instance it names.
fn failure_line(error: &PreparationError, text: &str) -> Option<usize> {
    error
        .line()
        .or_else(|| instance_card(error.message(), text))
}

/// The line of `text`, from 1, of the card of the instance `message` names:
/// the word after "instance", as in "Subcircuit AMP has not been defined for
/// instance X2", or else the first, as in "Q1 (BJT) references unknown
/// model".
fn instance_card(message: &str, text: &str) -> Option<usize> {
    let mut words = message.split_whitespace();
    let first = words.next()?;
    let instance = words
        .skip_while(|word| *word != "instance")
        .nth(1)
        .map_or(first, |word| word.trim_end_matches(['.', ',', ':']));
    text.lines()
        .position(|card| {
            card.split_whitespace()
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case(instance))
        })
        .map(|index| index + 1)
}

fn queued_inputs(cx: &Cx<'_, SourceFeature>) -> Option<Box<waiting::QueuedDeck>> {
    let netlist = &cx.state.netlist;
    let deck = if cx.wb.workspace == Workspace::Netlist {
        netlist.run_deck()?
    } else {
        netlist
            .decks
            .get(deck_files::project_run_deck(cx.model, netlist)?.id)?
    };
    let revisions = std::iter::once(&deck.root)
        .chain(netlist.decks.shared().map(|held| &held.file))
        .map(|file| (file.path.clone(), file.text.revision()))
        .collect();
    Some(Box::new(waiting::QueuedDeck {
        id: deck.id,
        revisions,
        disk: Vec::new(),
        catalog: cx
            .model
            .model_library_manager
            .design_inspection_catalog_key(),
        selection: format!(
            "{:?} {:?} {:?} {:?}",
            cx.model.workspace.content.project.include_search_paths(),
            cx.model.library_folders(),
            cx.model.sim_setup.model_file_choices,
            cx.model.sim_setup.run_set
        ),
    }))
}

fn queue(cx: &mut Cx<'_, SourceFeature>) {
    cx.runs.waiting.deck_run = queued_inputs(cx);
    #[cfg(not(target_arch = "wasm32"))]
    {
        cx.state.queued_files = None;
        if let Some(id) = cx.runs.waiting.deck_run.as_ref().map(|queued| queued.id)
            && let Some(deck) = cx
                .state
                .netlist
                .decks
                .get(id)
                .filter(|d| !d.is_stored() && d.root.disk.is_some())
                .and_then(|d| cx.state.netlist.decks.reading_all(d.id))
        {
            match deck_files::QueuedFiles::begin(cx.model, &deck) {
                Ok(task) => cx.state.queued_files = Some(Box::new(task)),
                Err(_) => cx.runs.waiting.deck_run = None,
            }
        }
    }
    if cx.runs.waiting.deck_run.is_none() {
        cx.wb
            .prompt_warning(cx.wb.messages().text(MessageId::NetlistRunCheckIncludes));
    }
}

/// Revalidate only when compilation finishes, never on each frame.
pub fn poll_waiting_deck_run(cx: &mut Cx<'_, SourceFeature>) {
    if waiting::compiling() {
        return;
    }
    let Some(queued) = cx.runs.waiting.deck_run.take() else {
        return;
    };
    let unchanged = queued_inputs(cx).as_deref() == Some(queued.as_ref());
    #[cfg(not(target_arch = "wasm32"))]
    let unchanged = if let Some(mut check) = cx.state.queued_files.take()
        && let Some(deck) = cx.state.netlist.decks.reading_all(queued.id)
        && unchanged
    {
        let Some(same) = check.unchanged(cx.model, &deck) else {
            cx.state.queued_files = Some(check);
            cx.runs.waiting.deck_run = Some(queued);
            return;
        };
        same
    } else {
        unchanged
    };
    if !unchanged {
        let why = cx
            .wb
            .messages()
            .text(MessageId::NetlistRunChangedWhileCompiling);
        cx.model
            .record(LogSeverity::Warning, LogSource::Netlist, why.clone());
        cx.wb.prompt_warning(why);
        return;
    }
    request_deck_run(cx);
}
