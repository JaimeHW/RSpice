//! Keeping one live session with the server.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt as _;
use futures_util::future::{Either, select};
use futures_util::stream::FuturesUnordered;
use rspice_cloud_client::contract::{
    DeliveredLiveFrame, LIVE_CLOSE_LEFT, LiveFrameClass, LiveSession, LiveSessionAdmission,
    LiveSessionCapability, LiveSessionPolicy, LiveSessionTicketProtocol, SentLiveFrame,
    UpdateLiveSessionParticipantRequest,
};
use rspice_cloud_client::{BearerToken, CloudClient, CloudError, IdempotencyKey};
use rspice_cloud_live::{Guest, Host, Seat, Uuid};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::{mpsc, watch};

use super::socket::{self, Incoming};
use super::{Ask, Choices, Facts, Person, Phase, Shared, Side};
use crate::services::access::SignedIn;
use crate::services::pause::pause;

/// How long a connection may take before it is tried again.
const CONNECTING: Duration = Duration::from_secs(15);
/// The server says something every 20 seconds. A connection that is silent for
/// this long is gone.
const SILENCE: Duration = Duration::from_secs(60);
/// How often the engine looks at the time.
const TICK: Duration = Duration::from_millis(100);
/// How long the server is waited for when the session is ended or left.
const FINISHING: Duration = Duration::from_secs(10);

const NOT_REACHED: &str = "RSpice Cloud could not be reached. Check your connection and try again.";

pub(super) enum Opening {
    Host { choices: Choices, highest_id: u64 },
    Join(String),
}

type Task<T> = Pin<Box<dyn Future<Output = T>>>;

/// Why a connection is gone.
enum Break {
    /// The session is over, and why.
    Over(String),
    /// It is made again, at once when only the server started anew.
    Again { at_once: bool },
}

/// The server's answer to one request.
enum Answer {
    /// The session as it is now.
    Session(Box<LiveSession>),
    NewCode(Box<LiveSession>, String),
    /// The request is done; the session is to be read again.
    Done,
    /// The request was refused, in words for the person.
    Refused(String),
    /// The session is over or has this person in it no more.
    Gone,
    /// The session could not be read just now.
    NotRead,
}

pub(super) struct Driver {
    shared: Arc<Shared>,
    api_origin: String,
    access: watch::Receiver<Option<SignedIn>>,
    asks: mpsc::UnboundedReceiver<Ask>,
}

/// A session that the server has opened.
struct Held {
    id: Uuid,
    me: Seat,
    /// Names the session the host opened, to ask for another code of it.
    key: Option<String>,
    /// For the first connection. Every later one asks for its own.
    ticket: Option<LiveSessionTicketProtocol>,
}

impl Driver {
    pub(super) fn new(
        shared: Arc<Shared>,
        api_origin: String,
        access: watch::Receiver<Option<SignedIn>>,
        asks: mpsc::UnboundedReceiver<Ask>,
    ) -> Self {
        Self {
            shared,
            api_origin,
            access,
            asks,
        }
    }

    pub(super) fn refuse(&self, why: &str) {
        self.shared.state().phase = Phase::Over(why.to_owned());
        self.shared.repaint();
    }

    pub(super) async fn run(mut self, cloud: CloudClient, opening: Opening) {
        let Some(access) = self.access.borrow_and_update().clone() else {
            self.refuse("Sign in first.");
            return;
        };
        let (Some(account), Some(_)) = (access.account, &access.token) else {
            self.refuse(NOT_REACHED);
            return;
        };
        let why = match open(&self.shared, &cloud, account, &access, opening).await {
            Ok(held) => self.hold(cloud, access, held).await,
            Err(why) => why,
        };
        self.refuse(&why);
    }

