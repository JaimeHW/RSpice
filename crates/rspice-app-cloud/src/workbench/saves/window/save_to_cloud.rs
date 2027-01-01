//! File > Save to cloud: put the project in front in the cloud.

use egui::{Context, Id, Ui};
use rspice_cloud_client::contract::MAX_PROJECT_NAME;

use super::super::facts::few;
use super::super::{Account, Ask, EachSave, Elsewhere, Facts, OtherFiles, Sizes};
use super::Desk;
use crate::ui::widgets::{Dialog, DialogChoice, DialogHintTone, DialogSize, FormRows};
use crate::workbench::cloud::commands::CloudCommand;
use crate::workbench::publish::words;
use crate::workbench::window_parts::{
    BAR_HEIGHT, WIDE, faint, keep_within, parted_bar, sentence, small,
};

const TITLE: &str = "Save to cloud";

/// What is filled in.
#[derive(Default)]
pub(super) struct SaveToCloud {
    /// `None` until the name of the project was taken over.
    name: Option<String>,
    /// 0 with the results and 1 without them, as the choice shows them.
    without_results: usize,
    /// Whether the files in other folders stay on this computer.
    leaves: bool,
    /// Whether the copies were asked for.
    waits: bool,
}

/// What the button does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    Save(EachSave),
    SignIn,
    CancelSignIn,
    /// Show the projects, to delete one.
    MakeRoom,
    Close,
}

