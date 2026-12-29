//! A published circuit: what RSpice uploads, and the page that shows it.
//!
//! RSpice, the server and the page meet in this crate, so they cannot disagree
//! about what a published page holds.
//!
//! - [`format`] is the description of a page: its schematic sheets, results,
//!   notes and files. It is JSON, and it names the files that hold the bulk.
//! - [`pack`] writes the description and its files into the few parts that
//!   RSpice uploads, and reads a file back out of them.
//! - [`numbers`] writes curves of any length as binary numbers, with coarser
//!   levels, so a page can draw a million points without loading them.
//! - [`check`] is what the server runs before it accepts a page.
//! - [`page`] is the web page itself: its HTML and the program that draws it.
//!
//! Every text in a page is plain text. The page escapes it, so nothing an
//! author writes can become markup or a link.

pub mod check;
pub mod format;
pub mod numbers;
pub mod pack;
pub mod page;

pub use check::PageError;
pub use format::Page;
pub use pack::{Packed, Packer};
