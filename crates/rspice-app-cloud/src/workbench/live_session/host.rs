//! The host's project, as the others see it.
//!
//! The project goes out as documents, each when it changed: a sheet soon after
//! the last stroke, everything else when it has settled. A guest's drawing goes
//! into the project as one step that Undo takes back.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use rspice_cloud_live::{Content, Digest, DocumentKind, Host, HostEvent, RunState, Seat, Uuid};

use super::documents::{self, Document, Judged, Sheet};
use super::sheets::{self, Stamp};
use super::{OpenProject, Work};
use crate::product::{ProjectId, RunId};
use crate::services::live_sessions::{LiveSession, Side, State};
use crate::state::write_policy::LiveEditing;
use crate::state::{PreflightRemediation, SheetId, SimulationRun, SimulationRunLifecycle};
use crate::workbench::app_state::Model;
use crate::workbench::lifecycle::project_lifecycle::{self, WorkingStamp};
use rspice_app_services::io::capture_run;
use rspice_design::schematic::owned::Schematic;

/// How long a sheet stays as it is before the others get it.
const SHEET_SETTLES: Duration = Duration::from_millis(150);
/// How long the project stays as it is before the others get it.
const PROJECT_SETTLES: Duration = Duration::from_millis(600);
/// The project goes out at least this often while it never settles.
const PROJECT_LATEST: Duration = Duration::from_secs(5);
/// The session holds the content of a result up to this size. A larger one is
/// made again when somebody fetches it.
const HELD_RESULT: usize = 1 << 20;
/// How often the others hear how far a run is.
const RUN_SHOWN: Duration = Duration::from_millis(250);

/// How a sheet stands with the others.
#[derive(Default)]
struct Shown {
    seen: Stamp,
    since: Duration,
    /// The state that was made into a document last.
    made: Option<Stamp>,
    /// What that document was.
    digest: Option<Digest>,
    /// How the sheet stood once the newest drawing of a guest was put in. The
    /// others have it already.
    installed: Option<Stamp>,
}

/// What of a result shows whether it is another one than before.
#[derive(Clone, PartialEq)]
struct ResultMark {
    lifecycle: SimulationRunLifecycle,
    analyses: usize,
    elapsed: u64,
    label: String,
}

struct Installing {
    view: String,
    by: Seat,
    content: Content,
    onto: Stamp,
    work: Work<Result<Sheet, String>>,
}

struct MadeSheet {
    view: String,
    stamp: Stamp,
    made: Result<Document, String>,
}

struct MadeResult {
    run: RunId,
    title: String,
    made: Result<(Content, Digest), String>,
}

pub(super) struct HostsProject {
    id: ProjectId,
    stamp: Option<(WorkingStamp, Judged)>,
    /// When the project changed first since it was taken, and when last.
    moved: Option<(Duration, Duration)>,
    making: Option<Work<Result<Vec<Document>, String>>>,
    sheets: HashMap<String, Shown>,
    making_sheets: Option<Work<Vec<MadeSheet>>>,
    /// Drawings of guests that wait to be put in, by the key of the sheet.
    drawn: BTreeMap<String, (Seat, Content)>,
    installing: Option<Installing>,
    results: HashMap<RunId, ResultMark>,
    making_result: Option<Work<MadeResult>>,
    /// Results that somebody fetches.
    needed: BTreeSet<String>,
    pub run: Option<RunState>,
    run_shown: Duration,
    /// A run that nothing is known of yet, with the newest run before it.
    begins: Option<Option<RunId>>,
    /// Who waits to be let in, and is known to the host.
    waiting: HashSet<Uuid>,
}

/// The project that was shared is not the one that is open.
pub(super) struct AnotherProject;

fn host(state: &mut State) -> Option<&mut Host> {
    match state.side.as_mut() {
        Some(Side::Host(host)) => Some(host),
        _ => None,
    }
}

impl HostsProject {
    pub fn new(id: ProjectId) -> Self {
        Self {
            id,
            stamp: None,
            moved: None,
            making: None,
            sheets: HashMap::new(),
            making_sheets: None,
            drawn: BTreeMap::new(),
            installing: None,
            results: HashMap::new(),
            making_result: None,
            needed: BTreeSet::new(),
            run: None,
            run_shown: Duration::ZERO,
            begins: None,
            waiting: HashSet::new(),
        }
    }