/// What stands at the foot: what is in the way, and what to do about it.
struct Foot {
    words: Option<String>,
    primary: (&'static str, Act),
}

pub(super) fn show(ctx: &Context, desk: &mut Desk<'_>, form: &mut SaveToCloud) {
    let Some(here) = &desk.facts.here else {
        desk.open.save_to_cloud = false;
        return;
    };
    if let Some(why) = &here.refused {
        let choice = small(TITLE, "Close", why).show(ctx, |ui| sentence(ui, why));
        desk.open.save_to_cloud = choice == DialogChoice::None;
        return;
    }
    if form.waits && desk.is_done() {
        desk.open.save_to_cloud = false;
        return;
    }
    // The storage comes with the projects.
    if desk.facts.account == Account::Ready && desk.is_forgotten(&desk.facts.projects) {
        desk.ask(Ask::ReadProjects);
    }
    let mut name = form.name.take().unwrap_or_else(|| here.name.clone());
    let each_save = match form.without_results {
        0 => EachSave::WithResults,
        _ => EachSave::WithoutResults,
    };
    let other_files = here.elsewhere.as_ref().map(|_| match form.leaves {
        true => OtherFiles::Leave,
        false => OtherFiles::Copy,
    });
    let copies = other_files == Some(OtherFiles::Copy);
    let sizes = match &here.elsewhere {
        Some(elsewhere) if copies => Some(elsewhere.sizes),
        _ => here.sizes,
    };
    let mut foot = foot(desk, sizes, each_save);
    let saves = matches!(foot.primary.1, Act::Save(_));
    if let Some(why) = desk.not_copied().filter(|_| copies) {
        foot.words = Some(why.to_owned());
    }
    let is_named = !name.trim().is_empty();
    let mut dialog = Dialog::new(TITLE, foot.primary.0)
        .description("What each Save of this project sends to the cloud.")
        .size(DialogSize::Transaction)
        .width_from_content(WIDE)
        .primary_enabled((is_named && !desk.is_copying()) || !saves);
    if foot.primary.1 != Act::Close {
        dialog = dialog.ghost("Cancel");
    }
    if let Some(words) = foot.words {
        dialog = dialog.hint(words).hint_tone(DialogHintTone::Warn);
    }
    if saves && !is_named {
        dialog = dialog.footer_problem("The name is missing");
    }
    let facts = desk.facts;
    let choice = dialog.show(ctx, |ui| {
        rows(ui, facts, here.elsewhere.as_ref(), sizes, &mut name, form);
    });
    keep_within(&mut name, MAX_PROJECT_NAME);
    let said = name.trim().to_owned();
    form.name = Some(name);
    match (choice, foot.primary.1) {
        (DialogChoice::None, _) => {}
        (DialogChoice::Primary, Act::SignIn) => desk.account.sign_in(),
        (DialogChoice::Primary, Act::CancelSignIn) => desk.account.cancel_sign_in(),
        (DialogChoice::Primary, Act::Save(each_save)) => {
            desk.ask(Ask::SaveToCloud {
                name: said,
                each_save,
                other_files,
            });
            form.waits = copies;
            desk.open.save_to_cloud = copies;
            return;
        }
        (DialogChoice::Primary, Act::MakeRoom) => {
            desk.then = Some(CloudCommand::OpenFromCloud);
            desk.open.save_to_cloud = false;
        }
        _ => desk.open.save_to_cloud = false,
    }
    if form.waits && !desk.open.save_to_cloud {
        desk.ask(Ask::Forget);
    }
}

fn foot(desk: &Desk<'_>, sizes: Option<Sizes>, each_save: EachSave) -> Foot {
    let warn = |words: String, label, act| Foot {
        words: Some(words),
        primary: (label, act),
    };
    if desk.signs_in() {
        let words = "Finish signing in in your browser.".to_owned();
        return warn(words, "Cancel sign-in", Act::CancelSignIn);
    }
    match desk.facts.account {
        Account::SignedOut => {
            let words = "Sign in to save in the cloud.".to_owned();
            return warn(words, "Sign in…", Act::SignIn);
        }
        Account::NoPlan => {
            let words = "Your plan does not include saving in the cloud.".to_owned();
            return warn(words, "Close", Act::Close);
        }
        Account::NotKnown | Account::Ready => {}
    }
    if let Some(sizes) = &sizes
        && chosen(sizes, each_save).1 > 0
    {
        let is_free = free_words(desk.facts, sizes, each_save);
        return match sizes.too_much_without_results {
            0 => warn(
                format!("This project needs {is_free}"),
                "Save without results",
                Act::Save(EachSave::WithoutResults),
            ),
            _ => warn(
                format!("Even without its results, this project needs {is_free}"),
                "Make room…",
                Act::MakeRoom,
            ),
        };
    }
    let words = desk
        .facts
        .no_connection
        .then(|| "There is no connection. RSpice sends the project when it is back.".to_owned());
    Foot {
        words,
        primary: ("Save", Act::Save(each_save)),
    }
}

/// How large the project is this way, and how much of that has no room.
fn chosen(sizes: &Sizes, each_save: EachSave) -> (u64, u64) {
    match each_save {
        EachSave::WithResults => (sizes.with_results, sizes.too_much_with_results),
        _ => (sizes.without_results, sizes.too_much_without_results),
    }
}

/// "1.9 GB, and 0.7 GB of your 20 GB is free."
fn free_words(facts: &Facts, sizes: &Sizes, each_save: EachSave) -> String {
    let each_save = match sizes.too_much_without_results {
        0 => each_save,
        _ => EachSave::WithoutResults,
    };
    let (needs, too_much) = chosen(sizes, each_save);
    let free = needs.saturating_sub(too_much);
    match facts.storage {
        Some(storage) => {
            let limit = storage.limit_bytes;
            let (needs, free) = words::needs_and_free(needs, free, limit);
            format!(
                "{needs}, and {free} of your {} is free.",
                words::size(limit)
            )
        }
        None => {
            let (needs, free) = words::needs_and_free(needs, free, needs);
            format!("{needs}, and {free} is free.")
        }
    }
}

fn rows(
    ui: &mut Ui,
    facts: &Facts,
    elsewhere: Option<&Elsewhere>,
    sizes: Option<Sizes>,
    name: &mut String,
    form: &mut SaveToCloud,
) {
    let mut rows = FormRows::in_ui(ui);
    rows.text_sans("Name", Id::new("rspice.save_to_cloud.name"), name, "");
    let [with, without] = sizes
        .map(|sizes| [sizes.with_results, sizes.without_results].map(words::size))
        .unwrap_or_default();
    rows.stacked_choice_with_values(
        "Save",
        &[
            "The project and its results",
            "The project without its results",
        ],
        &[&with, &without],
        &mut form.without_results,
    );
    rows.derived("After this, the normal Save (Ctrl+S) also saves to the cloud.");
    if let Some(elsewhere) = elsewhere {
        let options = ["Copy into the project", "Leave on this computer"].map(str::to_owned);
        let selected = &options[usize::from(form.leaves)];
        let id = "rspice.save_to_cloud.other_files";
        if let Some(chosen) = rows.select("Other files", id, selected, &options) {
            form.leaves = chosen == 1;
        }
        rows.derived(&other_files_words(&elsewhere.names, form.leaves));
    }
    // Nobody has a storage who cannot save.
    if matches!(facts.account, Account::SignedOut | Account::NoPlan) {
        return;
    }
    let Some(storage) = facts.storage else {
        if !facts.no_connection {
            rows.content("Storage", |ui, _| {
                storage_bar(ui, 0.0, 0.0, "Asking the server");
            });
        }
        return;
    };
    let size = sizes.map_or(0, |sizes| match form.without_results {
        0 => sizes.with_results,
        _ => sizes.without_results,
    });
    let (used, limit) = (storage.used_bytes, storage.limit_bytes);
    let share = |bytes: u64| (bytes as f64 / limit.max(1) as f64) as f32;
    let mut said = format!("{} used", words::part_of(used, limit));
    if size > 0 {
        let after = words::in_unit(used + size, limit);
        said.push_str(&format!(", {after} with this project"));
    }
    rows.content("Storage", |ui, _| {
        storage_bar(ui, share(used), share(size), &said);
    });
}

/// The bar of the storage, level with its label, and what it says close
/// under it.
fn storage_bar(ui: &mut Ui, used: f32, added: f32, said: &str) {
    let height = crate::ui::tokens::Tokens::get(ui.ctx()).metrics.ctl_h;
    ui.add_space((height - BAR_HEIGHT) * 0.5);
    parted_bar(ui, used, added);
    ui.add_space(6.0);
    ui.add(faint(ui, said).wrap());
}

/// Where the files are, and what the choice means for the other computers.
fn other_files_words(names: &[String], leaves: bool) -> String {
    let (is, stays, another, it) = match names.len() {
        1 => ("is", "stays", "another folder", "it"),
        _ => ("are", "stay", "other folders", "them"),
    };
    let names = few(names);
    match leaves {
        true => format!(
            "{names} {stays} on this computer. Elsewhere the project does not run without {it}."
        ),
        false => {
            format!("{names} {is} in {another}. With a copy, the project runs on every computer.")
        }
    }
}
