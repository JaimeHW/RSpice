//! Whether the folders a page lists are there.
//!
//! A folder on a share that does not answer can keep the one who asks waiting
//! for half a minute, so each is asked for on a thread of its own: once when
//! the page opens, and once when it joins the list. The last answer stands
//! until the next one comes.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// How long a folder may keep the check waiting, in seconds, before the page
/// says that it is being looked for.
const SAID_AFTER: f64 = 0.3;

/// What the page says of a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderPresence {
    /// It is there, or was only just asked for.
    Found,
    NotFound,
    Checking,
}

/// One folder of a page, asked for.
#[derive(Clone)]
struct Asked {
    folder: PathBuf,
    answer: Arc<OnceLock<bool>>,
    since: f64,
    /// What the last question found, until this one is answered.
    last: Option<bool>,
}

/// A page's folders, and the frame that last drew them.
#[derive(Clone, Default)]
struct Page {
    asked: Vec<Asked>,
    frame: u64,
}

/// Whether each of `folders`, which `page` lists this frame, is there. The
/// browser has no folders to ask for, and finds every one.
pub fn folder_presence(
    ctx: &egui::Context,
    page: egui::Id,
    folders: &[PathBuf],
) -> Vec<FolderPresence> {
    presence_through(ctx, page, folders, ask)
}

fn presence_through(
    ctx: &egui::Context,
    page: egui::Id,
    folders: &[PathBuf],
    ask: impl Fn(&egui::Context, &Path) -> Arc<OnceLock<bool>>,
) -> Vec<FolderPresence> {
    let (frame, now) = (ctx.cumulative_frame_nr(), ctx.input(|input| input.time));
    let mut held = ctx
        .data(|data| data.get_temp::<Page>(page))
        .unwrap_or_default();
    let opened = held.frame + 1 < frame;
    let asked = folders
        .iter()
        .map(|folder| {
            let known = held.asked.iter().find(|asked| asked.folder == *folder);
            match known {
                // One not answered yet is waited for, not asked for again.
                Some(known) if !opened || known.answer.get().is_none() => known.clone(),
                _ => Asked {
                    folder: folder.clone(),
                    answer: ask(ctx, folder),
                    since: now,
                    last: known.and_then(|known| known.answer.get().copied()),
                },
            }
        })
        .collect::<Vec<_>>();
    let said = asked
        .iter()
        .map(|asked| match asked.answer.get().copied().or(asked.last) {
            Some(true) => FolderPresence::Found,
            Some(false) => FolderPresence::NotFound,
            None if now - asked.since < SAID_AFTER => {
                let left = SAID_AFTER - (now - asked.since);
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
                FolderPresence::Found
            }
            None => FolderPresence::Checking,
        })
        .collect();
    held.asked = asked;
    held.frame = frame;
    ctx.data_mut(|data| data.insert_temp(page, held));
    said
}

#[cfg(not(target_arch = "wasm32"))]
fn ask(ctx: &egui::Context, folder: &Path) -> Arc<OnceLock<bool>> {
    let answer = Arc::new(OnceLock::new());
    let (ctx, folder, sent) = (ctx.clone(), folder.to_owned(), Arc::clone(&answer));
    let started = std::thread::Builder::new()
        .name("rspice-folder-presence".to_owned())
        .spawn(move || {
            let _ = sent.set(folder.is_absolute() && folder.is_dir());
            ctx.request_repaint();
        });
    // With no thread to ask on, nothing says that the folder is missing.
    if started.is_err() {
        let _ = answer.set(true);
    }
    answer
}

#[cfg(target_arch = "wasm32")]
fn ask(_ctx: &egui::Context, _folder: &Path) -> Arc<OnceLock<bool>> {
    Arc::new(OnceLock::from(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_ui_kit::raster::HeadlessContext as _;
    use std::cell::RefCell;

    /// A folder that does not answer keeps neither the page nor the others
    /// waiting, and nothing is asked twice but by opening the page again.
    #[test]
    fn a_folder_that_does_not_answer_keeps_nothing_waiting() {
        let ctx = egui::Context::default();
        let asked = RefCell::new(Vec::new());
        let folders = [PathBuf::from("/far"), PathBuf::from("/near")];
        let draw = |time: f64, listed: bool| {
            let mut said = Vec::new();
            let input = egui::RawInput {
                time: Some(time),
                ..egui::RawInput::default()
            };
            let _ = ctx.run_headless(input, |ui| {
                if listed {
                    said =
                        presence_through(ui.ctx(), egui::Id::new("page"), &folders, |_, folder| {
                            asked.borrow_mut().push(folder.to_owned());
                            let answer = OnceLock::new();
                            if folder.ends_with("near") {
                                let _ = answer.set(false);
                            }
                            Arc::new(answer)
                        });
                }
            });
            said
        };
        use FolderPresence::{Checking, Found, NotFound};
        assert_eq!(draw(0.0, true), [Found, NotFound], "only just asked for");
        assert_eq!(draw(1.0, true), [Checking, NotFound]);
        assert_eq!(*asked.borrow(), folders);
        draw(2.0, false);
        draw(3.0, false);
        assert_eq!(draw(4.0, true), [Checking, NotFound]);
        assert_eq!(asked.borrow()[2..], folders[1..], "asked again");
    }
}
