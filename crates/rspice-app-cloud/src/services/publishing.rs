//! Published pages: what RSpice asks the server about them, and the sending
//! of one.
//!
//! The account's own executor answers one command at a time, and an upload
//! would hold it up for minutes. So everything about pages runs beside it, on
//! a thread of its own, or in the browser as a task of its own. The executor
//! shares the access token of the moment and renews it when a page's request
//! finds it refused.

mod access;
mod pages;
mod sending;

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rspice_cloud_client::contract::ProblemCode;
use rspice_cloud_client::{BearerToken, CloudClient, CloudError, CloudResponse};

use crate::services::cloud_account::config::CloudAccountConfig;
pub(crate) use access::Access;
pub use pages::{Found, Page, Removal};
pub use sending::{Order, Sending, Sent, Stage};

/// How long a page on its way waits for a lost connection to come back.
const ON_ITS_WAY: Duration = Duration::from_secs(45);
/// The same for a request whose answer somebody waits for at a window.
const AT_A_WINDOW: Duration = Duration::from_secs(8);
/// The longest pause between two attempts.
const LONGEST_PAUSE: Duration = Duration::from_secs(8);

/// Why the server did not do what it was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// No answer came: the connection is lost, or the server is down.
    NoConnection,
    /// Nobody is signed in, or the sign-in is over.
    SignedOut,
    NoPlan,
    /// The page has a version that the author has not seen, and when it was
    /// published.
    NewerVersion {
        number: u32,
        published: String,
    },
    /// An uploaded file is gone. It is uploaded again.
    FilesGone,
    /// The account has no room for the page.
    AccountFull,
    /// Too many versions in a day.
    TooManyVersions,
    /// Only one version of the page is open.
    LastVersion,
    /// The person has no such page.
    NotFound,
    /// The server refused the page, in its own words.
    Refused(String),
    /// The server failed.
    Server,
}

impl Failure {
    fn of(error: &CloudError) -> Self {
        let status = error.status();
        let Some(problem) = error.problem() else {
            return match status {
                None | Some(408 | 429 | 502..=504) => Self::NoConnection,
                Some(401) => Self::SignedOut,
                Some(404) => Self::NotFound,
                Some(status) => {
                    log::warn!("RSpice Cloud gave an unusable answer: {error} ({status})");
                    Self::Server
                }
            };
        };
        match problem.code() {
            Some(ProblemCode::NewerVersion) => {
                problem
                    .newer_version
                    .as_ref()
                    .map_or(Self::Server, |newer| Self::NewerVersion {
                        number: newer.number,
                        published: newer.published_at.clone(),
                    })
            }
            Some(ProblemCode::PlanWithoutPublishing) => Self::NoPlan,
            Some(ProblemCode::UploadNotUsable) => Self::FilesGone,
            Some(ProblemCode::TooManyVersions) => Self::TooManyVersions,
            Some(ProblemCode::LastVersion) => Self::LastVersion,
            Some(ProblemCode::AccountFull) => Self::AccountFull,
            Some(ProblemCode::PageTooLarge | ProblemCode::PageNotValid) => {
                Self::Refused(problem.detail.clone())
            }
            None => match problem.status {
                401 => Self::SignedOut,
                404 => Self::NotFound,
                408 | 429 | 502..=504 => Self::NoConnection,
                status => {
                    log::warn!(
                        "RSpice Cloud refused a request about a page: {} ({status})",
                        problem.title
                    );
                    Self::Server
                }
            },
        }
    }
}

/// The server, asked in the name of whoever is signed in.
#[derive(Clone)]
pub struct Server {
    cloud: CloudClient,
    access: Access,
    /// Where the pages are, without a slash at the end.
    origin: String,
    repaint: Option<egui::Context>,
}

impl Server {
    pub(crate) fn new(
        cloud: CloudClient,
        access: Access,
        configuration: &CloudAccountConfig,
        repaint: Option<egui::Context>,
    ) -> Self {
        Self {
            cloud,
            access,
            origin: configuration.pages_origin.clone(),
            repaint,
        }
    }

    /// Where the pages are, without a slash at the end.
    pub(crate) fn origin(&self) -> &str {
        &self.origin
    }

    /// The full address of the page `slug`.
    pub(crate) fn page_url(&self, slug: &str) -> String {
        format!("{}/{slug}", self.origin)
    }

