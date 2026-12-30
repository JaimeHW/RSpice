//! A guest's copy of the host's project, for as long as the session lasts.
//!
//! It follows the host, except for the sheet that the guest edits: what they
//! see of that one is their own drawing, which goes to the host.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::time::Duration;

use rspice_cloud_live::{Content, DocumentKind, Guest, GuestEvent, Refusal, RunState};
use rspice_design::schematic::clipboard::ClipboardData;

use super::documents::{self, Document, Judged, Sheet};
use super::sheets::{self, Stamp};
use super::{OpenProject, Step, Work};
use crate::io::ProjectSnapshot;
use crate::product::ProjectId;
use crate::services::live_sessions::{LiveSession, Side, State};
use crate::state::SimulationRun;
use crate::state::write_policy::{LiveEditing, OpenedReadOnly};
use crate::workbench::framework::feature::HostsResult;
use rspice_app_services::io::restore_project_run;

/// Several documents often change together. The project is read again once no
/// more arrive for this long.
const SETTLES: Duration = Duration::from_millis(250);

/// A sheet that this window edits.
#[derive(Default)]
struct Mine {
    /// The state that is on its way to the host, or there.
    told: Option<Stamp>,
    telling: Option<(Stamp, Work<Result<Document, String>>)>,
    /// The guest is done with it; the last strokes still go to the host.
    done: bool,
}

/// Where the project of the host stands in this window.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    /// The guest has not asked for it.
    No,
    /// It opens once all of it has arrived.
    Asked,
    /// The application is opening it.
    Opening,
    Open(ProjectId),
}

type ReadProject = Work<Result<Option<(ProjectSnapshot, Judged)>, String>>;

pub(crate) struct GuestsProject {
    shown: Shown,
    /// All of the host's project but its results.
    contents: BTreeMap<String, Content>,
    /// When something other than a sheet last changed.
    changed: Option<Duration>,
    /// The project that is being read, and the sheets as it has them.
    reading: Option<(HashMap<String, Content>, ReadProject)>,
    judged: Judged,
    /// What the window shows of each sheet that it does not edit.
    shown_sheets: HashMap<String, Content>,
    /// Sheets whose new state the window does not show yet.
    new_sheets: BTreeSet<String>,
    reading_sheet: Option<(String, Content, Work<Result<Sheet, String>>)>,
    mine: HashMap<String, Mine>,
    results: VecDeque<Content>,
    reading_result: Option<Work<Result<SimulationRun, String>>>,
    /// How the host's run stands, or how the last one ended.
    pub run: Option<RunState>,
    /// The guest asked the host to run, and has no answer yet.
    pub asked_to_run: bool,
    /// Why the host's project cannot be shown.
    pub problem: Option<String>,
}

fn guest(state: &mut State) -> Option<&mut Guest> {
    match state.side.as_mut() {
        Some(Side::Guest(guest)) => Some(guest),
        _ => None,
    }
}

impl GuestsProject {
    pub fn new() -> Self {
        Self {
            shown: Shown::No,
            contents: BTreeMap::new(),
            changed: None,
            reading: None,
            judged: Judged::new(),
            shown_sheets: HashMap::new(),
            new_sheets: BTreeSet::new(),
            reading_sheet: None,
            mine: HashMap::new(),
            results: VecDeque::new(),
            reading_result: None,
            run: None,
            asked_to_run: false,
            problem: None,
        }
    }

    /// Open the host's project as soon as it is here.
    pub fn show(&mut self) {
        if self.shown == Shown::No {
            self.shown = Shown::Asked;
            self.changed = Some(Duration::ZERO);
        }
    }

    pub const fn is_open(&self) -> bool {
        matches!(self.shown, Shown::Open(_))
    }

    pub const fn opens(&self) -> bool {
        matches!(self.shown, Shown::Asked | Shown::Opening)
    }

    /// The application did what [`Step::Open`] or [`Step::Change`] asked for,
    /// or could not. It then tries again with the next change.
    pub fn settled(&mut self, open: Option<ProjectId>) {
        match (open, self.shown) {
            (Some(id), _) => {
                self.shown = Shown::Open(id);
                self.problem = None;
            }
            (None, Shown::Opening) => {
                self.shown = Shown::No;
                self.problem = Some("The project could not be opened here.".to_owned());
            }
            (None, _) => {}
        }
    }

    /// Ask to edit a sheet, or go on with it. A window edits one at a time.
    pub fn edit(&mut self, session: &LiveSession, view: &str) {
        for (other, mine) in &mut self.mine {
            mine.done = other != view;
        }
        session.with(|state, _| {
            if let Some(guest) = guest(state) {
                guest.edit(&documents::sheet_name(view));
            }
        });
    }