    pub const fn id(&self) -> ProjectId {
        self.id
    }

    /// The host edits the sheet again. What a guest drew and the host's app
    /// had not put in yet goes back to that guest.
    pub fn take_over(&mut self, session: &LiveSession, view: &str) {
        self.drawn.remove(view);
        self.installing
            .take_if(|installing| installing.view == view);
        session.with(|state, _| {
            if let Some(host) = host(state) {
                host.take_over(&documents::sheet_name(view));
            }
        });
    }

    pub fn pump(
        &mut self,
        session: &LiveSession,
        open: &mut OpenProject<'_>,
    ) -> Result<(), AnotherProject> {
        if !open.platform.project_lifecycle.is_open()
            || open.model.workspace.content.project.id() != self.id
        {
            return Err(AnotherProject);
        }
        let now = session.now();
        self.announce_waiting(session, open);
        self.hear(session, open);
        self.install(session, open);
        self.share_sheets(session, open.model, now);
        self.share_project(session, open, now);
        self.share_results(session, open.model);
        self.show_run(session, open, now);
        session.with(|state, now| {
            let live = editing(state);
            if let Some(host) = host(state) {
                let view = sheets::in_front(open.model).filter(|_| open.shows_design());
                let drawing = open.model.schematic.has_pending_operation();
                let sheet = view.as_deref().map(documents::sheet_name);
                host.hold(sheet.as_deref().filter(|_| drawing));
                host.be_at(open.activity(sheet.as_deref()), now);
                let (pointer, screen) = open.place(sheet.as_deref());
                host.place(pointer, screen, now);
            }
            open.model.set_live_editing(live);
        });
        Ok(())
    }

    /// Tell the host once of everybody who asks to be let in.
    fn announce_waiting(&mut self, session: &LiveSession, open: &mut OpenProject<'_>) {
        let mut waiting = HashSet::new();
        if let Some(facts) = &session.state().facts {
            for person in facts.people.iter().filter(|person| person.waits) {
                if !self.waiting.contains(&person.account) {
                    open.workbench.prompt(format!(
                        "{} wants to join. Answer in the live session panel.",
                        person.name
                    ));
                }
                waiting.insert(person.account);
            }
        }
        self.waiting = waiting;
    }

    fn hear(&mut self, session: &LiveSession, open: &mut OpenProject<'_>) {
        let events: Vec<HostEvent> = session.with(|state, _| {
            host(state).map_or_else(Vec::new, |host| {
                std::iter::from_fn(|| host.next_event()).collect()
            })
        });
        for event in events {
            match event {
                HostEvent::Drawn {
                    document,
                    content,
                    by,
                } => {
                    if let Some(view) = documents::sheet_of(&document) {
                        self.drawn.insert(view.to_owned(), (by, content));
                    }
                }
                HostEvent::Needed { document } => {
                    self.needed.insert(document);
                }
                HostEvent::RunAsked { by } => {
                    let name = session.name(by.account);
                    open.workbench.prompt(format!(
                        "{name} asks you to run the simulation. Answer in the live session panel."
                    ));
                }
                HostEvent::EditorChanged { .. } | HostEvent::PeopleChanged => {}
            }
        }
    }