    /// Keep the session until it is over, and say why it is.
    async fn hold(&mut self, cloud: CloudClient, mut access: SignedIn, mut held: Held) -> String {
        let hosting = held.key.is_some();
        let mut connection: Option<Task<Break>> = None;
        let mut connect_at = Duration::ZERO;
        let mut attempts = 0;
        let mut requests: FuturesUnordered<Task<Answer>> = FuturesUnordered::new();
        let mut reading = false;
        let mut read_at = self.shared.now() + self.between_reads();
        loop {
            let now = self.shared.now();
            let let_in = self.shared.state().phase == Phase::Open;
            if let_in && connection.is_none() && now >= connect_at {
                connection = Some(Box::pin(carry(
                    Arc::clone(&self.shared),
                    cloud.clone(),
                    self.api_origin.clone(),
                    access.clone(),
                    held.id,
                    held.me.app,
                    held.ticket.take(),
                )));
            }
            if !reading && now >= read_at {
                reading = true;
                read_at = Duration::MAX;
                requests.push(Box::pin(read(cloud.clone(), access.clone(), held.id)));
            }
            let mut wake = if reading { now + TICK * 50 } else { read_at };
            if let_in && connection.is_none() {
                wake = wake.min(connect_at);
            }
            let connected = async {
                match connection.as_mut() {
                    Some(connection) => connection.await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                gone = connected => {
                    connection = None;
                    let was_connected = {
                        let mut state = self.shared.state();
                        let connected = state.side.as_ref().is_some_and(Side::connected);
                        match state.side.as_mut() {
                            Some(Side::Host(host)) => host.disconnect(),
                            Some(Side::Guest(guest)) => guest.disconnect(),
                            None => {}
                        }
                        connected
                    };
                    self.shared.repaint();
                    match gone {
                        Break::Over(why) => return why,
                        Break::Again { at_once } => {
                            attempts = if was_connected { 0 } else { attempts + 1 };
                            connect_at = self.shared.now() + until_next(attempts, at_once);
                            // Whether the session is still there shows when it is read.
                            read_at = self.shared.now();
                        }
                    }
                }
                Some(answer) = requests.next(), if !requests.is_empty() => {
                    match answer {
                        Answer::Session(session) => {
                            reading = false;
                            read_at = read_at.min(self.shared.now() + self.between_reads());
                            if !self.show(&session, held.me.account, None) {
                                return self.over_for(hosting, "removed by the host");
                            }
                        }
                        Answer::NewCode(session, code) => {
                            self.show(&session, held.me.account, Some(code));
                            if session.id != held.id {
                                // The session was too old; this is a new one.
                                held.id = session.id;
                                connection = None;
                                connect_at = Duration::ZERO;
                                if let Some(Side::Host(host)) = self.shared.state().side.as_mut() {
                                    host.disconnect();
                                }
                            }
                        }
                        Answer::Done => read_at = Duration::ZERO,
                        Answer::Refused(why) => {
                            self.shared.state().notice = Some(why);
                            read_at = Duration::ZERO;
                        }
                        Answer::Gone => return self.over_for(hosting, ""),
                        Answer::NotRead => {
                            reading = false;
                            read_at = read_at.min(self.shared.now() + self.between_reads());
                        }
                    }
                    self.shared.repaint();
                }
                ask = self.asks.recv() => match ask {
                    None | Some(Ask::Finish) => {
                        finish(&self.shared, &cloud, &access, &held, connection).await;
                        return if hosting {
                            "You ended the live session.".to_owned()
                        } else {
                            "You left the live session.".to_owned()
                        };
                    }
                    Some(ask) => {
                        self.shared.state().notice = None;
                        requests.push(Box::pin(answer(
                            cloud.clone(),
                            access.clone(),
                            held.id,
                            held.key.clone(),
                            held.me.app,
                            self.choices(),
                            ask,
                        )));
                    }
                },
                _ = self.access.changed() => {
                    let current = self.access.borrow_and_update().clone();
                    match current {
                        Some(current) if current.account == access.account => access = current,
                        _ => {
                            finish(&self.shared, &cloud, &access, &held, connection).await;
                            return "You signed out, so the live session is over for you.".to_owned();
                        }
                    }
                }
                () = self.shared.people.notified() => read_at = Duration::ZERO,
                () = pause(wake.saturating_sub(now)) => {}
            }
        }
    }

    /// The connection tells when somebody comes or goes, so the session is
    /// read again mostly for what no connection tells: who waits to be let in.
    fn between_reads(&self) -> Duration {
        let state = self.shared.state();
        Duration::from_secs(match state.phase {
            Phase::Open if !state.hosting => 15,
            Phase::Open => 5,
            _ => 3,
        })
    }

    fn choices(&self) -> Option<Choices> {
        self.shared
            .state()
            .facts
            .as_ref()
            .map(|facts| facts.choices)
    }

    /// Take over what the server says of the session. Says whether this
    /// person is still in it.
    fn show(&self, session: &LiveSession, me: Uuid, code: Option<String>) -> bool {
        let mut state = self.shared.state();
        let code = code.or_else(|| state.facts.take().and_then(|facts| facts.code));
        show(&mut state, session, me, code)
    }

    fn over_for(&self, hosting: bool, reason: &str) -> String {
        let state = self.shared.state();
        let host = state.facts.as_ref().map_or("The host", Facts::host);
        over(reason, hosting, host)
    }
}

/// How long to wait before the connection is made again. It differs from app to app,
/// so that not everybody comes back in the same moment.
fn until_next(attempts: u32, at_once: bool) -> Duration {
    let base = match attempts {
        _ if at_once && attempts < 2 => 200,
        0 | 1 => 500,
        2 => 1_000,
        3 => 2_000,
        4 => 4_000,
        _ => 5_000,
    };
    let part = u64::from(Uuid::new_v4().as_bytes()[0]);
    Duration::from_millis(base / 2 + base * part / 255)
}

fn show(state: &mut super::State, session: &LiveSession, me: Uuid, code: Option<String>) -> bool {
    let mut admission = None;
    let people = session
        .participants
        .iter()
        .enumerate()
        .filter(|(_, person)| {
            if person.principal_id == me {
                admission = Some(person.admission);
            }
            person.admission != LiveSessionAdmission::Removed
        })
        .map(|(place, person)| {
            let host = person.principal_id == session.host_principal_id;
            Person {
                account: person.principal_id,
                name: person.display_name.clone(),
                place,
                host,
                me: person.principal_id == me,
                waits: person.admission == LiveSessionAdmission::Pending,
                may_edit: host || person.capability == LiveSessionCapability::Edit,
            }
        })
        .collect();
    state.facts = Some(Facts {
        code,
        choices: Choices {
            host_lets_in: session.policy.approve_joins,
            guests_edit: session.policy.default_capability == LiveSessionCapability::Edit,
            guests_keep_copy: session.policy.allow_save_copy,
        },
        people,
        since: OffsetDateTime::parse(&session.created_at, &Rfc3339)
            .ok()
            .and_then(|began| u64::try_from(began.unix_timestamp_nanos() / 1_000_000).ok()),
    });
    state.phase = match admission {
        Some(LiveSessionAdmission::Admitted) => Phase::Open,
        _ => Phase::WaitsForHost,
    };
    matches!(
        admission,
        Some(LiveSessionAdmission::Admitted | LiveSessionAdmission::Pending)
    )
}

fn policy(choices: Choices) -> LiveSessionPolicy {
    LiveSessionPolicy {
        default_capability: capability(choices.guests_edit),
        approve_joins: choices.host_lets_in,
        allow_save_copy: choices.guests_keep_copy,
    }
}

const fn capability(may_edit: bool) -> LiveSessionCapability {
    if may_edit {
        LiveSessionCapability::Edit
    } else {
        LiveSessionCapability::View
    }
}

/// Why the session is over, for the person who reads it.
fn over(reason: &str, hosting: bool, host: &str) -> String {
    match (reason, hosting) {
        ("the host ended the session", false) => format!("{host} ended the live session."),
        ("removed by the host", false) => format!("{host} removed you from the live session."),
        ("the session reached its longest length", true) => {
            "The live session reached its longest length and has ended. You can start another one."
                .to_owned()
        }
        ("the session reached its longest length", false) => {
            "The live session reached its longest length and has ended.".to_owned()
        }
        ("the host did not come back", true) => {
            "The live session has ended because this computer was not connected for ten minutes. \
             You can start another one."
                .to_owned()
        }
        ("the host did not come back", false) => {
            format!("The live session has ended because {host} did not come back.")
        }
        _ => "The live session has ended.".to_owned(),
    }
}

/// What to say when the server did not do what it was asked.
fn refusal(error: &CloudError) -> String {
    match error {
        CloudError::Problem { details, .. } if details.status == 401 => {
            "The server does not know your sign-in any more. Sign in again.".to_owned()
        }
        CloudError::Problem { details, .. } => details.detail.clone(),
        CloudError::Transport { .. } => NOT_REACHED.to_owned(),
        _ => "RSpice Cloud gave an answer that this version of RSpice does not understand. \
              Install the newest version."
            .to_owned(),
    }
}

/// Whether the plan of this person does not include live sessions any more.
/// Reading the session does not tell.
fn without_plan(error: &CloudError) -> bool {
    matches!(
        error,
        CloudError::Problem { details, .. }
            if details.kind.ends_with("/plan-without-live-sessions")
    )
}

fn token(access: &SignedIn) -> Result<BearerToken<'_>, String> {
    BearerToken::new(access.token.as_deref().unwrap_or_default())
        .map_err(|_| "The server does not know your sign-in any more. Sign in again.".to_owned())
}