    pub fn done(&mut self, view: &str) {
        if let Some(mine) = self.mine.get_mut(view) {
            mine.done = true;
        }
    }

    pub fn ask_to_run(&mut self, session: &LiveSession) {
        self.asked_to_run = true;
        session.with(|state, _| {
            if let Some(guest) = guest(state) {
                guest.ask_to_run();
            }
        });
    }

    /// Whether the guest has drawn something that the host does not have.
    fn unsent(&self, session: &LiveSession, open: &OpenProject<'_>) -> bool {
        self.mine.iter().any(|(view, mine)| {
            mine.telling.is_some()
                || match sheets::settled(open.model, view) {
                    Some(drawing) => mine.told != Some(sheets::stamp(open.model, view, drawing)),
                    None => true,
                }
        }) || session.with(|state, _| guest(state).is_some_and(|guest| guest.unsent()))
    }

    pub fn pump(
        &mut self,
        session: &LiveSession,
        open: &mut OpenProject<'_>,
        steps: &mut VecDeque<Step>,
    ) {
        // The guest closed the host's project or opened another one.
        if let Shown::Open(id) = self.shown
            && !self.holds(open, id)
        {
            session.finish();
            self.shown = Shown::No;
            open.model.set_live_editing(LiveEditing::default());
            return;
        }
        let now = session.now();
        self.hear(session, open, steps, now);
        if self.is_open() {
            self.tell(session, open);
        }
        self.read_project(session, open, steps, now);
        if self.is_open() {
            self.read_sheets(session, open);
            self.read_results(session, open);
        }
        let live = if self.is_open() {
            self.editing(session, open)
        } else {
            LiveEditing::default()
        };
        open.model.set_live_editing(live);
        session.with(|state, now| {
            let Some(guest) = guest(state) else {
                return;
            };
            let view = sheets::in_front(open.model)
                .filter(|_| self.is_open() && open.shows_design())
                .map(|view| documents::sheet_name(&view));
            guest.be_at(open.activity(view.as_deref()), now);
            let (pointer, screen) = open.place(view.as_deref());
            guest.place(pointer, screen, now);
        });
    }

    fn holds(&self, open: &OpenProject<'_>, id: ProjectId) -> bool {
        open.platform.project_lifecycle.is_open()
            && open.model.safe_mode.hosts_project()
            && open.model.workspace.content.project.id() == id
    }

    fn hear(
        &mut self,
        session: &LiveSession,
        open: &mut OpenProject<'_>,
        steps: &mut VecDeque<Step>,
        now: Duration,
    ) {
        let events: Vec<GuestEvent> = session.with(|state, _| {
            guest(state).map_or_else(Vec::new, |guest| {
                std::iter::from_fn(|| guest.next_event()).collect()
            })
        });
        for event in events {
            match event {
                GuestEvent::Content { document, content } => {
                    if documents::run_of(&document).is_some() {
                        self.results.push_back(content);
                        continue;
                    }
                    let known = self.contents.insert(document.clone(), content).is_some();
                    match documents::sheet_of(&document) {
                        Some(view) if known && self.is_open() => {
                            self.new_sheets.insert(view.to_owned());
                        }
                        _ => self.changed = Some(now),
                    }
                }
                GuestEvent::Removed { document } => {
                    self.contents.remove(&document);
                }
                GuestEvent::MayEdit { document } => {
                    if let Some(view) = documents::sheet_of(&document) {
                        self.begin(open, view);
                    }
                }
                GuestEvent::MayNotEdit {
                    document,
                    refusal,
                    unsent,
                } => {
                    if let Some(view) = documents::sheet_of(&document) {
                        self.lost(session, open, steps, view, refusal, unsent.is_some());
                    }
                }
                GuestEvent::Run(state) => {
                    let host = session.host();
                    // Somebody who joins hears of the last run too, and it is
                    // no news.
                    let news = self.run.as_ref().is_some_and(|run| !run.is_over());
                    match &state {
                        RunState::Failed { reason } if news => open.model.report_warning(
                            "The run failed",
                            format!("The run on {host}\u{2019}s computer failed: {reason}"),
                        ),
                        RunState::NotStarted { reason } if news => {
                            let why = reason.clone().unwrap_or_else(|| {
                                format!("RSpice on {host}\u{2019}s computer did not start it.")
                            });
                            open.model.report_warning("The run did not start", why);
                        }
                        _ => {}
                    }
                    self.asked_to_run = false;
                    self.run = Some(state);
                }
                GuestEvent::RunAnswered { yes } => {
                    self.asked_to_run = false;
                    if yes {
                        self.run = Some(RunState::Checking);
                    } else {
                        let host = session.host();
                        open.workbench
                            .prompt(format!("{host} does not run the simulation now."));
                    }
                }
                GuestEvent::PeopleChanged => {}
            }
        }
    }

