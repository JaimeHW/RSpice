//! Every built-in the compiler knows, called with every argument count from
//! none to eight and every kind of argument, is answered with a diagnostic
//! or compiles. None of them stops the compiler: a half-typed call is what an
//! editor's check reads between keystrokes.

use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use rspice_veriloga::VerilogACompiler;
use rspice_veriloga::language_catalog::{BuiltinKind, builtins};

/// The kinds of argument a call is written with.
const ARGUMENTS: &[&str] = &["1.5", "\"s\"", "V(a, b)", "'{1.0, 2.0}", "br"];

/// Arguments tried only a few at a time: a bare net, and an empty argument.
const SPARSE_ARGUMENTS: &[&str] = &["a", ""];

/// Event functions written only inside `@( )`.
const EVENTS: &[&str] = &[
    "cross",
    "above",
    "timer",
    "initial_step",
    "final_step",
    "absdelta",
];

/// A module around `site`. Its discipline is declared in place: reading
/// the standard header for every call would double the test's time.
fn module(site: &str) -> String {
    format!(
        "nature Voltage; access = V; units = \"V\"; abstol = 1e-6; endnature\n\
         nature Current; access = I; units = \"A\"; abstol = 1e-12; endnature\n\
         discipline electrical; potential Voltage; flow Current; enddiscipline\n\
         module m(a, b);\n\
         inout a, b;\n\
         electrical a, b;\n\
         branch (a, b) br;\n\
         real x;\n\
         analog begin\n\
         {site}\n\
         end\n\
         endmodule\n"
    )
}

/// The argument lists a call is tried with: every count from none to eight
/// of one kind, and a few of each kind behind a probe, which is where most
/// built-ins take the expression they work on.
fn argument_lists() -> Vec<String> {
    let mut lists = vec![String::new()];
    for count in 1..=8 {
        for argument in ARGUMENTS {
            lists.push(vec![*argument; count].join(", "));
        }
    }
    for count in 2..=4 {
        for argument in ARGUMENTS.iter().chain(SPARSE_ARGUMENTS) {
            lists.push(vec![*argument; count].join(", "));
            let mut behind_probe = vec!["V(a, b)"];
            behind_probe.extend(std::iter::repeat_n(*argument, count - 1));
            lists.push(behind_probe.join(", "));
        }
    }
    lists.sort();
    lists.dedup();
    lists
}

/// The statement a built-in is called in, if it is called.
fn site(name: &str, kind: BuiltinKind, arguments: &str) -> Option<String> {
    let call = format!("{name}({arguments})");
    match kind {
        BuiltinKind::SystemTask => Some(format!("{call};")),
        BuiltinKind::Constant => None,
        BuiltinKind::Function | BuiltinKind::AnalogOperator => Some(format!("I(a, b) <+ {call};")),
        BuiltinKind::SystemFunction => Some(format!("x = {call};")),
    }
}

/// What each panic said and where, by its message: the compile that panics
/// runs on a thread of its own.
static PANICS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}

#[test]
fn no_call_of_a_built_in_stops_the_compiler() {
    std::panic::set_hook(Box::new(|info| {
        let location = info
            .location()
            .map_or_else(String::new, |location| location.to_string());
        PANICS
            .lock()
            .unwrap()
            .push((panic_text(info.payload()), location));
    }));
    let lists = argument_lists();
    let mut statements = Vec::new();
    for (name, kind) in builtins() {
        for arguments in &lists {
            statements.extend(site(name, kind, arguments));
        }
    }
    for name in EVENTS {
        for arguments in &lists {
            statements.push(format!("@({name}({arguments})) x = 1;"));
        }
    }
    let next = AtomicUsize::new(0);
    let stopped = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(4, |count| count.get().min(8));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let compiler = VerilogACompiler::default();
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(statement) = statements.get(index) else {
                        break;
                    };
                    let source = module(statement);
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        compiler.compile_runtime(&source, None).map(|_| ())
                    }));
                    let finding = match outcome {
                        Ok(Ok(())) => None,
                        Ok(Err(error)) => {
                            let message = error.to_string();
                            if message.trim().is_empty() {
                                Some(format!("`{statement}` was refused without a message"))
                            } else if error.diagnostic_code() == "VA-COMPILER-FAULT" {
                                Some(format!("`{statement}`: {message}"))
                            } else {
                                None
                            }
                        }
                        Err(payload) => {
                            let text = panic_text(payload.as_ref());
                            let location = PANICS
                                .lock()
                                .unwrap()
                                .iter()
                                .find(|(said, _)| *said == text)
                                .map(|(_, location)| location.clone())
                                .unwrap_or_default();
                            Some(format!("`{statement}`: {location}: {text}"))
                        }
                    };
                    if let Some(finding) = finding {
                        stopped.lock().unwrap().push(finding);
                    }
                }
            });
        }
    });
    let _ = std::panic::take_hook();
    let mut stopped = stopped.into_inner().unwrap();
    stopped.sort();
    let mut report = String::new();
    for finding in &stopped {
        let _ = writeln!(report, "{finding}");
    }
    assert!(
        stopped.is_empty(),
        "{} of {} calls stopped the compiler:\n{report}",
        stopped.len(),
        statements.len()
    );
}
