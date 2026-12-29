//! The stack the compiler's recursive phases run on.
//!
//! Parsing, semantic analysis, lowering and code generation recurse over the
//! syntax tree, so the stack a compile needs grows with how deeply its source
//! nests: statements inside statements, parentheses, and chains of operators
//! (`a + b + c ...` builds a tree as deep as the chain is long). On desktop,
//! each compile runs on a thread whose stack is sized from the deepest
//! nesting its text can build
//! ([`nesting_bound`]), whatever thread called it; pages are committed only as
//! they are touched, so a shallow model costs no more than it would on the
//! caller's stack. A source that would need more stack than the machine has
//! memory is refused before it is read.

use std::cell::{Cell, RefCell};
use std::panic::AssertUnwindSafe;
use std::sync::Mutex;

use smol_str::SmolStr;

use crate::error::{CompileError, CompileResult, NestingLimit};
use crate::source::{SourceId, Span};

/// Stack every compile thread reserves, however shallow its source: the
/// compiler's own frames and an ordinary model. The built-in generator runs
/// the same phases on the same reservation.
const BASE_STACK_BYTES: usize = 256 * 1024 * 1024;

/// Stack reserved for each block, statement and bracket open at the deepest
/// point of a source. Measured on an unoptimized build, whose frames are the
/// largest: 53 KB per level for nested parentheses and calls, 48 KB for
/// nested blocks and conditions.
const STACK_PER_STRUCTURE: usize = 96 * 1024;

/// Stack reserved for each operator of the expression open at the deepest
/// point: 8 KB per term of a sum or a run of negations, 11 KB per level of
/// nested conditional expressions, measured as above.
const STACK_PER_OPERATOR: usize = 16 * 1024;

/// A browser worker has a fixed linear stack and a separate engine call
/// stack. In the optimized worker, nested multi-argument calls exhaust the
/// latter much sooner than flat arithmetic. Allow headroom for the caller
/// and differences between engines. See the weighting in nesting_bound.
#[cfg(any(test, target_arch = "wasm32"))]
const BROWSER_STACK_BUDGET: usize = 640;

thread_local! {
    /// The stack of the compile thread this is, or 0 on any other thread.
    static COMPILE_STACK: Cell<usize> = const { Cell::new(0) };
    /// What the compile on this thread is reading, for the error a fault in
    /// the compiler becomes.
    static READING: RefCell<Reading> = const {
        RefCell::new(Reading {
            module: None,
            span: None,
        })
    };
}

/// The module a compile is reading, and the statement or declaration in it.
struct Reading {
    module: Option<SmolStr>,
    span: Option<Span>,
}

/// Note that the compile on this thread has started on module `name`.
pub(crate) fn reading_module(name: &SmolStr, span: Span) {
    READING.with_borrow_mut(|reading| {
        reading.module = Some(name.clone());
        reading.span = Some(span);
    });
}

/// Note that the compile on this thread has reached `span`.
pub(crate) fn reading_at(span: Span) {
    READING.with_borrow_mut(|reading| reading.span = Some(span));
}

/// The error a panic of the compile on this thread becomes: the compile ends
/// with one error at what it was reading, and its caller (a check that runs
/// as the source is typed, a run) carries on.
fn fault() -> CompileError {
    READING.with_borrow_mut(|reading| CompileError::Fault {
        module: reading.module.take().map(String::from),
        span: reading.span.take(),
    })
}

/// Run `work`, turning a panic in it into [`fault`].
fn caught<T>(work: impl FnOnce() -> CompileResult<T>) -> CompileResult<T> {
    READING.with_borrow_mut(|reading| {
        reading.module = None;
        reading.span = None;
    });
    std::panic::catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(fault()))
}

