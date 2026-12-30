//! The host's project, as the others see it.
//!
//! The project goes out as documents. A sheet goes out as a whole once, and
//! then change by change: the host's own after each step, and what guests drew
//! once it is in. What comes first has the object. Everything else goes out as
//! a whole when it has changed and settled.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::time::Duration;

use rspice_cloud_live::{
    Content, Digest, DocumentKind, Host, HostEvent, Refusal, RunState, Seat, Uuid,
};
use rspice_design::schematic::change::{Drawing, DrawingView};
use rspice_design::schematic::together::HostedDrawing;

use super::documents::{self, Document, Judged};
use super::holding::Held;
use super::sheets::{self, Ids, Stamp};
use super::{OpenProject, Work};
use crate::product::{ProjectId, RunId};
use crate::services::live_sessions::{LiveSession, Side, State};
use crate::state::write_policy::LiveEditing;
use crate::state::{PreflightRemediation, SimulationRun, SimulationRunLifecycle};
use crate::workbench::app_state::Model;
use crate::workbench::lifecycle::project_lifecycle::{self, WorkingStamp};
use rspice_app_services::io::capture_run;

/// How long the project stays as it is before the others get it.
const PROJECT_SETTLES: Duration = Duration::from_millis(600);
/// The project goes out at least this often while it never settles.
const PROJECT_LATEST: Duration = Duration::from_secs(5);
/// The session holds the content of a result up to this size. A larger one is
/// made again when somebody fetches it.
const HELD_RESULT: usize = 1 << 20;
/// How often the others hear how far a run is.
const RUN_SHOWN: Duration = Duration::from_millis(250);

/// A sheet, and how the others have it.
#[derive(Default)]
struct SharedSheet {
    /// The drawing as the others were told of it. `None` until the sheet is
    /// packed for the first time.
    drawing: Option<HostedDrawing>,
    /// The others can get it.
    shared: bool,
    /// The state of the drawing that `drawing` is.
    seen: Option<Stamp>,
    /// What guests did to it and have no answer to, oldest first.
    drawn: VecDeque<(Seat, Content)>,
}

/// What of a result shows whether it is another one than before.
#[derive(Clone, PartialEq)]
struct ResultMark {
    lifecycle: SimulationRunLifecycle,
    analyses: usize,
    elapsed: u64,
    label: String,
}

/// Sheets that are being packed as a whole. Nothing goes out about them, and
/// nothing goes into them, until that is done.
struct Packing {
    views: HashSet<String>,
    work: Work<Vec<(String, Result<Document, String>)>>,
}

struct MadeResult {
    run: RunId,
    title: String,
    made: Result<(Content, Digest), String>,
}

/// The project as it goes out, or why it cannot.
type MadeProject = Result<(Digest, Vec<Document>), String>;

pub(super) struct HostsProject {
    id: ProjectId,
    stamp: Option<(WorkingStamp, Judged)>,
    /// When the project changed first since it was taken, and when last.
    moved: Option<(Duration, Duration)>,
    making: Option<Work<MadeProject>>,
    /// What the project was, when it was shared last, without what goes with
    /// its sheets.
    shared: Option<Digest>,
    sheets: HashMap<String, SharedSheet>,
    packing: Option<Packing>,
    ids: Ids,
    results: HashMap<RunId, ResultMark>,
    making_result: Option<Work<MadeResult>>,
    /// Sheets and results that somebody fetches as a whole.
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
            shared: None,
            sheets: HashMap::new(),
            packing: None,
            ids: Ids::default(),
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

