//! What a person decides about the project in front: what each Save does, and
//! which version counts when another computer saved it too.

use egui::Context;
use rspice_project::cloud::CloudBinding;

use super::super::{
    Asked, AskedFor, EachSave, NotSent, OtherFiles, Question, Saves, Sending, from_cloud,
};
use super::{
    Front, Outgoing, Way, front_as_saved, lifecycle_view, not_now, now, send_after, send_asked,
    send_into_list, with_results,
};
use crate::services::saves::record::Record;
use crate::services::server::AT_A_WINDOW;
use crate::time_compat::Instant;
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::ProjectFileAction;
use crate::workbench::lifecycle::project_lifecycle;

/// Change what is kept of the project in front.
fn change(saves: &mut Saves, change: impl FnOnce(&mut Record)) -> Option<&mut Front> {
    let front = saves.to_cloud.front.as_mut()?;
    let CloudBinding { id, account } = front.cloud;
    saves.records.change(&front.file, id, account, change);
    front.read_again(&saves.records);
    Some(front)
}

pub(super) fn each_save(cx: &mut Cx<'_, CloudFeature>, each_save: EachSave) {
    let saves = &mut cx.own.saves;
    let Some(front) = change(saves, |record| record.each_save = each_save) else {
        return;
    };
    let cloud = front.cloud;
    if !front.sends() {
        // What has to be asked is asked all the same.
        if let Sending::NotSent { why, .. } = &front.last
            && !matches!(why, NotSent::SavedElsewhere(_) | NotSent::Deleted)
        {
            front.last = Sending::Quiet;
        }
        saves.to_cloud.stop(cloud);
        return;
    }
    let is_unsent = front.record.unsent.is_some();
    let wanted = with_results(each_save);
    if let Some(copying) = &mut saves.to_cloud.copying
        && copying.is_of(cloud)
    {
        copying.order.with_results = wanted;
        return;
    }
    let way = saves.to_cloud.way_of(cloud);
    if way.map_or(is_unsent, |way| way.sending.order().with_results != wanted) {
        send_asked(cx, wanted);
    }
}

/// What becomes of the files in other folders. They are copied at once when
/// the person wants it, and the cloud has the project with them then.
pub(super) fn other_files(cx: &mut Cx<'_, CloudFeature>, other_files: OtherFiles) {
    let saves = &mut cx.own.saves;
    let front = change(saves, |record| record.other_files = Some(other_files));
    let over = front.and_then(|front| front.over);
    if other_files == OtherFiles::Leave {
        return;
    }
    if let Some(why) = cx.model.safe_mode.read_only_reason() {
        cx.own.saves.facts.asked = Some(Asked {
            what: AskedFor::Copies,
            failed: Some(why),
        });
        return;
    }
    cx.own.saves.facts.asked = Some(Asked {
        what: AskedFor::Copies,
        failed: None,
    });
    let each_save = (cx.own.saves.to_cloud.front.as_ref()).map(|front| front.record.each_save);
    if let Some((each_save, saved)) = each_save.zip(front_as_saved(cx)) {
        let outgoing = Outgoing {
            with_results: with_results(each_save),
            copies: true,
            only_if_new: true,
            ..saved
        };
        send_after(cx, outgoing, over);
    }
}

/// The version of this computer follows the one of the other, which stays in
/// the list.
pub(super) fn keep_mine(cx: &mut Cx<'_, CloudFeature>) {
    let saves = &mut cx.own.saves;
    let question = saves.facts.question.take();
    if let Some(front) = &mut saves.to_cloud.front
        && let Some(Question::Newer { cloud, .. } | Question::SavedElsewhere { cloud, .. }) =
            question
    {
        front.over = Some(cloud.number);
        let each_save = front.record.each_save;
        send_asked(cx, with_results(each_save));
    }
}

