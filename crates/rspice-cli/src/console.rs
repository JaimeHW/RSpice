//! Fallible command output. A disconnected pipe is an I/O outcome, not a panic.

use crate::cli::CliError;
use rspice_core::config::HdlOrigin;
use rspice_core::config::{HdlOutputRecord, HdlOutputSink, HdlSeverity, HdlStream};
use rspice_output::{AtomicArtifactFile, StagedArtifact};
use std::collections::BTreeMap;
use std::fmt::Arguments;
use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

pub(crate) fn line(arguments: Arguments<'_>) -> Result<(), CliError> {
    let mut out = io::stdout().lock();
    writeln!(out, "{arguments}")
        .and_then(|()| out.flush())
        .map_err(|error| CliError::output_error(Path::new("stdout"), error))
}

/// Diagnostics are best effort: a closed stderr must not replace the primary
/// command failure with a panic, and there is no remaining error channel.
pub(crate) fn diagnostic_line(arguments: Arguments<'_>) {
    let mut err = io::stderr().lock();
    let _ = writeln!(err, "{arguments}").and_then(|()| err.flush());
}

pub(crate) fn bytes(bytes: &[u8]) -> Result<(), CliError> {
    let mut out = io::stdout().lock();
    out.write_all(bytes)
        .and_then(|()| out.flush())
        .map_err(|error| CliError::output_error(Path::new("stdout"), error))
}

pub(crate) fn json(payload: &serde_json::Value, pretty: bool) -> Result<(), CliError> {
    write_json(&mut io::stdout().lock(), payload, pretty)
}

pub(crate) fn write_json(
    out: &mut impl Write,
    payload: &serde_json::Value,
    pretty: bool,
) -> Result<(), CliError> {
    if pretty {
        serde_json::to_writer_pretty(&mut *out, payload)
    } else {
        serde_json::to_writer(&mut *out, payload)
    }
    .map_err(|error| CliError::output_json_error(Path::new("stdout"), error))?;
    writeln!(out)
        .and_then(|()| out.flush())
        .map_err(|error| CliError::output_error(Path::new("stdout"), error))
}

/// Retain complete records or drop them. A shared limit applies to the
/// invocation even with parallel runs or repeated control datasets.
#[derive(Default, Debug, Clone, serde::Serialize)]
struct Budget {
    retained_bytes: usize,
    dropped_records: u64,
    dropped_bytes: u64,
}

impl Budget {
    fn admit(&mut self, limit: usize, bytes: usize) -> bool {
        if self.dropped_records == 0 && bytes <= limit - self.retained_bytes {
            self.retained_bytes += bytes;
            true
        } else {
            self.dropped_records += 1;
            self.dropped_bytes += bytes as u64;
            false
        }
    }
}

#[derive(Default, Debug, serde::Serialize)]
struct Diagnostics {
    #[serde(flatten)]
    budget: Budget,
    info: u64,
    warnings: u64,
    errors: u64,
    fatals: u64,
}

impl Diagnostics {
    fn admit(&mut self, limit: usize, bytes: usize, severity: HdlSeverity) -> bool {
        match severity {
            HdlSeverity::Info => self.info += 1,
            HdlSeverity::Warning => self.warnings += 1,
            HdlSeverity::Error => self.errors += 1,
            HdlSeverity::Fatal => self.fatals += 1,
        }
        self.budget.admit(limit, bytes)
    }
}

#[derive(Default, Debug, Clone, serde::Serialize)]
pub(crate) struct OmittedHdl {
    pub records: u64,
    pub errors: u64,
    pub fatals: u64,
    pub first_failure: Option<Box<HdlOrigin>>,
}

impl OmittedHdl {
    fn count(&mut self, severity: HdlSeverity, origin: &HdlOrigin) {
        self.records += 1;
        match severity {
            HdlSeverity::Error => self.errors += 1,
            HdlSeverity::Fatal => self.fatals += 1,
            _ => return,
        }
        self.first_failure
            .get_or_insert_with(|| Box::new(origin.clone()));
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.records += other.records;
        self.errors += other.errors;
        self.fatals += other.fatals;
        if self.first_failure.is_none() {
            self.first_failure = other.first_failure;
        }
    }