    /// The guest may edit the sheet under the key `view` from now on, and
    /// starts from what the host has.
    fn begin(&mut self, open: &mut OpenProject<'_>, view: &str) {
        self.new_sheets.remove(view);
        let newest = self.contents.get(&documents::sheet_name(view)).cloned();
        if let Some(newest) = newest
            && self.shown_sheets.get(view) != Some(&newest)
        {
            let shown = documents::to_sheet(&newest)
                .and_then(|sheet| sheets::show(open.model, view, &sheet, None));
            if let Err(why) = shown {
                log::warn!("A sheet of the host could not be shown: {why}");
            }
        }
        self.shown_sheets.remove(view);
        let told = sheets::settled(open.model, view)
            .map(|drawing| sheets::stamp(open.model, view, drawing));
        self.mine.insert(
            view.to_owned(),
            Mine {
                told,
                ..Mine::default()
            },
        );
    }

    /// The right to edit a sheet is refused or gone. What the host does not
    /// have goes to the clipboard.
    fn lost(
        &mut self,
        session: &LiveSession,
        open: &mut OpenProject<'_>,
        steps: &mut VecDeque<Step>,
        view: &str,
        refusal: Refusal,
        unsent: bool,
    ) {
        let mine = self.mine.remove(view);
        let host = session.host();
        let why = match refusal {
            Refusal::NotAllowed => format!("{host} lets you look, but not edit."),
            Refusal::Busy { editor } => {
                format!("{} is editing this sheet.", session.name(editor.account))
            }
            Refusal::Changed { by } => {
                let who = by.map_or_else(|| host.clone(), |by| session.name(by.account));
                format!("{who} changed this sheet in the meantime.")
            }
            Refusal::TakenBack => format!("{host} edits this sheet again."),
            Refusal::NotReadable => format!("{host}\u{2019}s app could not read your last change."),
            Refusal::NotThere => format!("{host} removed this sheet."),
        };
        let undelivered = mine.is_some_and(|mine| {
            mine.telling.is_some()
                || sheets::settled(open.model, view).is_none_or(|drawing| {
                    mine.told != Some(sheets::stamp(open.model, view, drawing))
                })
        });
        if sheets::in_front(open.model).as_deref() == Some(view) {
            open.model.schematic.cancel_operation();
        }
        if (unsent || undelivered)
            && self.is_open()
            && let Some(circuit) = sheets::circuit(open.model, view)
        {
            steps.push_back(Step::ToClipboard(Box::new(circuit)));
            open.model.report_warning(
                "Your changes are on the clipboard",
                format!(
                    "{why} What you drew last did not reach {host}. It is on the clipboard as a \
                     circuit, so that you can paste it."
                ),
            );
            // What the host has comes in its place. Where the last change was
            // on its way it follows by itself.
            self.shown_sheets.remove(view);
            if !unsent {
                self.new_sheets.insert(view.to_owned());
            }
        } else {
            open.workbench.prompt_warning(why);
        }
    }

    /// The session is over. What the host does not have, as a circuit.
    pub fn leftover(
        &self,
        session: &LiveSession,
        open: &OpenProject<'_>,
    ) -> Option<Box<ClipboardData>> {
        if !self.is_open() || !self.unsent(session, open) {
            return None;
        }
        let view = self.mine.keys().next()?;
        sheets::circuit(open.model, view).map(Box::new)
    }