/// Run `work`, which compiles `source`, on a compile thread with stack for
/// the nesting `source` can build, or inline on a compile thread that already
/// has that much.
///
/// A panic in `work` ends it with one error naming the module and the line
/// it was reading. A browser has only the caller's stack, so reject
/// excessive nesting before entering the parser.
pub(crate) fn run<T: Send>(
    source: &str,
    work: impl FnOnce() -> CompileResult<T> + Send,
) -> CompileResult<T> {
    let bound = nesting_bound(source);
    let stack = BASE_STACK_BYTES.saturating_add(bound.stack);
    if COMPILE_STACK.get() >= stack {
        return work();
    }
    #[cfg(target_arch = "wasm32")]
    if let Some((levels, offset)) = bound.browser_overflow {
        return Err(CompileError::NestingTooDeep {
            levels,
            limit: NestingLimit::Browser(BROWSER_STACK_BUDGET),
            span: Span::new(SourceId::new(0), offset, offset),
        });
    }
    let levels = bound.levels;
    let deepest = bound.deepest;
    if let Some(installed) = installed_memory_bytes()
        && u64::try_from(stack).unwrap_or(u64::MAX) > installed
    {
        return Err(CompileError::NestingTooDeep {
            levels,
            limit: NestingLimit::Memory {
                needed_bytes: stack as u64,
                installed_bytes: installed,
            },
            span: Span::new(SourceId::new(0), deepest, deepest),
        });
    }
    let work = Mutex::new(Some(work));
    let take = || {
        work.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("compile work runs once")
    };
    // The caller's abort hook goes with the work: a constant function or a
    // loop the phases evaluate (a generate bound, a parameter's value) stops
    // with the caller's run or job, not only at the next phase.
    rspice_veriloga_runtime::loop_abort::with_current_hook(|hook| {
        std::thread::scope(|scope| {
            let spawned = std::thread::Builder::new()
                .name("rspice-veriloga-compile".to_owned())
                .stack_size(stack)
                .spawn_scoped(scope, || {
                    COMPILE_STACK.set(stack);
                    caught(|| rspice_veriloga_runtime::loop_abort::with_hook(hook, take()))
                });
            match spawned {
                Ok(thread) => thread.join().unwrap_or_else(|_| Err(fault())),
                // No thread to give the source its stack: a browser, which
                // was bounded above, or a system out of address space.
                Err(_) if cfg!(target_arch = "wasm32") => caught(take()),
                Err(_) => Err(CompileError::NestingTooDeep {
                    levels,
                    limit: NestingLimit::Memory {
                        needed_bytes: stack as u64,
                        installed_bytes: installed_memory_bytes().unwrap_or(0),
                    },
                    span: Span::new(SourceId::new(0), deepest, deepest),
                }),
            }
        })
    })
}

/// How deeply a source can nest, read from its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Nesting {
    /// Levels of the syntax tree at the deepest point.
    pub(crate) levels: usize,
    /// Maximum stack beyond [`BASE_STACK_BYTES`] at any point in the source.
    pub(crate) stack: usize,
    /// The byte offset of the maximum nesting depth.
    pub(crate) deepest: u32,
    /// Actual depth and source offset when the browser first exceeds its budget.
    #[cfg(any(test, target_arch = "wasm32"))]
    browser_overflow: Option<(usize, u32)>,
}

/// One block open at a point of the source.
#[derive(Debug, Default)]
struct Frame {
    /// Statements opened in it and not yet ended (`if`, `for`, an event
    /// control): each holds the next statement as its body.
    open: usize,
    /// The `else` branches chained since the last statement that did not
    /// end with one: each `else if` holds the rest of the chain.
    chain: usize,
    /// Whether the last token ended a statement, so that an `else` next
    /// continues its chain and anything else ends the chain.
    ended: bool,
}