    /// Put what guests drew into the project, one sheet after the other.
    fn install(&mut self, session: &LiveSession, open: &mut OpenProject<'_>) {
        if let Some(read) = (self.installing.as_ref()).and_then(|doing| doing.work.finished())
            && let Some(Installing {
                view,
                by,
                content,
                onto,
                ..
            }) = self.installing.take()
        {
            let name = session.name(by.account);
            // A sheet that moved in the meantime takes the drawing anew.
            let still = sheets::settled(open.model, &view)
                .is_some_and(|drawing| sheets::stamp(open.model, &view, drawing) == onto);
            let put = match read {
                Some(Ok(_)) if !still => {
                    self.drawn.entry(view).or_insert((by, content));
                    return;
                }
                Some(Ok(sheet)) => {
                    let step = format!("changes by {name}");
                    sheets::show(open.model, &view, &sheet, Some(&step))
                }
                Some(Err(why)) => Err(why),
                None => Err("the drawing was not read".to_owned()),
            };
            let document = documents::sheet_name(&view);
            let put_in = sheets::settled(open.model, &view)
                .map(|drawing| sheets::stamp(open.model, &view, drawing));
            session.with(|state, _| {
                let Some(host) = host(state) else {
                    return;
                };
                let edits = host
                    .document(&document)
                    .is_some_and(|entry| entry.editor == Some(by));
                if put.is_ok() {
                    // Once the guest has gone, their last drawing goes to the
                    // others like the host's own.
                    self.sheets.entry(view).or_default().installed = put_in.filter(|_| edits);
                    host.accept(&document);
                } else {
                    host.refuse(&document);
                }
            });
            if let Err(why) = put {
                log::warn!("A drawing of a guest could not be put in: {why}");
                open.model.report_warning(
                    "Changes not taken over",
                    format!(
                        "RSpice could not read what {name} drew last. {name} has it on their \
                         clipboard."
                    ),
                );
            }
        }
        if self.installing.is_none()
            && let Some(view) = self.drawn.keys().next().cloned()
        {
            let Some(drawing) = sheets::settled(open.model, &view) else {
                return;
            };
            let onto = sheets::stamp(open.model, &view, drawing);
            let mine = drawing.clone();
            if let Some((by, content)) = self.drawn.remove(&view) {
                let drawn = content.clone();
                let work = Work::start(session.repaint(), move || {
                    documents::to_my_sheet(&drawn, &mine)
                });
                self.installing = Some(Installing {
                    view,
                    by,
                    content,
                    onto,
                    work,
                });
            }
        }
    }

    fn share_sheets(&mut self, session: &LiveSession, model: &Model, now: Duration) {
        if let Some(made) = self.making_sheets.as_ref().and_then(Work::finished) {
            self.making_sheets = None;
            session.with(|state, _| {
                let Some(host) = host(state) else {
                    return;
                };
                for MadeSheet { view, stamp, made } in made.unwrap_or_default() {
                    let shown = self.sheets.entry(view).or_default();
                    shown.made = Some(stamp);
                    let sheet = match made {
                        Ok(sheet) => sheet,
                        Err(why) => {
                            log::warn!("A sheet could not be shared: {why}");
                            continue;
                        }
                    };
                    let digest = Digest::of(&sheet.content);
                    // Stamps only grow, so this also leaves out a drawing that
                    // was put in before the newest one.
                    let of_a_guest = shown.installed.is_some_and(|put_in| stamp <= put_in);
                    if shown.digest.replace(digest) != Some(digest) && !of_a_guest {
                        host.share(&sheet.name, sheet.kind, &sheet.title, sheet.content);
                    }
                }
            });
        }
        let keys = &model.workspace.content.schematic_buffers;
        self.sheets.retain(|view, _| keys.contains_key(view));
        let mut changed: Vec<(String, Stamp, Schematic, BTreeMap<u64, SheetId>)> = Vec::new();
        for view in keys.keys() {
            let Some(drawing) = sheets::settled(model, view) else {
                continue;
            };
            let stamp = sheets::stamp(model, view, drawing);
            let shown = self.sheets.entry(view.to_owned()).or_default();
            if shown.seen != stamp {
                shown.seen = stamp;
                shown.since = now;
            }
            let settled = shown.made.is_none() || now >= shown.since + SHEET_SETTLES;
            if self.making_sheets.is_none() && settled && shown.made != Some(stamp) {
                let pages = sheets::pages(model, view);
                changed.push((view.to_owned(), stamp, drawing.clone(), pages));
            }
        }
        if !changed.is_empty() {
            self.making_sheets = Some(Work::start(session.repaint(), move || {
                changed
                    .into_iter()
                    .map(|(view, stamp, drawing, pages)| MadeSheet {
                        made: documents::from_sheet(&view, &drawing, &pages),
                        view,
                        stamp,
                    })
                    .collect()
            }));
        }
    }

