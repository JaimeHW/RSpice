//! The last Save went to the cloud without files from other folders: whether
//! they are copied into the project.

use egui::Context;

use super::super::facts::few;
use super::super::{Ask, InCloud, OtherFiles};
use super::Desk;
use crate::ui::widgets::{DialogChoice, DialogHintTone};
use crate::workbench::window_parts::{sentence, small};

/// What the window keeps while it is open.
#[derive(Default)]
pub(super) struct FilesElsewhere {
    names: Vec<String>,
    /// Whether the copies were asked for.
    waits: bool,
}

impl FilesElsewhere {
    pub(super) fn of(cloud: &InCloud) -> Self {
        Self {
            names: cloud.without.clone(),
            waits: false,
        }
    }
}

pub(super) fn show(ctx: &Context, desk: &mut Desk<'_>, window: &mut FilesElsewhere) {
    const SAYS: &str = "With a copy, the project runs on every computer.";
    let is_in_cloud = (desk.facts.here.as_ref()).is_some_and(|here| here.cloud.is_some());
    if !is_in_cloud || (window.waits && desk.is_done()) {
        desk.open.other_files = false;
        return;
    }
    let names = few(&window.names);
    let (title, leave) = match window.names.len() {
        1 => (format!("{names} is in another folder"), "Leave it here"),
        _ => (format!("{names} are in other folders"), "Leave them here"),
    };
    let can = !desk.is_busy();
    let mut dialog = small(&title, "Copy into the project", SAYS)
        .secondary(leave)
        .secondary_enabled(can)
        .primary_enabled(can);
    if let Some(why) = desk.not_copied() {
        dialog = dialog.hint(why).hint_tone(DialogHintTone::Warn);
    }
    match dialog.show(ctx, |ui| sentence(ui, SAYS)) {
        DialogChoice::None => return,
        DialogChoice::Primary => {
            desk.ask(Ask::OtherFiles(OtherFiles::Copy));
            window.waits = true;
            return;
        }
        DialogChoice::Secondary => desk.ask(Ask::OtherFiles(OtherFiles::Leave)),
        DialogChoice::Ghost | DialogChoice::Cancelled => {}
    }
    desk.ask(Ask::Forget);
    desk.open.other_files = false;
}
