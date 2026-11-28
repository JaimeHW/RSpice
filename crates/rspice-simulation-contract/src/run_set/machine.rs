//! The machine a run set is edited and run on, and how much of a run set it
//! holds.
//!
//! On the reader's own machine a run set is as large as that machine holds:
//! every point runs at least one task, and each task keeps its record in
//! memory until it runs, so a space whose tasks need more memory than the
//! machine has installed is refused, saying how many it makes and what
//! there is. The count is reckoned from the axes as written, before any
//! point is held, so a mistyped step is refused rather than expanded. Where
//! the host cannot say what its machine has (the cloud's shared hardware, a
//! browser tab) the engine's fixed count of runs bounds the run set instead.

/// The machine a run set is held on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunSetMachine {
    /// The memory the machine has installed, and what one task holds of it
    /// at least; `None` where the host cannot say.
    memory: Option<(u64, u64)>,
}

impl RunSetMachine {
    /// A machine that cannot say what it has, where the engine's fixed count
    /// of runs bounds a run set.
    #[must_use]
    pub const fn unknown() -> Self {
        Self { memory: None }
    }

    /// A machine with `installed_memory` bytes, on which each task of a run
    /// holds at least `task_bytes`.
    #[must_use]
    pub const fn with_memory(installed_memory: u64, task_bytes: u64) -> Self {
        Self {
            memory: Some((installed_memory, task_bytes)),
        }
    }

    /// Why this machine cannot hold `count` tasks, opening with `subject`
    /// ("This range makes"), or `None` when it can.
    #[must_use]
    pub fn refusal(&self, subject: &str, count: f64, noun: &str) -> Option<String> {
        let counted = grouped(count);
        match self.memory {
            Some((installed, task_bytes)) => {
                let needed = count * task_bytes as f64;
                (needed > installed as f64).then(|| {
                    format!(
                        "{subject} {counted} {noun}, whose runs hold at least {} in memory, more \
                         than the {} this computer has.",
                        memory_words(needed),
                        memory_words(installed as f64)
                    )
                })
            }
            None => {
                let limit = rspice_core::ResourceLimits::default().max_batch_runs;
                (count > limit as f64).then(|| {
                    format!(
                        "{subject} {counted} {noun}, more than the {} runs a run set holds \
                         where the machine it runs on cannot be asked.",
                        grouped(limit as f64)
                    )
                })
            }
        }
    }
}

/// `count`, a whole number, with its thousands grouped: `10,648`.
fn grouped(count: f64) -> String {
    let digits = format!("{:.0}", count.max(0.0));
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `bytes` as the operating system states memory, `3.1 GB`, as every
/// refusal for want of memory says it.
fn memory_words(bytes: f64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * MB;
    if bytes >= GB {
        format!("{:.1} GB", bytes / GB)
    } else {
        format!("{:.0} MB", (bytes / MB).max(1.0))
    }
}