    fn share_project(&mut self, session: &LiveSession, open: &OpenProject<'_>, now: Duration) {
        if let Some(made) = self.making.as_ref().and_then(Work::finished) {
            self.making = None;
            match made {
                Some(Ok(documents)) => self.replace_documents(session, documents),
                Some(Err(why)) => log::warn!("The project could not be shared: {why}"),
                None => {}
            }
        }
        let judged = open.model.simulation.retained.kept_setups.judgements();
        let stamp = (project_lifecycle::working_stamp(open), judged.clone());
        if self.stamp.as_ref() != Some(&stamp) {
            let first = self.stamp.replace(stamp).is_none();
            let since = self.moved.map_or(now, |(since, _)| since);
            // The first state goes out at once.
            self.moved = Some((since, if first { Duration::ZERO } else { now }));
        }
        let due = self.moved.is_some_and(|(since, last)| {
            now >= last + PROJECT_SETTLES || now >= since + PROJECT_LATEST
        });
        if due && self.making.is_none() && !open.model.schematic.has_pending_operation() {
            self.moved = None;
            match project_lifecycle::snapshot_with_run_headers(open) {
                Ok(project) => {
                    let judged = judged.clone();
                    self.making = Some(Work::start(session.repaint(), move || {
                        documents::from_project(project, judged)
                    }));
                }
                Err(error) => log::warn!("The project could not be shared: {error}"),
            }
        }
    }

    fn replace_documents(&self, session: &LiveSession, documents: Vec<Document>) {
        session.with(|state, _| {
            let Some(host) = host(state) else {
                return;
            };
            let mut named: BTreeSet<String> = self
                .sheets
                .keys()
                .map(|view| documents::sheet_name(view))
                .collect();
            for document in documents {
                host.share(
                    &document.name,
                    document.kind,
                    &document.title,
                    document.content,
                );
                named.insert(document.name);
            }
            let gone: Vec<String> = host
                .documents()
                .filter(|entry| entry.kind != DocumentKind::Result && !named.contains(&entry.name))
                .map(|entry| entry.name.clone())
                .collect();
            for name in gone {
                host.remove(&name);
            }
        });
    }

    fn share_results(&mut self, session: &LiveSession, model: &Model) {
        if let Some(made) = self.making_result.as_ref().and_then(Work::finished) {
            self.making_result = None;
            if let Some(MadeResult { run, title, made }) = made {
                match made {
                    Ok((content, digest)) => {
                        self.share_result(session, run, &title, content, digest)
                    }
                    Err(why) => log::warn!("{title} could not be shared: {why}"),
                }
            }
        }
        let runs = &model.simulation.retained.runs;
        self.results.retain(|id, _| {
            let kept = runs.iter().any(|run| run.run_id == *id);
            if !kept {
                session.with(|state, _| {
                    if let Some(host) = host(state) {
                        host.remove(&documents::result_name(id));
                    }
                });
            }
            kept
        });
        if self.making_result.is_some() {
            return;
        }
        // The newest first: that is the one people wait for.
        let next = runs.iter().find(|run| {
            let ended =
                run.lifecycle.is_terminal() || run.lifecycle == SimulationRunLifecycle::Imported;
            let new = self.results.get(&run.run_id) != Some(&mark(run));
            ended
                && !run.analyses.is_empty()
                && (new || self.needed.contains(&documents::result_name(&run.run_id)))
        });
        if let Some(run) = next {
            self.results.insert(run.run_id, mark(run));
            let run = run.clone();
            self.making_result = Some(Work::start(session.repaint(), move || MadeResult {
                run: run.run_id,
                title: run.name().to_owned(),
                made: documents::from_result(capture_run(&run)).map(|content| {
                    let digest = Digest::of(&content);
                    (content, digest)
                }),
            }));
        }
    }

    fn share_result(
        &mut self,
        session: &LiveSession,
        run: RunId,
        title: &str,
        content: Content,
        digest: Digest,
    ) {
        let name = documents::result_name(&run);
        let needed = self.needed.remove(&name);
        session.with(|state, now| {
            let Some(host) = host(state) else {
                return;
            };
            if content.len() <= HELD_RESULT {
                host.share(&name, DocumentKind::Result, title, content);
                return;
            }
            let size = content.len() as u64;
            host.share_large(&name, DocumentKind::Result, title, digest, size);
            if needed {
                host.provide(&name, content, now);
            }
        });
    }

    /// A run was asked for, and the app is about to check the project.
    pub fn run_begins(&mut self, model: &Model) {
        self.begins.get_or_insert_with(|| newest(model));
    }

