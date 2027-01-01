//! What everything beside the account asks the server through: in whose name,
//! how patiently, and what it answers when something is not done.
//!
//! The account's own executor answers one command at a time, and an upload
//! would hold it up for minutes. So pages and saved projects run beside it, on
//! a thread of their own, or in the browser as a task of their own. The
//! executor shares the access token of the moment and renews it when a request
//! finds it refused.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rspice_cloud_client::contract::{NewerSave, ProblemCode};
use rspice_cloud_client::{BearerToken, CloudClient, CloudError, CloudResponse};
use rspice_cloud_live::Uuid;

use super::access::{Access, SignedIn};
use super::cloud_account::config::CloudAccountConfig;
use super::pause::pause;

/// How long something on its way waits for a lost connection to come back.
pub(crate) const ON_ITS_WAY: Duration = Duration::from_secs(45);
/// The same for a request whose answer somebody waits for at a window.
pub(crate) const AT_A_WINDOW: Duration = Duration::from_secs(8);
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
    /// The account has no room: what the request needs, and what is free, in
    /// bytes.
    StorageFull {
        needs: u64,
        free: u64,
    },
    /// Too many versions in a day.
    TooManyVersions,
    /// Only one version of the page is open.
    LastVersion,
    /// Another computer saved a version of the project in the meantime.
    NewerSave(NewerSave),
    /// The person has no such page or project.
    NotFound,
    /// The server refused it, in its own words.
    Refused(String),
    /// The server failed.
    Server,
}