    pub(crate) fn description(&self) -> String {
        let mut text = format!(
            "HDL diagnostic limit exceeded ($error: {}, $fatal: {})",
            self.errors, self.fatals
        );
        if let Some(origin) = &self.first_failure {
            text.push_str(&origin_place(origin));
        }
        text
    }
}

pub(crate) const HDL_OUTPUT_BYTES: usize = 16 << 20;

/// Sink callbacks cannot return errors. Preserve the first failed delivery
/// until the run can combine it with any verification failure.
#[derive(Debug)]
pub(crate) struct HdlOutput {
    error: Mutex<Option<CliError>>,
    // The event loop polls this without taking a lock on each scheduler step.
    delivery_failed: std::sync::atomic::AtomicBool,
    pub transcript: Option<PathBuf>,
    log_failed: std::sync::atomic::AtomicBool,
    limit: usize,
    log: Mutex<Budget>,
    diagnostics: Mutex<Diagnostics>,
}

impl Default for HdlOutput {
    fn default() -> Self {
        Self::new(None, HDL_OUTPUT_BYTES)
    }
}

impl HdlOutput {
    pub(crate) fn new(transcript: Option<PathBuf>, limit: usize) -> Self {
        Self {
            transcript,
            limit,
            log: Mutex::default(),
            log_failed: Default::default(),
            diagnostics: Mutex::default(),
            error: Mutex::default(),
            delivery_failed: Default::default(),
        }
    }

    fn budget<T>(budget: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        budget
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn stats(&self) -> serde_json::Value {
        serde_json::json!({
            "limit_bytes": self.limit,
            "transcript": *Self::budget(&self.log),
            "diagnostics": *Self::budget(&self.diagnostics),
        })
    }

    pub(crate) fn truncation(&self) -> Option<String> {
        let log = Self::budget(&self.log);
        let diagnostics = Self::budget(&self.diagnostics);
        (log.dropped_records != 0 || diagnostics.budget.dropped_records != 0).then(||format!(
            "HDL output truncated at {} bytes per channel. Omitted {} transcript records ({} bytes) and {} diagnostic records ({} bytes).",
            self.limit, log.dropped_records, log.dropped_bytes, diagnostics.budget.dropped_records, diagnostics.budget.dropped_bytes
        ))
    }

    pub(crate) fn delivery_failed(&self) -> bool {
        self.delivery_failed.load(Ordering::Relaxed)
    }

    pub(crate) fn failed(&self, error: CliError) {
        self.error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_or_insert(error);
        self.delivery_failed.store(true, Ordering::Relaxed);
    }

    pub(crate) fn check_delivery(&self) -> Result<(), CliError> {
        self.error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .map_or(Ok(()), Err)
    }
}

/// The console of the run's HDL designs.
///
/// Records arrive at each accepted point, in emission order, and are written
/// as they arrive: design text to stdout (to stderr when stdout carries a
/// machine payload), severity reports and finish notices to stderr. A
/// severity report is printed the first time its call reports; the later
/// reports of the same call are counted and summed up once, when the run
/// ends. The same rendering is kept as the transcript `<run>.hdl.log`.
#[derive(Debug, Default)]
pub(crate) struct HdlConsole {
    stdout_is_payload: bool,
    output: std::sync::Arc<HdlOutput>,
    stdout: Mutex<Option<BufWriter<io::Stdout>>>,
    /// `$error` and `$fatal` reports, which fail the process (exit 3).
    failures: AtomicU32,
    /// `$fatal` reports, each of which ends its deck's run.
    fatals: AtomicU32,
    warnings: AtomicU32,
    transcript: Mutex<Option<BufWriter<AtomicArtifactFile>>>,
    /// The severity-task records retained for the JSON summary.
    diagnostics: Mutex<Kept>,
    /// The severity reports a call made after its first, by call.
    repeats: Mutex<BTreeMap<ReportingCall, Repeated>>,
}

/// The severity-task records kept for the JSON summary, and their bytes.
#[derive(Debug, Default)]
struct Kept {
    records: Vec<HdlOutputRecord>,
    omitted: OmittedHdl,
}

/// A severity-task call of one instance: its file, line, instance and task,
/// and what it reports with its numbers left out, which tells calls on one
/// line apart.
type ReportingCall = (String, u32, String, HdlSeverity, String);

/// The reports a call made after its first: how many, and the last.
#[derive(Debug)]
struct Repeated {
    count: u64,
    last: Option<HdlOutputRecord>,
}

impl HdlConsole {
    pub(crate) fn new(output: std::sync::Arc<HdlOutput>, stdout_is_payload: bool) -> Self {
        Self {
            output,
            stdout_is_payload,
            ..Self::default()
        }
    }

