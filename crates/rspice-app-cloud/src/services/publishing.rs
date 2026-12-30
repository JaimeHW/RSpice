//! Published pages: what RSpice asks the server about them, and the sending
//! of one.

mod pages;
mod sending;

pub use super::server::{Answer, Failure, Server};
pub use pages::{Found, Page, Removal};
pub use sending::{Order, Sending, Sent, Stage};