/// Independent upper bounds on syntax depth and compile stack use, read
/// from the source without parsing it.
///
/// It counts, at each point, the open blocks (`begin`, `case`, `function` and
/// their kind), the statements opened and not yet ended (`if`, `for`, an event
/// control), the `else` branches chained, the open brackets, and the
/// operators since the statement began. Each is at most one level of the
/// tree there, so their sum bounds the depth any phase recurses to; an
/// operator level costs less stack than the others.
pub(crate) fn nesting_bound(source: &str) -> Nesting {
    let bytes = source.as_bytes();
    let mut frames = vec![Frame::default()];
    let mut open_statements = 0_usize;
    let mut chains = 0_usize;
    let mut brackets = 0_usize;
    let mut operators = 0_usize;
    let mut deepest = Nesting {
        levels: 0,
        stack: 0,
        deepest: 0,
        #[cfg(any(test, target_arch = "wasm32"))]
        browser_overflow: None,
    };
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        let start = index;
        index += 1;
        match byte {
            _ if byte.is_ascii_whitespace() => continue,
            b'/' if bytes.get(index) == Some(&b'/') => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
                continue;
            }
            b'/' if bytes.get(index) == Some(&b'*') => {
                index += 1;
                while index < bytes.len()
                    && !(bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/'))
                {
                    index += 1;
                }
                index += 2;
                continue;
            }
            b'"' => {
                while index < bytes.len() && bytes[index] != b'"' {
                    index += if bytes[index] == b'\\' { 2 } else { 1 };
                }
                index += 1;
            }
            // An escaped identifier runs to the next white space.
            b'\\' => {
                while index < bytes.len() && !bytes[index].is_ascii_whitespace() {
                    index += 1;
                }
            }
            _ if byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$' => {
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric()
                        || bytes[index] == b'_'
                        || bytes[index] == b'$')
                {
                    index += 1;
                }
            }
            _ => {}
        }
        index = index.min(bytes.len());
        let word = &bytes[start..index];
        let frame = frames.last_mut().expect("the outermost frame stays");
        if std::mem::take(&mut frame.ended) {
            if word == b"else" {
                frame.chain += 1;
                chains += 1;
            } else {
                chains -= std::mem::take(&mut frame.chain);
            }
        }
        match word {
            b"(" | b"[" | b"{" => brackets += 1,
            b")" | b"]" | b"}" => brackets = brackets.saturating_sub(1),
            b";" => {
                // The separators in a for header end expressions, but the
                // loop and any enclosing statements still await their body.
                if brackets == 0 {
                    open_statements -= std::mem::take(&mut frame.open);
                    frame.ended = true;
                }
                operators = 0;
            }
            b"+" | b"-" | b"*" | b"/" | b"%" | b"<" | b">" | b"=" | b"!" | b"~" | b"&" | b"|"
            | b"^" | b"?" | b":" => operators += 1,
            b"@" | b"#" | b"if" | b"for" | b"while" | b"repeat" | b"forever" | b"always"
            | b"initial" | b"analog" => {
                frame.open += 1;
                open_statements += 1;
            }
            b"begin" | b"case" | b"casex" | b"casez" | b"fork" | b"function" | b"task"
            | b"generate" | b"specify" => {
                frames.push(Frame::default());
                operators = 0;
            }
            b"end" | b"endcase" | b"join" | b"join_any" | b"join_none" | b"endfunction"
            | b"endtask" | b"endgenerate" | b"endspecify" => {
                if frames.len() > 1
                    && let Some(closed) = frames.pop()
                {
                    open_statements -= closed.open;
                    chains -= closed.chain;
                }
                // The statement that held the block ends with it.
                let frame = frames.last_mut().expect("the outermost frame stays");
                open_statements -= std::mem::take(&mut frame.open);
                frame.ended = true;
                operators = 0;
            }
            _ => continue,
        }
        let structures = frames.len() + open_statements + chains + brackets;
        let stack = structures
            .saturating_mul(STACK_PER_STRUCTURE)
            .saturating_add(operators.saturating_mul(STACK_PER_OPERATOR));
        // Parentheses cost more stack per level than operators. A short
        // parenthesized expression can set the native stack reservation
        // while a longer sum sets the browser's nesting limit.
        deepest.stack = deepest.stack.max(stack);
        let levels = structures + operators;
        // Charge three levels for brackets (including function arguments)
        // and two for open statements. Operators, blocks and else chains
        // cost one. Keep the first over-budget location for the diagnostic.
        #[cfg(any(test, target_arch = "wasm32"))]
        if deepest.browser_overflow.is_none()
            && levels
                .saturating_add(brackets.saturating_mul(2))
                .saturating_add(open_statements)
                > BROWSER_STACK_BUDGET
        {
            deepest.browser_overflow = Some((levels, u32::try_from(start).unwrap_or(u32::MAX)));
        }
        if levels > deepest.levels {
            deepest.levels = levels;
            deepest.deepest = u32::try_from(start).unwrap_or(u32::MAX);
        }
    }
    deepest
}

/// Memory allowed for each iteration a loop is unrolled to: the statements
/// its body analyzes to, with room for a body of several statements.
const UNROLLED_ITERATION_BYTES: u64 = 16 * 1024;

/// The most iterations a module's loops unroll to where the host cannot say
/// how much memory it has, as a browser cannot.
const UNROLL_ITERATIONS_UNKNOWN_MEMORY: usize = 65_536;

/// Memory allowed for each element of an array: its slot, its name and the
/// statement that gives it its first value.
const ARRAY_ELEMENT_BYTES: u64 = 1024;

/// The memory a browser is taken to have, as it cannot say: about what one
/// tab holds before the browser stops it.
const BROWSER_MEMORY_BYTES: u64 = 1 << 30;

