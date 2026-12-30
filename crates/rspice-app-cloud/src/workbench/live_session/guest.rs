//! A guest's copy of the host's project, for as long as the session lasts.
//!
//! It follows the host. What the guest draws on a sheet shows at once and goes
//! to the host, whose project it is.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::Duration;

use rspice_cloud_live::{Content, DocumentKind, Guest, GuestEvent, LiveRole, RunState};
use rspice_design::schematic::change::Drawing;
use rspice_design::schematic::clipboard::ClipboardData;

use super::documents::{self, Judged};
use super::guests_sheet::{GuestsSheet, Heard, Lost};
use super::holding::Held;
use super::sheets::{self, Ids};
use super::{OpenProject, Step, Work};
use crate::io::ProjectSnapshot;
use crate::product::ProjectId;
use crate::services::live_sessions::{LiveSession, Side, State};
use crate::state::SimulationRun;
use crate::state::write_policy::{LiveEditing, OpenedReadOnly};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::HostsResult;
use rspice_app_services::io::restore_project_run;
use rspice_app_state::diagnostics::{LogSeverity, LogSource};

/// Several documents often change together. The project is read again once no
/// more arrive for this long.
const SETTLES: Duration = Duration::from_millis(250);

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

/// The host's project as it was read.
struct ReadProject {
    project: ProjectSnapshot,
    judged: Judged,
    /// The sheets that are new here, as the host told them.
    sheets: HashMap<String, Drawing>,
}

pub(crate) struct GuestsProject {
    shown: Shown,
    /// All of the host's project but its results, and but the sheets that are
    /// open here.
    contents: BTreeMap<String, Content>,
    sheets: BTreeMap<String, GuestsSheet>,
    /// When the project last changed in something other than what is on the
    /// sheets that are open here.
    changed: Option<Duration>,
    reading: Option<Work<Result<Option<ReadProject>, String>>>,
    /// The new sheets of the project that the application is opening.
    opening: HashMap<String, Drawing>,
    judged: Judged,
    ids: Ids,
    results: VecDeque<Content>,
    reading_result: Option<Work<Result<SimulationRun, String>>>,
    /// How the host's run stands, or how the last one ended.
    pub run: Option<RunState>,
    /// What that run is called, once it is under way: "Run 42".
    pub run_name: Option<String>,
    /// The Console line that says why it did not finish.
    pub run_line: Option<u64>,
    /// The guest asked the host to run, and has no answer yet.
    pub asked_to_run: bool,
    /// Why the host's project cannot be shown.
    pub problem: Option<String>,
}