/// Have the server open the session, or accept the code.
async fn open(
    shared: &Shared,
    cloud: &CloudClient,
    account: Uuid,
    access: &SignedIn,
    opening: Opening,
) -> Result<Held, String> {
    let me = Seat {
        account,
        app: Uuid::now_v7(),
    };
    let token = token(access)?;
    match opening {
        Opening::Host {
            choices,
            highest_id,
        } => {
            let key = Uuid::now_v7().to_string();
            let created = cloud
                .create_live_session_idempotent(
                    &token,
                    &IdempotencyKey::new(&key)
                        .map_err(|_| "The session has no name.".to_owned())?,
                    policy(choices),
                    me.app,
                )
                .await
                .map_err(|error| refusal(&error))?
                .into_body();
            let mut state = shared.state();
            state.side = Some(Side::Host(Host::new(me, highest_id)));
            show(
                &mut state,
                &created.session,
                me.account,
                Some(created.join_code),
            );
            drop(state);
            shared.repaint();
            Ok(Held {
                id: created.session.id,
                me,
                key: Some(key),
                ticket: Some(created.ticket),
            })
        }
        Opening::Join(code) => {
            let joined = cloud
                .join_live_session(&token, &code, me.app)
                .await
                .map_err(|error| match error.status() {
                    Some(404) => {
                        "No live session has this code. Ask the host for the code that their \
                         window shows now."
                            .to_owned()
                    }
                    _ => refusal(&error),
                })?
                .into_body();
            let mut state = shared.state();
            state.side = Some(Side::Guest(Guest::new(me)));
            show(&mut state, &joined.session, me.account, None);
            drop(state);
            shared.repaint();
            Ok(Held {
                id: joined.session.id,
                me,
                key: None,
                ticket: joined.ticket,
            })
        }
    }
}