impl Failure {
    pub(crate) fn of(error: &CloudError) -> Self {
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
            Some(ProblemCode::AccountFull) => Self::StorageFull {
                needs: problem.needed_bytes.unwrap_or(0),
                free: problem.storage.map_or(0, |storage| {
                    storage.limit_bytes.saturating_sub(storage.used_bytes)
                }),
            },
            Some(ProblemCode::PageTooLarge | ProblemCode::PageNotValid) => {
                Self::Refused(problem.detail.clone())
            }
            Some(ProblemCode::NewerSave) => {
                (problem.newer_save.clone()).map_or(Self::Server, Self::NewerSave)
            }
            None => match problem.status {
                401 => Self::SignedOut,
                404 => Self::NotFound,
                408 | 429 | 502..=504 => Self::NoConnection,
                status => {
                    log::warn!(
                        "RSpice Cloud refused a request: {} ({status})",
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
    pub(crate) cloud: CloudClient,
    access: Access,
    /// The only person in whose name it is asked, once it is asked for one.
    person: Option<Uuid>,
    /// Where the pages are, without a slash at the end.
    origin: String,
    pub(crate) repaint: Option<egui::Context>,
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

    /// A server on this computer that nobody is signed in at yet.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn at(api: &str, files: &str) -> Self {
        let addresses = rspice_cloud_client::ClientConfig::loopback_development(api, files)
            .expect("both are addresses on this computer");
        Self {
            cloud: CloudClient::new(addresses).expect("the client needs nothing else"),
            access: Access::default(),
            person: None,
            origin: String::new(),
            repaint: None,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn sign_in_as(&self, person: Option<Uuid>) {
        let token = person.map(|person| person.to_string());
        self.access.put(person, token.as_deref());
    }

    /// The server for what the person who is signed in began. It is over for
    /// everybody else who signs in.
    pub(crate) fn for_this_person(mut self) -> Self {
        self.person = self.access.now().and_then(|now| now.account);
        self
    }

    /// Who is signed in, if this server is asked in their name.
    pub(crate) fn signed_in(&self) -> Option<SignedIn> {
        self.access.now().filter(|now| now.is(self.person))
    }

    /// Have the window draw what is new.
    pub(crate) fn draw(&self) {
        if let Some(ctx) = &self.repaint {
            ctx.request_repaint();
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
    /// Somebody who stays signed in and gets no token has no connection.
    pub(crate) async fn ask<T>(
        &self,
        call: impl AsyncFn(&CloudClient, &BearerToken<'_>) -> Result<CloudResponse<T>, CloudError>,
    ) -> Result<T, Failure> {
        let mut held = self.signed_in();
        let mut renewed = false;
        loop {
            let Some(signed_in) = held else {
                return Err(Failure::SignedOut);
            };
            if let Some(token) = &signed_in.token {
                let bearer = BearerToken::new(token).map_err(|_| Failure::SignedOut)?;
                match call(&self.cloud, &bearer).await {
                    Ok(answer) => return Ok(answer.into_body()),
                    Err(error) if error.status() == Some(401) && !renewed => renewed = true,
                    Err(error) => return Err(Failure::of(&error)),
                }
            }
            held = self.access.renewed(&signed_in).await;
            if held.is_none() && self.signed_in().is_some() {
                return Err(Failure::NoConnection);
            }
        }
    }

    /// [`Self::ask`], repeated for `most` while there is no answer.
    pub(crate) async fn ask_patiently<T>(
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
pub(crate) struct Patience {
    since: crate::time_compat::Instant,
    most: Duration,
    pause: Duration,
}

impl Patience {
    pub(crate) fn of(most: Duration) -> Self {
        Self {
            since: crate::time_compat::Instant::now(),
            most,
            pause: Duration::from_millis(500),
        }
    }

    /// Wait before the next attempt. False when it is time to give up.
    pub(crate) async fn goes_on(&mut self) -> bool {
        let left = self.most.saturating_sub(self.since.elapsed());
        if left.is_zero() {
            return false;
        }
        pause(self.pause.min(left)).await;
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
    use rspice_cloud_client::TransportFailure;

    use super::*;

    /// What one person began is not finished in the name of the next.
    #[test]
    fn what_is_on_its_way_is_not_sent_by_somebody_else() {
        let (ada, max) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let server = Server::at("http://127.0.0.1:9", "http://127.0.0.1:10");
        let access = server.access.clone();
        access.put(Some(ada), Some("ada"));
        let server = server.for_this_person();
        assert!(server.signed_in().is_some());
        access.put(None, None);
        assert!(server.signed_in().is_none());
        access.put(Some(max), Some("max"));
        assert!(server.signed_in().is_none());
        access.put(Some(ada), Some("ada again"));
        assert!(
            server
                .signed_in()
                .is_some_and(|now| now.token.as_deref() == Some("ada again"))
        );
    }

    /// Whoever waits at a window is told after the time that is meant, and not
    /// after one more long pause.
    #[test]
    fn the_last_attempt_is_made_when_the_time_is_up() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let most = Duration::from_millis(600);
        let mut patience = Patience::of(most);
        let mut pauses = 0;
        while runtime.block_on(patience.goes_on()) {
            pauses += 1;
        }
        assert!(pauses >= 2 && patience.since.elapsed() >= most);
        assert!(patience.since.elapsed() < Duration::from_millis(1_400));
    }

    /// RSpice can start without a connection. Whoever is signed in stays so,
    /// and a request asks for the first token by itself.
    #[test]
    fn a_request_gets_the_first_token_since_the_start() {
        let ada = Uuid::from_u128(1);
        let server = Server::at("http://127.0.0.1:9", "http://127.0.0.1:10");
        let access = server.access.clone();
        access.put(Some(ada), None);
        let server = server.for_this_person();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let ask = |server: &Server| {
            let sent = std::cell::Cell::new(0);
            let answer: Result<(), Failure> = runtime.block_on(server.ask(async |_, _| {
                sent.set(sent.get() + 1);
                Err(CloudError::Transport {
                    failure: TransportFailure::Connect,
                    status: None,
                    metadata: None,
                })
            }));
            (answer, sent.get())
        };
        assert_eq!(ask(&server), (Err(Failure::NoConnection), 0));

        let service = access.clone();
        access.renew_with(move || service.put(Some(ada), Some("ada")));
        assert_eq!(ask(&server).1, 1);

        access.put(Some(ada), None);
        let service = access.clone();
        access.renew_with(move || service.put(None, None));
        assert_eq!(ask(&server), (Err(Failure::SignedOut), 0));
    }
}