pub(super) fn guest(state: &mut State) -> Option<&mut Guest> {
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
            sheets: BTreeMap::new(),
            changed: None,
            reading: None,
            opening: HashMap::new(),
            judged: Judged::new(),
            ids: Ids::default(),
            results: VecDeque::new(),
            reading_result: None,
            run: None,
            run_name: None,
            run_line: None,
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
                for (view, told) in std::mem::take(&mut self.opening) {
                    // The host may have removed it since.
                    if let Some(sheet) = self.sheets.get_mut(&view) {
                        self.contents.remove(&documents::sheet_name(&view));
                        sheet.open(told);
                    }
                }
            }
            (None, Shown::Opening) => {
                self.shown = Shown::No;
                self.problem = Some("The project could not be opened here.".to_owned());
            }
            (None, _) => {}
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

    pub fn pump(
        &mut self,
        session: &LiveSession,
        open: &mut OpenProject<'_>,
        held: Held,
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
            self.meet_sheets(session, open, steps);
        }
        self.read_project(session, open, steps, now);
        if self.is_open() {
            self.read_results(session, open);
        }
        let is_open = self.is_open();
        let removed: HashSet<String> = (open.model.workspace.content.schematic_buffers.keys())
            .filter(|view| is_open && !self.sheets.get(*view).is_some_and(GuestsSheet::is_open))
            .cloned()
            .collect();
        session.with(|state, now| {
            let mut live = LiveEditing::default();
            if is_open {
                live.held = held;
                live.removed = removed;
                live.unsent = self.sheets.values().any(GuestsSheet::is_unsent);
                self.say_how_it_stands(state, &mut live);
            }
            open.model.set_live_editing(live);
            let Some(guest) = guest(state) else {
                return;
            };
            if is_open && let Some(ids) = guest.ids() {
                self.ids.give(open.model, ids);
            }
            let view = sheets::in_front(open.model)
                .filter(|_| is_open && open.shows_design())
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
                GuestEvent::Content {
                    document,
                    content,
                    taken,
                } => {
                    if documents::run_of(&document).is_some() {
                        self.results.push_back(content);
                    } else if let Some(view) = documents::sheet_of(&document) {
                        let sheet = self.sheets.entry(view.to_owned()).or_default();
                        sheet.hear(Heard::Whole { content, taken });
                        if !sheet.is_open() {
                            self.changed = Some(now);
                        }
                    } else {
                        self.contents.insert(document, content);
                        self.changed = Some(now);
                    }
                }
                GuestEvent::Changed {
                    document,
                    content,
                    by,
                    taken,
                } => {
                    let by = by.map_or_else(|| session.host(), |by| session.name(by.account));
                    self.hear_of_sheet(&document, Heard::Change { content, by, taken });
                }
                GuestEvent::Refused { document, refusal } => {
                    self.hear_of_sheet(&document, Heard::Refused(refusal));
                }
                GuestEvent::Removed { document } => {
                    self.contents.remove(&document);
                    if let Some(view) = documents::sheet_of(&document) {
                        self.lose_sheet(session, open, steps, view);
                    }
                }
                GuestEvent::Run(state) => {
                    let host = session.host();
                    // Somebody who joins hears of the last run too, and it is
                    // no news.
                    let news = self.run.as_ref().is_some_and(|run| !run.is_over());
                    let why = match &state {
                        RunState::Failed { reason } => Some((
                            "The run failed",
                            format!("The run on {host}\u{2019}s computer failed: {reason}"),
                        )),
                        RunState::NotStarted { reason } => {
                            let why = reason.clone().unwrap_or_else(|| {
                                format!("RSpice on {host}\u{2019}s computer did not start it.")
                            });
                            Some(("The run did not start", why))
                        }
                        _ => None,
                    };
                    self.asked_to_run = false;
                    self.run_stands(state);
                    self.run_line = why.map(|(title, why)| say_why(open.model, title, why, news));
                }
                GuestEvent::RunAnswered { yes } => {
                    self.asked_to_run = false;
                    if yes {
                        self.run_stands(RunState::Checking);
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

    /// The host's run stands so now.
    fn run_stands(&mut self, state: RunState) {
        match &state {
            RunState::Running { doing, .. } => {
                let name = doing.split(" \u{b7} ").next();
                self.run_name = (name.filter(|name| name.starts_with("Run "))).map(str::to_owned);
            }
            state if !state.is_over() => self.run_name = None,
            _ => {}
        }
        self.run_line = None;
        self.run = Some(state);
    }

    fn hear_of_sheet(&mut self, document: &str, heard: Heard) {
        let view = documents::sheet_of(document);
        if let Some(sheet) = view.and_then(|view| self.sheets.get_mut(view)) {
            sheet.hear(heard);
        }
    }

    /// Bring together what the guest drew on the sheets and what the host
    /// told of them.
    fn meet_sheets(
        &mut self,
        session: &LiveSession,
        open: &mut OpenProject<'_>,
        steps: &mut VecDeque<Step>,
    ) {
        let may_edit = session
            .with(|state, _| guest(state).is_some_and(|guest| guest.role() == LiveRole::Edits));
        for (view, sheet) in &mut self.sheets {
            if let Some(lost) = sheet.meet(session, open, view, may_edit) {
                say_what_is_lost(session, open, steps, lost);
            }
        }
    }

    /// The host removed the sheet under the key `view`. What the guest drew
    /// on it and the host does not have goes to the clipboard.
    fn lose_sheet(
        &mut self,
        session: &LiveSession,
        open: &mut OpenProject<'_>,
        steps: &mut VecDeque<Step>,
        view: &str,
    ) {
        let Some(mut sheet) = self.sheets.remove(view) else {
            return;
        };
        if !sheet.is_open() {
            return;
        }
        if sheets::in_front(open.model).as_deref() == Some(view) {
            open.model.schematic.cancel_operation();
        }
        sheet.draw(open.model, view);
        let undelivered = sheet.give_up();
        let shown = sheets::in_front(open.model).as_deref() == Some(view);
        if shown || !undelivered.is_empty() {
            let lost = Lost {
                why: format!(
                    "{} removed the sheet {}.",
                    session.host(),
                    documents::sheet_title(view)
                ),
                circuit: sheets::circuit(&undelivered),
            };
            say_what_is_lost(session, open, steps, lost);
        }
    }

    /// The session is over. What the host does not have, as a circuit.
    pub fn leftover(&mut self, open: &OpenProject<'_>) -> Option<Box<ClipboardData>> {
        if !self.is_open() {
            return None;
        }
        let mut undelivered = Vec::new();
        for (view, sheet) in &mut self.sheets {
            sheet.draw(open.model, view);
            undelivered.extend(sheet.give_up());
        }
        sheets::circuit(&undelivered).map(Box::new)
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
        if let Some(read) = self.reading.as_ref().and_then(Work::finished) {
            self.reading = None;
            match read {
                Some(Ok(Some(read))) => {
                    self.judged = read.judged;
                    self.opening = read.sheets;
                    let project = Box::new(read.project);
                    let access = OpenedReadOnly::LiveSession {
                        host: session.host(),
                        may_keep_copy: session.guests_keep_copy(),
                    };
                    if self.is_open() {
                        let keep = (self.sheets.iter())
                            .filter_map(|(view, sheet)| {
                                let pages = sheets::pages(open.model, view, sheet.shown()?.pages);
                                Some((view.clone(), pages))
                            })
                            .collect();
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
            let mut here = HashMap::new();
            for (view, sheet) in &mut self.sheets {
                if let Some(told) = sheet.told() {
                    here.insert(view.clone(), told);
                } else if let Some(content) = sheet.take_whole() {
                    self.contents.insert(documents::sheet_name(view), content);
                }
            }
            let contents = self.contents.clone();
            self.reading = Some(Work::start(session.repaint(), move || {
                read_project(&contents, here)
            }));
        }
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

    fn say_how_it_stands(&self, state: &State, live: &mut LiveEditing) {
        let Some(Side::Guest(guest)) = &state.side else {
            return;
        };
        live.may_edit = guest.role() == LiveRole::Edits;
        live.hosts_results = (guest.documents())
            .filter_map(|entry| documents::run_of(&entry.name))
            .map(|run| (run, self.judged.get(&run).copied()))
            .collect();
    }
}

fn read_project(
    contents: &BTreeMap<String, Content>,
    here: HashMap<String, Drawing>,
) -> Result<Option<ReadProject>, String> {
    let mut sheets = HashMap::new();
    for (name, content) in contents {
        if let Some(view) = documents::sheet_of(name) {
            let told = documents::to_sheet(content)?.into_drawing();
            sheets.insert(view.to_owned(), told);
        }
    }
    let read = documents::to_project(contents, here)?;
    Ok(read.map(|(project, judged)| {
        // A sheet can arrive before the project that has it.
        let there = &project.file.workspace.schematic_buffers;
        sheets.retain(|view, _| there.contains_key(view));
        ReadProject {
            project,
            judged,
            sheets,
        }
    }))
}

/// Say why the host does not have what the guest drew, and put on the
/// clipboard what they would have to draw again.
fn say_what_is_lost(
    session: &LiveSession,
    open: &mut OpenProject<'_>,
    steps: &mut VecDeque<Step>,
    Lost { why, circuit }: Lost,
) {
    let Some(circuit) = circuit else {
        open.workbench.prompt_warning(why);
        return;
    };
    steps.push_back(Step::ToClipboard(Box::new(circuit)));
    open.model.report_warning(
        "Your changes are on the clipboard",
        format!(
            "{why} What you drew last did not reach {}. It is on the clipboard as a circuit, so \
             that you can paste it.",
            session.host()
        ),
    );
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

/// Say in the Console why the host's run did not finish, and in a notice too
/// when it is `news`. The line it is said on.
fn say_why(model: &mut Model, title: &str, why: String, news: bool) -> u64 {
    if news {
        model.report_warning(title, why);
        return model.log_buffer.revision() - 1;
    }
    let line = format!("{title}: {why}");
    model.record(LogSeverity::Warning, LogSource::Studio, line)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_that_failed_goes_by_its_own_name() {
        let mut project = GuestsProject::new();
        project.run_stands(RunState::Running {
            fraction: 0.5,
            doing: "Run 42 \u{b7} Transient".to_owned(),
        });
        let reason = "No operating point".to_owned();
        project.run_stands(RunState::Failed { reason });
        assert_eq!(project.run_name.as_deref(), Some("Run 42"));
        project.run_stands(RunState::Checking);
        assert_eq!(project.run_name, None, "another run");
    }
}
