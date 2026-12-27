//! IEEE 1800-2017 12.4.2 and 12.5.3. Qualified decision reports.
use super::*;

fn run(source: &str, schedule: HdlSchedule) -> HdlTestbenchReport {
    testbench(
        &[("decision.sv", source)],
        &HdlTestbenchOptions {
            schedule,
            ..Default::default()
        },
    )
}

#[test]
fn qualified_case_counts_items_and_reports_before_strobe() {
    let source = r#"module top;
        integer result;
        initial begin
            result=0;
            $strobe("settled %0d", result);
            unique casez (2'b1z)
                2'b11, 2'b10: result=1;
                2'b1?: result=2;
                default: result=3;
            endcase
            unique casez (2'b1z)
                2'b11, 2'b10: result=result+10;
                default: result=99;
            endcase
            priority case (2'bxz)
                2'bxx: result=0;
            endcase
            unique0 case (2'bzz)
                2'b11: result=0;
            endcase
            unique case (2'bxz)
                2'bxz: result=result+1;
            endcase
            $display("active %0d", result);
        end
    endmodule"#;
    let report = run(source, HdlSchedule::Source);
    assert_eq!(stdout(&report), "active 12\nsettled 12\n");
    assert_eq!(report.warnings, 2);
    let text: Vec<_> = report
        .records
        .iter()
        .map(|item| item.text.as_str())
        .collect();
    assert_eq!(
        text,
        [
            "active 12\n",
            "unique case violation: multiple matching branches",
            "priority case violation: no matching branch",
            "settled 12\n",
        ]
    );
    assert_eq!(report.records[1].origin.line, 6);
    assert_eq!(report.records[2].origin.line, 15);
    assert!(report.records[1].origin.file.ends_with("decision.sv"));
}

#[test]
fn qualified_if_counts_true_conditions_once_and_priority_short_circuits() {
    let source = r#"module top;
        integer calls, result;
        function automatic integer probe(input integer v);
            begin calls=calls+1; probe=v; end
        endfunction
        initial begin
            calls=0; result=0;
            unique0 if (1'bx) result=99;
                else if (probe(1)) result=1;
                else if (probe(2)) result=2;
            priority if (probe(1)) result=result+10;
                else if (probe(1)) result=0;
            unique if (1'bz) result=0;
            priority if (0) result=0; else if (0) result=0;
            unique0 if (0) result=0;
            unique if (0) result=0; else result=result+1;
            unique casex (probe(2))
                probe(2): result=result+1;
                probe(3): result=0;
            endcase
            $display("%0d %0d", calls, result);
        end
    endmodule"#;
    let report = run(source, HdlSchedule::Source);
    assert_eq!(stdout(&report), "6 13\n");
    assert_eq!(report.warnings, 3);
    assert!(report.records[1].text.starts_with("unique0 if"));
    assert!(report.records[2].text.starts_with("unique if"));
    assert!(report.records[3].text.starts_with("priority if"));
}

#[test]
fn qualified_checks_drop_glitches_but_keep_other_threads_and_zero_delay_reports() {
    let source = r#"module top;
        logic a=1, b=1, q;
        always_comb begin
            unique if (a) q=1;
            else if (b) q=0;
        end
        initial begin
            priority if (0) ;
            #0 b=0;
            priority if (0) ;
            #1 $display("%b",q);
        end
    endmodule"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = run(source, schedule);
        assert_eq!(stdout(&report), "1\n");
        assert_eq!(report.warnings, 2);
        for record in report.records.iter().take(2) {
            assert_eq!(record.text, "priority if violation: no matching branch");
        }
    }
}

#[test]
fn qualified_reports_belong_to_each_fork_branch_and_iteration() {
    let source = r#"module top;
        logic ready=0;
        initial fork
            begin
                unique if (0) ;
                wait (ready) ;
            end
            begin
                repeat (2) priority if (0) ;
                #0 ready=1;
            end
        join
    endmodule"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = run(source, schedule);
        assert_eq!(report.warnings, 2);
        for record in &report.records {
            assert_eq!(record.text, "priority if violation: no matching branch");
            assert_eq!(record.origin.line, 9);
        }
    }
}

#[test]
fn qualified_decisions_require_one_chain_prefix_and_sv_keywords() {
    for statement in [
        "unique while (0) ;",
        "unique priority case (0) 0: ; endcase",
        "if (0) ; else unique if (1) ;",
        "priority if (0) ; else unique0 if (1) ;",
    ] {
        let source = format!("module top; initial {statement} endmodule");
        assert!(run_digital_testbench(&[("bad.sv".into(), source)], &Default::default()).is_err());
    }
    let legacy = bench(
        r#"module tb; reg unique, priority, unique0;
        initial begin unique=1; priority=0; unique0=1;
        $display("%b%b%b", unique, priority, unique0); end endmodule"#,
        &[],
    );
    assert_eq!(stdout(&legacy), "101\n");
}