/// How many items of `bytes_each` bytes this machine's memory holds.
pub(crate) fn machine_count(bytes_each: u64) -> usize {
    static INSTALLED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let installed =
        *INSTALLED.get_or_init(|| installed_memory_bytes().unwrap_or(BROWSER_MEMORY_BYTES));
    usize::try_from(installed / bytes_each.max(1)).unwrap_or(usize::MAX)
}

/// The most elements one array holds, a parameter array or a net or
/// variable array: as many as this machine's memory holds.
pub(crate) fn array_element_limit() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| machine_count(ARRAY_ELEMENT_BYTES))
}

/// The most iterations the loops of one module unroll to: as many as this
/// machine's memory holds.
pub(crate) fn unroll_limit() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        installed_memory_bytes().map_or(UNROLL_ITERATIONS_UNKNOWN_MEMORY, |installed| {
            usize::try_from(installed / UNROLLED_ITERATION_BYTES).unwrap_or(usize::MAX)
        })
    })
}

/// The memory installed in this machine, or `None` where the host cannot
/// say, as a browser cannot.
fn installed_memory_bytes() -> Option<u64> {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct MemoryStatus {
            length: u32,
            memory_load: u32,
            total_physical: u64,
            available_physical: u64,
            total_page_file: u64,
            available_page_file: u64,
            total_virtual: u64,
            available_virtual: u64,
            available_extended_virtual: u64,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GlobalMemoryStatusEx(buffer: *mut MemoryStatus) -> i32;
        }
        let mut status = MemoryStatus {
            length: std::mem::size_of::<MemoryStatus>() as u32,
            memory_load: 0,
            total_physical: 0,
            available_physical: 0,
            total_page_file: 0,
            available_page_file: 0,
            total_virtual: 0,
            available_virtual: 0,
            available_extended_virtual: 0,
        };
        // SAFETY: `status` is a live, writable MEMORYSTATUSEX whose `length`
        // states its size, as the call requires.
        let answered = unsafe { GlobalMemoryStatusEx(&mut status) } != 0;
        answered.then_some(status.total_physical)
    }
    #[cfg(unix)]
    {
        // SAFETY: sysconf reads constants of the running system.
        let (pages, page) = unsafe {
            (
                libc::sysconf(libc::_SC_PHYS_PAGES),
                libc::sysconf(libc::_SC_PAGESIZE),
            )
        };
        (pages > 0 && page > 0).then(|| pages as u64 * page as u64)
    }
    #[cfg(not(any(windows, unix)))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_runs_once_on_one_compile_thread_and_nested_work_stays_on_it() {
        let outer = run("", || {
            let outer = std::thread::current().id();
            let inner = run("", || Ok(std::thread::current().id()))?;
            Ok((outer, inner))
        })
        .unwrap();
        assert_eq!(outer.0, outer.1);
        assert_ne!(outer.0, std::thread::current().id());
    }

    #[test]
    fn canonical_analysis_and_lowering_share_one_compile_stack() {
        use crate::metrics::{PhaseTiming, PipelineControl, PipelineMetrics, PipelinePhase};

        #[derive(Default)]
        struct Observer(Mutex<Vec<(PipelinePhase, std::thread::ThreadId)>>);
        impl PipelineControl for Observer {
            fn is_cancelled(&self) -> bool {
                false
            }

            fn phase_completed(&self, timing: PhaseTiming, _: &PipelineMetrics) {
                self.0
                    .lock()
                    .unwrap()
                    .push((timing.phase, std::thread::current().id()));
            }
        }

        let observer = Observer::default();
        crate::VerilogACompiler::default()
            .compile_canonical_ir_module_measured_with_control(
                "module counter; integer n; initial n = 1; endmodule",
                None,
                &observer,
            )
            .unwrap();
        let phases = observer.0.into_inner().unwrap();
        let thread_for = |phase| phases.iter().find(|(p, _)| *p == phase).unwrap().1;
        let lex = thread_for(PipelinePhase::Lex);
        assert_eq!(lex, thread_for(PipelinePhase::Semantic));
        assert_eq!(lex, thread_for(PipelinePhase::HirLowering));
        assert_eq!(lex, thread_for(PipelinePhase::IntegrityValidation));
    }

    #[test]
    fn the_callers_abort_hook_reaches_the_compile_thread() {
        use rspice_veriloga_runtime::loop_abort::{aborted, with_hook};
        assert!(!run("", || Ok(aborted())).unwrap());
        assert!(with_hook(&|| true, || run("", || Ok(aborted()))).unwrap());
    }

    #[test]
    fn a_panic_in_the_work_is_one_error_at_what_it_was_reading() {
        let span = Span::new(SourceId::new(0), 7, 9);
        let error = run("", || -> CompileResult<()> {
            reading_module(&SmolStr::new("amp"), Span::new(span.source, 0, 1));
            reading_at(span);
            panic!("compile work failed")
        })
        .expect_err("the panic must end the compile with an error");
        assert!(matches!(
            &error,
            CompileError::Fault { module: Some(module), span: Some(at) }
                if module == "amp" && *at == span
        ));
        // The thread that asked carries on and can compile again.
        assert_eq!(run("", || Ok(1)).unwrap(), 1);
    }

    #[test]
    fn stack_reservation_and_browser_depth_can_peak_in_different_expressions() {
        let parens = format!("x={}v{};", "(".repeat(200), ")".repeat(200));
        let sum = format!("y={}v;", "v+".repeat(1040));
        for source in [format!("{parens}{sum}"), format!("{sum}{parens}")] {
            let bound = nesting_bound(&source);
            assert_eq!(bound.levels, 1042);
            assert_eq!(bound.deepest as usize, source.rfind('+').unwrap());
            assert_eq!(bound.stack, nesting_bound(&parens).stack);
        }
    }

    #[test]
    fn browser_budget_counts_call_frames_and_preserves_the_first_diagnostic() {
        let calls = |n| format!("x={}v{};", "max(v,".repeat(n), ")".repeat(n));
        let flat = |n| format!("x={}v;", "v+".repeat(n));
        let budget = super::BROWSER_STACK_BUDGET;
        let fits = (budget - 2) / 3;
        assert_eq!(nesting_bound(&calls(fits)).browser_overflow, None);
        assert_eq!(nesting_bound(&flat(budget - 2)).browser_overflow, None);
        let first = calls(fits + 1);
        let later = flat(budget);
        let excess = nesting_bound(&format!("{first}{later}")).browser_overflow;
        assert_eq!(excess, Some((fits + 3, first.rfind('(').unwrap() as u32)));
        assert_eq!(
            nesting_bound(&format!("{later}{first}")).browser_overflow,
            Some((budget + 1, later.rfind('+').unwrap() as u32 - 2))
        );
        assert!(
            nesting_bound(&"if(v) ".repeat(budget / 2))
                .browser_overflow
                .is_some()
        );
    }

    #[test]
    fn for_header_separators_keep_enclosing_statements_open() {
        let header = "for(i=0;i<1;i=i+1)";
        let single = nesting_bound(&format!("{header}begin x=((a)); end"));
        let nested = nesting_bound(&format!("if (a) {header}{header}begin x=((a)); end"));
        assert_eq!(nested.levels, single.levels + 2);
        assert_eq!(nested.stack, single.stack + 2 * super::STACK_PER_STRUCTURE);
    }

    #[test]
    fn the_bound_counts_each_way_a_source_nests() {
        let levels = |source: &str| nesting_bound(source).levels;
        assert_eq!(levels("x = 1;"), 2);
        assert_eq!(levels("x = a + b + c + d;"), 5);
        assert_eq!(levels("x = ((((a))));"), 6);
        assert_eq!(levels("if (a) if (b) if (c) x = 1;"), 5);
        assert_eq!(levels("begin begin begin x = 1; end end end"), 5);
        // Each `else if` holds the rest of its chain; a chain ends at the
        // first statement that does not continue it.
        let chain = "if (a) x = 1; else if (b) x = 2; else if (c) x = 3; else x = 4;";
        assert_eq!(levels(chain), 5);
        let after = format!("{chain} y = 1; if (d) y = 2; else y = 3;");
        assert_eq!(levels(&after), 5);
        assert_eq!(
            levels("if (a) begin x = 1; end else if (b) begin x = 2; end else x = 3;"),
            5
        );
        // Text in comments and strings does not nest, and text cut short
        // ends the scan.
        assert_eq!(
            levels("x = 1; // ((((((\n/* if if if */ $strobe(\"((((\");"),
            2
        );
        assert_eq!(levels("x = \"((( \u{e9}"), 2);
        assert_eq!(levels("x = 1; /* ((("), 2);
    }
}