async fn read(cloud: CloudClient, access: SignedIn, session: Uuid) -> Answer {
    let Ok(token) = token(&access) else {
        return Answer::NotRead;
    };
    match cloud.get_live_session(&token, session).await {
        Ok(session) => Answer::Session(Box::new(session.into_body())),
        Err(error) if matches!(error.status(), Some(403 | 404 | 410)) => Answer::Gone,
        Err(_) => Answer::NotRead,
    }
}

/// Ask the server for what the host chose.
#[allow(clippy::too_many_arguments, reason = "one request owns what it needs")]
async fn answer(
    cloud: CloudClient,
    access: SignedIn,
    session: Uuid,
    key: Option<String>,
    app: Uuid,
    choices: Option<Choices>,
    ask: Ask,
) -> Answer {
    let token = match token(&access) {
        Ok(token) => token,
        Err(why) => return Answer::Refused(why),
    };
    let done = match ask {
        Ask::NewCode => {
            let (Some(key), Some(choices)) = (key, choices) else {
                return Answer::Done;
            };
            let Ok(key) = IdempotencyKey::new(&key) else {
                return Answer::Done;
            };
            return match cloud
                .create_live_session_idempotent(&token, &key, policy(choices), app)
                .await
            {
                Ok(created) => {
                    let created = created.into_body();
                    Answer::NewCode(Box::new(created.session), created.join_code)
                }
                Err(error) => Answer::Refused(refusal(&error)),
            };
        }
        Ask::Choose(choices) => cloud
            .update_live_session_policy(&token, session, policy(choices))
            .await
            .map(drop),
        Ask::LetIn(person) => cloud
            .approve_live_session_participant(&token, session, person)
            .await
            .map(drop),
        Ask::Remove(person) => cloud
            .remove_live_session_participant(&token, session, person)
            .await
            .map(drop),
        Ask::MayEdit(person, may_edit) => cloud
            .update_live_session_participant(
                &token,
                session,
                person,
                &UpdateLiveSessionParticipantRequest {
                    capability: capability(may_edit),
                },
            )
            .await
            .map(drop),
        Ask::Finish => return Answer::Done,
    };
    match done {
        Ok(()) => Answer::Done,
        // Whoever it was about has gone in the meantime.
        Err(error) if error.status() == Some(404) => Answer::Done,
        Err(error) => Answer::Refused(refusal(&error)),
    }
}

