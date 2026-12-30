//! Live sessions: one project that several people work on at once.
//!
//! A [`LiveSession`] is a session as the application holds it, from the moment
//! somebody starts or joins one. A driver of its own keeps the connection to
//! the server, makes it again when it breaks, and asks the server what the
//! person chose. The driver is a thread on the desktop and a task in the
//! browser, and it feeds what arrives to the session's engine without waiting
//! for the window, so that a hidden or busy window still serves the others.

mod driver;
#[cfg_attr(not(target_arch = "wasm32"), path = "live_sessions/socket_native.rs")]
#[cfg_attr(target_arch = "wasm32", path = "live_sessions/socket_browser.rs")]
mod socket;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rspice_cloud_client::CloudClient;
use rspice_cloud_live::{Guest, Host, Uuid};
use tokio::sync::{Notify, mpsc};

use super::access::Access;
use super::cloud_account::client_config;
use super::cloud_account::config::CloudAccountConfig;
use crate::time_compat::Instant;

/// What the host chooses for everybody who joins.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Choices {
    /// The host lets each person in, instead of everybody with the code.
    pub host_lets_in: bool,
    pub guests_edit: bool,
    pub guests_keep_copy: bool,
}

impl Default for Choices {
    /// The host lets people in, they work along, and nothing stays with them.
    fn default() -> Self {
        Self {
            host_lets_in: true,
            guests_edit: true,
            guests_keep_copy: false,
        }
    }
}

/// Somebody who has joined, or waits to be let in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Person {
    pub account: Uuid,
    pub name: String,
    /// How many people had joined or asked to join before them, whoever has
    /// left since. It is the same in every window.
    pub place: usize,
    pub host: bool,
    pub me: bool,
    pub waits: bool,
    pub may_edit: bool,
}

/// What the server says of the session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Facts {
    /// The code that others join with. Only the host's app has it.
    pub code: Option<String>,
    pub choices: Choices,
    pub people: Vec<Person>,
    /// When the session began, in milliseconds since 1970.
    pub since: Option<u64>,
}

impl Facts {
    /// The host's name.
    pub fn host(&self) -> &str {
        self.people
            .iter()
            .find(|person| person.host)
            .map_or("The host", |person| &person.name)
    }

    pub fn name(&self, account: Uuid) -> Option<&str> {
        self.people
            .iter()
            .find(|person| person.account == account)
            .map(|person| person.name.as_str())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Phase {
    /// The server is asked to open the session or to accept the code.
    Opening,
    /// The host has not let this person in yet.
    WaitsForHost,
    Open,
    /// The session is over, and why.
    Over(String),
}

/// The side of the session that this app is on.
pub enum Side {
    Host(Host),
    Guest(Guest),
}

impl Side {
    pub fn connected(&self) -> bool {
        match self {
            Self::Host(host) => host.connected(),
            Self::Guest(guest) => guest.connected(),
        }
    }
}

/// The session as the driver and the window share it.
pub struct State {
    pub phase: Phase,
    pub hosting: bool,
    pub facts: Option<Facts>,
    /// Why the last thing that the person asked of the server did not happen.
    pub notice: Option<String>,
    /// There once the server has opened the session.
    pub side: Option<Side>,
}

/// What a person can ask of the server during a session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Ask {
    NewCode,
    Choose(Choices),
    LetIn(Uuid),
    /// Take somebody out, or refuse somebody who waits.
    Remove(Uuid),
    MayEdit(Uuid, bool),
    /// End the session when this app hosts it, and leave it otherwise.
    Finish,
}

struct Shared {
    state: Mutex<State>,
    began: Instant,
    /// The engine may have something to send.
    to_send: Notify,
    /// The server said that somebody came, went or may do something else.
    people: Notify,
    /// The connection is to close as one that is left on purpose.
    leave: Notify,
    repaint: Option<egui::Context>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Duration {
        self.began.elapsed()
    }

    fn repaint(&self) {
        if let Some(repaint) = &self.repaint {
            repaint.request_repaint();
        }
    }
}

/// A session that this app hosts or has joined.
pub struct LiveSession {
    shared: Arc<Shared>,
    asks: mpsc::UnboundedSender<Ask>,
    #[cfg(not(target_arch = "wasm32"))]
    finished: Option<std::sync::mpsc::Receiver<()>>,
}

impl LiveSession {
    /// Host a session for a project in which no object has an id above
    /// `highest_id`.
    pub(crate) fn start(connector: &Connector, choices: Choices, highest_id: u64) -> Self {
        let opening = driver::Opening::Host {
            choices,
            highest_id,
        };
        Self::open(connector, true, opening)
    }