/// The version of the other computer comes here. The one of this computer is in
/// the list first, if it has something that the cloud does not have.
pub(super) fn take_from_cloud(cx: &mut Cx<'_, CloudFeature>) {
    let saves = &mut cx.own.saves;
    let Some(front) = &mut saves.to_cloud.front else {
        return;
    };
    let wanted = match &saves.facts.question {
        Some(Question::Newer { .. }) => None,
        Some(Question::SavedElsewhere { cloud, .. }) => Some(cloud.number),
        _ => return,
    };
    saves.facts.asked = Some(Asked {
        what: AskedFor::Choice,
        failed: None,
    });
    match wanted {
        None => from_cloud::take_newest(cx),
        Some(number) if front.version() > number && front.record.unsent.is_none() => {
            from_cloud::go_back_to(cx, number);
        }
        Some(number) => {
            front.takes = Some(number);
            send_into_list(cx, number);
        }
    }
}

/// The version of this computer is in the list, and the other one can come.
pub(super) fn mine_is_sent(cx: &mut Cx<'_, CloudFeature>) {
    let front = cx.own.saves.to_cloud.front.as_mut();
    if let Some(number) = front.and_then(|front| front.takes.take()) {
        from_cloud::go_back_to(cx, number);
    }
}

/// The version of this computer is not in the list, and a sentence says why.
/// So the other one does not take its place.
pub(super) fn mine_is_not_sent(saves: &mut Saves, why: &str) {
    let front = saves.to_cloud.front.as_mut();
    if let Some(front) = front.filter(|front| front.takes.is_some()) {
        front.takes = None;
        saves.facts.asked = Some(Asked {
            what: AskedFor::Choice,
            failed: Some(format!(
                "Your version has to be in the cloud before the other one takes its place. {why}"
            )),
        });
    }
}

/// Nobody waits at a window for a connection that does not come back. The
/// person chooses once more when it is there.
pub(super) fn settle_waiting(saves: &mut Saves, ctx: &Context) {
    let to_cloud = &mut saves.to_cloud;
    for way in &mut to_cloud.ways {
        way.waits = match way.is_waiting() {
            true => way.waits.or_else(|| Some(Instant::now())),
            false => None,
        };
    }
    let chosen = (to_cloud.front.as_ref()).filter(|front| front.takes.is_some());
    let waits = chosen
        .and_then(|front| to_cloud.way_of(front.cloud))
        .and_then(|way: &Way| way.waits);
    if let Some(since) = waits {
        let left = AT_A_WINDOW.saturating_sub(since.elapsed());
        if left.is_zero() {
            not_now(saves);
            mine_is_not_sent(saves, "RSpice could not reach the server.");
        } else {
            ctx.request_repaint_after(left);
        }
    }
}

/// The project was deleted from the cloud and stays a file of this computer.
pub(super) fn keep_only_here(cx: &mut Cx<'_, CloudFeature>) {
    let has_changes = project_lifecycle::has_unsaved_changes(&lifecycle_view(cx));
    let saves = &mut cx.own.saves;
    saves.facts.question = None;
    let Some(front) = saves.to_cloud.front.take() else {
        return;
    };
    saves.to_cloud.stop(front.cloud);
    saves.records.remove(&front.file);
    cx.model.workspace.content.set_cloud(None);
    // What else changed is saved when the person says so, and this with it.
    if !has_changes {
        cx.wb.outbox.push(ProjectFileAction::Save);
    }
}

/// The project was deleted from the cloud and goes there once more.
pub(super) fn save_to_cloud_again(cx: &mut Cx<'_, CloudFeature>) {
    let saves = &mut cx.own.saves;
    saves.facts.question = None;
    let front = change(saves, |record| {
        record.version = None;
        record.unanswered.clear();
        record.unsent.get_or_insert_with(now);
    });
    if let Some(front) = front {
        front.over = None;
        let each_save = front.record.each_save;
        send_asked(cx, with_results(each_save));
    }
}
