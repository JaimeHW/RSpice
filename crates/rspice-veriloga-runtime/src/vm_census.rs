//! A census of interpreter evaluations: every run of a bytecode VM, a tree
//! walk or the digital interpreter, counted by what ran and who asked.
//!
//! A JIT build must reach no interpreter, so this proves it per deck. Never
//! shipped: the `vm-census` feature exists for that proof alone, and every
//! site that records is compiled out without it.
//!
//! Each interpreter entry records its kind and its caller, which the entry
//! learns by `#[track_caller]`. The first evaluation at a site also records
//! the calling thread's name (a test's name under libtest) and, when
//! `RSPICE_VM_CENSUS_TRACE` is set, a backtrace. At process exit the table is
//! appended to the file `RSPICE_VM_CENSUS` names, or written to standard
//! error when it names none.

use std::backtrace::Backtrace;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::panic::Location;
use std::sync::{Mutex, Once};

/// How many distinct thread names one site keeps.
const THREADS_PER_SITE: usize = 4;

struct Site {
    kind: String,
    location: &'static Location<'static>,
    count: u64,
    threads: Vec<String>,
    trace: Option<String>,
}

type Key = ([(usize, usize); 3], usize);

static SITES: Mutex<Option<HashMap<Key, Site>>> = Mutex::new(None);
static AT_EXIT: Once = Once::new();

unsafe extern "C" {
    fn atexit(callback: extern "C" fn()) -> i32;
}

extern "C" fn write_at_exit() {
    let rows = take();
    if rows.is_empty() {
        return;
    }
    let text = format_rows(&rows);
    match std::env::var_os("RSPICE_VM_CENSUS") {
        Some(path) => {
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = file.write_all(text.as_bytes());
            }
        }
        None => eprint!("{text}"),
    }
}

/// One site's count, as [`take`] reports it.
#[derive(Clone, Debug)]
pub struct CensusRow {
    /// What ran: the interpreter and why its compiled form did not.
    pub kind: String,
    /// `file:line:column` of the caller.
    pub site: String,
    /// Evaluations at this site.
    pub count: u64,
    /// The first few distinct thread names that evaluated here.
    pub threads: Vec<String>,
    /// The first evaluation's backtrace, when traces were asked for.
    pub trace: Option<String>,
}

/// Count one interpreter evaluation of `kind` at `location`.
#[inline(never)]
#[cold]
pub fn record(kind: &'static str, location: &'static Location<'static>) {
    record_parts([kind, "", ""], location);
}

/// [`record`] for a kind named by up to three parts, joined by `: `.
#[inline(never)]
#[cold]
pub fn record_parts(parts: [&'static str; 3], location: &'static Location<'static>) {
    AT_EXIT.call_once(|| {
        // SAFETY: `write_at_exit` is a plain `extern "C"` function with no
        // arguments, as the C runtime's exit handlers must be.
        unsafe {
            atexit(write_at_exit);
        }
    });
    let key = (
        parts.map(|part| (part.as_ptr() as usize, part.len())),
        std::ptr::from_ref(location) as usize,
    );
    let mut guard = SITES.lock().unwrap_or_else(|poison| poison.into_inner());
    let sites = guard.get_or_insert_with(HashMap::new);
    let site = sites.entry(key).or_insert_with(|| Site {
        kind: parts
            .iter()
            .filter(|part| !part.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(": "),
        location,
        count: 0,
        threads: Vec::new(),
        trace: std::env::var_os("RSPICE_VM_CENSUS_TRACE")
            .map(|_| Backtrace::force_capture().to_string()),
    });
    site.count += 1;
    if site.threads.len() < THREADS_PER_SITE {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        if !site.threads.iter().any(|known| known == name) {
            site.threads.push(name.to_owned());
        }
    }
}

/// Every site counted since the last call, most evaluations first, and
/// forget them.
pub fn take() -> Vec<CensusRow> {
    let sites = SITES
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .take()
        .unwrap_or_default();
    let mut rows: Vec<CensusRow> = sites
        .into_values()
        .map(|site| CensusRow {
            kind: site.kind,
            site: format!(
                "{}:{}:{}",
                site.location.file(),
                site.location.line(),
                site.location.column()
            ),
            count: site.count,
            threads: site.threads,
            trace: site.trace,
        })
        .collect();
    rows.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.site.cmp(&b.site))
    });
    rows
}

/// `rows` as text, one line per site and its trace beneath it.
pub fn format_rows(rows: &[CensusRow]) -> String {
    let mut text = String::new();
    let _ = writeln!(
        text,
        "== vm census: {} sites, {} evaluations ({})",
        rows.len(),
        rows.iter().map(|row| row.count).sum::<u64>(),
        std::env::current_exe().map_or_else(|_| "?".into(), |exe| exe.display().to_string())
    );
    for row in rows {
        let _ = writeln!(
            text,
            "{:>12}  {:<44} {}  [{}]",
            row.count,
            row.kind,
            row.site,
            row.threads.join(", ")
        );
        if let Some(trace) = &row.trace {
            for line in trace
                .lines()
                .filter(|line| line.contains("rspice") && !line.contains("vm_census"))
                .take(40)
            {
                let _ = writeln!(text, "              | {}", line.trim());
            }
        }
    }
    text
}
