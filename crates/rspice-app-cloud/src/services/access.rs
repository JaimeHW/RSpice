//! Who is signed in, and the access token of the moment.
//!
//! The account's service keeps both current. Everything that asks the server
//! beside it takes them from here: the requests about published pages, and the
//! live session.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::future::{Either, select};
use rspice_cloud_live::Uuid;
use tokio::sync::watch;

use super::pause::pause;

/// How long a request waits for the account's service to renew the token.
const RENEWAL: Duration = Duration::from_secs(20);
/// The same for the first token since RSpice started. Without a connection
/// there is none, and the request is repeated.
const FIRST: Duration = Duration::from_secs(5);

/// Somebody who is signed in.
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct SignedIn {
    /// `None` until the server has said who it is.
    pub account: Option<Uuid>,
    /// `None` until the server is reached for the first time since RSpice
    /// started.
    pub token: Option<String>,
}

impl SignedIn {
    /// Whether this is `person`, as far as both are known.
    pub fn is(&self, person: Option<Uuid>) -> bool {
        self.account.is_none() || person.is_none() || self.account == person
    }
}

struct Shared {
    held: watch::Sender<Option<SignedIn>>,
    renew: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// Whether the account's service was asked for a token and has not
    /// answered yet.
    asked: AtomicBool,
}

/// Where the account's service puts the token, and the others take it.
#[derive(Clone)]
pub(crate) struct Access(Arc<Shared>);

impl Default for Access {
    fn default() -> Self {
        Self(Arc::new(Shared {
            held: watch::Sender::new(None),
            renew: Mutex::default(),
            asked: AtomicBool::default(),
        }))
    }
}

impl Access {
    /// How a request asks for a new token.
    pub fn renew_with(&self, renew: impl Fn() + Send + 'static) {
        *(self.0.renew.lock()).unwrap_or_else(PoisonError::into_inner) = Some(Box::new(renew));
    }

    /// The account and the token that count from now on. Without both nobody
    /// is signed in.
    pub fn put(&self, account: Option<Uuid>, token: Option<&str>) {
        self.0.asked.store(false, Ordering::Relaxed);
        let now = (account.is_some() || token.is_some()).then(|| SignedIn {
            account,
            token: token.map(str::to_owned),
        });
        self.0.held.send_if_modified(|held| {
            let new = *held != now;
            if new {
                *held = now;
            }
            new
        });
    }

    pub fn now(&self) -> Option<SignedIn> {
        self.0.held.borrow().clone()
    }

    /// The token of the moment, and every later one.
    pub fn follow(&self) -> watch::Receiver<Option<SignedIn>> {
        self.0.held.subscribe()
    }

    /// Have the token renewed that the server refused `held`, or that it does
    /// not have yet, and wait for it. `None` when none came, or that person is
    /// not signed in any more.
    pub async fn renewed(&self, held: &SignedIn) -> Option<SignedIn> {
        let mut follow = self.follow();
        let is_new = |now: &Option<SignedIn>| !matches!(now, Some(now) if now.token == held.token);
        let is_old = !is_new(&follow.borrow());
        if is_old
            && let Some(renew) = &*(self.0.renew.lock()).unwrap_or_else(PoisonError::into_inner)
            && !self.0.asked.swap(true, Ordering::Relaxed)
        {
            renew();
        }
        let most = if held.token.is_some() { RENEWAL } else { FIRST };
        let new = std::pin::pin!(follow.wait_for(is_new));
        let Either::Left((Ok(now), _)) = select(new, std::pin::pin!(pause(most))).await else {
            return None;
        };
        now.clone().filter(|now| now.is(held.account))
    }
}
