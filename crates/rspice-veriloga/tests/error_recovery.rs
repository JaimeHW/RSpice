//! A source with several mistakes is reported whole in one compile, each
//! mistake once, at its own place.

use rspice_veriloga::{VerilogACompiler, compile_diagnostics};

/// Every finding of a refused source, as `line:code`, its line counted from
/// the source's own first line.
fn findings(source: &str) -> Vec<String> {
    let source = format!("{DISCIPLINES}{source}");
    let error = match VerilogACompiler::default().compile_runtime(&source, None) {
        Ok(_) => panic!("compiled, but must be refused:\n{source}"),
        Err(error) => error,
    };
    let offset = DISCIPLINES.lines().count() as u32;
    compile_diagnostics(&source, &error)
        .iter()
        .map(|diagnostic| {
            let line = diagnostic
                .span
                .as_ref()
                .and_then(|span| span.start.as_ref());
            format!(
                "{}:{}",
                line.map_or(0, |position| position.line - offset),
                diagnostic.code
            )
        })
        .collect()
}

/// The disciplines the modules use, written out so that lines count as the
/// test writes them.
const DISCIPLINES: &str = "nature Current; units = \"A\"; access = I; abstol = 1e-12; endnature\n\
    nature Voltage; units = \"V\"; access = V; abstol = 1e-6; endnature\n\
    discipline electrical; potential Voltage; flow Current; enddiscipline\n";

const HEAD: &str = "\nmodule m(a, b);\n  inout a, b;\n  electrical a, b;\n  real x;\n";

#[test]
fn every_syntax_error_is_reported_once() {
    let source = format!(
        "{HEAD}  analog begin\n    x = (1 + ;\n    x = 2 * * 3;\n    I(a, b) <+ x;\n  end\nendmodule\n"
    );
    let found = findings(&source);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found[0].starts_with("7:VA-PARSE"), "{found:?}");
    assert!(found[1].starts_with("8:VA-PARSE"), "{found:?}");
}

#[test]
fn a_syntax_error_in_one_module_leaves_the_next_read() {
    let source = format!(
        "{HEAD}  analog x = ;\nendmodule\nmodule n(a);\n  inout a;\n  electrical a;\n  analog I(a) <+ ;\nendmodule\n"
    );
    let found = findings(&source);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found[0].starts_with("6:"), "{found:?}");
    assert!(found[1].starts_with("11:"), "{found:?}");
}

#[test]
fn a_call_with_the_wrong_arguments_does_not_end_the_check() {
    let source = format!(
        "{HEAD}  analog begin\n    x = undeclared_one;\n    I(a, b) <+ ddt();\n    x = slw(V(a), 1);\n    I(a, b) <+ x;\n  end\nendmodule\n"
    );
    let found = findings(&source);
    assert_eq!(found.len(), 3, "{found:?}");
    for (finding, line) in found.iter().zip(["7:", "8:", "9:"]) {
        assert!(finding.starts_with(line), "{found:?}");
    }
}

#[test]
fn each_semantic_mistake_is_reported_once() {
    let source = format!(
        "{HEAD}  analog begin\n    x = undeclared_one;\n    y = 2;\n    I(a, c) <+ $nope(x);\n    I(a, b) <+ x;\n  end\nendmodule\n"
    );
    let found = findings(&source);
    let lines = found
        .iter()
        .map(|finding| finding.split(':').next().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert!(lines.len() >= 3, "{found:?}");
    let mut unique = lines.clone();
    unique.dedup();
    assert_eq!(unique, ["7", "8", "9"], "{found:?}");
}

#[test]
fn a_mistake_inside_a_block_is_read_past_with_the_block() {
    let source = format!(
        "{HEAD}  analog begin\n    if (x > 0) begin\n      x = (1 + ;\n      x = 2;\n    end else\n      x = 3;\n    I(a, b) <+ x;\n  end\nendmodule\n"
    );
    let found = findings(&source);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("8:VA-PARSE"), "{found:?}");
}

#[test]
fn a_mistake_inside_a_task_or_a_process_is_read_past_with_it() {
    let source = "\nmodule d;\n  reg r;\n  task t(a, b);\n    r = a;\n  endtask\n  initial fork\n    r = 1 + ;\n    r = 0;\n  join\n  initial begin\n    r = 1 + ;\n    r = 2;\n  end\nendmodule\n";
    let found = findings(source);
    assert_eq!(found.len(), 3, "{found:?}");
    for (finding, line) in found
        .iter()
        .zip(["4:VA-PARSE", "8:VA-PARSE", "12:VA-PARSE"])
    {
        assert!(finding.starts_with(line), "{found:?}");
    }
}
