//! Open from Web: a link to a published page, and the project behind it.

use std::sync::{Arc, Mutex, PoisonError};

use egui::{Context, Id};

use super::{share, words};
use crate::services::cloud_account::CloudAccountService;
use crate::services::publishing::Answer;
use crate::services::shared_page::{self, Link, Load, Refused, SharedProject};
use crate::ui::theme;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::{Dialog, DialogChoice, DialogHintTone, DialogInitialFocus, DialogSize};
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::OpenSharedProject;
use crate::workbench::window_parts::{Bar, SMALL};

/// What the window keeps while it is open.
#[derive(Default)]
pub struct OpenFromWeb {
    link: String,
    /// Why the last link opened nothing.
    trouble: Option<String>,
    loading: Option<Loading>,
    /// The project that waits to take the place of the open one.
    ready: Option<Box<SharedProject>>,
    links: Links,
}

/// Links that come from outside RSpice.
#[derive(Clone, Default)]
pub struct Links {
    waiting: Arc<Mutex<Option<String>>>,
    window: Option<Context>,
}

impl Links {
    /// Open `link`, and bring the window to the front.
    pub fn put(&self, link: String) {
        *self.waiting.lock().unwrap_or_else(PoisonError::into_inner) = Some(link);
        if let Some(window) = &self.window {
            window.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            window.send_viewport_cmd(egui::ViewportCommand::Focus);
            window.request_repaint();
        }
    }

