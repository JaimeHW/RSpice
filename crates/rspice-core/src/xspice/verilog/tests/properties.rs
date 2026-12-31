//! IEEE 1800-2017 sections 16.5, 16.9, 16.12 and 16.15.
use super::*;

fn exercise(body: &str, check: impl Fn(&HdlTestbenchReport)) {
    let src = format!("`timescale 1ns/1ns\n{body}");
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = testbench(
            &[("prop.sv", &src)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        check(&report)
    }
}

#[test]
fn nested_format_calls_preserve_failure_arguments_and_do_not_reinterpret_text() {
    exercise(
        r#"module m;
  integer i;
  initial begin
    i=3;
    hit: assume (i==4) else $error("fail=%s n=%0d", $sformatf("i=%0d %%m %s/%m",i, $sformatf("%02h",8'h3f)), i);
    $display($sformatf("literal: %%s %%m"), " ok");
    $strobe("later=%s", $sformatf("i=%0d",i));
    i=5;
  end
endmodule"#,
        |r| {
            let messages: Vec<_> = r.records.iter().map(|m| m.text.as_str()).collect();
            assert!(
                messages
                    .iter()
                    .any(|s| s.contains("fail=i=3 %m 3f/m.hit n=3")),
                "{r:?}"
            );
            assert!(
                messages.iter().any(|s| s.contains("literal: %s %m ok")),
                "{r:?}"
            );
            assert!(messages.iter().any(|s| s.contains("later=i=5")), "{r:?}");
            assert_eq!(r.properties.len(), 1);
            assert_eq!(r.properties[0].failed, 1);
        },
    );
}

#[test]
fn generated_property_scopes_bind_local_clocks_signals_and_action_arguments() {
    exercise(
        r#"module leaf #(parameter bit Active=0)(input logic c,ack,input logic [1:0] requests);
     for(genvar i=0;i<2;i++) begin: lane
        wire pulse=c;
        wire req=requests[i];
        if (Active) begin: check_lane
           grant: assert property (@(posedge pulse) (req |-> ack)) else $error("%m #%0d",i);
        end
     end
   endmodule
   module top;
     logic clk,ack; logic [1:0] requests;
     leaf #(.Active(1)) live(clk,ack,requests);
     leaf hidden(clk,ack,requests);
     initial begin
       clk=0; ack=0; requests=2;
       #1 clk=1;
       #1 clk=0;requests=1;
       #1 clk=1;
       #1 $finish;
     end
   endmodule"#,
        |r| {
            assert_eq!((r.errors, r.properties.len()), (2, 2), "{r:?}");
            for (i, p) in r.properties.iter().enumerate() {
                assert_eq!(p.scope, format!("top.live.lane[{i}].check_lane"));
                assert_eq!(p.label.as_deref(), Some("grant"));
                assert_eq!(
                    (p.line, p.samples, p.attempts, p.vacuous, p.failed),
                    (7, 2, 1, 1, 1)
                );
            }
            let events: Vec<_> = diagnostics(r)
                .map(|f| (f.tick, f.text.rsplit_once(" - ").unwrap().1))
                .collect();
            assert_eq!(
                events,
                [
                    (1, "top.live.lane[1].check_lane #1"),
                    (3, "top.live.lane[0].check_lane #0")
                ]
            );
        },
    );
}

#[test]
fn simulation_checks_concurrent_assumptions_without_constraining_the_design() {
    exercise(
        r#"module top;
    bit clk, rst, req, ack;
    ready: assume property (@(posedge clk) disable iff (rst) (req |=> ack));
    still_low: assert property (@(posedge clk) !ack);
    initial begin
        rst=1; req=1;
        #1 clk=1;
        #1 clk=0; rst=0;
        #1 clk=1;
        #1 clk=0; req=0;
        #1 clk=1;
        #1 $finish;
    end
    endmodule"#,
        |r| {
            assert_eq!((r.errors, r.properties.len()), (1, 2), "{r:?}");
            let p = &r.properties[0];
            assert_eq!(p.kind, "assume_property");
            assert_eq!(
                (
                    p.samples, p.disabled, p.attempts, p.failed, p.vacuous, p.pending
                ),
                (3, 1, 1, 1, 1, 0)
            );
            assert_eq!(r.properties[1].passed, 3);
            let msg = diagnostics(r).next().unwrap();
            assert_eq!(msg.tick, 5);
            assert!(msg.text.contains("assume property ready failed"));
        },
    );
}

#[test]
fn delayed_failure_actions_resolve_time_format_and_origin_at_the_failure_edge() {
    exercise(
        r#"module top;
    bit c, req, valid;
    timing: assert property (@(posedge c) req |=> valid) else begin
        $error("%0t %0d %0f [%m] (%0s:%0d) %0d", $time, $stime, $realtime, `__FILE__, `__LINE__, -3);
    end
    initial begin
        req=1;
        #1 c=1;
        #1 c=0; req=0;
        $timeformat(-9,1," ns",0);
        #5 c=1;
        #1 $finish;
    end
    endmodule"#,
        |r| {
            assert_eq!(r.errors, 1, "{r:?}");
            let msg = diagnostics(r).next().unwrap();
            assert_eq!(msg.tick, 7);
            assert!(
                msg.text.ends_with("7.0 ns 7 7.000000 [top] (prop.sv:5) -3"),
                "{msg:?}"
            );
        },
    );
}

#[test]
fn sampled_enum_and_parameter_comparisons_use_preponed_values_per_instance() {
    exercise(
        r#"package commands;
        typedef enum logic [1:0] {Standard,Dual,Quad,Reserved} speed_t;
    endpackage
    module check_cmd #(parameter int unsigned NumCS=4)
      (input bit clk, input commands::speed_t speed, input logic rd,wr, input logic [2:0] cs);
      import commands::*;
      bidir: assert property (@(posedge clk) speed==Standard || !(rd && wr));
      known: assert property (@(posedge clk) speed!=Reserved);
      target: assert property (@(posedge clk) cs<NumCS);
    endmodule
    module top;
      import commands::*;
      bit c; speed_t mode; logic [2:0] chip;
      check_cmd #(.NumCS(3)) a(c,mode,1'b1,1'b1,chip);
      check_cmd #(.NumCS(6)) b(c,mode,1'b1,1'b0,chip);
      initial begin
        mode=Standard; chip=0;
        #1 c=1; mode<=Reserved; chip<=5;
        #1 c=0;
        #1 c=1; mode<=Dual; chip<=2;
        #1 c=0;
        #1 c=1;
        #1 $finish;
      end
    endmodule"#,
        |r| {
            assert_eq!((r.errors, r.properties.len()), (5, 6), "{r:?}");
            let failed: Vec<_> = r
                .properties
                .iter()
                .map(|p| {
                    assert_eq!((p.samples, p.attempts, p.passed + p.failed), (3, 3, 3));
                    (p.scope.as_str(), p.label.as_deref().unwrap(), p.failed)
                })
                .collect();
            assert_eq!(
                failed,
                [
                    ("top.a", "bidir", 2),
                    ("top.a", "known", 1),
                    ("top.a", "target", 1),
                    ("top.b", "bidir", 0),
                    ("top.b", "known", 1),
                    ("top.b", "target", 0)
                ]
            );
            assert_eq!(
                diagnostics(r).map(|m| m.tick).collect::<Vec<_>>(),
                [3, 3, 3, 3, 5]
            );
            assert!(
                diagnostics(r).any(|m| m.tick == 3 && m.text.contains("cs=101")),
                "{r:?}"
            );
        },
    );
}

#[test]
fn sampled_integral_expressions_retain_direction_width_sign_and_unknowns() {
    exercise(
        r#"module top;
        bit c; logic d; logic signed s; logic [0:3] bus; logic [1:0] idx;
        nonzero: assert property (@(posedge c) bus);
        reduction: assert property (@(posedge c) |bus);
        onehot: assert property (@(posedge c) $onehot0(bus));
        selected: assert property (@(posedge c) bus[idx]);
        known: assert property (@(posedge c) !$isunknown({bus[0],bus[1:2]}));
        guarded: assert property (@(posedge c) bus[0:1]==2'b01 |-> !bus[2]);
        sign: assert property (@(posedge c) s == 1);
        negative: assert property (@(posedge c) s < 0);
        wide_not: assert property (@(posedge c) ~1);
        wide_and: assert property (@(posedge c) d & 1);
        context_not: assert property (@(posedge c) ~d == 1);
        context_case: assert property (@(posedge c) 1 !== ~d);
        initial begin
            bus=4'b0100; idx=1; d=1; s=1;
            #1 c=1;
            #1 c=0; bus=4'b01xz; idx=2;
            #1 c=1;
            #1 c=0; bus=4'b1010; idx=0;
            #1 c=1;
            #1 $finish;
        end
    endmodule"#,
        |r| {
            let counts: Vec<_> = r
                .properties
                .iter()
                .map(|p| (p.label.as_deref().unwrap(), p.failed, p.vacuous))
                .collect();
            assert_eq!(
                counts,
                [
                    ("nonzero", 0, 0),
                    ("reduction", 0, 0),
                    ("onehot", 1, 0),
                    ("selected", 1, 0),
                    ("known", 1, 0),
                    ("guarded", 1, 1),
                    ("sign", 3, 0),
                    ("negative", 0, 0),
                    ("wide_not", 0, 0),
                    ("wide_and", 0, 0),
                    ("context_not", 3, 0),
                    ("context_case", 0, 0)
                ],
                "{r:?}"
            );
        },
    );
}

#[test]
fn chained_overlapped_implications_count_vacuity_and_delay_only_the_inner_check() {
    exercise(
        r#"module top;
        bit c; logic a,b,g;
        grant: assert property (@(posedge c) (a |-> b |-> g));
        delayed: assert property (@(posedge c) (a |-> (b |=> g)));
        initial begin
            a=0;b=1;g=0;
            #1 c=1;
            #1 c=0;a=1;b=1'bx;
            #1 c=1;
            #1 c=0;b=1;
            #1 c=1;
            #1 c=0;g=1;
            #1 c=1;
            #1 c=0;g=0;b=0;
            #1 c=1;
            #1 $finish;
        end
    endmodule"#,
        |r| {
            assert_eq!(r.errors, 2, "{r:?}");
            assert_eq!(diagnostics(r).map(|m| m.tick).collect::<Vec<_>>(), [5, 9]);
            for p in &r.properties {
                assert_eq!(
                    (
                        p.samples, p.vacuous, p.attempts, p.passed, p.failed, p.pending
                    ),
                    (5, 3, 2, 1, 1, 0)
                );
            }
        },
    );
}

#[test]
fn vector_history_samples_whole_words_and_edge_functions_use_only_the_lsb() {
    exercise(
        r#"module top;
       bit c; logic [3:0] d=0; logic [3:0] q;
       ordinary: assert property (@(posedge c) q==$past(d));
       exact: assert property (@(posedge c) $past(d)===q);
       stable: assert property (@(posedge c) $stable(d));
       rise: assert property (@(posedge c) $rose(d));
       fall: assert property (@(posedge c) $fell(d));
       initial begin
         d=5; q=0;
         #1 c=1; d<=4'b0100;
         #1 c=0; q=5;
         #1 c=1;
         #1 c=0; q=4;
         #1 c=1; d<=4'bx100;
         #1 c=0;
         #1 c=1;
         #1 c=0; q=4'bx100;
         #1 c=1;
         #1 $finish;
       end
     endmodule"#,
        |r| {
            let failed = |label: &str| {
                diagnostics(r)
                    .filter(|m| m.text.contains(&format!("property {label} ")))
                    .map(|m| m.tick)
                    .collect::<Vec<_>>()
            };
            assert_eq!(failed("ordinary"), [9], "{r:?}");
            assert!(failed("exact").is_empty());
            assert_eq!(failed("stable"), [1, 3, 7]);
            assert_eq!(failed("rise"), [3, 5, 7, 9]);
            assert_eq!(failed("fall"), [1, 5, 7, 9]);
            assert!(diagnostics(r).any(|m| m.text.contains("q=x100, $past(d,1)=x100")));
        },
    );
}

#[test]
fn bounded_terminal_repetition_agrees_with_an_independent_attempt_scoreboard() {
    exercise(
        r#"module top;
       bit c,rst,d; bit [0:9] values=10'b1101111011;
       direct: assert property (@(posedge c) disable iff(rst) (d[*2:3]));
       late: assert property (@(posedge c) disable iff(rst) 1 |=> d[*3]);
       several: assert property (@(posedge c) disable iff(rst) 1 |-> ##[1:2] (d[*2]));
       initial begin
          for(int i=0;i<10;i++) begin
             d=values[i]; rst=i==7;
             #1 c=1;
             #1 c=0; if(i==2) rst=1;
             #1 rst=0;
             #1;
          end
          $finish;
       end
    endmodule"#,
        |r| {
            // Enumerate every candidate start independently. Reset interrupts
            // two of the ten-sample trace's runs, once between clock edges.
            let bits = b"1101111011";
            for (label, min, max, repeat) in
                [("direct", 0, 0, 2), ("late", 1, 1, 3), ("several", 1, 2, 2)]
            {
                let mut failures = Vec::new();
                let (mut pass, mut cancel, mut pending) = (0, 0, 0);
                for trigger in (0..bits.len()).filter(|&i| i != 7) {
                    let stop = match trigger {
                        0..=2 => 3,
                        3..=6 => 7,
                        _ => bits.len(),
                    };
                    let mut failed_at = 0;
                    let mut running = false;
                    let mut matched = false;
                    for start in trigger + min..=trigger + max {
                        if let Some(i) =
                            (start..(start + repeat).min(stop)).find(|&i| bits[i] == b'0')
                        {
                            failed_at = failed_at.max(i);
                        } else if start + repeat <= stop {
                            matched = true;
                        } else {
                            running = true;
                        }
                    }
                    if matched {
                        pass += 1;
                    } else if !running {
                        failures.push((4 * failed_at + 1) as u64);
                    } else if stop < bits.len() {
                        cancel += 1;
                    } else {
                        pending += 1;
                    }
                }
                let p = r
                    .properties
                    .iter()
                    .find(|p| p.label.as_deref() == Some(label))
                    .unwrap();
                assert_eq!((p.samples, p.disabled, p.attempts), (10, 1, 9));
                assert_eq!(
                    (p.passed, p.failed, p.canceled, p.pending),
                    (pass, failures.len() as u64, cancel, pending),
                    "{p:?}"
                );
                let observed = diagnostics(r)
                    .filter(|m| m.text.contains(&format!("property {label} failed")))
                    .map(|m| m.tick)
                    .collect::<Vec<_>>();
                assert_eq!(observed, failures, "{label}");
            }
        },
    );
}

#[test]
fn wrapped_implications_preserve_macro_actions_and_four_state_resets() {
    exercise(
        r#"`define CHECK(label,body) label: assert property (@(posedge clk) disable iff ((!rst_n || clr) !== '0) (body)) else begin $error("%m: %s at %0d",`"label`",`__LINE__); end
module top;
 logic clk,req,ack,rst_n,clr;
 `CHECK(current, req |-> ack)
 `CHECK(delayed, (req) |=> (ack))
 initial begin
   clk=0; req=1;ack=0;rst_n='x;clr=0;
   #1 clk=1;
   #1 clk=0;rst_n=1;
   #1 clk=1;
   #1 clk=0;clr=1;clr=0;req=0;
   #1 clk=1;
   #1 clk=0;req=1;
   #1 clk=1;
   #1 clk=0;req=0;
   #1 clk=1;
   #1 $finish;
 end
endmodule"#,
        |r| {
            assert_eq!(r.errors, 3, "{r:?}");
            assert_eq!(r.properties.len(), 2);
            for p in &r.properties {
                assert_eq!((p.samples, p.disabled, p.attempts, p.vacuous), (5, 1, 2, 2));
            }
            let failures: Vec<_> = diagnostics(r)
                .map(|f| {
                    assert!(f.origin.file.ends_with("prop.sv"));
                    (f.tick, f.origin.line, f.text.rsplit_once(" - ").unwrap().1)
                })
                .collect();
            assert_eq!(
                failures,
                [
                    (3, 5, "top: current at 5"),
                    (7, 5, "top: current at 5"),
                    (9, 6, "top: delayed at 6")
                ]
            );
        },
    );
}

#[test]
fn preponed_operands_and_live_disable_see_opposite_sides_of_the_nba() {
    exercise(
        r#"module top;
 logic clk,req,ack,reset;
 sampled: assert property (@(posedge clk) req |-> ack) else $error("sampled");
 disabled: assert property (@(posedge clk) disable iff (reset) req |-> ack) else $error("disabled");
 initial begin
   clk=0; req=1;ack=0;reset=0;
   #1 clk=1;ack<=1;reset<=1;
   #1 clk=0;
   #1 clk=1;ack<=0;reset<=0;
   #1 clk=0;
   #1 clk=1;
   #1 $finish;
 end
endmodule"#,
        |r| {
            assert_eq!(r.errors, 3, "{r:?}");
            let failures: Vec<_> = diagnostics(r)
                .map(|f| {
                    assert_eq!(f.origin.scope, "top");
                    assert!(f.origin.file.ends_with("prop.sv"));
                    assert!(f.text.contains("sampled result 0"), "{f:?}");
                    assert!(f.text.contains("ack=0"), "{f:?}");
                    assert!(f.text.contains("req=1"), "{f:?}");
                    (f.tick, f.origin.line, f.text.rsplit_once(" - ").unwrap().1)
                })
                .collect();
            assert_eq!(
                failures,
                [(1, 4, "sampled"), (5, 4, "sampled"), (5, 5, "disabled")]
            );
        },
    );
}

#[test]
fn a_grant_can_discharge_two_attempts_and_a_reset_between_edges_cancels_one() {
    // Attempts launched at 1 and 3 both see a grant at 5. For |=> the
    // first already expired at 3. Attempts at 7 are canceled at 8.
    // The request at 10 expires at 12 or 14. At 12 req is X (vacuous).
    // At 14 ack is X (a failure) and a new request is still incomplete.
    exercise(
        r#"module top;
 logic clk,req,ack,reset;
 grant: assert property (@(posedge clk) disable iff(reset) req |-> ##[1:2] ack);
 next: assert property (@(posedge clk) disable iff(reset) req |=> ack);
 initial begin
   clk=0;req=1;ack=0;reset=0;
   #1 clk=1;
   #1 clk=0;
   #1 clk=1;
   #1 clk=0;req=0;ack=1;
   #1 clk=1;
   #1 clk=0;req=1;ack=0;
   #1 clk=1;
   #1 clk=0;reset=1;
   #1 reset=0;
   #1 clk=1;
   #1 clk=0;req=1'bx;
   #1 clk=1;
   #1 clk=0;ack=1'bx;req=1;
   #1 clk=1;
   #1 $finish;
 end
endmodule"#,
        |r| {
            assert_eq!(r.errors, 3, "{r:?}");
            let stats: Vec<_> = r
                .properties
                .iter()
                .map(|p| {
                    assert_eq!(
                        (p.kind, p.scope.as_str(), p.edge),
                        ("concurrent", "top", Some("posedge"))
                    );
                    assert_eq!((p.samples, p.disabled, p.attempts, p.vacuous), (7, 0, 5, 2));
                    assert_eq!(p.attempts, p.passed + p.failed + p.canceled + p.pending);
                    (
                        p.label.as_deref(),
                        p.passed,
                        p.failed,
                        p.canceled,
                        p.pending,
                    )
                })
                .collect();
            assert_eq!(
                stats,
                [(Some("grant"), 2, 1, 1, 1), (Some("next"), 1, 2, 1, 1)]
            );
            let events: Vec<_> = diagnostics(r)
                .map(|f| {
                    let HdlStream::Diagnostic { severity } = f.stream else {
                        panic!("{f:?}")
                    };
                    let (_, detail) = f.text.split_once("from tick ").unwrap();
                    let start: u64 = detail.split([',', ')']).next().unwrap().parse().unwrap();
                    (f.tick, f.origin.line, severity, start)
                })
                .collect();
            use HdlSeverity::{Error, Info};
            assert_eq!(
                events,
                [
                    (3, 5, Error, 1),
                    (12, 5, Error, 10),
                    (14, 4, Error, 10),
                    (15, 4, Info, 14),
                    (15, 5, Info, 14)
                ]
            );
            assert!(
                diagnostics(r)
                    .nth(2)
                    .unwrap()
                    .text
                    .contains("sampled result x")
            );
            assert!(
                diagnostics(r)
                    .skip(3)
                    .all(|f| f.text.contains("incomplete"))
            );
        },
    );
}

#[test]
fn history_advances_even_while_the_assertion_is_disabled() {
    exercise(
        r#"module top;
 logic clk,q,d,reset;
 match_d: assert property (@(posedge clk) disable iff(reset) q == $past(d));
 rise: assert property (@(posedge clk) $rose(d) |-> !$stable(d));
 fall: assert property (@(posedge clk) $fell(d) |-> !$stable(d));
 initial begin
   clk=0;d=1;q=0;reset=1;
   #1 clk=1;
   #1 clk=0;d=0;q=1;reset=0;
   #1 clk=1;
   #1 clk=0;d=0;q=1;
   #1 clk=1;
   #1 $finish;
 end
endmodule"#,
        |r| {
            assert_eq!(r.errors, 1, "{r:?}");
            assert!(r.records[0].text.contains("match_d"));
            assert_eq!(r.records[0].tick, 5);
        },
    );
}

#[test]
fn startup_uses_type_defaults_and_history_keeps_all_four_states() {
    exercise(
        r#"module top;
    bit b;
    logic clk, d, unset;
    initial begin
        clk=0;d=1;b=1;
        #1 clk=1;
        #1 clk=0; d=1'bz;
        #1 clk=1;
        #1 clk=0; d=0;
        #1 clk=1;
        #1 clk=0;
        #1 clk=1;
        #1 $finish;
    end
    init_bit: assert property (@(posedge clk) !$past(b));
    init_logic: assert property (@(posedge clk) $past(d,2) === unset);
    rose: assert property (@(posedge clk) $rose(d));
    fell: assert property (@(posedge clk) $fell(d));
    stable: assert property (@(posedge clk) $stable(d));
endmodule"#,
        |r| {
            let failures = |label: &str| {
                r.records
                    .iter()
                    .filter(|f| f.text.split_whitespace().nth(2) == Some(label))
                    .map(|f| f.tick)
                    .collect::<Vec<_>>()
            };
            assert_eq!(failures("init_bit"), [3, 5, 7], "{r:?}");
            assert_eq!(failures("init_logic"), [5, 7]);
            assert_eq!(failures("rose"), [3, 5, 7]);
            assert_eq!(failures("fell"), [1, 3, 7]);
            assert_eq!(failures("stable"), [1, 3, 5]);
        },
    );
}

#[test]
fn time_zero_and_past_use_declaration_defaults_even_for_undriven_nets() {
    exercise(
        r#"module top;
    logic clk, uninitialized;
    logic initialized = 1;
    wire floating;

    at_start: assert property (@(posedge clk) floating === uninitialized);
    old: assert property (@(posedge clk) $past(floating) === uninitialized);
    init: assert property (@(posedge clk) $past(initialized));

    initial begin
        clk=1; initialized=0;
        #1 clk=0;
        #1 clk=1;
        #1 clk=0;
        #1 clk=1;
        #1 $finish;
    end
endmodule"#,
        |r| {
            let hits: Vec<_> = diagnostics(r).map(|f| (f.tick, f.origin.line)).collect();
            assert_eq!(hits, [(2, 7), (4, 7), (4, 8), (4, 9)], "{r:?}");
        },
    );
}

#[test]
fn reactive_write_reenters_active_and_nba_before_postponed_output() {
    exercise(
        r#"module top;
 logic clk,d,bad,seen;
 check_d: assert property (@(posedge clk) d) else bad=1'b1;
 always @(posedge bad) seen<=1'b1;
 initial begin
   bad=0;seen=0;clk=0;d=0;
   #1 clk=1;
   $strobe("reactive: %b %b",bad,seen);
   #1 $finish;
 end
endmodule"#,
        |r| {
            assert_eq!(r.errors, 0, "{r:?}");
            assert_eq!(stdout(r), "reactive: 1 1\n");
        },
    );
}

#[test]
fn a_reactive_clock_uses_the_same_snapshot_and_runs_before_strobe() {
    exercise(
        r#"module top;
    logic clk, data, late, bad;
    a: assert property (@(posedge clk) data) else late=1;
    b: assert property (@(posedge late) data) else bad=1;
    initial begin
        clk=0; data=0; late=0; bad=0;
        #1 clk=1; data=1;
        $strobe("%b %b %b", data,late,bad);
        #1 $finish;
    end
endmodule"#,
        |r| {
            assert_eq!(stdout(r), "1 1 1\n");
        },
    );
}

#[test]
fn properties_in_process_free_children_keep_their_scope_and_clock() {
    exercise(
        r#"module check_bit(input logic clk, d);
    must: assert property (@(negedge clk) d);
endmodule
module top;
    logic c, a, b;
    check_bit left(c,a);
    check_bit right(c,b);
    initial begin
        c=1; a=0; b=1;
        #1 c=0;
        #1 c=1; a=1; b=0;
        #1 c=0;
        #1 $finish;
    end
endmodule"#,
        |r| {
            assert_eq!(r.errors, 2, "{r:?}");
            let hits: Vec<_> = diagnostics(r)
                .map(|f| (f.tick, f.origin.scope.as_str(), f.origin.line))
                .collect();
            assert_eq!(hits, [(1, "top.left", 3), (3, "top.right", 3)]);
        },
    );
}

#[test]
fn sized_bitwise_comparisons_and_boolean_literals_keep_their_value() {
    exercise(
        r#"module top;
    logic clk, d;
    logic signed s;
    initial begin
        clk=0; d=1; s=1;
        #1 clk=1;
        #1 $finish;
    end
    a: assert property (@(posedge clk) 1 && (d == 1) && !0);
    b: assert property (@(posedge clk) (~d | s) === 1'b1);
    c: assert property (@(posedge clk) ~1'b1);
endmodule"#,
        |r| {
            assert_eq!(r.errors, 1, "{r:?}");
            assert!(
                diagnostics(r)
                    .next()
                    .unwrap()
                    .text
                    .contains("property c failed")
            );
        },
    );
}

#[test]
fn unsupported_property_forms_do_not_compile_as_immediates_or_vacuous_successes() {
    for body in [
        "assert property (d);",
        "assume property (d);",
        "a: assume property (@(posedge c) d); a: assert property (@(posedge c) d);",
        "assume property (@(posedge c) d) else n=1;",
        "assert property (@(c) d);",
        "assert property (@(posedge c) d |-> ##[2:1] d);",
        "assert property (@(posedge c) d |-> ##[1:$] d);",
        "assert property (@(posedge c) d |=> ##4096 d);",
        "assert property (@(posedge c) d |=> d |-> d);",
        "assert property (@(posedge c) d |-> ##1 (d |-> d));",
        "assert property (@(posedge c) d |-> @(posedge d) d);",
        "assert property (@(posedge c) d |-> d[*0]);",
        "assert property (@(posedge c) d |-> d[*3:1]);",
        "assert property (@(posedge c) d |-> d[*2:$]);",
        "assert property (@(posedge c) d |=> ##4095 d[*2]);",
        "assert property (@(posedge c) d |-> d[*2] ##1 d);",
        "assert property (@(posedge c) d[*2] |-> d);",
        "assert property (@(posedge c) d |-> d[=2]);",
        "assert property (@(posedge c) $past(d,0));",
        "assert property (@(posedge c) $past(d,4097));",
        "assert property (@(posedge c) bus == $past(bus,4097));",
        "assert property (@(posedge c) bus === $past(bus,0));",
        "logic [1023:0] wide; assert property (@(posedge c) wide==$past(wide,1025));",
        "assert property (@(posedge c) $past(d,1,c));",
        "assert property (@(posedge c) $random);",
        "assert property (@(posedge c) $isunknown($time));",
        "assert property (@(posedge bus) d);",
        "assert property (@(posedge c) unknown_bus == 1);",
        "logic signed s; assert property (@(posedge c) $past(s) === 1);",
        "assert property (@(posedge c) d) else d<=1;",
        "assert property (@(posedge c) d) else $error($time(2));",
        "assert property (@(posedge c) d) else $error($random);",
        "assert property (@(posedge c) d) else $error(d);",
        "assert property (@(posedge c) d) else n=1;",
        "assert property (@(posedge c) d) else d=1; always_ff @(posedge c) d<=0;",
        "q: assert property (@(posedge c) d); q: assert property (@(posedge c) d);",
        "d: assert property (@(posedge c) d);",
        "if (1) begin : x a: assert property (@(posedge c) d); a: assert property (@(posedge c) d); end",
        "if (1) begin : x wire a; a: assert property (@(posedge c) d); end",
        "if (1) begin : x if (1) begin : a wire b; end a: assert property (@(posedge c) d); end",
    ] {
        let src = format!("module bad; logic c,d; wire n; logic [2:0] bus;\n{body}\nendmodule");
        assert!(
            run_digital_testbench(&[("bad.sv".into(), src)], &Default::default()).is_err(),
            "{body}"
        );
    }
}
