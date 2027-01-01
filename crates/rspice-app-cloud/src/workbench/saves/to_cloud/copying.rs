//! Files from other folders that are copied into the project in front because
//! the person wants it. The project names the copies from then on and is saved
//! once more, and only then goes to the cloud.

use std::path::{Path, PathBuf};

use rspice_app_state::diagnostics::{LogSeverity, LogSource};
use rspice_app_state::simulation::files_named::CopiedFiles;
use rspice_project::cloud::CloudBinding;

use super::super::facts::few;
use super::super::{AskedFor, OtherFiles};
use super::{Record, ToCloud, Way, cloud_of};
use crate::services::saves::files::Source;
use crate::services::saves::sending::{Order, Stage};
use crate::services::server::{Answer, Server};
use crate::time_compat::Instant;
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::{
    Drain, FollowDeckFiles, ProjectFileAction, VoidVerilogAEvidence,
};
use crate::workbench::lifecycle::project_lifecycle::file_of;

/// The copies on their way into the folder of a project.
pub(super) struct Copies {
    file: PathBuf,
    answer: Answer<Result<Option<CopiedFiles>, String>>,
}

/// A Save that waits for the copies.
pub(super) struct Copying {
    /// What goes to the cloud without them when they cannot be made.
    pub(super) order: Order,
    pub(super) since: Instant,
    step: Step,
    /// Whether a Save is not over yet.
    pub(super) goes_on: bool,
}

enum Step {
    Copies(Copies),
    /// The project names the copies.
    Named,
    /// It is being saved.
    Saves,
}

impl Copies {
    pub(super) fn start(server: &Server, source: Source) -> Self {
        Self {
            file: source.file.clone(),
            answer: server.beside(async move |_| source.copy_from_elsewhere()),
        }
    }

    /// Whether they are for the project in front.
    pub(super) fn is_in_front(&self, cx: &Cx<'_, CloudFeature>) -> bool {
        is_in_front(cx, &self.file)
    }

    /// Have the project name the copies once they are there, and say whether
    /// there were any. `None` until then. Nothing is changed when one of them
    /// cannot be made, and a sentence says why.
    pub(super) fn take_up(&self, cx: &mut Cx<'_, CloudFeature>) -> Option<Result<bool, String>> {
        let copied = match self.answer.take()? {
            Ok(Some(copied)) => copied,
            Ok(None) => return Some(Ok(false)),
            Err(why) => return Some(Err(why)),
        };
        let line = format!("Copied {} into the project.", few(&copied.names));
        Some(cx.model.take_copied_files(copied).map(|effects| {
            if effects.void_veriloga_evidence {
                cx.wb.outbox.push(VoidVerilogAEvidence);
            }
            if effects.moved_decks {
                cx.wb.outbox.push(FollowDeckFiles);
            }
            (cx.model).record(LogSeverity::Info, LogSource::Studio, line);
            true
        }))
    }
}

impl Copying {
    pub(super) fn is_of(&self, cloud: CloudBinding) -> bool {
        cloud_of(&self.order) == cloud
    }

    /// Whether the next Save of the project is the one with the copies.
    pub(super) fn saves(&self) -> bool {
        matches!(self.step, Step::Saves)
    }
}

impl ToCloud {
    pub(super) fn copying_of(&self, cloud: CloudBinding) -> Option<&Copying> {
        self.copying.as_ref().filter(|copying| copying.is_of(cloud))
    }
}

fn is_in_front(cx: &Cx<'_, CloudFeature>, file: &Path) -> bool {
    let lifecycle = &cx.platform.project_lifecycle;
    lifecycle.is_open() && (lifecycle.binding()).is_some_and(|binding| file_of(binding) == file)
}

/// Whether a Save of the project in front copies what it reads from other
/// folders.
pub(super) fn is_wanted(cx: &Cx<'_, CloudFeature>, record: &Record) -> bool {
    record.other_files == Some(OtherFiles::Copy) && !cx.model.safe_mode.project_read_only()
}