    /// Send what was drawn to the host.
    fn tell(&mut self, session: &LiveSession, open: &OpenProject<'_>) {
        let opened = &open.model.workspace.content.open_views;
        let mut finished = Vec::new();
        for (view, mine) in &mut self.mine {
            if let Some((stamp, told)) =
                (mine.telling.as_ref()).and_then(|(stamp, work)| Some((*stamp, work.finished()?)))
            {
                mine.telling = None;
                mine.told = Some(stamp);
                match told {
                    Some(Ok(sheet)) => {
                        self.contents
                            .insert(sheet.name.clone(), sheet.content.clone());
                        self.shown_sheets
                            .insert(view.clone(), sheet.content.clone());
                        session.with(|state, _| {
                            if let Some(guest) = guest(state) {
                                guest.draw(&sheet.name, sheet.content);
                            }
                        });
                    }
                    Some(Err(why)) => log::warn!("A sheet could not be sent: {why}"),
                    None => {}
                }
            }
            // Whoever closes the sheet is done with it.
            mine.done |= !opened.iter().any(|open| open.reference.key() == *view);
            let Some(drawing) = sheets::settled(open.model, view) else {
                continue;
            };
            let stamp = sheets::stamp(open.model, view, drawing);
            if mine.telling.is_some() {
                continue;
            }
            if mine.told != Some(stamp) {
                let (drawing, pages) = (drawing.clone(), sheets::pages(open.model, view));
                let key = view.clone();
                let work = Work::start(session.repaint(), move || {
                    documents::from_sheet(&key, &drawing, &pages)
                });
                mine.telling = Some((stamp, work));
            } else if mine.done {
                finished.push(view.clone());
            }
        }
        for view in finished {
            self.mine.remove(&view);
            session.with(|state, _| {
                if let Some(guest) = guest(state) {
                    guest.done(&documents::sheet_name(&view));
                }
            });
        }
    }

    fn read_project(
        &mut self,
        session: &LiveSession,
        open: &OpenProject<'_>,
        steps: &mut VecDeque<Step>,
        now: Duration,
    ) {
        if self.shown == Shown::No || self.shown == Shown::Opening {
            return;
        }
        let busy = open.model.schematic.has_pending_operation()
            || open.model.simulation.execution.has_active_execution()
            || open.platform.project_lifecycle.operation_in_progress();
        if busy {
            return;
        }
        if let Some(read) = (self.reading.as_ref()).and_then(|(_, work)| work.finished())
            && let Some((sheets, _)) = self.reading.take()
        {
            match read {
                Some(Ok(Some((project, judged)))) => {
                    self.judged = judged;
                    let project = Box::new(project);
                    let access = OpenedReadOnly::LiveSession {
                        host: session.host(),
                        may_keep_copy: session.guests_keep_copy(),
                    };
                    let shows = |view: &String| self.shown_sheets.get(view) == sheets.get(view);
                    let keep = (sheets.keys())
                        .filter(|view| self.mine.contains_key(*view) || shows(view))
                        .cloned()
                        .collect();
                    for (view, sheet) in sheets {
                        if !self.mine.contains_key(&view) {
                            self.shown_sheets.insert(view, sheet);
                        }
                    }
                    if self.is_open() {
                        steps.push_back(Step::Change {
                            project,
                            access,
                            keep,
                        });
                    } else {
                        self.shown = Shown::Opening;
                        steps.push_back(Step::Open { project, access });
                    }
                }
                // What is missing is on its way.
                Some(Ok(None)) => {}
                Some(Err(why)) => {
                    log::warn!("The host's project could not be read: {why}");
                    self.problem = Some(
                        "This version of RSpice cannot read the host\u{2019}s project. Install \
                         the newest version on both computers."
                            .to_owned(),
                    );
                }
                None => {}
            }
            return;
        }
        if self.reading.is_none() && self.changed.is_some_and(|changed| now >= changed + SETTLES) {
            self.changed = None;
            self.new_sheets.clear();
            let contents = self.contents.clone();
            let sheets = (contents.iter())
                .filter_map(|(name, content)| {
                    Some((documents::sheet_of(name)?.to_owned(), content.clone()))
                })
                .collect();
            let work = Work::start(session.repaint(), move || documents::to_project(&contents));
            self.reading = Some((sheets, work));
        }
    }

    fn read_sheets(&mut self, session: &LiveSession, open: &mut OpenProject<'_>) {
        if let Some((view, read)) = (self.reading_sheet.as_ref())
            .and_then(|(view, _, work)| Some((view.clone(), work.finished()?)))
        {
            if sheets::settled(open.model, &view).is_none() && self.has(open, &view) {
                // In the middle of a gesture, such as a selection frame.
                return;
            }
            let content = self.reading_sheet.take().map(|(_, content, _)| content);
            let shown = match read {
                _ if self.mine.contains_key(&view) => Ok(()),
                Some(Ok(sheet)) => {
                    self.shown_sheets
                        .extend(content.map(|content| (view.clone(), content)));
                    sheets::show(open.model, &view, &sheet, None)
                }
                Some(Err(why)) => Err(why),
                None => Ok(()),
            };
            if let Err(why) = shown {
                log::warn!("A sheet of the host could not be shown: {why}");
            }
        }
        if self.reading_sheet.is_none()
            && self.reading.is_none()
            && let Some(view) = self.new_sheets.pop_first()
            && let Some(content) = self.contents.get(&documents::sheet_name(&view)).cloned()
        {
            let read = content.clone();
            let work = Work::start(session.repaint(), move || documents::to_sheet(&read));
            self.reading_sheet = Some((view, content, work));
        }
    }