    pub(super) fn take(&self) -> Option<String> {
        self.waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

struct Loading {
    load: Arc<Load>,
    answer: Answer<Result<SharedProject, Refused>>,
}

impl OpenFromWeb {
    pub(super) fn new(window: Option<Context>) -> Self {
        Self {
            links: Links {
                window,
                ..Links::default()
            },
            ..Self::default()
        }
    }

    /// Where links are put that come from outside RSpice.
    pub fn links(&self) -> &Links {
        &self.links
    }

    /// The project that was loaded, once.
    pub fn take(&mut self) -> Option<Box<SharedProject>> {
        self.ready.take()
    }

    /// Hold `project` as if it had just been loaded.
    #[cfg(any(test, feature = "test-support"))]
    pub fn hold(&mut self, project: SharedProject) {
        self.ready = Some(Box::new(project));
    }

    fn stop(&mut self) {
        if let Some(loading) = self.loading.take() {
            loading.load.stop();
        }
    }

    fn start(&mut self, account: &CloudAccountService) {
        let Some(server) = account.server() else {
            self.trouble = Some("This build of RSpice cannot reach published pages.".to_owned());
            return;
        };
        let Some(link) = Link::parse(&self.link, server.origin()) else {
            self.trouble = Some("This is not a link to a published page.".to_owned());
            return;
        };
        self.stop();
        self.trouble = None;
        let load = Arc::new(Load::default());
        let progress = Arc::clone(&load);
        self.loading = Some(Loading {
            load,
            answer: server.beside(move |server| async move {
                shared_page::load(link, server.origin().to_owned(), progress).await
            }),
        });
    }
}

/// Ask for a link.
pub(crate) fn open(cx: &mut Cx<'_, CloudFeature>) {
    let web = &mut cx.own.publishing.web;
    web.stop();
    *web = OpenFromWeb {
        links: web.links.clone(),
        ..OpenFromWeb::default()
    };
    cx.state.windows.open_from_web = true;
}

/// Open the project behind `link`, which came from outside RSpice.
pub(crate) fn open_link(cx: &mut Cx<'_, CloudFeature>, link: String) {
    open(cx);
    cx.own.publishing.web.link = link;
    cx.own.publishing.web.start(&cx.own.account);
}

/// The page that the address of the browser version names, as in
/// `?share=<page>/v<number>`. It is taken out of the address, so that it is
/// not opened again when the tab loads again.
#[cfg(target_arch = "wasm32")]
pub fn take_link_from_address() -> Option<String> {
    let window = web_sys::window()?;
    let mut address = url::Url::parse(&window.location().href().ok()?).ok()?;
    let (named, others): (Vec<_>, Vec<_>) =
        (address.query_pairs().into_owned()).partition(|(name, _)| name == "share");
    let (_, page) = named.into_iter().next()?;
    address.set_query(None);
    if !others.is_empty() {
        address.query_pairs_mut().extend_pairs(others);
    }
    let history = window.history().ok()?;
    let _ =
        history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(address.as_str()));
    Some(format!("{}{page}", shared_page::SCHEME))
}

fn words_of(refused: &Refused) -> String {
    match refused {
        Refused::NotFound => "There is no page at this address.".to_owned(),
        Refused::Gone => "This page is not published any more.".to_owned(),
        Refused::NoProject => "The author did not put the project on this page.".to_owned(),
        Refused::Newer => {
            "This page was made with a newer version of RSpice. Update RSpice to open it."
                .to_owned()
        }
        Refused::NoConnection => {
            "The page could not be reached. Check your connection and try again.".to_owned()
        }
        Refused::TooLarge => "The project on this page is too large to open.".to_owned(),
        Refused::Unreadable(why) => format!("The project on this page cannot be opened: {why}."),
    }
}

/// Draw the window.
pub(crate) fn show(cx: &mut Cx<'_, CloudFeature>, ctx: &Context) {
    if !cx.state.windows.open_from_web {
        return;
    }
    let web = &mut cx.own.publishing.web;
    if let Some(loading) = &web.loading {
        match loading.answer.take() {
            Some(Ok(project)) => {
                web.loading = None;
                web.ready = Some(Box::new(project));
                cx.state.windows.open_from_web = false;
                cx.wb.outbox.push(OpenSharedProject);
                return;
            }
            Some(Err(refused)) => {
                web.loading = None;
                web.trouble = Some(words_of(&refused));
            }
            None => {
                if show_loading(ctx, &loading.load) {
                    web.stop();
                    cx.state.windows.open_from_web = false;
                }
                return;
            }
        }
    }
    let id = Id::new("rspice.open_from_web.link");
    let mut dialog = Dialog::new("Open from Web", "Open")
        .description("Open the project of a published page by its link.")
        .size(DialogSize::Confirmation)
        .width_from_content(SMALL)
        .initial_focus(DialogInitialFocus::BodyControl)
        .primary_enabled(!web.link.trim().is_empty())
        .secondary("Cancel");
    if let Some(trouble) = &web.trouble {
        dialog = dialog
            .hint(trouble.clone())
            .hint_tone(DialogHintTone::Error);
    }
    let mut changed = false;
    let choice = dialog.show_with_initial_body_focus(ctx, |ui| {
        let width = ui.available_width();
        let field = crate::ui::widgets::text_field(
            ui,
            egui::TextEdit::singleline(&mut web.link)
                .id(id)
                .hint_text("https://share.rspice.app/…")
                .font(theme::field_mono())
                .text_color(Tokens::get(ui.ctx()).color.text)
                .margin(egui::Margin::symmetric(8, 4)),
            width,
        );
        crate::ui::widgets::name_control(ui, &field, "Link");
        changed = field.changed();
        Some(field.id)
    });
    if changed {
        web.trouble = None;
    }
    match choice {
        DialogChoice::None => {}
        DialogChoice::Primary => web.start(&cx.own.account),
        _ => cx.state.windows.open_from_web = false,
    }
}

/// Draw how far the download is. Returns whether it was stopped.
fn show_loading(ctx: &Context, load: &Load) -> bool {
    let (read, of) = load.progress();
    let words = match load.title() {
        None => "Looking for the page".to_owned(),
        Some(title) => {
            let done = words::part_of(read, of);
            format!("Loading \u{201c}{title}\u{201d}, {done}")
        }
    };
    let bar = Bar {
        title: "Open from Web",
        words,
        share: share(read, of),
        button: "Stop",
    };
    bar.show(ctx, true) != DialogChoice::None
}
