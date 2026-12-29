//! What a Verilog-A instance reads from the run's HDL options: its open
//! files, its plusargs and the run's random seed.
//!
//! The open files (LRM 2.4 section 9.5) are kept by the digital kernel's
//! file machinery: the same path rules and confinement,
//! descriptor numbering, run store and `$fscanf` scanner, under the analog
//! transaction [`AnalogFileTable`] describes.
//!
//! An evaluation works on a candidate copy of the accepted table, so a
//! `$fopen` or `$fscanf` of a rejected point leaves no descriptor, position
//! or read behind. Writes reach the table only when an accepted point's file
//! tasks are delivered, and the run's store receives them, with the files an
//! accepted `$fopen` created, at once.
//!
//! A `$fseek` of a file the same evaluation wrote to is kept until the
//! writes before it are delivered, so that each write lands where the source
//! put it.

use std::collections::VecDeque;

use rspice_veriloga::canonical_ir::digital::DigitalValueClass;
use rspice_veriloga::canonical_ir::digital_eval::DigitalScalar;
use rspice_veriloga::device::VerilogADevice;
use rspice_veriloga_runtime::{
    AnalogFileOpen, AnalogFileTable, AnalogFileWrite, AnalogScan, AnalogScanValue,
    AnalogSystemFunction, AnalogTaskKind, AnalogValueType,
};

use super::files::scan::{self, ScanContext, ScanOutcome, Scanned, TextSource};
use super::files::{
    HandleImage, HdlFileOptions, HdlFiles, OpenFailure, WriteTarget, invalid_descriptor, text_bytes,
};
use super::plusargs;
use crate::config::HdlRunConfig;

/// Give `device` what its value-returning system functions read from the
/// run: the plusargs the run was given, the run's random seed, and, when the
/// model opens or reads files, a table over the run's files.
pub(crate) fn configure_device(
    device: &mut VerilogADevice,
    config: &HdlRunConfig,
    files: &HdlFileOptions,
) -> Result<(), String> {
    let sites = device.analog_system_sites();
    if sites.is_empty() {
        return Ok(());
    }
    let mut opens_files = false;
    let mut answers = Vec::with_capacity(sites.len());
    for site in sites {
        let text = site.text.first().map(String::as_str).unwrap_or_default();
        answers.push(match site.function {
            AnalogSystemFunction::TestPlusargs => {
                plusargs::test(&config.plusargs, text).then_some(1.0)
            }
            AnalogSystemFunction::ValuePlusargs => {
                let class = site.targets.first().map_or(INTEGER, |kind| class(*kind));
                plusargs::value(&config.plusargs, text, class)
                    .map_err(|error| format!("{}: {error}", site.label()))?
                    .map(|value| match value {
                        DigitalScalar::Real(value) => value,
                        DigitalScalar::Integer(value) => f64::from(value),
                        // An analog integer has no unknown bits.
                        DigitalScalar::FourState(bits) => {
                            f64::from(bits.to_u64().map_or(0, |bits| bits as u32 as i32))
                        }
                        DigitalScalar::Effect => 0.0,
                    })
            }
            function if function.uses_file_table() => {
                opens_files = true;
                None
            }
            AnalogSystemFunction::Simprobe => {
                return Err(format!(
                    "{}: RSpice cannot read another instance's value yet; bring the value in \
                     through a port instead",
                    site.label()
                ));
            }
            _ => None,
        });
    }
    device
        .set_analog_plusargs(answers)
        .map_err(|error| error.to_string())?;
    // Each instance's stream starts from the run's seed and the instance's
    // name; the design's stream, a "global" draw's, from the run's seed, as
    // the digital kernel's `$random` does.
    device.set_analog_random_seed(config.seed as i32);
    if opens_files {
        let table = AnalogHdlFiles::new(files.clone(), &device.name);
        device.set_analog_files(Box::new(table));
    }
    Ok(())
}

/// The `$fscanf` targets an analog integer reads as.
const INTEGER: DigitalValueClass = DigitalValueClass::FourState {
    width: 32,
    signed: true,
};

