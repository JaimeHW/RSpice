//! The access token, shared by the account's executor with the requests about
//! pages.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How long a request waits for the executor to renew the token.
const RENEWAL: Duration = Duration::from_secs(20);

/// The token of the moment.
pub(super) struct Token {
    pub text: String,
    /// Which one it is: a renewed token has a higher number.
    pub number: u64,
}

#[derive(Default)]
struct Held {
    token: Option<String>,
    number: u64,
    renew: Option<Box<dyn Fn() + Send>>,
}

/// Where the executor puts the token and the requests about pages take it.
#[derive(Clone, Default)]
pub(crate) struct Access(Arc<Mutex<Held>>);

impl Access {
    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How a request asks for a new token.
    pub(crate) fn renew_with(&self, renew: impl Fn() + Send + 'static) {
        self.held().renew = Some(Box::new(renew));
    }

    /// The executor has a new token, or none any more.
    pub(crate) fn put(&self, token: Option<&str>) {
        let mut held = self.held();
        held.token = token.map(str::to_owned);
        held.number += 1;
    }

    pub(super) fn token(&self) -> Option<Token> {
        let held = self.held();
        Some(Token {
            text: held.token.clone()?,
            number: held.number,
        })
    }

    /// Have the executor renew the token `number`, and wait for it.
    pub(super) async fn renewed(&self, number: u64) -> Option<Token> {
        const STEP: Duration = Duration::from_millis(100);
        {
            let held = self.held();
            if held.number == number
                && let Some(renew) = &held.renew
            {
                renew();
            }
        }
        let mut waited = Duration::ZERO;
        while self.held().number == number {
            if waited >= RENEWAL {
                return None;
            }
            super::pause(STEP).await;
            waited += STEP;
        }
        self.token()
    }
}
