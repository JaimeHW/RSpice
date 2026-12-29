//! The open files of one analog instance (LRM 2.4 section 9.5), as the host
//! keeps them.
//!
//! The table is the host's: the run's files, path confinement, descriptor
//! numbering and formatting belong to the simulator, which shares them with
//! its digital kernel. A model reaches it only through this interface.
//!
//! # Transactions
//!
//! What an evaluation does to the table is a candidate. Every evaluation
//! starts again from the accepted table, so a `$fopen` or a `$fscanf` of a
//! rejected point leaves no descriptor, position or read behind (LRM 2.4
//! section 9.5.9); accepting the point makes its last evaluation's table the
//! accepted one. Writes never happen during an evaluation: the file output
//! tasks are journaled with the other analog tasks, and the host delivers an
//! accepted point's calls to [`AnalogFileTable::deliver`] after the point
//! is accepted.
//!
//! So a write of this evaluation is not in its file yet when the evaluation
//! goes on. [`AnalogFileTable::queued`] tells the table of each one: a later
//! `$fseek` or `$rewind` of the file then waits behind it, and a later read
//! or `$ftell`, whose answer the write decides, fails with a warning.

use std::fmt;

/// One write a delivered file task made, for the run's output records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnalogFileWrite {
    /// To the standard output: descriptor `32'h8000_0001` or multichannel
    /// bit 0.
    Stdout(String),
    /// To the standard error, descriptor `32'h8000_0002`.
    Stderr(String),
    /// To a file the instance opened: the descriptor and the name `$fopen`
    /// was given.
    File {
        handle: u32,
        name: String,
        text: String,
    },
    /// The call could not write: a closed or invalid descriptor, or a file
    /// the host could not write.
    Warning(String),
}

/// The result of `$fopen`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnalogFileOpen {
    /// The descriptor.
    Opened(u32),
    /// Zero, the way IEEE 1364-2005 section 17.2.1 fails, with the warning
    /// the host reports if the point is accepted, if any.
    Failed(Option<String>),
}

/// The type of a variable a call assigns, or of a value it formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AnalogValueType {
    Integer,
    Real,
    String,
}

/// One converted `$fscanf` or `$sscanf` field.
#[derive(Debug, Clone, PartialEq)]
pub enum AnalogScanValue {
    Integer(i32),
    Real(f64),
    String(String),
}

/// The result of one `$fscanf` or `$sscanf` (LRM 2.4 section 9.5.4.2).
#[derive(Debug, Clone, PartialEq)]
pub struct AnalogScan {
    /// The number of fields converted and assigned, or `-1` at the end of the
    /// input before the first conversion.
    pub count: i32,
    pub values: Vec<AnalogScanValue>,
}

/// One analog instance's open files. See the module documentation for the
/// transaction it keeps.
pub trait AnalogFileTable: fmt::Debug + Send + Sync {
    /// A copy for a rollback image.
    fn clone_table(&self) -> Box<dyn AnalogFileTable>;

    /// An evaluation begins: the candidate restarts from the accepted table.
    fn begin_evaluation(&mut self);

    /// The point is accepted: the candidate becomes the accepted table.
    fn accept(&mut self);

    /// The analysis starts over: nothing an earlier analysis left pending
    /// remains, but files opened by it stay open (LRM 2.4 section 9.5.1.1).
    fn reset_analysis(&mut self);

    /// `$fopen(name)` or `$fopen(name, mode)`, on the candidate.
    fn open(&mut self, name: &str, mode: Option<&str>) -> AnalogFileOpen;

    /// `$fscanf(descriptor, format, ...)` into variables of the types
    /// `targets`, on the candidate. A `%m` in the format reads `scope`, the
    /// full name of the module that makes the call.
    fn scan(
        &mut self,
        scope: &str,
        descriptor: u32,
        format: &str,
        targets: &[AnalogValueType],
    ) -> AnalogScan;

    /// `$sscanf(text, format, ...)`, which `scan` reads the same way.
    fn scan_text(
        &mut self,
        scope: &str,
        text: &str,
        format: &str,
        targets: &[AnalogValueType],
    ) -> AnalogScan;

    /// `$fgets`: the rest of the line the file stands at, its line break
    /// included; empty when nothing could be read.
    fn read_line(&mut self, descriptor: u32) -> String;

    /// `$feof`: nonzero once a read has met the end of the file, or for a
    /// descriptor that is not open.
    fn end_of_file(&mut self, descriptor: u32) -> i32;

    /// `$ftell`: the byte the next read or write starts at, or `-1`.
    fn tell(&mut self, descriptor: u32) -> i32;

    /// `$fseek(descriptor, offset, whence)`: `0`, or `-1` when the file
    /// cannot be moved there.
    fn seek(&mut self, descriptor: u32, offset: i32, whence: i32) -> i32;

    /// `$ferror`: the code and the description of the file's last error; zero
    /// and an empty text when there was none.
    fn last_error(&mut self, descriptor: u32) -> (i32, String);

    /// The evaluation ran the file task `kind` on `descriptor`; its write or
    /// close waits for the point to be accepted.
    fn queued(&mut self, kind: crate::AnalogTaskKind, descriptor: u32);

    /// Deliver one accepted file task: `Some(text)` writes it to the
    /// descriptor's targets, `None` closes the descriptor.
    fn deliver(&mut self, descriptor: u32, text: Option<&str>) -> Vec<AnalogFileWrite>;

    /// The host writes nothing for one accepted task of `kind`, as at a
    /// small-signal frequency point: what waits for it still has to happen.
    fn skip(&mut self, kind: crate::AnalogTaskKind);

    /// Deliver one `$fdebug`, which belongs to no accepted evaluation's order.
    fn deliver_debug(&mut self, descriptor: u32, text: &str) -> Vec<AnalogFileWrite>;

    /// Deliver one accepted `$fflush(descriptor)`.
    fn flush(&mut self, descriptor: u32) -> Vec<AnalogFileWrite>;

    /// Warnings accepted evaluations raised, in order, to report once.
    fn take_warnings(&mut self) -> Vec<String>;

    /// The accepted table, serialized, for a checkpoint; `Err` when it cannot
    /// be saved exactly.
    fn checkpoint(&self) -> Result<String, String>;

    /// Reopen a checkpoint's table as the accepted one.
    fn restore(&mut self, image: &str) -> Result<(), String>;
}

/// Tell `files` that the evaluation ran the task `kind`, whose first operand
/// is the descriptor when it is a file task.
pub fn queue_file_task(
    files: Option<&mut Box<dyn AnalogFileTable>>,
    kind: crate::AnalogTaskKind,
    operands: &[f64],
) {
    if kind.writes_file()
        && let (Some(files), Some(descriptor)) = (files, operands.first())
    {
        files.queued(kind, descriptor.round() as i64 as u32);
    }
}

impl Clone for Box<dyn AnalogFileTable> {
    fn clone(&self) -> Self {
        self.clone_table()
    }
}
