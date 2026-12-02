//! The drive a run's results are written to, and the room it has. The Save
//! panel measures a run against it, Run warns before a run that may not fit
//! above its reserve, and a run pauses at the reserve rather than fill it.
//! The app and the command line both ask here, so they name the same drive
//! and say the same of it.

use std::sync::Arc;
#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::{AtomicU64, Ordering};

pub use rspice_results_store::{DiskGuard, FreeSpace};

/// The free space a run leaves on its drive where nothing sets one: the
/// command line's, and Preferences' until a person changes it.
pub const DEFAULT_RESERVE_BYTES: u64 =
    rspice_simulation_contract::output_policy::RunRetention::DEFAULT_RESERVE_BYTES;

/// The drive a run's results go to, and what it has free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultsDrive {
    /// How a reader knows the drive: "C:" on Windows, the results folder
    /// elsewhere.
    pub name: String,
    pub free_bytes: u64,
}

/// The drive this process writes its runs' results to, or `None` where the
/// host cannot say, as a browser cannot.
#[must_use]
pub fn results_drive() -> Option<ResultsDrive> {
    Some(ResultsDrive {
        name: results_drive_name(),
        free_bytes: results_free_space()()?,
    })
}

/// How a reader knows the drive a run's results go to.
#[must_use]
pub fn results_drive_name() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        drive_name(&crate::results_store::stores_root())
    }
    #[cfg(target_arch = "wasm32")]
    {
        "this browser's storage".to_owned()
    }
}

/// The free space of the results drive, as a run's writers ask it: what a
/// test on this thread pretends, read where the writer runs, or what the
/// operating system says.
#[must_use]
pub fn results_free_space() -> FreeSpace {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(free) = PRETENDED.with_borrow(Clone::clone) {
        return Arc::new(move || Some(free.load(Ordering::Acquire)));
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let root = crate::results_store::stores_root();
        Arc::new(move || {
            // The folder may not exist before the first run: the drive is
            // the folder's parent's.
            let at = if root.exists() {
                root.as_path()
            } else {
                root.parent().unwrap_or(&root)
            };
            rspice_results_store::available_bytes(at)
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        Arc::new(|| None)
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// The free space a test on this thread gives the results drive.
    static PRETENDED: std::cell::RefCell<Option<Arc<AtomicU64>>> =
        const { std::cell::RefCell::new(None) };
}

/// Measure, warn and run from this thread as if the results drive had
/// `free` bytes free, which the test may change as a run goes: how a test
/// reaches a full drive without filling one. A run started from this thread
/// carries the figure to its writers, whichever thread they write on.
#[cfg(any(test, feature = "test-support"))]
pub fn pretend_results_drive_here(free: Arc<AtomicU64>) {
    PRETENDED.set(Some(free));
}

/// Measure, warn and run from this thread against the real drive again.
#[cfg(any(test, feature = "test-support"))]
pub fn forget_results_drive_here() {
    PRETENDED.set(None);
}

/// "C:" for a path on a Windows drive, the share for a network path, and the
/// path itself elsewhere, where a drive has no name of its own.
fn drive_name(path: &std::path::Path) -> String {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if let Some(Component::Prefix(prefix)) = path.components().next() {
            return match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    format!("{}:", char::from(letter).to_ascii_uppercase())
                }
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => format!(
                    "\\\\{}\\{}",
                    server.to_string_lossy(),
                    share.to_string_lossy()
                ),
                _ => prefix.as_os_str().to_string_lossy().into_owned(),
            };
        }
    }
    path.display().to_string()
}

/// A run that may write more than its results drive has above the reserve:
/// it waits, before it starts, for Run anyway or Stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskWarning {
    /// The most the run writes.
    pub bytes: u64,
    pub drive: String,
    pub free_bytes: u64,
    pub reserve_bytes: u64,
}

impl DiskWarning {
    /// The warning for a run that writes at most `bytes`, when the drive
    /// has less than that above `reserve_bytes`; `None` when it fits or the
    /// drive cannot say what it has.
    #[must_use]
    pub fn of(bytes: u64, drive: Option<ResultsDrive>, reserve_bytes: u64) -> Option<Self> {
        let drive = drive?;
        (bytes > drive.free_bytes.saturating_sub(reserve_bytes)).then_some(Self {
            bytes,
            drive: drive.name,
            free_bytes: drive.free_bytes,
            reserve_bytes,
        })
    }

    /// Whether the run waits for Run anyway under `cap`, the most it may
    /// keep: not when a cap within the drive's room above the reserve stops
    /// it first.
    #[must_use]
    pub fn waits_under(&self, cap: Option<u64>) -> bool {
        cap.is_none_or(|cap| cap > self.free_bytes.saturating_sub(self.reserve_bytes))
    }

    /// What the run may write against what the drive has: the band's words.
    #[must_use]
    pub fn numbers(&self) -> String {
        format!(
            "This run may write up to {}, and {} has {} free above its {} reserve.",
            size_words(self.bytes),
            self.drive,
            size_words(self.free_bytes.saturating_sub(self.reserve_bytes)),
            size_words(self.reserve_bytes)
        )
    }

    /// The same, with what running it anyway does.
    #[must_use]
    pub fn message(&self) -> String {
        format!(
            "{} Run anyway starts it, and it pauses if the drive comes down to the reserve.",
            self.numbers()
        )
    }