    pub fn pump(
        &mut self,
        session: &LiveSession,
        open: &mut OpenProject<'_>,
        held: Held,
    ) -> Result<(), AnotherProject> {
        if !open.platform.project_lifecycle.is_open()
            || open.model.workspace.content.project.id() != self.id
        {
            return Err(AnotherProject);
        }
        let now = session.now();
        self.announce_waiting(session, open);
        self.hear(session, open);
        self.share_sheets(session, open.model);
        self.share_project(session, open, now);
        self.share_results(session, open.model);
        self.show_run(session, open, now);
        session.with(|state, now| {
            if let Some(host) = host(state) {
                let view = sheets::in_front(open.model).filter(|_| open.shows_design());
                let sheet = view.as_deref().map(documents::sheet_name);
                host.be_at(open.activity(sheet.as_deref()), now);
                let (pointer, screen) = open.place(sheet.as_deref());
                host.place(pointer, screen, now);
                self.ids.give(open.model, host.ids());
                open.model.set_live_editing(LiveEditing {
                    hosting: true,
                    may_edit: true,
                    held,
                    ..LiveEditing::default()
                });
            }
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
                    let sheet =
                        documents::sheet_of(&document).and_then(|view| self.sheets.get_mut(view));
                    if let Some(sheet) = sheet {
                        sheet.drawn.push_back((by, content));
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
                HostEvent::PeopleChanged => {}
            }
        }
    }

    /// Bring every sheet and what the others have of it together.
    fn share_sheets(&mut self, session: &LiveSession, model: &mut Model) {
        if let Some(packed) = (self.packing.as_ref()).and_then(|packing| packing.work.finished()) {
            self.packing = None;
            self.hand_out(session, packed.unwrap_or_default());
        }
        let there = &model.workspace.content.schematic_buffers;
        let gone: Vec<String> = (self.sheets.keys())
            .filter(|view| !there.contains_key(*view))
            .cloned()
            .collect();
        for view in gone {
            self.sheets.remove(&view);
            session.with(|state, _| {
                if let Some(host) = host(state) {
                    host.remove(&documents::sheet_name(&view));
                }
            });
        }
        let views: Vec<String> = there.keys().cloned().collect();
        let mut pack = Vec::new();
        for view in views {
            let is_packed =
                (self.packing.as_ref()).is_some_and(|doing| doing.views.contains(&view));
            if is_packed || sheets::settled(model, &view).is_none() {
                continue;
            }
            let sheet = self.sheets.entry(view.clone()).or_default();
            if sheet.shared {
                sheet.tell(session, model, &view, None);
                while let Some((by, content)) = sheet.drawn.pop_front() {
                    sheet.decide(session, model, &view, by, &content);
                }
            }
            let name = documents::sheet_name(&view);
            let whole = if sheet.shared {
                self.needed.contains(&name)
            } else {
                sheet.is_new(model, &view)
            };
            if whole
                && self.packing.is_none()
                && let Some(now) = drawing(model, &view)
            {
                self.needed.remove(&name);
                sheet.drawing = Some(HostedDrawing::new(now.clone()));
                sheet.seen = stamp(model, &view);
                pack.push((view, now));
            }
        }
        if !pack.is_empty() {
            self.packing = Some(Packing {
                views: pack.iter().map(|(view, _)| view.clone()).collect(),
                work: Work::start(session.repaint(), move || {
                    (pack.into_iter())
                        .map(|(view, drawing)| {
                            let document = documents::from_sheet(&view, &drawing);
                            (view, document)
                        })
                        .collect()
                }),
            });
        }
    }

    /// Give the others the sheets that were packed as a whole.
    fn hand_out(&mut self, session: &LiveSession, packed: Vec<(String, Result<Document, String>)>) {
        session.with(|state, now| {
            let Some(host) = host(state) else {
                return;
            };
            for (view, document) in packed {
                let Some(sheet) = self.sheets.get_mut(&view) else {
                    continue;
                };
                match document {
                    Ok(document) if sheet.shared => {
                        host.provide(&document.name, document.content, now);
                    }
                    Ok(document) => {
                        host.share(
                            &document.name,
                            document.kind,
                            &document.title,
                            document.content,
                        );
                        sheet.shared = true;
                    }
                    Err(why) => log::warn!("A sheet could not be shared: {why}"),
                }
            }
        });
    }

    fn share_project(&mut self, session: &LiveSession, open: &OpenProject<'_>, now: Duration) {
        if let Some(made) = self.making.as_ref().and_then(Work::finished) {
            self.making = None;
            match made {
                Some(Ok((digest, documents))) => {
                    // Everybody would read the project again for it, so it
                    // goes out only when it says something new.
                    let says_more = self.shared.replace(digest) != Some(digest);
                    if says_more {
                        self.replace_documents(session, documents);
                    }
                }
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
            self.making_result = Some(Work::waiting(session.repaint(), move || async move {
                let made = documents::from_result(capture_run(&run)).await;
                MadeResult {
                    run: run.run_id,
                    title: run.name().to_owned(),
                    made: made.map(|content| {
                        let digest = Digest::of(&content);
                        (content, digest)
                    }),
                }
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

fn stamp(model: &Model, view: &str) -> Option<Stamp> {
    let drawing = model.drawing_under(view)?;
    Some(sheets::stamp(model, view, drawing))
}

fn drawing(model: &Model, view: &str) -> Option<Drawing> {
    Some(Drawing {
        document: model.drawing_under(view)?.document().clone(),
        pages: model.pages_of(view),
    })
}

impl SharedSheet {
    /// Whether the drawing changed since it could not be shared.
    fn is_new(&self, model: &Model, view: &str) -> bool {
        self.seen != stamp(model, view)
    }

    /// Tell the others what changed since they were told last. With `by` that
    /// is the answer to a guest, who gets one in any case.
    fn tell(&mut self, session: &LiveSession, model: &Model, view: &str, by: Option<Seat>) {
        let stamp = stamp(model, view);
        if by.is_none() && self.seen == stamp {
            return;
        }
        self.seen = stamp;
        let (Some(hosted), Some(drawing)) = (&mut self.drawing, model.drawing_under(view)) else {
            return;
        };
        let pages = model.pages_of(view);
        let change = hosted.tell(DrawingView {
            document: drawing.document(),
            pages: &pages,
        });
        let change = change.unwrap_or_default();
        let shared = rspice_project::change_for_another_person(&change)
            .map_err(|error| error.to_string())
            .and_then(|change| {
                let says_something = by.is_some() || !change.is_empty();
                (says_something.then(|| documents::from_change(&change))).transpose()
            });
        match shared {
            Ok(Some(content)) => session.with(|state, _| {
                if let Some(host) = host(state) {
                    host.change(&documents::sheet_name(view), content, by);
                }
            }),
            Ok(None) => {}
            Err(why) => log::warn!("A change of a sheet could not be shared: {why}"),
        }
    }

    /// Put into the project what the guest `by` did, unless somebody was
    /// first.
    fn decide(
        &mut self,
        session: &LiveSession,
        model: &mut Model,
        view: &str,
        by: Seat,
        content: &[u8],
    ) {
        let read = |mine| {
            let change = documents::to_change(content)?;
            rspice_project::change_by_another_person(change, mine)
                .map_err(|error| error.to_string())
        };
        let refusal = match model.drawing_under(view).map(|mine| read(mine.document())) {
            None => Refusal::NotThere,
            Some(Err(why)) => {
                log::warn!("What a guest did could not be read: {why}");
                Refusal::NotReadable
            }
            Some(Ok(change)) => match model.decide_on_change(view, &change) {
                Ok(_) => return self.tell(session, model, view, Some(by)),
                Err(_) => Refusal::TooLate,
            },
        };
        session.with(|state, _| {
            if let Some(host) = host(state) {
                host.refuse(&documents::sheet_name(view), by, refusal);
            }
        });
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
