#![forbid(unsafe_code)]

//! The two sides of a live session.
//!
//! The host shares documents: the project, its sheets and files, and results.
//! It tells everybody when one changes, and whoever lacks the content asks for
//! it in pieces. A guest who edits a sheet offers changes the same way, and the
//! host asks for them. So nobody is ever sent more than they asked for, and
//! somebody who joins or comes back costs the others nothing.
//!
//! One person at a time edits a sheet. The host decides who.

mod guest;
mod host;
mod message;
#[cfg(test)]
mod right_to_edit_tests;
mod room;
mod transfer;

pub use guest::{AUTOMATIC_BYTES, Guest, GuestEvent};
pub use host::{COME_BACK, Host, HostEvent};
pub use message::{Activity, DocumentKind, Entry, Point, Refusal, RunState, Seat, Version, View};
pub use room::{Outgoing, Person};
pub use rspice_cloud_contract::{LiveRole, Uuid};
pub use transfer::{Content, Digest, INLINE_BYTES, PIECE_BYTES, PIECES_ON_THE_WAY};