    pub(crate) fn join(connector: &Connector, code: String) -> Self {
        Self::open(connector, false, driver::Opening::Join(code))
    }

    fn open(connector: &Connector, hosting: bool, opening: driver::Opening) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                phase: Phase::Opening,
                hosting,
                facts: None,
                notice: None,
                side: None,
            }),
            began: Instant::now(),
            to_send: Notify::new(),
            people: Notify::new(),
            leave: Notify::new(),
            repaint: connector.repaint.clone(),
        });
        let (asks, received) = mpsc::unbounded_channel();
        let driver = driver::Driver::new(
            Arc::clone(&shared),
            connector.configuration.api_origin.clone(),
            connector.access.follow(),
            received,
        );
        let configuration = connector.configuration.clone();
        let run = move || async move {
            match client_config(&configuration)
                .ok()
                .and_then(|config| CloudClient::new(config).ok())
            {
                Some(cloud) => driver.run(cloud, opening).await,
                None => driver.refuse("This version of RSpice has no address of the server."),
            }
        };
        #[cfg(target_arch = "wasm32")]
        {
            wasm_bindgen_futures::spawn_local(run());
            Self { shared, asks }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (done, finished) = std::sync::mpsc::channel();
            let started = std::thread::Builder::new()
                .name("rspice-live-session".to_owned())
                .spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build();
                    if let Ok(runtime) = runtime {
                        runtime.block_on(run());
                    }
                    let _ = done.send(());
                });
            if started.is_err() {
                shared.state().phase =
                    Phase::Over("This computer could not start the live session.".to_owned());
            }
            Self {
                shared,
                asks,
                finished: Some(finished),
            }
        }
    }

    /// A session in `state` that no driver keeps, to draw a window in a state
    /// that takes a server to reach.
    #[cfg(any(test, feature = "test-support"))]
    pub fn standing(state: State) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(state),
                began: Instant::now(),
                to_send: Notify::new(),
                people: Notify::new(),
                leave: Notify::new(),
                repaint: None,
            }),
            asks: mpsc::unbounded_channel().0,
            #[cfg(not(target_arch = "wasm32"))]
            finished: None,
        }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.shared.state()
    }

    /// Work with the session's engine. What it then has to say is sent.
    pub fn with<R>(&self, work: impl FnOnce(&mut State, Duration) -> R) -> R {
        let now = self.shared.now();
        let result = work(&mut self.shared.state(), now);
        self.shared.to_send.notify_one();
        result
    }

    pub fn ask(&self, ask: Ask) {
        let _ = self.asks.send(ask);
    }

    /// End the session when this app hosts it, and leave it otherwise.
    pub fn finish(&self) {
        self.ask(Ask::Finish);
    }

    /// Why the session is over, once it is.
    pub fn over(&self) -> Option<String> {
        match &self.state().phase {
            Phase::Over(why) => Some(why.clone()),
            _ => None,
        }
    }

    /// The time as the session's engine counts it.
    pub fn now(&self) -> Duration {
        self.shared.now()
    }

    /// The window to draw again when something changed.
    pub fn repaint(&self) -> Option<egui::Context> {
        self.shared.repaint.clone()
    }

    pub fn host(&self) -> String {
        let state = self.state();
        state
            .facts
            .as_ref()
            .map_or("The host", Facts::host)
            .to_owned()
    }

    pub fn name(&self, account: Uuid) -> String {
        let state = self.state();
        let name = state.facts.as_ref().and_then(|facts| facts.name(account));
        name.unwrap_or("Somebody").to_owned()
    }

    pub fn guests_keep_copy(&self) -> bool {
        let state = self.state();
        (state.facts.as_ref()).is_some_and(|facts| facts.choices.guests_keep_copy)
    }

    /// End or leave the session before the program goes, and wait a moment
    /// for the server to hear of it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn finish_now(&mut self) {
        const LONGEST: Duration = Duration::from_secs(3);
        self.ask(Ask::Finish);
        if let Some(finished) = self.finished.take() {
            let _ = finished.recv_timeout(LONGEST);
        }
    }
}

/// What it takes to open a session: the server's address and the account.
pub(crate) struct Connector {
    configuration: CloudAccountConfig,
    access: Access,
    repaint: Option<egui::Context>,
}

impl Connector {
    pub(crate) fn new(
        configuration: CloudAccountConfig,
        access: Access,
        repaint: Option<egui::Context>,
    ) -> Self {
        Self {
            configuration,
            access,
            repaint,
        }
    }
}
