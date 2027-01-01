//! How large the project in front is. It is looked at while a window shows it.

use std::path::PathBuf;

use rspice_cloud_client::contract::StorageUse;

use super::super::{Here, Sizes};
use super::source;
use crate::services::server::Answer;
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::lifecycle::project_lifecycle;

/// What was found of the project in front.
#[derive(Default)]
pub(super) struct Look {
    /// What was looked at last.
    at: Option<At>,
    answer: Option<Answer<Result<Found, String>>>,
    found: Option<Found>,
}

/// A project file as one Save left it, beside one version of the cloud.
#[derive(PartialEq, Eq)]
struct At {
    file: PathBuf,
    save: u64,
    version: u32,
}

/// Each size with the results and without them, in bytes.
struct Found {
    all: (u64, u64),
    /// What the cloud does not have.
    new: (u64, u64),
    stays: Vec<String>,
    empty: Vec<String>,
}

impl Look {
    /// Have `here` say it, with what the cloud has room for.
    pub(super) fn show(&self, storage: Option<StorageUse>, here: &mut Here) {
        let Some(found) = &self.found else {
            return;
        };
        // Nothing is said of the room before the server said how much it is.
        let free = storage.map_or(u64::MAX, |storage| {
            storage.limit_bytes.saturating_sub(storage.used_bytes)
        });
        here.sizes = Some(Sizes {
            with_results: found.all.0,
            without_results: found.all.1,
            too_much_with_results: found.new.0.saturating_sub(free),
            too_much_without_results: found.new.1.saturating_sub(free),
        });
        here.stays_here.clone_from(&found.stays);
        here.empty_files.clone_from(&found.empty);
    }
}

pub(super) fn poll(cx: &mut Cx<'_, CloudFeature>) {
    let is_shown = cx.state.saves.save_to_cloud || cx.state.saves.versions;
    let source = (cx.platform.project_lifecycle.binding())
        .filter(|_| is_shown && cx.platform.project_lifecycle.is_open())
        .map(|binding| source(cx, binding));
    let save = project_lifecycle::accepted_generation(cx.platform);
    let to_cloud = &mut cx.own.saves.to_cloud;
    let Some(source) = source else {
        to_cloud.sizes = Look::default();
        return;
    };
    let front = to_cloud.front.as_ref();
    let at = At {
        file: source.file.clone(),
        save,
        version: front.map_or(0, super::Front::version),
    };
    let record = front.map(|front| front.record.clone());
    let look = &mut to_cloud.sizes;
    if let Some(answer) = look.answer.as_ref().and_then(Answer::take) {
        look.answer = None;
        look.found = answer
            .inspect_err(|why| log::warn!("the size of the project is not known: {why}"))
            .ok();
    }
    if look.at.as_ref() == Some(&at) {
        return;
    }
    let Some(server) = cx.own.account.server() else {
        return;
    };
    if (look.at.as_ref()).is_none_or(|before| before.file != at.file) {
        look.found = None;
    }
    look.at = Some(at);
    look.answer = Some(server.beside(async move |_| {
        let (known, version) = record.map_or_else(Default::default, |record| {
            let version = record
                .version
                .map_or_else(Vec::new, |version| version.files);
            (record.read, version)
        });
        let contents = source.look(&version, true).await?;
        Ok(Found {
            all: contents.sizes(),
            new: contents.new_since(&version, &known),
            stays: contents.stays,
            empty: contents.empty,
        })
    }));
}
