//! IEEE 1800-2017 section 16.3, simple immediate assertions.
use super::*;

fn run(source: &str) -> HdlTestbenchReport {
    testbench(&[("checks.sv", source)], &Default::default())
}

#[test]
fn assert_and_assume_report_failures_at_their_source_time_and_site() {
    let report = run(r#"`timescale 1ns/1ns
module top;
    initial begin
        assert (1'b1);
        assume (4'bx1z0);
        #2 assert (1'b0);
        #1 assert (1'bx);
        #1 assume (1'bz);
        #1 assert (0) else $warning("handled");
        #1 assume (0) else ;
        #1 assert (0) else $fatal(1, "stop");
        $display("unreachable");
    end
endmodule"#);
    assert_eq!(stdout(&report), "");
    assert_eq!(report.end, HdlTestbenchEnd::Fatal);
    assert_eq!((report.warnings, report.errors, report.fatals), (1, 3, 1));
    let diagnostics: Vec<_> = report
        .records
        .iter()
        .filter_map(|record| {
            let HdlStream::Diagnostic { severity } = record.stream else {
                return None;
            };
            assert!(record.origin.file.ends_with("checks.sv"));
            Some((
                severity,
                record.origin.line,
                record.tick,
                record.text.as_str(),
            ))
        })
        .collect();
    assert_eq!(
        diagnostics,
        [
            (HdlSeverity::Error, 6, 2, "immediate assert failed"),
            (HdlSeverity::Error, 7, 3, "immediate assert failed"),
            (HdlSeverity::Error, 8, 4, "immediate assume failed"),
            (HdlSeverity::Warning, 9, 5, "handled"),
            (HdlSeverity::Fatal, 11, 7, "stop"),
        ]
    );
}

#[test]
fn assertions_execute_once_and_preserve_else_binding() {
    let report = run(r#"module tb;
        integer n, calls;
        function automatic probe(input logic value);
            begin calls=calls+1; probe=value; end
        endfunction
        initial begin
            calls=0; n=0;
            if (0) assert (0); else n=1;
            if (1) assert (probe(0)) n=99; else n=n+2;
            assume (probe(1)) n=n+4; else n=99;
            assert (0) assert (1); else n=n+8;
            unique if (1) n=n+16; else assert (probe(1));
            assert (1'bx) else #2 n=n+32;
            $display("%0d %0d",n,calls);
        end endmodule"#);
    assert_eq!(stdout(&report), "63 2\n");
    assert_eq!((report.errors, report.warnings), (0, 0));
}

#[test]
fn labeled_immediate_actions_run_in_the_label_scope() {
    let report = run(r#"module tb;
        initial begin : checks
            captures: cover (1) $display("%m");
            invariant: assume (0) else $display("%m");
            delayed: assert (1) #2 $display("%m");
            inactive: assert (0) $display("unreachable"); else ;
            $display("%m");
        end
        initial begin : other
            captures: assert (1) begin disable captures; $display("unreachable"); end
        end
    endmodule"#);
    assert_eq!(
        stdout(&report),
        "tb.checks.captures\ntb.checks.invariant\ntb.checks.delayed\ntb.checks\n"
    );
    assert_eq!((report.errors, report.warnings), (0, 0));
}

#[test]
fn unsupported_assertions_are_refused_and_legacy_names_are_preserved() {
    for body in [
        "initial assert #0 (1);",
        "initial assume final (1);",
        "initial assert property (1);",
        "initial label: assert property (1);",
        "initial label: cover #0 (1);",
        "logic mark; initial mark: assert (1);",
        "initial label: assert (1); initial label: cover (1);",
        "initial begin : grp label: assume (1); label: assert (1); end",
        "label: assert (1);",
        "assert property (1);",
        "initial assert(1); else ;",
        "initial cover (1) else ;",
        "initial cover property (1);",
        "initial cover #0 (1);",
    ] {
        let source = format!("module tb; {body} endmodule");
        assert!(
            run_digital_testbench(&[("bad.sv".into(), source)], &Default::default()).is_err(),
            "{body}"
        );
    }
    let legacy = bench(
        "module tb; reg assert, assume, cover; initial begin assert=1; assume=0; cover=1; $display(\"%b%b%b\",assert,assume,cover); end endmodule",
        &[],
    );
    assert_eq!(stdout(&legacy), "101\n");
}

#[test]
fn cover_counts_evaluations_and_successes_by_site_and_runs_only_the_pass_action() {
    let report = run(r#"module top;
        logic [3:0] samples;
        integer calls, passes;
        function automatic probe(input logic value);
            begin calls=calls+1; probe=value; end
        endfunction
        initial begin
            samples=4'bzx10; calls=0; passes=0;
            repeat(4) begin
                cover (probe(samples[0])) passes=passes+1;
                samples=samples >> 1;
            end
            cover (4'b1xxz);
            if (0) cover (1);
            $display("%0d %0d",calls,passes);
        end
    endmodule"#);
    assert_eq!(stdout(&report), "4 1\n");
    let results: Vec<_> = report
        .records
        .iter()
        .filter_map(|r| {
            matches!(
                r.stream,
                HdlStream::Diagnostic {
                    severity: HdlSeverity::Info
                }
            )
            .then_some((r.origin.line, r.text.as_str()))
        })
        .collect();
    assert_eq!(
        results,
        [
            (10, "immediate cover evaluations=4 successes=1"),
            (13, "immediate cover evaluations=1 successes=1"),
            (14, "immediate cover evaluations=0 successes=0"),
        ]
    );
}
