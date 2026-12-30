#![forbid(unsafe_code)]

//! The two sides of a live session.
//!
//! The host shares documents: the project, its sheets and files, and results.
//! Whoever lacks a document fetches it in pieces. So nobody is ever sent more
//! than they asked for, and somebody who joins or comes back costs the others
//! nothing.
//!
//! Everybody who may edit can change a document at the same time. A guest sends
//! each change to the host. The host's app puts all changes in one order, its
//! own among them, and tells everybody what each came to. Whoever missed some
//! of them asks for those, or for the whole document if the host no longer has
//! them. What a change says is the app's business: here it is bytes with a
//! number.

mod guest;
mod host;
mod message;
mod room;
#[cfg(test)]
mod together_tests;
mod transfer;

pub use guest::{AUTOMATIC_BYTES, Guest, GuestEvent};
pub use host::{Host, HostEvent};
pub use message::{Activity, DocumentKind, Entry, Point, Refusal, RunState, Seat, Version, View};
pub use room::{Outgoing, Person};
pub use rspice_cloud_contract::{LiveRole, Uuid};
pub use transfer::{Content, Digest, INLINE_BYTES, PIECE_BYTES, PIECES_ON_THE_WAY};