    /// Ask something beside the window.
    pub(crate) fn beside<T, F>(&self, ask: impl FnOnce(Self) -> F + Send + 'static) -> Answer<T>
    where
        T: Send + 'static,
        F: Future<Output = T> + 'static,
    {
        let server = self.clone();
        Answer::of(self.repaint.clone(), move || ask(server))
    }

    /// Ask once, and once more with a new token when the old one is refused.
    async fn ask<T>(
        &self,
        call: impl AsyncFn(&CloudClient, &BearerToken<'_>) -> Result<CloudResponse<T>, CloudError>,
    ) -> Result<T, Failure> {
        let mut held = self.access.token();
        let mut renewed = false;
        loop {
            let Some(token) = held else {
                return Err(Failure::SignedOut);
            };
            let bearer = BearerToken::new(&token.text).map_err(|_| Failure::SignedOut)?;
            match call(&self.cloud, &bearer).await {
                Ok(answer) => return Ok(answer.into_body()),
                Err(error) if error.status() == Some(401) && !renewed => {
                    renewed = true;
                    held = self.access.renewed(token.number).await;
                }
                Err(error) => return Err(Failure::of(&error)),
            }
        }
    }

    /// [`Self::ask`], repeated for `most` while there is no answer.
    async fn ask_patiently<T>(
        &self,
        most: Duration,
        call: impl AsyncFn(&CloudClient, &BearerToken<'_>) -> Result<CloudResponse<T>, CloudError>,
    ) -> Result<T, Failure> {
        let mut patience = Patience::of(most);
        loop {
            match self.ask(&call).await {
                Err(Failure::NoConnection) if patience.goes_on().await => {}
                answer => return answer,
            }
        }
    }
}

/// The pauses between attempts, and when to give up.
struct Patience {
    since: crate::time_compat::Instant,
    most: Duration,
    pause: Duration,
}

impl Patience {
    fn of(most: Duration) -> Self {
        Self {
            since: crate::time_compat::Instant::now(),
            most,
            pause: Duration::from_millis(500),
        }
    }

    /// Wait before the next attempt. False when it is time to give up.
    async fn goes_on(&mut self) -> bool {
        if self.since.elapsed() >= self.most {
            return false;
        }
        pause(self.pause).await;
        self.pause = (self.pause * 2).min(LONGEST_PAUSE);
        true
    }
}

/// An answer on its way, which the window looks for every frame.
pub struct Answer<T>(Arc<Mutex<Option<T>>>);

impl<T> Clone for Answer<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> std::fmt::Debug for Answer<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Answer")
    }
}

impl<T: Send + 'static> Answer<T> {
    /// Start `work` beside the window.
    pub(crate) fn of<F>(
        repaint: Option<egui::Context>,
        work: impl FnOnce() -> F + Send + 'static,
    ) -> Self
    where
        F: Future<Output = T> + 'static,
    {
        let answer = Self(Arc::default());
        let kept = answer.clone();
        beside(move || async move {
            let result = work().await;
            kept.put(result);
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        });
        answer
    }

    fn put(&self, answer: T) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(answer);
    }

    /// The answer, once.
    pub(crate) fn take(&self) -> Option<T> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// Run `work` on a thread of its own.
#[cfg(not(target_arch = "wasm32"))]
fn beside<F>(work: impl FnOnce() -> F + Send + 'static)
where
    F: Future<Output = ()> + 'static,
{
    let started = std::thread::Builder::new()
        .name("rspice-pages".to_owned())
        .spawn(move || {
            match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(work()),
                Err(error) => log::error!("a request about a page did not start: {error}"),
            }
        });
    if let Err(error) = started {
        log::error!("a request about a page did not start: {error}");
    }
}

/// Run `work` between the page's frames.
#[cfg(target_arch = "wasm32")]
fn beside<F>(work: impl FnOnce() -> F + Send + 'static)
where
    F: Future<Output = ()> + 'static,
{
    wasm_bindgen_futures::spawn_local(work());
}

/// Let the window draw before work that holds it up. A desktop does such work
/// on another thread.
pub(crate) async fn let_draw() {
    #[cfg(target_arch = "wasm32")]
    pause(Duration::from_millis(20)).await;
}

#[cfg(not(target_arch = "wasm32"))]
async fn pause(time: Duration) {
    tokio::time::sleep(time).await;
}

#[cfg(target_arch = "wasm32")]
async fn pause(time: Duration) {
    let milliseconds = u32::try_from(time.as_millis()).unwrap_or(u32::MAX);
    gloo_timers::future::TimeoutFuture::new(milliseconds).await;
}