    fn stdout(&self, text: &str) {
        let mut pending = self
            .stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stream = pending.get_or_insert_with(|| {
            let stdout = io::stdout();
            // An interactive bench must deliver prompts immediately, including
            // writes without a terminating newline.
            let capacity = if stdout.is_terminal() { 0 } else { 64 << 10 };
            BufWriter::with_capacity(capacity, stdout)
        });
        let result = stream.write_all(text.as_bytes()).and_then(|_| {
            if stream.capacity() == 0 {
                stream.flush()
            } else {
                Ok(())
            }
        });
        if let Err(error) = result {
            self.output
                .failed(CliError::output_error(Path::new("stdout"), error));
        }
    }

    pub(crate) fn flush(&self) {
        let mut pending = self
            .stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(stream) = pending.as_mut()
            && let Err(error) = stream.flush()
        {
            self.output
                .failed(CliError::output_error(Path::new("stdout"), error));
        }
    }

    /// How many `$error` and `$fatal` reports the designs made.
    pub(crate) fn failures(&self) -> u32 {
        self.failures.load(Ordering::Relaxed)
    }

    /// How many `$fatal` reports the designs made.
    pub(crate) fn fatals(&self) -> u32 {
        self.fatals.load(Ordering::Relaxed)
    }

    /// Drain the completed analysis in emission order. Its bytes remain
    /// charged to this run even after the records move into the report.
    pub(crate) fn take_diagnostics(&self) -> Vec<HdlOutputRecord> {
        let mut diagnostics = self
            .diagnostics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut diagnostics.records)
    }