    fn show_run(&mut self, session: &LiveSession, open: &OpenProject<'_>, now: Duration) {
        let (model, preflight) = (&*open.model, open.preflight);
        let execution = &model.simulation.execution;
        let held = preflight.holds_run();
        let checked = preflight.run_and_queue_requested
            || preflight.run_awaits_check()
            || execution.trigger_simulation;
        let state = if execution.has_active_execution() {
            self.begins = None;
            let runs = matches!(self.run, Some(RunState::Running { .. }));
            if runs && now < self.run_shown + RUN_SHOWN {
                return;
            }
            let doing = execution.phase.as_ref().unwrap_or(&execution.status);
            let doing = rspice_project::without_folders(doing);
            RunState::Running {
                fraction: (execution.progress.clamp(0.0, 1.0) * 100.0).round() / 100.0,
                doing: match model.simulation.retained.runs.first() {
                    Some(run) => format!("Run {} \u{b7} {doing}", run.id),
                    None => doing.into_owned(),
                },
            }
        } else if held || checked {
            self.run_begins(model);
            if held {
                RunState::Held
            } else {
                RunState::Checking
            }
        } else if let Some(before) = self.begins.take() {
            if newest(model) == before {
                RunState::NotStarted {
                    reason: refusal(open),
                }
            } else {
                ended(model)
            }
        } else if matches!(self.run, Some(RunState::Running { .. })) {
            ended(model)
        } else {
            return;
        };
        if self.run.as_ref() != Some(&state) {
            self.run = Some(state.clone());
            self.run_shown = now;
            session.with(|live, _| {
                if let Some(host) = host(live) {
                    host.show_run(state);
                }
            });
        }
    }
}

fn mark(run: &SimulationRun) -> ResultMark {
    ResultMark {
        lifecycle: run.lifecycle,
        analyses: run.analyses.len(),
        elapsed: run.elapsed_time.to_bits(),
        label: run.label.clone(),
    }
}

fn newest(model: &Model) -> Option<RunId> {
    model.simulation.retained.runs.first().map(|run| run.run_id)
}

/// Why the check let no run start.
fn refusal(open: &OpenProject<'_>) -> Option<String> {
    let blockers = &open.preflight.report.as_ref()?.blockers;
    let first = blockers.first()?;
    let mut more = blockers.len() - 1;
    // One blocker stands for everything that is wrong with the drawing.
    let root = open.model.workspace.content.simulation_root_reference();
    let drawing = (open.model.design_checks.receipt(&root))
        .filter(|_| first.remediation == PreflightRemediation::DesignRuleErrors)
        .map(|check| check.result.errors())
        .unwrap_or_default();
    more += drawing.len().saturating_sub(1);
    let reason = (drawing.first()).map_or(&first.observed, |error| &error.message);
    let reason = rspice_project::without_folders(reason);
    let reason = reason.trim_end_matches('.');
    Some(match more {
        0 => format!("{reason}."),
        1 => format!("{reason}. There is one more problem."),
        _ => format!("{reason}. There are {more} more problems."),
    })
}

/// How the run that has just ended did.
fn ended(model: &Model) -> RunState {
    let runs = &model.simulation.retained.runs;
    let run = (model.simulation.execution.ended.as_ref())
        .and_then(|ended| runs.iter().find(|run| run.id == ended.run))
        .or_else(|| runs.first());
    let Some(run) = run else {
        return RunState::Stopped;
    };
    let failed = run
        .analyses
        .iter()
        .find_map(|analysis| analysis.error_message.as_deref());
    match run.lifecycle {
        SimulationRunLifecycle::Aborted => RunState::Stopped,
        SimulationRunLifecycle::Completed if failed.is_none() => RunState::Finished,
        _ => RunState::Failed {
            reason: failed.map_or_else(
                || "The simulator gave no reason.".to_owned(),
                |reason| rspice_project::without_folders(reason).into_owned(),
            ),
        },
    }
}

/// Who edits what, for the sheets in the host's window.
fn editing(state: &State) -> LiveEditing {
    let Some(Side::Host(host)) = &state.side else {
        return LiveEditing::default();
    };
    let elsewhere = host
        .documents()
        .filter_map(|entry| {
            let editor = entry.editor?;
            let view = documents::sheet_of(&entry.name)?;
            let name = state
                .facts
                .as_ref()
                .and_then(|facts| facts.name(editor.account));
            Some((view.to_owned(), name.unwrap_or("A guest").to_owned()))
        })
        .collect();
    LiveEditing {
        hosting: true,
        may_edit: true,
        elsewhere,
        waits: (!host.connected()).then(|| {
            "RSpice is connecting to the live session again. The others do not see what you do \
             until then."
                .to_owned()
        }),
        ..LiveEditing::default()
    }
}
