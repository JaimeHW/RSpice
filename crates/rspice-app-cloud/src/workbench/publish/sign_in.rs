//! A browser leaves RSpice to sign in and starts it again afterwards. The
//! window that asked for it comes back with what was filled in.

use rspice_project::publication::PageChoices;
use serde::{Deserialize, Serialize};

use super::{open, open_project};
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;

/// Where the tab keeps it meanwhile.
const KEY: &str = "rspice.publish.signing-in";

#[derive(Serialize, Deserialize)]
struct Left {
    project: String,
    choices: PageChoices,
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.session_storage().ok()?
}

/// Keep what was filled in for `project`.
pub(super) fn keep(project: &str, choices: &PageChoices) {
    let left = Left {
        project: project.to_owned(),
        choices: choices.clone(),
    };
    let kept = serde_json::to_string(&left).ok();
    let kept = kept.and_then(|left| storage()?.set_item(KEY, &left).ok());
    if kept.is_none() {
        log::warn!("what was filled in for the page is not kept while signing in");
    }
}

/// Open the window again after a sign-in, once.
pub(super) fn come_back(cx: &mut Cx<'_, CloudFeature>) {
    if std::mem::replace(&mut cx.own.publishing.came_back, true) {
        return;
    }
    let Some(storage) = storage() else {
        return;
    };
    let left = storage.get_item(KEY).ok().flatten();
    let _ = storage.remove_item(KEY);
    let left = left.and_then(|left| serde_json::from_str::<Left>(&left).ok());
    let Some(left) = left.filter(|left| left.project == open_project(cx)) else {
        return;
    };
    let mut page = cx.model.workspace.content.publication.clone();
    page.choices = Some(left.choices);
    cx.model.workspace.content.set_publication(page);
    open(cx);
}