    pub(crate) fn take_omitted(&self) -> OmittedHdl {
        let mut diagnostics = self
            .diagnostics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut diagnostics.omitted)
    }

    /// Close the file now, so a sweep never holds a descriptor per run.
    pub(crate) fn take_transcript(&self) -> Option<Arc<StagedArtifact>> {
        let path = self.output.transcript.as_ref()?;
        let writer = self
            .transcript
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()?;
        let file = writer
            .into_inner()
            .map_err(|e| e.into_error())
            .and_then(|file| file.prepare_for_commit().map_err(|e| e.into_io_error()));
        match file {
            Ok(prepared) => Some(Arc::new(StagedArtifact::from_prepared(prepared))),
            Err(error) => {
                self.output.failed(CliError::output_error(path, error));
                None
            }
        }
    }

    fn stderr(&self, text: &str) {
        self.flush();
        let mut err = io::stderr().lock();
        let result = if crate::observability::machine_diagnostics() {
            writeln!(
                err,
                "{}",
                crate::observability::envelope(
                    "rspice.diagnostic",
                    serde_json::json!({"diagnostic": {"code": "hdl", "line": null, "message": text}}),
                )
            )
        } else {
            err.write_all(text.as_bytes())
        };
        if let Err(error) = result.and_then(|_| err.flush()) {
            self.output
                .failed(CliError::output_error(Path::new("stderr"), error));
        }
    }

    /// Print, once the run has ended, how often each severity-task call
    /// reported after its first report, and its last report.
    pub(crate) fn report_repeats(&self) {
        let repeats = std::mem::take(
            &mut *self
                .repeats
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for ((_, _, _, severity, _), repeated) in repeats {
            let Some(last) = repeated.last else {
                continue;
            };
            let task = last.origin.report_name(severity);
            let times = if repeated.count == 1 {
                "once more".to_owned()
            } else {
                format!("{} more times", repeated.count)
            };
            let text = format!(
                "{task}{} reported {times} after its first report; the last report was: {}\n",
                place(&last),
                last.text.trim_end_matches(['\r', '\n'])
            );
            self.stderr(&text);
            self.record(&text);
        }
    }

    /// Whether `record`'s call reported before: then it is counted, not
    /// printed.
    fn repeats(&self, record: &HdlOutputRecord, severity: HdlSeverity) -> bool {
        let origin = &record.origin;
        if origin.file.is_empty() || origin.line == 0 {
            return false;
        }
        let call = (
            origin.file.clone(),
            origin.line,
            origin.scope.clone(),
            severity,
            without_numbers(&record.text),
        );
        let mut repeats = self
            .repeats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match repeats.get_mut(&call) {
            Some(repeated) => {
                repeated.count += 1;
                repeated.last = Some(record.clone());
                true
            }
            None => {
                repeats.insert(
                    call,
                    Repeated {
                        count: 0,
                        last: None,
                    },
                );
                false
            }
        }
    }

    fn record(&self, text: &str) {
        let Some(path) = self.output.transcript.as_ref() else {
            return;
        };
        if text.is_empty()
            || self.output.log_failed.load(Ordering::Relaxed)
            || !HdlOutput::budget(&self.output.log).admit(self.output.limit, text.len())
        {
            return;
        }
        let mut pending = self
            .transcript
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let file = match &mut *pending {
            Some(file) => file,
            None => match AtomicArtifactFile::prepare(path) {
                Ok(file) => pending.insert(BufWriter::with_capacity(64 << 10, file)),
                Err(error) => {
                    self.output.log_failed.store(true, Ordering::Relaxed);
                    self.output
                        .failed(CliError::output_error(path, error.into_io_error()));
                    return;
                }
            },
        };
        if let Err(error) = file.write_all(text.as_bytes()) {
            self.output.log_failed.store(true, Ordering::Relaxed);
            self.output.failed(CliError::output_error(path, error));
        }
    }
}

impl HdlOutputSink for HdlConsole {
    fn emit(&self, record: &HdlOutputRecord) {
        use std::borrow::Cow;
        let (text, to_stderr) = match &record.stream {
            HdlStream::Stdout => (Cow::Borrowed(record.text.as_str()), self.stdout_is_payload),
            // A design's writes to standard error stay there.
            HdlStream::Stderr => (Cow::Borrowed(record.text.as_str()), true),
            // File writes land in their files, not the console.
            HdlStream::File { .. } => return,
            HdlStream::Diagnostic { severity } => {
                match severity {
                    HdlSeverity::Error | HdlSeverity::Fatal => {
                        if *severity == HdlSeverity::Fatal {
                            self.fatals.fetch_add(1, Ordering::Relaxed);
                        }
                        self.failures.fetch_add(1, Ordering::Relaxed);
                    }
                    HdlSeverity::Warning => {
                        self.warnings.fetch_add(1, Ordering::Relaxed);
                    }
                    HdlSeverity::Info => {}
                }
                let mut diagnostics = self
                    .diagnostics
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let bytes = std::mem::size_of::<HdlOutputRecord>()
                    + record.text.len()
                    + record.origin.file.len()
                    + record.origin.scope.len()
                    + record.origin.card.as_ref().map_or(0, |card| {
                        card.device.len() + card.path.as_ref().map_or(0, String::len)
                    });
                let retained = HdlOutput::budget(&self.output.diagnostics).admit(
                    self.output.limit,
                    bytes,
                    *severity,
                );
                if retained {
                    diagnostics.records.push(record.clone());
                } else {
                    diagnostics.omitted.count(*severity, &record.origin);
                }
                drop(diagnostics);
                // Keep the repeat index bounded by the same records. Later
                // calls are still delivered live and count toward failure.
                if retained && *severity != HdlSeverity::Fatal && self.repeats(record, *severity) {
                    return;
                }
                let task = record.origin.report_name(*severity);
                (
                    Cow::Owned(format!("{task} {}: {}\n", located(record), record.text)),
                    true,
                )
            }
            HdlStream::Finish { stop, level } => {
                if *level == 0 {
                    return;
                }
                let verb = if *stop {
                    "stopped by $stop"
                } else {
                    "finished by $finish"
                };
                let mut text = format!("{verb} {}\n", located(record));
                if *level >= 2 {
                    text.push_str(&format!(
                        "  {} warning(s), {} error(s) reported by the design\n",
                        self.warnings.load(Ordering::Relaxed),
                        self.failures.load(Ordering::Relaxed)
                    ));
                }
                (Cow::Owned(text), true)
            }
        };
        if to_stderr {
            self.stderr(&text);
        } else {
            self.stdout(&text);
        }
        self.record(&text);
    }
}