    /// The status line's words: "Writes up to 26 GB · 20 GB free on C:".
    #[must_use]
    pub fn status(&self) -> String {
        format!(
            "Writes up to {} \u{b7} {} free on {}",
            size_words(self.bytes),
            size_words(self.free_bytes.saturating_sub(self.reserve_bytes)),
            self.drive
        )
    }
}

/// A run paused because its results drive came down to the reserve: what it
/// says where the run's state shows and in the run's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskPause {
    pub drive: String,
    pub free_bytes: u64,
    pub reserve_bytes: u64,
}

impl DiskPause {
    /// "Paused: C: has 1.9 GB free, and runs pause at 2 GB. Free some space,
    /// then resume."
    #[must_use]
    pub fn message(&self) -> String {
        format!(
            "Paused: {} has {} free, and runs pause at {}. Free some space, then resume.",
            self.drive,
            size_words(self.free_bytes),
            size_words(self.reserve_bytes)
        )
    }

    /// The run's state in a few words: "Paused · 1.9 GB free on C:".
    #[must_use]
    pub fn status(&self) -> String {
        format!(
            "Paused \u{b7} {} free on {}",
            size_words(self.free_bytes),
            self.drive
        )
    }

    /// The command line's words: it resumes by itself once there is room.
    #[must_use]
    pub fn command_line_message(&self) -> String {
        format!(
            "Paused: {} has {} free, and runs pause at {}. Free some space and the run resumes; \
             Ctrl+C stops it.",
            self.drive,
            size_words(self.free_bytes),
            size_words(self.reserve_bytes)
        )
    }
}

/// `bytes` as a reader sizes a disk: "0.6 GB", "40 MB", "412 GB". The Save
/// panel's meter and every word said of a run's drive use it, so they agree.
#[must_use]
pub fn size_words(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let trimmed = |text: String| {
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_owned()
        } else {
            text
        }
    };
    let gb = bytes as f64 / GIB;
    if gb >= 10.0 {
        format!("{gb:.0} GB")
    } else if gb >= 0.1 {
        format!("{} GB", trimmed(format!("{gb:.1}")))
    } else if gb >= 0.01 {
        format!("{} GB", trimmed(format!("{gb:.2}")))
    } else if bytes as f64 >= MIB {
        format!("{:.0} MB", bytes as f64 / MIB)
    } else {
        format!("{} kB", (bytes as f64 / 1024.0).ceil())
    }
}

/// What a run says as it writes on after a pause: "Resumed: C: has room
/// above its 2 GB reserve again."
#[must_use]
pub fn resumed_message(drive: &str, reserve_bytes: u64) -> String {
    format!(
        "Resumed: {drive} has room above its {} reserve again.",
        size_words(reserve_bytes)
    )
}

/// How a reader knows the drive `path` is on: "C:" on Windows, the path
/// itself elsewhere.
#[must_use]
pub fn drive_of(path: &std::path::Path) -> String {
    drive_name(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn drive(free: u64) -> Option<ResultsDrive> {
        Some(ResultsDrive {
            name: "C:".to_owned(),
            free_bytes: free,
        })
    }

    #[test]
    fn a_run_warns_only_past_the_room_above_the_reserve() {
        assert_eq!(DiskWarning::of(8 * GIB, drive(10 * GIB), 2 * GIB), None);
        let warning =
            DiskWarning::of(8 * GIB + 1, drive(10 * GIB), 2 * GIB).expect("past the room");
        assert_eq!(warning.free_bytes, 10 * GIB);
        assert_eq!(
            DiskWarning::of(u64::MAX, None, 2 * GIB),
            None,
            "no drive, no warning"
        );
    }

    #[test]
    fn a_pause_says_its_sizes_as_the_save_panel_does() {
        let pause = DiskPause {
            drive: "C:".to_owned(),
            free_bytes: 19 * GIB / 10,
            reserve_bytes: 2 * GIB,
        };
        assert_eq!(
            pause.message(),
            "Paused: C: has 1.9 GB free, and runs pause at 2 GB. Free some space, then resume."
        );
        assert_eq!(size_words(412 * GIB), "412 GB");
        assert_eq!(size_words(7 << 20), "7 MB");
    }

    #[test]
    fn a_run_waits_unless_a_cap_within_the_room_stops_it_first() {
        let warning = DiskWarning::of(20 * GIB, drive(10 * GIB), 2 * GIB).expect("past the room");
        assert!(warning.waits_under(None), "no cap: the run waits");
        assert!(
            warning.waits_under(Some(8 * GIB + 1)),
            "a cap past the room"
        );
        assert!(
            !warning.waits_under(Some(8 * GIB)),
            "a cap within the room stops it first"
        );
    }

    #[test]
    fn a_pretended_drive_is_read_where_the_writer_runs() {
        let free = Arc::new(AtomicU64::new(5 * GIB));
        pretend_results_drive_here(Arc::clone(&free));
        let asked = results_free_space();
        forget_results_drive_here();
        let elsewhere = std::thread::spawn(move || asked())
            .join()
            .expect("the writer");
        assert_eq!(elsewhere, Some(5 * GIB));
        free.store(GIB, Ordering::Release);
        assert_eq!(free.load(Ordering::Acquire), GIB);
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_drive_is_named_by_its_letter() {
        assert_eq!(drive_name(std::path::Path::new(r"c:\Temp\rspice")), "C:");
        assert_eq!(
            drive_name(std::path::Path::new(r"\\server\share\runs")),
            r"\\server\share"
        );
    }
}
