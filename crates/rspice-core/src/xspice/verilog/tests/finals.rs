//! IEEE 1800-2017 section 9.2.3. Final procedures have no time-zero activation.
use super::*;

fn run(source: &str) -> HdlTestbenchReport {
    testbench(&[("end.sv", source)], &Default::default())
}

#[test]
fn final_blocks_see_last_committed_values_and_do_not_restart_event_dispatch() {
    let source = r#"`timescale 1ns/1ns
module tb;
    int n;
    initial begin n=1; #5 n<=3; end
    always @(n) if (n==4) $error("no further events");
    final begin
        assert (n==3);
        n=n+1;
        $display("first %0d %0d", $time,n);
    end
    final $display("second %0d %0d", $time,n);
endmodule"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = testbench(
            &[("end.sv", source)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!(report.end, HdlTestbenchEnd::Quiescent);
        assert_eq!(report.errors, 0);
        assert_eq!(stdout(&report), "first 5 4\nsecond 5 4\n");
    }
    assert_eq!(
        stdout(&run("module t; final $display(\"done\"); endmodule")),
        "done\n"
    );
}

#[test]
fn explicit_finish_enters_final_and_a_second_finish_terminates_the_sequence() {
    let report = run(r#"`timescale 1ns/1ns
module tb;
    initial #7 $finish;
    final begin
        $display("final %0d",$time);
        $finish;
        $display("late");
    end
    final $display("unreachable");
endmodule"#);
    assert_eq!(stdout(&report), "final 7\n");
    assert_eq!(report.end, HdlTestbenchEnd::Finished);
    assert_eq!(report.end_tick, 7);
    let failure = run(r#"module t; initial $finish; final $fatal(1,"failed"); endmodule"#);
    assert_eq!(failure.end, HdlTestbenchEnd::Fatal);
    assert_eq!(failure.fatals, 1);
}

#[test]
fn fatal_stop_cancellation_and_safety_limits_do_not_invoke_final() {
    for stop in ["$stop", "$fatal"] {
        let report = run(&format!(
            "module t; initial {stop}; final $display(\"bad\"); endmodule"
        ));
        assert_eq!(stdout(&report), "");
    }
    let sources = [(
        "stop.sv".into(),
        "`timescale 1ns/1ns\nmodule t; initial #7; final $display(\"%0d\",$time); endmodule".into(),
    )];
    let limited = run_digital_testbench(
        &sources,
        &HdlTestbenchOptions {
            tick_ceiling: Some(3),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(limited.end, HdlTestbenchEnd::TickCeiling);
    assert_eq!(stdout(&limited), "");
    let timed = run_digital_testbench_observed(
        &sources,
        &Default::default(),
        TestbenchControl {
            end_tick: Some(&|_| Ok(3)),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(stdout(&timed), "3\n");
    let sink = crate::config::HdlOutputCollector::new();
    assert!(
        run_digital_testbench_observed(
            &sources,
            &Default::default(),
            TestbenchControl {
                output: Some(&sink),
                cancelled: Some(&|| true),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(sink.take().is_empty());
}

#[test]
fn reject_final_statements_that_cannot_finish_in_zero_time() {
    for body in [
        "#0 q=1;",
        "@(q) q=1;",
        "wait(q);",
        "q<=1;",
        "q=#1 1;",
        "fork q=1; join",
        "t();",
    ] {
        let source =
            format!("module tb; logic q; task t; q=1; endtask final begin {body} end endmodule");
        assert!(
            run_digital_testbench(&[("bad.sv".into(), source)], &Default::default()).is_err(),
            "{body}"
        );
    }
}