/// ` (file:line, scope)`, the file by its name alone; what a record does not
/// carry is left out.
fn place(record: &HdlOutputRecord) -> String {
    origin_place(&record.origin)
}

fn origin_place(origin: &HdlOrigin) -> String {
    // A module RSpice wrote is placed at the card it was written for.
    if let Some(card) = &origin.card {
        return match card.path.as_deref() {
            Some(path) => {
                let file = path.rsplit(['/', '\\']).next().unwrap_or_default();
                format!(" ({file}:{}, {})", card.line, card.device)
            }
            None => format!(" (line {}, {})", card.line, card.device),
        };
    }
    let file = origin.file.rsplit(['/', '\\']).next().unwrap_or_default();
    match (file.is_empty() || origin.line == 0, origin.scope.is_empty()) {
        (true, true) => String::new(),
        (true, false) => format!(" ({})", origin.scope),
        (false, true) => format!(" ({file}:{})", origin.line),
        (false, false) => format!(" ({file}:{}, {})", origin.line, origin.scope),
    }
}

/// `at t (file:line, scope)`.
fn located(record: &HdlOutputRecord) -> String {
    format!("at {}{}", si_seconds(record.seconds), place(record))
}

/// `text` with each number in it written `#`: `t=1e-06 v=1` is `t=# v=#`.
fn without_numbers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if !ch.is_ascii_digit() {
            out.push(ch);
            continue;
        }
        out.push('#');
        let mut exponent = false;
        while let Some(&next) = chars.peek() {
            let number = next.is_ascii_digit()
                || next == '.'
                || (!exponent && matches!(next, 'e' | 'E'))
                || (exponent && matches!(next, '+' | '-') && out.ends_with('#'));
            if !number {
                break;
            }
            exponent |= matches!(next, 'e' | 'E');
            chars.next();
        }
    }
    out
}

/// A time in seconds with an SI prefix: `65 ns`, `1.5 us`, `0 s`.
pub(crate) fn si_seconds(seconds: f64) -> String {
    if seconds == 0.0 || !seconds.is_finite() {
        return format!("{seconds} s");
    }
    let (scale, unit) = [
        (1.0, "s"),
        (1e-3, "ms"),
        (1e-6, "us"),
        (1e-9, "ns"),
        (1e-12, "ps"),
        (1e-15, "fs"),
    ]
    .into_iter()
    .find(|(scale, _)| seconds.abs() >= *scale * (1.0 - 1e-12))
    .unwrap_or((1e-15, "fs"));
    let value = format!("{:.6}", seconds / scale);
    let value = value.trim_end_matches('0').trim_end_matches('.');
    format!("{value} {unit}")
}

