//! IEEE 1800-2017 sections 16.3 and 16.4, simple and deferred immediate assertions.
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
fn simple_checks_are_counted_by_instance_and_source_including_skipped_sites() {
    let source = r#"module leaf #(parameter int D=1);
        initial begin
          depth: assert(D>0) else $warning("small");
          if (D>0) present: assert(D==1);
          assume (D>0) else ;
        end
    endmodule
    module tb;
        leaf good();
        leaf #(.D(0)) bad();
    endmodule"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = testbench(
            &[("checks.sv", source)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!(
            (report.records.len(), report.warnings, report.errors),
            (1, 1, 0),
            "{report:?}"
        );
        let counts: Vec<_> = report
            .properties
            .iter()
            .map(|p| {
                assert!(p.file.ends_with("checks.sv"));
                (
                    p.kind,
                    p.scope.as_str(),
                    p.label.as_deref(),
                    p.line,
                    p.attempts,
                    p.passed,
                    p.failed,
                )
            })
            .collect();
        assert_eq!(
            counts,
            [
                ("immediate", "tb.good", Some("depth"), 3, 1, 1, 0),
                ("immediate", "tb.good", Some("present"), 4, 1, 1, 0),
                ("assume", "tb.good", None, 5, 1, 1, 0),
                ("immediate", "tb.bad", Some("depth"), 3, 1, 0, 1),
                ("immediate", "tb.bad", Some("present"), 4, 0, 0, 0),
                ("assume", "tb.bad", None, 5, 1, 0, 1),
            ]
        );
    }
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
        "initial assert #1 (1);",
        "initial assert #0 (1) else $error(\"%b\", 1);",
        "initial assert final (0) else $fatal(1);",
        "logic a; initial assume final (0) else a=1;",
        "initial begin : b assert #0 (1); disable b; end",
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

#[test]
fn deferred_actions_flush_on_event_resume_but_plain_assertions_see_the_glitch() {
    let src = r#"`timescale 1ns/1ns
module top;
    logic valid=1;
    always_comb begin
        assert (valid) else $error("immediate");
        assert #0 (valid) else $error("observed");
        assert final (valid) else $error("final");
    end
    initial begin
        #1 valid=0; valid<=1;
        #1 valid=0;
        #1 $finish;
    end
endmodule"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let r = testbench(
            &[("glitch.sv", src)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!(r.errors, 4, "{r:?}");
        let actions: Vec<_> = diagnostics(&r)
            .map(|f| (f.tick, f.origin.line, f.text.trim_end()))
            .collect();
        assert_eq!(
            actions,
            [
                (1, 5, "immediate"),
                (2, 5, "immediate"),
                (2, 6, "observed"),
                (2, 7, "final")
            ]
        );
    }
}

#[test]
fn a_reactive_repair_flushes_only_the_still_pending_final_report() {
    let r = run(r#"`timescale 1ns/1ns
module top;
    logic clk=0, good=0;
    before_repair: assert #0 (!clk || good) else $warning("seen in observed");
    after_repair: assert final (!clk || good) else $error("still wrong");
    fix_value: assert property (@(posedge clk) good) else good=1'b1;
    initial begin
        #1 clk=1;
        $strobe("end %b",good);
        #1 $finish;
    end
endmodule"#);
    assert_eq!((r.errors, r.warnings), (0, 1), "{r:?}");
    assert_eq!(r.records[0].tick, 1);
    assert_eq!(r.records[0].text, "seen in observed");
    assert_eq!(stdout(&r), "end 1\n");
}

#[test]
fn zero_delay_alone_does_not_flush_a_captured_deferred_decision() {
    let r = run(r#"`timescale 1ns/1ns
module top;
    logic ok;
    initial begin
        ok=0;
        assert #0 (ok);
        assume final (ok) else $warning("before");
        #0 ok=1;
        assert #0 (ok) $info("after");
        #1 $finish;
    end
endmodule"#);
    assert_eq!((r.errors, r.warnings), (1, 1), "{r:?}");
    let actions: Vec<_> = diagnostics(&r)
        .map(|f| (f.tick, f.origin.line, f.text.as_str()))
        .collect();
    assert_eq!(
        actions,
        [
            (0, 6, "deferred assert failed"),
            (0, 9, "after"),
            (0, 7, "before")
        ]
    );
}

#[test]
fn different_processes_keep_separate_flushable_reports() {
    let r = run(r#"`timescale 1ns/1ns
module top;
    logic ok=1;
    initial begin
        #1 assert final (ok==0) else $error("initial");
        ok<=0;
        #1 $finish;
    end
    always_comb if (ok) assert final (!ok) else $error("comb");
endmodule"#);
    // At time zero the always_comb report is real. At tick 1, waking
    // the always_comb cannot discard another thread's pending report.
    assert_eq!(r.errors, 2, "{r:?}");
    assert_eq!(r.records[0].text, "comb");
    assert_eq!(r.records[1].text, "initial");
}