    fn has(&self, open: &OpenProject<'_>, view: &str) -> bool {
        open.model
            .workspace
            .content
            .schematic_buffers
            .contains_key(view)
    }

    fn read_results(&mut self, session: &LiveSession, open: &mut OpenProject<'_>) {
        if let Some(read) = self.reading_result.as_ref().and_then(Work::finished) {
            self.reading_result = None;
            match read {
                Some(Ok(run)) => take_run(open, run, &session.host()),
                Some(Err(why)) => {
                    log::warn!("A result of the host could not be read: {why}");
                    open.model.report_warning(
                        "A result was not taken over",
                        "RSpice could not read a result of the host. Install the newest version \
                         on both computers.",
                    );
                }
                None => {}
            }
        }
        if self.reading_result.is_none()
            && let Some(content) = self.results.pop_front()
        {
            self.reading_result = Some(Work::start(session.repaint(), move || {
                let mut run = restore_project_run(documents::to_result(&content)?)?;
                run.store_samples()?;
                Ok(run)
            }));
        }
    }

    fn editing(&self, session: &LiveSession, open: &OpenProject<'_>) -> LiveEditing {
        let unsent = self.unsent(session, open);
        session.with(|state, _| {
            let facts = state.facts.as_ref();
            let Some(Side::Guest(guest)) = &state.side else {
                return LiveEditing::default();
            };
            let host = facts.map_or("The host", |facts| facts.host());
            let mut asked = HashSet::new();
            let mut elsewhere = HashMap::new();
            for entry in guest.documents() {
                let Some(view) = documents::sheet_of(&entry.name) else {
                    continue;
                };
                if guest.asks_to_edit(&entry.name) {
                    asked.insert(view.to_owned());
                } else if let Some(editor) = entry.editor
                    && !guest.edits(&entry.name)
                {
                    let name = facts.and_then(|facts| facts.name(editor.account));
                    elsewhere.insert(view.to_owned(), name.unwrap_or("Somebody").to_owned());
                }
            }
            LiveEditing {
                hosting: false,
                may_edit: guest.role() == rspice_cloud_live::LiveRole::Edits,
                here: (self.mine.iter())
                    .filter(|(_, mine)| !mine.done)
                    .map(|(view, _)| view.clone())
                    .collect(),
                asked,
                elsewhere,
                hosts_results: (guest.documents())
                    .filter_map(|entry| documents::run_of(&entry.name))
                    .map(|run| (run, self.judged.get(&run).copied()))
                    .collect(),
                unsent,
                waits: if !guest.connected() {
                    Some("RSpice is connecting to the live session again.".to_owned())
                } else if !guest.host_connected() {
                    Some(format!(
                        "{host} is not connected. Waiting for them to come back."
                    ))
                } else {
                    None
                },
            }
        })
    }
}

/// The host's results that are not here, and how far the ones are that are on
/// their way.
pub(crate) fn hosts_results(state: &State) -> Vec<HostsResult> {
    let Some(Side::Guest(guest)) = &state.side else {
        return Vec::new();
    };
    guest
        .documents()
        .filter(|entry| entry.kind == DocumentKind::Result && !guest.is_current(&entry.name))
        .map(|entry| HostsResult {
            document: entry.name.clone(),
            title: entry.title.clone(),
            size: entry.version.size,
            arrives: guest.progress(&entry.name),
        })
        .collect()
}

/// Add a run of the host to the runs here, or put it in the place of its
/// earlier state.
fn take_run(open: &mut OpenProject<'_>, mut run: SimulationRun, host: &str) {
    let simulation = &mut open.model.simulation;
    let runs = &simulation.retained.runs;
    if let Some(at) = runs.iter().position(|kept| kept.run_id == run.run_id) {
        run.data.id = runs[at].id;
        simulation.retained.runs[at] = run;
        return;
    }
    if runs.iter().any(|kept| kept.id == run.id) {
        let theirs = run.id;
        run.data.id = simulation.retained.next_run_id + 1;
        let name = format!("Run {} \u{b7} Run {theirs} of {host}", run.id);
        run.rename(&name);
    }
    let name = run.name().to_owned();
    // A new run shows at once, unless an earlier one is being read.
    let newest_shows = simulation.view.active_run_idx.unwrap_or(0) == 0;
    simulation.put_runs_back(vec![run], Vec::new());
    if newest_shows {
        simulation.select_run(0);
    }
    open.workbench
        .prompt(format!("{name} from {host} is in the results."));
}
