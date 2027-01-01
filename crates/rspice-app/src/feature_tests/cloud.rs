//! The cloud feature observed through a whole application: the account
//! console, two windows in one live session, and the projects that are saved
//! in the cloud.

mod account_organization;
#[cfg(not(target_arch = "wasm32"))]
mod copied_files;
#[cfg(not(target_arch = "wasm32"))]
mod live_session;
#[cfg(not(target_arch = "wasm32"))]
mod saved_projects;
#[cfg(not(target_arch = "wasm32"))]
mod sent_projects;