#[cfg(test)]
mod tests {
    use super::{si_seconds, without_numbers};

    #[test]
    fn a_fatal_between_sibling_analyses_is_local_to_the_sink() {
        use super::*;
        use rspice_core::config::{HdlOrigin, HdlPoint};
        use std::sync::Barrier;
        let path = std::env::temp_dir().join(format!("hdl-console-{}.log", std::process::id()));
        let output = Arc::new(HdlOutput::new(Some(path.clone()), 1024));
        let good = HdlConsole::new(output.clone(), false);
        let bad = HdlConsole::new(output.clone(), false);
        let read = |console: &HdlConsole| {
            let mut bytes = Vec::new();
            console
                .take_transcript()
                .unwrap()
                .copy_to(&mut bytes)
                .unwrap();
            String::from_utf8(bytes).unwrap()
        };
        let barrier = Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                good.record("first\n");
                barrier.wait();
                barrier.wait();
                assert_eq!(good.fatals(), 0);
                assert_eq!(good.failures(), 0);
                good.record("second\n");
            });
            barrier.wait();
            bad.emit(&HdlOutputRecord {
                point: HdlPoint::Initialization,
                tick: 0,
                seconds: 0.0,
                stream: HdlStream::Diagnostic {
                    severity: HdlSeverity::Fatal,
                },
                text: "stopped".into(),
                origin: HdlOrigin {
                    scope: "bad".into(),
                    file: "trial.va".into(),
                    line: 1,
                    card: None,
                },
            });
            barrier.wait();
        });
        assert_eq!(read(&good), "first\nsecond\n");
        assert!(good.take_diagnostics().is_empty());
        assert!(read(&bad).contains("stopped"));
        assert_eq!(bad.take_diagnostics().len(), 1);
        assert_eq!(bad.fatals(), 1);
        output.check_delivery().unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn transcript_admission_never_splits_a_record_or_resumes_after_the_limit() {
        use super::*;
        let path = std::env::temp_dir().join(format!("hdl-record-{}.log", std::process::id()));
        let output = Arc::new(HdlOutput::new(Some(path.clone()), 5));
        let console = HdlConsole::new(output.clone(), false);
        for record in ["é\n", "Ω\n", "x"] {
            console.record(record);
        }
        let mut kept = Vec::new();
        console
            .take_transcript()
            .unwrap()
            .copy_to(&mut kept)
            .unwrap();
        assert_eq!(String::from_utf8(kept).unwrap(), "é\n");
        assert_eq!(output.stats()["transcript"]["dropped_bytes"], 4);
        assert_eq!(output.stats()["transcript"]["dropped_records"], 2);
        assert!(!path.exists());
        let unused = HdlConsole::default();
        unused.record("text without a transcript");
        assert!(unused.take_transcript().is_none());
        assert_eq!(unused.output.stats()["transcript"]["retained_bytes"], 0);
    }

    #[test]
    fn hdl_times_print_with_an_si_prefix() {
        assert_eq!(si_seconds(0.0), "0 s");
        assert_eq!(si_seconds(65e-9), "65 ns");
        assert_eq!(si_seconds(1.5e-6), "1.5 us");
        assert_eq!(si_seconds(2.0), "2 s");
        assert_eq!(si_seconds(1e-18), "0.001 fs");
    }

    /// The reports of one call differ in their numbers; two checks on one
    /// line differ in more.
    #[test]
    fn a_call_is_told_by_its_report_without_numbers() {
        assert_eq!(without_numbers("WARN t=1e-06 v=1"), "WARN t=# v=#");
        assert_eq!(without_numbers("WARN t=0 v=0.5"), "WARN t=# v=#");
        assert_ne!(
            without_numbers("$setup(d, posedge clk, 2) violated at 11 ns"),
            without_numbers("$width(posedge clk, 3) violated at 12 ns")
        );
    }
}
