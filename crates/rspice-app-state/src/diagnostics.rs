//! Diagnostics the application reports about itself: the session's log, which
//! the Console shows, the engine's lines forwarded into each run's own log, and
//! the redaction applied when a log leaves the machine.
//!
//! They live here, below everything that produces a diagnostic and above
//! `state`, which a log entry may anchor to, so the simulation and schematic
//! layers report about their own work without reaching up through the shell.

pub mod engine_log;
mod log;
mod redaction;

pub use log::{LogAnchor, LogBuffer, LogEntry, LogSeverity, LogSource};
pub use redaction::{home_directory, redact_log_message};
/// A path as a reader is shown it, in every message and on every page: never
/// for a path that is compared or stored.
pub use rspice_core::display_source_path;
