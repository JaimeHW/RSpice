//! The cloud feature observed through a whole application: the account
//! console, and two windows in one live session.

mod account_organization;
#[cfg(not(target_arch = "wasm32"))]
mod live_session;