fn class(kind: AnalogValueType) -> DigitalValueClass {
    match kind {
        AnalogValueType::Real => DigitalValueClass::Real,
        // A string takes the characters of a `%s` field as they are.
        AnalogValueType::Integer | AnalogValueType::String => INTEGER,
    }
}

/// Bytes a file holds as text, one character each, the way the digital
/// kernel's strings and [`text_bytes`] read them.
fn bytes_text(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

/// A `$fseek` that waits for the writes before it.
#[derive(Debug, Clone, Copy)]
struct Move {
    /// How many file tasks are delivered before it.
    after: u64,
    descriptor: u32,
    offset: i32,
    whence: i32,
}

/// What an evaluation's file tasks leave for their delivery.
#[derive(Debug, Clone, Default)]
struct Queue {
    /// How many ran, without the `$fdebug` ones, which are delivered on their
    /// own.
    tasks: u64,
    written: Vec<u32>,
    debugged: Vec<u32>,
    closed: Vec<u32>,
    moves: Vec<Move>,
}

#[derive(Debug, Clone)]
pub(crate) struct AnalogHdlFiles {
    options: HdlFileOptions,
    accepted: HdlFiles,
    candidate: HdlFiles,
    queue: Queue,
    /// Moves of accepted points that wait for a delivery.
    moves: VecDeque<Move>,
    /// How many tasks accepted points ran, and how many were delivered.
    accepted_tasks: u64,
    delivered_tasks: u64,
    /// Warnings the candidate raised.
    raised: Vec<String>,
    /// Warnings accepted points raised, not yet reported.
    warnings: Vec<String>,
}

impl AnalogHdlFiles {
    pub(crate) fn new(options: HdlFileOptions, scope: &str) -> Self {
        Self {
            options,
            accepted: HdlFiles::for_instance(scope),
            candidate: HdlFiles::for_instance(scope),
            queue: Queue::default(),
            moves: VecDeque::new(),
            accepted_tasks: 0,
            delivered_tasks: 0,
            raised: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// Hand the accepted table's journal to the run's store.
    fn release(&mut self) -> Vec<String> {
        self.accepted.release(&self.options)
    }

    fn warn(&mut self, function: &str, message: &str) {
        self.raised.push(format!("{function}: {message}"));
    }

    /// Why a call cannot use `descriptor` any more in this evaluation: it
    /// closed the file, or, for a call `after_write` cannot answer, wrote to
    /// it.
    fn unsettled(&self, descriptor: u32, after_write: bool) -> Option<String> {
        if self.queue.closed.contains(&descriptor) {
            return Some(invalid_descriptor(descriptor));
        }
        let written = self.queue.debugged.contains(&descriptor)
            || (!after_write && self.queue.written.contains(&descriptor));
        written.then(|| {
            format!(
                "text written to file descriptor 0x{descriptor:08x} at this time point reaches \
                 the file once the point is accepted; make this call before the write, or at a \
                 later time point"
            )
        })
    }

    /// The file `descriptor` is open on, for a read when `reads`; `None` with
    /// a warning from `function` when it cannot be used.
    fn file(
        &mut self,
        function: &str,
        descriptor: u32,
        reads: bool,
        after_write: bool,
    ) -> Option<&mut super::files::OpenFile> {
        let problem = self.unsettled(descriptor, after_write).or_else(|| {
            if reads {
                self.candidate.reader(descriptor).err()
            } else {
                self.candidate.file_mut(descriptor).err()
            }
        });
        if let Some(problem) = problem {
            self.warn(function, &problem);
            return None;
        }
        self.candidate.file_mut(descriptor).ok()
    }

    /// What the variables of the types `targets` are assigned.
    fn scanned(outcome: &ScanOutcome, targets: &[AnalogValueType]) -> AnalogScan {
        // Conversions assign their targets in order, so the assigned ones are
        // a prefix.
        let values = outcome
            .values
            .iter()
            .zip(targets)
            .map_while(|(scanned, kind)| {
                let scanned = scanned.as_ref()?;
                if let (Scanned::Text(bytes), AnalogValueType::String) = (scanned, kind) {
                    return Some(AnalogScanValue::String(bytes_text(bytes)));
                }
                let value = match scan::fit(scanned, class(*kind)) {
                    DigitalScalar::Real(value) => return Some(AnalogScanValue::Real(value)),
                    // An analog integer has no unknown bits: an `x` or `z`
                    // field reads as zero.
                    DigitalScalar::FourState(bits) => bits.to_u64().map_or(0, |bits| bits as u32),
                    DigitalScalar::Integer(value) => value as u32,
                    DigitalScalar::Effect => 0,
                };
                Some(if *kind == AnalogValueType::String {
                    let bytes = value.to_be_bytes();
                    let first = bytes.iter().position(|byte| *byte != 0).unwrap_or(4);
                    AnalogScanValue::String(bytes_text(&bytes[first..]))
                } else {
                    AnalogScanValue::Integer(value as i32)
                })
            })
            .collect();
        AnalogScan {
            count: outcome.count,
            values,
        }
    }

    /// Write `text` to the targets of `descriptor`.
    fn write(&mut self, descriptor: u32, text: &str) -> Vec<AnalogFileWrite> {
        let targets = match self.accepted.write_targets(&self.options, descriptor) {
            Ok(targets) => targets,
            Err(message) => return vec![AnalogFileWrite::Warning(message)],
        };
        let bytes = text_bytes(text);
        let mut writes = Vec::with_capacity(targets.len());
        for target in targets {
            writes.push(match target {
                WriteTarget::Stdout => AnalogFileWrite::Stdout(text.to_owned()),
                WriteTarget::Stderr => AnalogFileWrite::Stderr(text.to_owned()),
                file => {
                    let Some((handle, name)) = self.accepted.write_file(&file, &bytes) else {
                        continue;
                    };
                    AnalogFileWrite::File {
                        handle,
                        name: name.to_string(),
                        text: text.to_owned(),
                    }
                }
            });
        }
        writes
    }

    /// A delivery is done: release what it wrote to the run's store.
    fn delivered(&mut self, mut writes: Vec<AnalogFileWrite>) -> Vec<AnalogFileWrite> {
        writes.extend(self.release().into_iter().map(AnalogFileWrite::Warning));
        self.candidate.clone_from(&self.accepted);
        writes
    }

    /// One more file task is delivered: make the moves that waited for it.
    fn task_delivered(&mut self) {
        self.delivered_tasks += 1;
        while let Some(moved) = self
            .moves
            .front()
            .copied()
            .filter(|moved| moved.after <= self.delivered_tasks)
        {
            self.moves.pop_front();
            if let Ok(file) = self.accepted.file_mut(moved.descriptor) {
                file.seek(i64::from(moved.offset), i64::from(moved.whence));
            }
        }
    }
}

impl AnalogFileTable for AnalogHdlFiles {
    fn clone_table(&self) -> Box<dyn AnalogFileTable> {
        Box::new(self.clone())
    }

    fn begin_evaluation(&mut self) {
        self.candidate.clone_from(&self.accepted);
        self.queue = Queue::default();
        self.raised.clear();
    }

    fn accept(&mut self) {
        self.accepted.clone_from(&self.candidate);
        let failures = self.release();
        self.candidate.clone_from(&self.accepted);
        let queue = std::mem::take(&mut self.queue);
        self.moves.extend(queue.moves.into_iter().map(|moved| Move {
            after: self.accepted_tasks + moved.after,
            ..moved
        }));
        self.accepted_tasks += queue.tasks;
        self.warnings.append(&mut self.raised);
        self.warnings.extend(failures);
    }

    fn reset_analysis(&mut self) {
        self.begin_evaluation();
        self.moves.clear();
        self.delivered_tasks = self.accepted_tasks;
    }

    fn open(&mut self, name: &str, mode: Option<&str>) -> AnalogFileOpen {
        match self.candidate.open(&self.options, name, mode) {
            Ok(descriptor) => {
                let opened = self.candidate.path(descriptor);
                let unwritten = self
                    .queue
                    .written
                    .iter()
                    .any(|written| self.candidate.path(*written) == opened);
                if unwritten && self.candidate.reader(descriptor).is_ok() {
                    self.raised.push(format!(
                        "$fopen(\"{name}\"): the text written to this file at this time point \
                         reaches it once the point is accepted, so it is not read here; open the \
                         file at a later time point"
                    ));
                }
                AnalogFileOpen::Opened(descriptor)
            }
            Err(OpenFailure::Quiet) => AnalogFileOpen::Failed(None),
            Err(OpenFailure::Warn(message)) => {
                let message = format!("$fopen(\"{name}\"): {message}");
                self.raised.push(message.clone());
                AnalogFileOpen::Failed(Some(message))
            }
        }
    }

    fn scan(
        &mut self,
        scope: &str,
        descriptor: u32,
        format: &str,
        targets: &[AnalogValueType],
    ) -> AnalogScan {
        let Some(file) = self.file("$fscanf", descriptor, true, false) else {
            return AnalogScan {
                count: -1,
                values: Vec::new(),
            };
        };
        let classes: Vec<_> = targets.iter().map(|kind| class(*kind)).collect();
        let outcome = scan::scan(file, &text_bytes(format), &classes, &scan_context(scope));
        Self::scanned(&outcome, targets)
    }

    fn scan_text(
        &mut self,
        scope: &str,
        text: &str,
        format: &str,
        targets: &[AnalogValueType],
    ) -> AnalogScan {
        let classes: Vec<_> = targets.iter().map(|kind| class(*kind)).collect();
        let outcome = scan::scan(
            &mut TextSource::new(&text_bytes(text)),
            &text_bytes(format),
            &classes,
            &scan_context(scope),
        );
        Self::scanned(&outcome, targets)
    }

    fn read_line(&mut self, descriptor: u32) -> String {
        self.file("$fgets", descriptor, true, false)
            .map(|file| bytes_text(&file.read_line(usize::MAX)))
            .unwrap_or_default()
    }

    fn end_of_file(&mut self, descriptor: u32) -> i32 {
        self.file("$feof", descriptor, false, true)
            .map_or(-1, |file| i32::from(file.at_eof()))
    }

    fn tell(&mut self, descriptor: u32) -> i32 {
        self.file("$ftell", descriptor, false, false)
            .map_or(-1, |file| file.offset())
    }

    fn seek(&mut self, descriptor: u32, offset: i32, whence: i32) -> i32 {
        if self.queue.written.contains(&descriptor)
            && self
                .file("$fseek or $rewind", descriptor, false, true)
                .is_some()
        {
            // Only its place from the start is known before the write is.
            if !(0..=2).contains(&whence) || (whence == 0 && offset < 0) {
                return -1;
            }
            self.queue.moves.push(Move {
                after: self.queue.tasks,
                descriptor,
                offset,
                whence,
            });
            return 0;
        }
        let moved = self
            .file("$fseek or $rewind", descriptor, false, true)
            .is_some_and(|file| file.seek(i64::from(offset), i64::from(whence)));
        if moved { 0 } else { -1 }
    }

    fn last_error(&mut self, descriptor: u32) -> (i32, String) {
        let descriptor = (!self.queue.closed.contains(&descriptor)).then_some(descriptor);
        let (code, message) = self.candidate.last_error(descriptor);
        (code, message.to_owned())
    }

    fn queued(&mut self, kind: AnalogTaskKind, descriptor: u32) {
        let descriptors = match kind {
            AnalogTaskKind::FileDebug => &mut self.queue.debugged,
            AnalogTaskKind::FileClose => &mut self.queue.closed,
            _ => &mut self.queue.written,
        };
        if kind != AnalogTaskKind::FileFlush && !descriptors.contains(&descriptor) {
            descriptors.push(descriptor);
        }
        if kind != AnalogTaskKind::FileDebug {
            self.queue.tasks += 1;
        }
    }

    fn deliver(&mut self, descriptor: u32, text: Option<&str>) -> Vec<AnalogFileWrite> {
        let writes = match text {
            Some(text) => self.write(descriptor, text),
            None => match self.accepted.close(descriptor) {
                Ok(()) => Vec::new(),
                Err(message) => vec![AnalogFileWrite::Warning(message)],
            },
        };
        self.task_delivered();
        self.delivered(writes)
    }

    fn skip(&mut self, kind: AnalogTaskKind) {
        if kind != AnalogTaskKind::FileDebug {
            self.task_delivered();
            self.candidate.clone_from(&self.accepted);
        }
    }

    fn deliver_debug(&mut self, descriptor: u32, text: &str) -> Vec<AnalogFileWrite> {
        let writes = self.write(descriptor, text);
        self.delivered(writes)
    }

    fn flush(&mut self, descriptor: u32) -> Vec<AnalogFileWrite> {
        // Every write reaches its file when it is delivered, so only a bad
        // descriptor is left to report.
        let writes = match self.accepted.write_targets(&self.options, descriptor) {
            Ok(_) => Vec::new(),
            Err(message) => vec![AnalogFileWrite::Warning(message)],
        };
        self.task_delivered();
        self.delivered(writes)
    }

    fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    fn checkpoint(&self) -> Result<String, String> {
        let images = self.accepted.capture()?;
        serde_json::to_string(&images).map_err(|error| error.to_string())
    }

    fn restore(&mut self, image: &str) -> Result<(), String> {
        let images: Vec<HandleImage> =
            serde_json::from_str(image).map_err(|error| error.to_string())?;
        self.accepted.restore(&self.options, &images)?;
        let failures = self.release();
        if let Some(failure) = failures.into_iter().next() {
            return Err(failure);
        }
        self.reset_analysis();
        self.warnings.clear();
        Ok(())
    }
}

fn scan_context(scope: &str) -> ScanContext<'_> {
    ScanContext {
        scope,
        time_shift: 0,
        time_precision: 0,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::xspice::verilog::effects::files::{HdlFileStore, HdlFileTarget};

    /// A run directory of the test's own on disk; the files themselves stay
    /// in the memory store.
    fn scratch(name: &str) -> std::path::PathBuf {
        let directory =
            std::env::temp_dir().join(format!("rspice-analog-files-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn table(directory: &std::path::Path) -> (AnalogHdlFiles, Arc<HdlFileStore>) {
        let store = Arc::new(HdlFileStore::new(HdlFileTarget::Memory));
        let options = HdlFileOptions::new(Some(directory), false, Arc::clone(&store));
        (AnalogHdlFiles::new(options, "x1"), store)
    }

    #[test]
    fn a_rejected_open_and_read_leave_no_descriptor_or_position_behind() {
        let directory = &scratch("rejected");
        let (mut files, store) = table(directory);
        store.apply(vec![
            crate::xspice::verilog::effects::files::FileOp::Write {
                path: directory.join("in.txt"),
                offset: 0,
                bytes: b"1 2.5\n3 4.5\n".to_vec(),
            },
        ]);
        files.begin_evaluation();
        let AnalogFileOpen::Opened(input) = files.open("in.txt", Some("r")) else {
            panic!("in.txt opens");
        };
        files.accept();
        // A rejected point reads a line; the retry reads the same one.
        for _ in 0..2 {
            files.begin_evaluation();
            let scan = files.scan(
                "x1",
                input,
                "%d %g",
                &[AnalogValueType::Integer, AnalogValueType::Real],
            );
            assert_eq!(scan.count, 2);
            assert_eq!(
                scan.values,
                vec![AnalogScanValue::Integer(1), AnalogScanValue::Real(2.5)]
            );
            let AnalogFileOpen::Opened(rejected) = files.open("rejected.txt", Some("w")) else {
                panic!("rejected.txt opens");
            };
            assert_eq!(rejected, input + 1);
        }
        files.begin_evaluation();
        assert_eq!(
            files
                .scan(
                    "x1",
                    input,
                    "%d %g",
                    &[AnalogValueType::Integer, AnalogValueType::Real]
                )
                .count,
            2
        );
        files.accept();
        files.begin_evaluation();
        let scan = files.scan(
            "x1",
            input,
            "%d %g",
            &[AnalogValueType::Integer, AnalogValueType::Real],
        );
        assert_eq!(
            scan.values,
            vec![AnalogScanValue::Integer(3), AnalogScanValue::Real(4.5)]
        );
        assert_eq!(store.written(&directory.join("rejected.txt")), None);
    }

    #[test]
    fn delivered_writes_land_in_the_store_and_a_checkpoint_reopens_them() {
        let directory = &scratch("delivered");
        let (mut files, store) = table(directory);
        files.begin_evaluation();
        let AnalogFileOpen::Opened(out) = files.open("out.txt", Some("w")) else {
            panic!("out.txt opens");
        };
        files.accept();
        let writes = files.deliver(out, Some("a 1\n"));
        assert_eq!(
            writes,
            vec![AnalogFileWrite::File {
                handle: out,
                name: "out.txt".into(),
                text: "a 1\n".into(),
            }]
        );
        let image = files.checkpoint().unwrap();
        files.deliver(out, Some("after the checkpoint\n"));
        let mut resumed = files.clone();
        resumed.restore(&image).unwrap();
        assert_eq!(
            store.written(&directory.join("out.txt")).as_deref(),
            Some(&b"a 1\n"[..])
        );
        resumed.deliver(out, Some("b 2\n"));
        assert_eq!(
            store.written(&directory.join("out.txt")).as_deref(),
            Some(&b"a 1\nb 2\n"[..])
        );
        assert_eq!(
            files.deliver(0x8000_0009, Some("x")),
            vec![AnalogFileWrite::Warning(
                "invalid file descriptor (0x80000009)".into()
            )]
        );
    }

    fn store_text(store: &HdlFileStore, path: std::path::PathBuf, text: &str) {
        store.apply(vec![
            crate::xspice::verilog::effects::files::FileOp::Write {
                path,
                offset: 0,
                bytes: text.as_bytes().to_vec(),
            },
        ]);
    }

    fn opened(files: &mut AnalogHdlFiles, name: &str, mode: &str) -> u32 {
        match files.open(name, Some(mode)) {
            AnalogFileOpen::Opened(descriptor) => descriptor,
            AnalogFileOpen::Failed(why) => panic!("{name} opens: {why:?}"),
        }
    }

    /// LRM 2.4 section 9.5.9: a rejected evaluation's reads give the position
    /// back, and the end of the file with it.
    #[test]
    fn a_rejected_line_is_read_again() {
        let directory = &scratch("lines");
        let (mut files, store) = table(directory);
        store_text(&store, directory.join("in.txt"), "one\ntwo\n");
        files.begin_evaluation();
        let input = opened(&mut files, "in.txt", "r");
        files.accept();
        for _ in 0..3 {
            files.begin_evaluation();
            assert_eq!(files.read_line(input), "one\n");
            assert_eq!(files.read_line(input), "two\n");
            assert_eq!(files.read_line(input), "");
            assert_eq!(files.end_of_file(input), 1);
        }
        files.begin_evaluation();
        assert_eq!((files.tell(input), files.end_of_file(input)), (0, 0));
        assert_eq!(files.read_line(input), "one\n");
        files.accept();
        files.begin_evaluation();
        assert_eq!(files.tell(input), 4);
        assert_eq!(files.seek(input, -1, 0), -1);
        assert_eq!(files.seek(input, -2, 2), 0);
        assert_eq!(files.read_line(input), "o\n");
        assert_eq!(files.last_error(0x8000_0040).0, 9);
    }

    /// A move between two writes of one evaluation is made between them when
    /// they are delivered, also when a second point is accepted first.
    #[test]
    fn a_move_between_writes_waits_for_the_first() {
        let directory = &scratch("moves");
        let (mut files, store) = table(directory);
        files.begin_evaluation();
        let out = opened(&mut files, "out.txt", "w+");
        files.accept();
        // A rejected evaluation's writes and moves are dropped.
        files.begin_evaluation();
        files.queued(AnalogTaskKind::FileWrite, out);
        assert_eq!(files.seek(out, 2, 0), 0);
        for _ in 0..2 {
            files.begin_evaluation();
            files.queued(AnalogTaskKind::FileWrite, out);
            assert_eq!(files.seek(out, 0, 0), 0);
            files.queued(AnalogTaskKind::FileWrite, out);
            assert_eq!(files.seek(out, 0, 2), 0);
            files.accept();
        }
        for text in ["abcd", "X", "efgh", "Y"] {
            files.deliver(out, Some(text));
        }
        assert_eq!(
            store.written(&directory.join("out.txt")).as_deref(),
            Some(&b"Ybcdefgh"[..])
        );
    }

    /// A task the host writes nothing for, as at a small-signal point, still
    /// counts, so a later move stays between its own two writes.
    #[test]
    fn a_skipped_task_does_not_delay_a_later_move() {
        let directory = &scratch("skipped");
        let (mut files, store) = table(directory);
        files.begin_evaluation();
        let out = opened(&mut files, "out.txt", "w+");
        files.queued(AnalogTaskKind::FileWrite, out);
        files.accept();
        files.skip(AnalogTaskKind::FileWrite);
        files.begin_evaluation();
        files.queued(AnalogTaskKind::FileWrite, out);
        assert_eq!(files.seek(out, 0, 0), 0);
        files.queued(AnalogTaskKind::FileWrite, out);
        files.accept();
        files.deliver(out, Some("abcd"));
        files.deliver(out, Some("X"));
        assert_eq!(
            store.written(&directory.join("out.txt")).as_deref(),
            Some(&b"Xbcd"[..])
        );
    }

    /// Text an evaluation wrote is not in the file yet, so a read of that
    /// file fails with the reason instead of returning what was there before.
    #[test]
    fn a_read_after_a_write_of_the_same_point_says_why_it_fails() {
        let directory = &scratch("unsettled");
        let (mut files, _store) = table(directory);
        files.begin_evaluation();
        let out = opened(&mut files, "out.txt", "w+");
        files.queued(AnalogTaskKind::FileWrite, out);
        assert_eq!(files.tell(out), -1);
        assert_eq!(files.read_line(out), "");
        files.queued(AnalogTaskKind::FileClose, out);
        assert_eq!(files.end_of_file(out), -1);
        files.accept();
        let warnings = files.take_warnings();
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(warnings[0].starts_with("$ftell: text written to file descriptor"));
        assert!(warnings[1].starts_with("$fgets: text written to file descriptor"));
        assert!(warnings[2].starts_with("$feof: invalid file descriptor"));
    }

    /// `%r` reads a number with a Verilog-AMS scale factor, and a string
    /// target takes a `%s` field as it is.
    #[test]
    fn a_scan_reads_scale_factors_and_words() {
        let (mut files, _store) = table(&scratch("scan"));
        let scan = files.scan_text(
            "x1",
            "2.2n 1.5K 3 word",
            "%r %r %r %s",
            &[
                AnalogValueType::Real,
                AnalogValueType::Real,
                AnalogValueType::Real,
                AnalogValueType::String,
            ],
        );
        assert_eq!(scan.count, 4);
        assert_eq!(
            scan.values,
            vec![
                AnalogScanValue::Real(2.2e-9),
                AnalogScanValue::Real(1500.0),
                AnalogScanValue::Real(3.0),
                AnalogScanValue::String("word".into()),
            ]
        );
    }
}