/// The project that `order` sends reads files from other folders. They are
/// copied now, if it is still in front.
pub(super) fn begin(cx: &mut Cx<'_, CloudFeature>, order: &Order) {
    let can = is_in_front(cx, &order.source.file) && !cx.model.safe_mode.project_read_only();
    match cx.own.account.server().filter(|_| can) {
        Some(server) => {
            cx.own.saves.to_cloud.copying = Some(Copying {
                order: order.clone(),
                since: Instant::now(),
                step: Step::Copies(Copies::start(server, order.source.clone())),
                goes_on: false,
            });
        }
        None => go_without(cx, order.clone()),
    }
}

fn go_without(cx: &mut Cx<'_, CloudFeature>, order: Order) {
    let order = Order {
        copies: false,
        ..order
    };
    let saves = &mut cx.own.saves;
    if let Some(server) = cx.own.account.server() {
        let way = Way::start(server, saves.records.clone(), order);
        saves.to_cloud.ways.push(way);
    }
}

pub(super) fn poll(cx: &mut Cx<'_, CloudFeature>) {
    if let Some(copying) = cx.own.saves.to_cloud.copying.take() {
        cx.own.saves.to_cloud.copying = go_on(cx, copying);
    }
    // Nothing is left to copy, or a Save took the place of this one.
    let to_cloud = &cx.own.saves.to_cloud;
    let may_copy = |way: &Way| {
        let stage = way.sending.stage();
        let looks = matches!(
            stage,
            Stage::HasToCopy
                | Stage::UnderWay {
                    bytes: None,
                    waiting: false
                }
        );
        looks && way.sending.order().copies
    };
    let goes_on = to_cloud.first.is_some()
        || to_cloud.copying.is_some()
        || to_cloud.ways.iter().any(may_copy);
    if !goes_on {
        (cx.own.saves.facts.asked)
            .take_if(|asked| asked.what == AskedFor::Copies && asked.failed.is_none());
    }
}

/// Returns what is still to be waited for.
fn go_on(cx: &mut Cx<'_, CloudFeature>, mut copying: Copying) -> Option<Copying> {
    if !is_in_front(cx, &copying.order.source.file) {
        go_without(cx, copying.order);
        return None;
    }
    // The project does not change under the person's hands.
    let waits = copying.goes_on
        || cx.wb.outbox.waits_at(Drain::AfterContribution)
        || cx.model.canvas_gesture_in_progress();
    if waits {
        return Some(copying);
    }
    let taken = match &copying.step {
        Step::Copies(copies) => copies.take_up(cx),
        // What is open of it goes by the copies, too.
        Step::Named => {
            copying.step = Step::Saves;
            copying.goes_on = true;
            cx.wb.outbox.push(ProjectFileAction::Save);
            return Some(copying);
        }
        // The person gave the Save up, or it failed and said why.
        Step::Saves => Some(Ok(false)),
    };
    match taken {
        None => return Some(copying),
        Some(Ok(true)) => {
            copying.step = Step::Named;
            if let Some(front) = &mut cx.own.saves.to_cloud.front {
                front.not_copied = None;
            }
            let asked = &mut cx.own.saves.facts.asked;
            asked.take_if(|asked| asked.what == AskedFor::Copies);
            return Some(copying);
        }
        Some(Ok(false)) => {}
        Some(Err(why)) => not_copied(cx, why),
    }
    go_without(cx, copying.order);
    None
}

/// Say why, in the window when the person waits there. What stands in the way
/// of each Save is said once.
fn not_copied(cx: &mut Cx<'_, CloudFeature>, why: String) {
    let saves = &mut cx.own.saves;
    let asked = saves.facts.asked.as_mut();
    if let Some(asked) = asked.filter(|asked| asked.what == AskedFor::Copies) {
        asked.failed = Some(why);
        return;
    }
    let front = saves.to_cloud.front.as_mut();
    if let Some(front) = front.filter(|front| front.not_copied.as_ref() != Some(&why)) {
        let words = format!("{why} Without a copy, the project does not run on other computers.");
        front.not_copied = Some(why);
        (cx.model).report_warning("Not copied into the project", words);
    }
}