/// End the session when this app hosts it, and close the connection as one
/// that is left on purpose.
async fn finish(
    shared: &Shared,
    cloud: &CloudClient,
    access: &SignedIn,
    held: &Held,
    connection: Option<Task<Break>>,
) {
    shared.leave.notify_one();
    let ended = async {
        if held.key.is_none() {
            return;
        }
        for _ in 0..3 {
            let Ok(token) = token(access) else {
                return;
            };
            match cloud.end_live_session(&token, held.id).await {
                Err(CloudError::Transport { .. }) => {
                    pause(Duration::from_millis(500)).await;
                }
                _ => return,
            }
        }
    };
    let closed = async {
        if let Some(connection) = connection {
            connection.await;
        }
    };
    let both = std::pin::pin!(futures_util::future::join(ended, closed));
    select(both, std::pin::pin!(pause(FINISHING))).await;
}

/// Connect to the session and carry messages until the connection is gone.
async fn carry(
    shared: Arc<Shared>,
    cloud: CloudClient,
    api_origin: String,
    access: SignedIn,
    session: Uuid,
    app: Uuid,
    ticket: Option<LiveSessionTicketProtocol>,
) -> Break {
    const AGAIN: Break = Break::Again { at_once: false };
    let ticket = match ticket {
        Some(ticket) => ticket,
        None => {
            let Ok(token) = token(&access) else {
                return AGAIN;
            };
            match cloud.issue_live_session_ticket(&token, session, app).await {
                Ok(ticket) => ticket.into_body(),
                Err(error) if without_plan(&error) => return Break::Over(refusal(&error)),
                // Reading the session tells whether it is over.
                Err(_) => return AGAIN,
            }
        }
    };
    let connecting = std::pin::pin!(socket::connect(
        &api_origin,
        &ticket.websocket_endpoint,
        &ticket.ticket_protocol,
    ));
    let limit = std::pin::pin!(pause(CONNECTING));
    let (mut writer, mut reader) = match select(connecting, limit).await {
        Either::Left((Some(connection), _)) => connection,
        _ => return AGAIN,
    };

    let reads = async {
        loop {
            let silence = std::pin::pin!(pause(SILENCE));
            let Either::Left((heard, _)) = select(std::pin::pin!(reader.next()), silence).await
            else {
                return AGAIN;
            };
            match heard {
                Incoming::Message(bytes) => {
                    let now = shared.now();
                    match shared.state().side.as_mut() {
                        Some(Side::Host(host)) => host.receive(&bytes, now),
                        Some(Side::Guest(guest)) => guest.receive(&bytes),
                        None => {}
                    }
                    if DeliveredLiveFrame::decode(&bytes)
                        .is_some_and(|frame| frame.class == LiveFrameClass::Arrival)
                    {
                        shared.people.notify_one();
                    }
                    shared.to_send.notify_one();
                    shared.repaint();
                }
                Incoming::Closed { code, reason } => return closed(&shared, code, &reason),
            }
        }
    };
    let writes = async {
        loop {
            let outgoing = {
                let now = shared.now();
                match shared.state().side.as_mut() {
                    Some(Side::Host(host)) => {
                        host.tick(now);
                        host.next_outgoing()
                    }
                    Some(Side::Guest(guest)) => {
                        guest.tick(now);
                        guest.next_outgoing()
                    }
                    None => None,
                }
            };
            match outgoing {
                Some(outgoing) => {
                    let message = SentLiveFrame {
                        class: outgoing.class,
                        to: outgoing.to,
                        content: &outgoing.content,
                    }
                    .encode();
                    if !writer.send(message).await {
                        return;
                    }
                }
                None => {
                    let more = std::pin::pin!(shared.to_send.notified());
                    select(more, std::pin::pin!(pause(TICK))).await;
                }
            }
        }
    };
    tokio::select! {
        gone = reads => gone,
        () = writes => AGAIN,
        () = shared.leave.notified() => {
            socket::close(writer, reader, LIVE_CLOSE_LEFT).await;
            AGAIN
        }
    }
}

/// What the server's reason to close the connection means.
fn closed(shared: &Shared, code: Option<u16>, reason: &str) -> Break {
    match code {
        Some(LIVE_CLOSE_LEFT) => {
            let state = shared.state();
            let host = state.facts.as_ref().map_or("The host", Facts::host);
            Break::Over(over(reason, state.hosting, host))
        }
        Some(1008) => Break::Over("Your account may not be in this live session.".to_owned()),
        Some(1002 | 1003 | 1007 | 1009) => Break::Over(
            "The server does not understand this version of RSpice. Install the newest version."
                .to_owned(),
        ),
        Some(1012) => Break::Again { at_once: true },
        _ => Break::Again { at_once: false },
    }
}
