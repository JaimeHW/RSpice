//! Published pages: what RSpice asks the server about them, and the sending
//! of one.
//!
//! The account's own executor answers one command at a time, and an upload
//! would hold it up for minutes. So everything about pages runs beside it, on
//! a thread of its own, or in the browser as a task of its own. The executor
//! shares the access token of the moment and renews it when a page's request
//! finds it refused.

mod pages;
mod sending;

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rspice_cloud_client::contract::ProblemCode;
use rspice_cloud_client::{BearerToken, CloudClient, CloudError, CloudResponse};
use rspice_cloud_live::Uuid;

use super::access::{Access, SignedIn};
use super::cloud_account::config::CloudAccountConfig;
use super::pause::pause;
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
            Some(ProblemCode::PlanWithoutPublishing | ProblemCode::PlanWithoutCloudSaves) => {
                Self::NoPlan
            }
            Some(ProblemCode::UploadNotUsable) => Self::FilesGone,
            Some(ProblemCode::TooManyVersions) => Self::TooManyVersions,
            Some(ProblemCode::LastVersion) => Self::LastVersion,
            Some(ProblemCode::AccountFull) => Self::AccountFull,
            Some(ProblemCode::PageTooLarge | ProblemCode::PageNotValid) => {
                Self::Refused(problem.detail.clone())
            }
            Some(ProblemCode::NewerSave) => Self::Server,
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
    /// The only person in whose name it is asked, once it is asked for one.
    person: Option<Uuid>,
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
            person: None,
            origin: configuration.pages_origin.clone(),
            repaint,
        }
    }

    /// The server for what the person who is signed in began. It is over for
    /// everybody else who signs in.
    fn for_this_person(mut self) -> Self {
        self.person = self.access.now().and_then(|now| now.account);
        self
    }

    /// Who is signed in, if this server is asked in their name.
    fn signed_in(&self) -> Option<SignedIn> {
        self.access.now().filter(|now| now.is(self.person))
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
        let mut held = self.signed_in();
        let mut renewed = false;
        loop {
            let Some(signed_in) = held else {
                return Err(Failure::SignedOut);
            };
            let bearer = BearerToken::new(&signed_in.token).map_err(|_| Failure::SignedOut)?;
            match call(&self.cloud, &bearer).await {
                Ok(answer) => return Ok(answer.into_body()),
                Err(error) if error.status() == Some(401) && !renewed => {
                    renewed = true;
                    held = self.access.renewed(&signed_in).await;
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
pub(crate) fn beside<F>(work: impl FnOnce() -> F + Send + 'static)
where
    F: Future<Output = ()> + 'static,
{
    let started = std::thread::Builder::new()
        .name("rspice-cloud-work".to_owned())
        .spawn(move || {
            match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(work()),
                Err(error) => log::error!("work for the cloud did not start: {error}"),
            }
        });
    if let Err(error) = started {
        log::error!("work for the cloud did not start: {error}");
    }
}

/// Run `work` between the page's frames.
#[cfg(target_arch = "wasm32")]
pub(crate) fn beside<F>(work: impl FnOnce() -> F + Send + 'static)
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

#[cfg(test)]
mod tests {
    use rspice_cloud_client::ClientConfig;

    use super::*;

    /// What one person began is not finished in the name of the next.
    #[test]
    fn a_page_on_its_way_is_not_sent_by_somebody_else() {
        let access = Access::default();
        let client =
            ClientConfig::loopback_development("http://127.0.0.1:9", "http://127.0.0.1:10");
        let (ada, max) = (Uuid::from_u128(1), Uuid::from_u128(2));
        access.put(Some(ada), Some("ada"));
        let server = Server {
            cloud: CloudClient::new(client.unwrap()).unwrap(),
            access: access.clone(),
            person: None,
            origin: String::new(),
            repaint: None,
        }
        .for_this_person();
        assert!(server.signed_in().is_some());
        access.put(None, None);
        assert!(server.signed_in().is_none());
        access.put(Some(max), Some("max"));
        assert!(server.signed_in().is_none());
        access.put(Some(ada), Some("ada again"));
        assert!(
            server
                .signed_in()
                .is_some_and(|now| now.token == "ada again")
        );
    }
}
