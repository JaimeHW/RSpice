//! Source-level task execution must agree across portable and native builds.

use rspice_veriloga_runtime::{AnalogTaskArgument, AnalogTaskInvocation, AnalogTaskKind};
mod support;
use support::DeviceFixture;

fn fixture(body: &str) -> DeviceFixture {
    DeviceFixture::compile(&format!(
        r#"`include "disciplines.vams"
module tasks(p,n);
inout p,n; electrical p,n;
integer i;
analog begin {body} I(p,n) <+ V(p,n); end
endmodule"#
    ))
}

fn levels(calls: &[AnalogTaskInvocation]) -> Vec<i64> {
    calls
        .iter()
        .map(|call| {
            assert_eq!(call.kind, AnalogTaskKind::Finish);
            let [AnalogTaskArgument::Integer(value)] = &*call.arguments else {
                panic!("integer diagnostic level");
            };
            *value
        })
        .collect()
}

#[test]
fn task_argument_functions_keep_authored_names_and_accepted_call_order() {
    let fixture = DeviceFixture::compile(include_str!("fixtures/task_argument_functions.va"));
    let mut device = fixture.device("FUNCTION_TASKS", &[1, 0]);
    for voltage in [1.0, 0.5] {
        device.update_voltages(&[voltage]);
        assert_eq!(device.try_evaluate().unwrap(), vec![voltage + 0.25]);
        fixture.observe(&mut device);
        device.try_compute_jacobian().unwrap();
        fixture.observe(&mut device);
        assert_eq!(device.variable("__fn1_identity__x"), Some(0.25));
        assert_eq!(device.drain_accepted_analog_tasks().count(), 0);
    }
    device.try_advance_state().unwrap();
    let calls = device.drain_accepted_analog_tasks().collect::<Vec<_>>();
    assert_eq!(levels(&calls), vec![0, 1, 2]);
    assert_eq!(calls[0].site, calls[1].site);
    assert_ne!(calls[0].site, calls[2].site);
}

#[test]
fn task_only_models_keep_identical_calls_on_every_loop_trip() {
    let fixture = DeviceFixture::compile(
        "module task_only(p,n); inout p,n; electrical p,n; integer i;
         parameter integer repetitions=3;
         analog for(i=0;i<repetitions;i=i+1) begin $finish(1); $finish(1); end endmodule",
    );
    let mut device = fixture.device("TASK_ONLY", &[1, 0]);
    assert!(device.try_evaluate().unwrap().is_empty());
    fixture.observe(&mut device);
    device.try_compute_jacobian().unwrap();
    device.try_advance_state().unwrap();
    let calls = device.drain_accepted_analog_tasks().collect::<Vec<_>>();
    assert_eq!(levels(&calls), vec![1; 6]);
    assert_ne!(calls[0].site, calls[1].site);
    assert!(
        calls
            .chunks_exact(2)
            .all(|pair| { pair[0].site == calls[0].site && pair[1].site == calls[1].site })
    );
}

#[test]
fn task_guards_skip_singular_arguments_and_replace_failed_candidates() {
    let fixture = fixture("$finish(1); if(V(p,n)!=0) $finish(1/V(p,n));");
    let mut device = fixture.device("GUARDED_TASK", &[1, 0]);
    for (voltage, expected) in [(0.0, vec![1]), (1.0, vec![1, 1])] {
        device.update_voltages(&[voltage]);
        device.try_evaluate().unwrap();
        device.try_advance_state().unwrap();
        assert_eq!(
            levels(&device.drain_accepted_analog_tasks().collect::<Vec<_>>()),
            expected
        );
    }
    device.update_voltages(&[0.01]);
    assert!(device.try_evaluate().is_err());
    assert!(device.try_advance_state().is_err());
    assert_eq!(device.drain_accepted_analog_tasks().count(), 0);
    device.update_voltages(&[0.0]);
    device.try_evaluate().unwrap();
    device.try_advance_state().unwrap();
    assert_eq!(
        levels(&device.drain_accepted_analog_tasks().collect::<Vec<_>>()),
        vec![1]
    );
}

#[test]
fn canonical_task_arguments_preserve_loop_calls_source_values_and_rollback() {
    let fixture = DeviceFixture::compile(include_str!("fixtures/canonical_task_arguments.va"));
    let mut device = fixture.device("LOOP_TASKS", &[1, 0]);
    device.try_set_analysis_step(true, false).unwrap();
    for voltage in [-0.5_f64, 0.75] {
        device.update_voltages(&[voltage]);
        assert_eq!(device.try_evaluate().unwrap(), vec![voltage]);
        fixture.observe(&mut device);
        device.try_compute_jacobian().unwrap();
        fixture.observe(&mut device);
        assert_eq!(device.variable("before"), Some(0.0));
        assert_eq!(device.variable("after"), Some(1.0));
        assert!((device.variable("reported").unwrap() - voltage.exp()).abs() < 1e-12);
        assert_eq!(device.drain_accepted_analog_tasks().count(), 0);
    }
    device.try_advance_state().unwrap();
    let calls = device.drain_accepted_analog_tasks().collect::<Vec<_>>();
    assert_eq!(levels(&calls), vec![2, 0, 1, 2]);
    assert!(calls[1..].iter().all(|call| call.site == calls[1].site));
    assert_ne!(calls[0].site, calls[1].site);
    device.try_set_analysis_step(false, false).unwrap();
    let accepted = device.checkpoint_state().unwrap();
    for voltage in [-1.0, 0.25] {
        device.validate_checkpoint_state(&accepted).unwrap();
        device.apply_validated_checkpoint_state(&accepted);
        device.try_set_analysis_step(false, false).unwrap();
        device.update_voltages(&[voltage]);
        assert_eq!(device.try_evaluate().unwrap(), vec![2.0 * voltage]);
        fixture.observe(&mut device);
        assert_eq!(device.variable("count"), Some(1.0));
        device.try_advance_state().unwrap();
        assert_eq!(device.drain_accepted_analog_tasks().count(), 0);
    }
}

#[test]
fn event_task_arguments_capture_higher_order_source_values() {
    let fixture = DeviceFixture::compile(
        "module task_derivative_argument(p,n); inout p,n; electrical p,n;
         real count=0,reported;
         analog begin reported=ddx(ddx(ddx(exp(V(p,n)),V(p,n)),V(p,n)),V(p,n));
         @(initial_step) begin count=count+1; $finish(reported); end
         I(p,n)<+count*V(p,n); end endmodule",
    );
    let mut device = fixture.device("DERIVATIVE_ARGUMENT", &[1, 0]);
    #[cfg(feature = "native")]
    assert!(device.is_using_native());
    device.try_set_analysis_step(true, false).unwrap();
    for voltage in [-0.5_f64, 0.75] {
        device.update_voltages(&[voltage]);
        assert_eq!(device.try_evaluate().unwrap(), vec![voltage]);
        fixture.observe(&mut device);
        assert!((device.variable("reported").unwrap() - voltage.exp()).abs() < 1e-12);
        assert_eq!(device.drain_accepted_analog_tasks().count(), 0);
    }
    device.try_advance_state().unwrap();
    assert_eq!(
        levels(&device.drain_accepted_analog_tasks().collect::<Vec<_>>()),
        vec![2]
    );
}

#[test]
fn event_higher_order_readback_keeps_task_capture_and_acceptance_order() {
    let fixture = DeviceFixture::compile(
        "module event_task_derivative(p,n); inout p,n; electrical p,n;
         real count=0,reported;
         analog begin @(initial_step) begin count=count+1; $finish(count); end
         reported=ddx(ddx(ddx(exp(V(p,n)),V(p,n)),V(p,n)),V(p,n));
         I(p,n)<+count*V(p,n); end endmodule",
    );
    let mut device = fixture.device("EVENT_DERIVATIVE_TASK", &[1, 0]);
    device.try_set_analysis_step(true, false).unwrap();
    for voltage in [-0.5_f64, 0.75] {
        device.update_voltages(&[voltage]);
        assert_eq!(device.try_evaluate().unwrap(), vec![voltage]);
        fixture.observe(&mut device);
        device.try_compute_jacobian().unwrap();
        fixture.observe(&mut device);
        assert!((device.variable("reported").unwrap() - voltage.exp()).abs() < 1e-12);
        assert_eq!(device.variable("count"), Some(1.0));
        assert_eq!(device.drain_accepted_analog_tasks().count(), 0);
    }
    device.try_advance_state().unwrap();
    assert_eq!(
        levels(&device.drain_accepted_analog_tasks().collect::<Vec<_>>()),
        vec![1]
    );
    device.try_set_analysis_step(false, false).unwrap();
    device.update_voltages(&[-0.25]);
    assert_eq!(device.try_evaluate().unwrap(), vec![-0.25]);
    fixture.observe(&mut device);
    assert!((device.variable("reported").unwrap() - (-0.25_f64).exp()).abs() < 1e-12);
    device.try_advance_state().unwrap();
    assert_eq!(device.drain_accepted_analog_tasks().count(), 0);
}

#[test]
fn event_readback_and_tasks_publish_one_accepted_source_ordered_effect() {
    let fixture = DeviceFixture::compile(
        "module event_tasks(p,n); inout p,n; electrical p,n; real count=0;
         analog begin @(initial_step) begin count=count+1; $finish(count); end
         I(p,n)<+count*V(p,n); end endmodule",
    );
    let mut device = fixture.device("EVENT_TASK", &[1, 0]);
    device.try_set_analysis_step(true, false).unwrap();
    for voltage in [-0.5, 0.75] {
        device.update_voltages(&[voltage]);
        assert_eq!(device.try_evaluate().unwrap(), vec![voltage]);
        fixture.observe(&mut device);
        device.try_compute_jacobian().unwrap();
        fixture.observe(&mut device);
        assert_eq!(device.variable("count"), Some(1.0));
        assert_eq!(device.drain_accepted_analog_tasks().count(), 0);
    }
    device.try_advance_state().unwrap();
    assert_eq!(
        levels(&device.drain_accepted_analog_tasks().collect::<Vec<_>>()),
        vec![1]
    );
    device.try_set_analysis_step(false, false).unwrap();
    device.try_evaluate().unwrap();
    fixture.observe(&mut device);
    device.try_advance_state().unwrap();
    assert_eq!(device.drain_accepted_analog_tasks().count(), 0);
}

#[test]
fn finish_publishes_only_the_last_candidate_and_captures_each_argument() {
    let fixture = fixture("i=0; while(i < 3) begin $finish(i); i=i+1; end");
    let mut device = fixture.device("X", &[1, 0]);
    device.try_set_time(1.0).unwrap();
    device.update_voltages(&[2.0]);
    device.try_evaluate().unwrap();
    assert_eq!(device.drain_accepted_analog_tasks().count(), 0);
    device.try_set_time(2.0).unwrap();
    device.try_evaluate().unwrap();
    device.try_advance_state().unwrap();
    let calls: Vec<_> = device.drain_accepted_analog_tasks().collect();
    assert_eq!(levels(&calls), vec![0, 1, 2]);
    assert!(calls.iter().all(|call| call.time == 2.0));
    assert!(calls.iter().all(|call| call.site == calls[0].site));
    assert_eq!(device.drain_accepted_analog_tasks().count(), 0);
}

#[test]
fn inactive_calls_do_not_evaluate_invalid_arguments() {
    let fixture = fixture("if(V(p,n)>0) $finish(99);");
    let mut device = fixture.device("X", &[1, 0]);
    device.update_voltages(&[-1.0]);
    device.try_evaluate().unwrap();
    device.try_advance_state().unwrap();
    assert_eq!(device.drain_accepted_analog_tasks().count(), 0);
    device.update_voltages(&[1.0]);
    assert!(device.try_evaluate().is_err());
    assert!(device.try_advance_state().is_err());
}

#[test]
fn jacobian_and_variable_observation_preserve_the_candidate_without_replaying_tasks() {
    let fixture = fixture("$finish(1);");
    let mut device = fixture.device("X", &[1, 0]);
    device.update_voltages(&[2.0]);
    device.try_evaluate().unwrap();
    fixture.observe(&mut device);
    device.try_compute_jacobian().unwrap();
    fixture.observe(&mut device);
    device.try_advance_state().unwrap();
    assert_eq!(
        levels(&device.drain_accepted_analog_tasks().collect::<Vec<_>>()),
        vec![1]
    );
}

#[test]
fn tasks_in_functions_and_transitive_wrappers_are_preserved() {
    let fixture = DeviceFixture::compile(
        r#"`include "disciplines.vams"
module tasks(p,n);
inout p,n; electrical p,n;
analog function real inner;
input level; real level;
begin $finish(level); inner=level; end
endfunction
analog function real outer;
input level; real level;
begin outer=inner(level); end
endfunction
analog I(p,n) <+ outer(2.0);
endmodule"#,
    );
    let mut device = fixture.device("X", &[1, 0]);
    assert_eq!(device.try_evaluate().unwrap(), vec![2.0]);
    device.try_advance_state().unwrap();
    assert_eq!(
        levels(&device.drain_accepted_analog_tasks().collect::<Vec<_>>()),
        vec![2]
    );
}

#[test]
fn a_failed_task_cannot_publish_an_earlier_call() {
    let fixture = fixture("$finish(1); $finish(99);");
    let mut device = fixture.device("X", &[1, 0]);
    assert!(device.try_evaluate().is_err());
    assert!(device.try_advance_state().is_err());
    assert_eq!(device.drain_accepted_analog_tasks().count(), 0);
}

#[test]
fn conditional_expression_executes_only_the_selected_function_call() {
    let fixture = DeviceFixture::compile(
        r#"`include "disciplines.vams"
module tasks(p,n);
inout p,n; electrical p,n;
analog function real call_finish;
input level; real level;
begin $finish(level); call_finish=level; end
endfunction
analog I(p,n) <+ (V(p,n)>0 ? call_finish(1) : call_finish(2));
endmodule"#,
    );
    let mut device = fixture.device("X", &[1, 0]);
    for (voltage, expected) in [(1.0, 1), (-1.0, 2)] {
        device.update_voltages(&[voltage]);
        assert_eq!(device.try_evaluate().unwrap(), vec![expected as f64]);
        device.try_advance_state().unwrap();
        assert_eq!(
            levels(&device.drain_accepted_analog_tasks().collect::<Vec<_>>()),
            vec![expected]
        );
    }
}

#[test]
fn a_branch_cannot_change_the_guard_of_its_own_else_arm() {
    let fixture = fixture("i=1; if(i) begin i=0; $finish(1); end else $finish(2);");
    let mut device = fixture.device("X", &[1, 0]);
    device.try_evaluate().unwrap();
    device.try_advance_state().unwrap();
    assert_eq!(
        levels(&device.drain_accepted_analog_tasks().collect::<Vec<_>>()),
        vec![1]
    );
}

#[test]
fn a_numerical_failure_after_a_task_invalidates_its_candidate() {
    let fixture = fixture("$finish; I(p,n) <+ 1.0 / V(p,n);");
    let mut device = fixture.device("X", &[1, 0]);
    device.update_voltages(&[0.0]);
    assert!(device.try_evaluate().is_err());
    assert!(device.try_advance_state().is_err());
    assert_eq!(device.drain_accepted_analog_tasks().count(), 0);
}

#[test]
fn conditional_output_arguments_update_the_caller_only_in_the_selected_arm() {
    let fixture = DeviceFixture::compile(
        r#"`include "disciplines.vams"
module tasks(p,n);
inout p,n; electrical p,n;
real y,z;
analog function real set_pair;
output yout; input xin; real yout,xin;
begin yout=xin+2.0; set_pair=yout+1.0; end
endfunction
analog begin
y=10.0;
z=V(p,n)>0 ? set_pair(y,3.0) : 0.0;
I(p,n) <+ y+z;
end
endmodule"#,
    );
    let mut device = fixture.device("X", &[1, 0]);
    for (voltage, expected) in [(1.0, 11.0), (-1.0, 10.0)] {
        device.update_voltages(&[voltage]);
        assert_eq!(device.try_evaluate().unwrap(), vec![expected]);
    }
}

#[test]
fn noise_probes_preserve_pending_calls_without_executing_them_again() {
    let fixture = fixture("$finish(1); I(p,n) <+ white_noise(1.0,\"n\");");
    let mut device = fixture.device("X", &[1, 0]);
    device.try_set_analysis_type(3).unwrap();
    device.update_voltages(&[2.0]);
    device.try_evaluate().unwrap();
    let noise = device
        .try_noise_processes_at_frequency(&[2.0], 1.0)
        .unwrap();
    assert_eq!(noise.len(), 1);
    device.try_advance_state().unwrap();
    assert_eq!(
        levels(&device.drain_accepted_analog_tasks().collect::<Vec<_>>()),
        vec![1]
    );
}

#[test]
fn canonical_validation_rejects_task_metadata_that_disagrees_with_execution() {
    use rspice_veriloga::canonical_ir::hir::HirRegion;
    let fixture = fixture("$finish(1);");
    let mut artifact = fixture.canonical_ir;
    let task = artifact
        .hir
        .body
        .iter_mut()
        .find_map(|region| {
            if let HirRegion::Task(task) = region {
                Some(task)
            } else {
                None
            }
        })
        .unwrap();
    task.initialization = !task.initialization;
    let diagnostics = artifact
        .hir
        .validate()
        .expect_err("mismatched task metadata must be rejected");
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("analog task region disagrees"))
    );
}

#[test]
fn file_close_without_file_monitors_needs_no_monitor_state() {
    let fixture = fixture(r#"$monitor("%g", V(p,n)); $fclose(5);"#);
    assert!(
        !fixture
            .model
            .variable_names
            .iter()
            .any(|name| name.starts_with("$rspice$monitor_fd"))
    );
}

#[test]
fn file_monitor_can_register_again_after_a_close_on_a_previous_point() {
    let fixture = fixture(
        r#"
        if (V(p,n) == 0 || V(p,n) == 3) $fmonitor(5, "%g", V(p,n));
        if (V(p,n) == 1) $fclose(5);
    "#,
    );
    for _ in 0..2 {
        let mut device = fixture.device("REUSE", &[1, 0]);
        use AnalogTaskKind::{FileClose, FileMonitor};
        for (voltage, expected) in [
            (0.0, Some(FileMonitor)),
            (1.0, Some(FileClose)),
            (2.0, None),
            (3.0, Some(FileMonitor)),
            (4.0, Some(FileMonitor)),
        ] {
            device.update_voltages(&[voltage]);
            device.try_evaluate().unwrap();
            device.try_advance_state().unwrap();
            let calls = accepted(&mut device);
            assert!(
                calls.iter().map(|call| call.kind).eq(expected),
                "at {voltage} V: {calls:?}"
            );
        }
    }
}

#[test]
fn independent_string_operands_use_one_task_per_source_site() {
    use rspice_veriloga::codegen::AssignmentStep;
    let fixture = DeviceFixture::compile(
        r#"
module variable_text(p,n);
inout p,n; electrical p,n;
string a, b;
analog begin
    if (V(p,n) == 0) $monitor("%s%s", a, b);
    a = V(p,n) < 1 ? "A" : "B";
    b = V(p,n) < 2 ? "C" : "D";
    $display("%s%s", a, b);
    I(p,n) <+ V(p,n);
end
endmodule"#,
    );
    assert_eq!(
        fixture
            .model
            .assignment_steps
            .iter()
            .filter(|step| matches!(step, AssignmentStep::Task(_)))
            .count(),
        2
    );
    let mut device = fixture.device("STRINGS", &[1, 0]);
    for (voltage, first, second) in [(0.0, "A", "C"), (1.0, "B", "C"), (2.0, "B", "D")] {
        device.update_voltages(&[voltage]);
        device.try_evaluate().unwrap();
        device.try_advance_state().unwrap();
        let calls = accepted(&mut device);
        assert_eq!(calls.len(), 2, "{calls:?}");
        for call in calls {
            use AnalogTaskArgument::String;
            assert_eq!(
                &*call.arguments,
                &[
                    String("%s%s".into()),
                    String(first.into()),
                    String(second.into())
                ]
            );
        }
    }
}

#[test]
fn a_registered_monitor_does_not_redraw_or_publish_during_observation() {
    let fixture = fixture(
        r#"
        if(V(p,n)==0) $monitor("%s %d %d %g", "word", i, $random, V(p,n));
        i=V(p,n);
    "#,
    );
    let mut device = fixture.device("MON", &[1, 0]);
    let mut draw = None;
    for voltage in [0.0, 1.0, 2.0] {
        device.update_voltages(&[voltage]);
        device.try_evaluate().unwrap();
        fixture.observe(&mut device);
        device.try_compute_jacobian().unwrap();
        assert!(accepted(&mut device).is_empty());
        device.try_advance_state().unwrap();
        let calls = accepted(&mut device);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].kind, AnalogTaskKind::Monitor);
        use AnalogTaskArgument::{Integer, Real, String};
        let [
            String(format),
            String(word),
            Integer(i),
            Integer(value),
            Real(signal),
        ] = &*calls[0].arguments
        else {
            panic!("{calls:?}")
        };
        assert_eq!(format, "%s %d %d %g");
        assert_eq!(word, "word");
        assert_eq!(*i, voltage as i64);
        assert_eq!(*draw.get_or_insert(*value), *value);
        assert_eq!(*signal, voltage);
    }
}

#[test]
fn output_tasks_publish_their_typed_arguments_and_line_only_from_accepted_points() {
    let fixture = DeviceFixture::compile(
        "module printer(p,n);
inout p,n; electrical p,n;
integer k;
analog begin
 k = 3;
 I(p,n) <+ V(p,n);
 $strobe(\"v=%g k=%d\", V(p,n), k);
 if (V(p,n) > 1) $warning(\"high %g\", V(p,n));
 $write(\"no newline\");
end
endmodule",
    );
    let mut device = fixture.device("XP", &[1, 0]);
    let published = |device: &mut rspice_veriloga::device::VerilogADevice| {
        let mut events = Vec::new();
        device.visit_accepted_analog_tasks(&mut |event| {
            events.push((
                event.call.kind,
                event.call.arguments.to_vec(),
                event.source.map(|source| source.line),
            ));
        });
        events
    };
    // Two Newton evaluations of one point publish nothing until the point is
    // accepted, and then only the last evaluation's calls.
    for voltage in [0.5, 2.0] {
        device.update_voltages(&[voltage]);
        device.try_evaluate().unwrap();
        assert!(published(&mut device).is_empty());
    }
    device.try_advance_state().unwrap();
    let text = |value: &str| AnalogTaskArgument::String(value.into());
    assert_eq!(
        published(&mut device),
        vec![
            (
                AnalogTaskKind::Strobe,
                vec![
                    text("v=%g k=%d"),
                    AnalogTaskArgument::Real(2.0),
                    AnalogTaskArgument::Integer(3)
                ],
                Some(7)
            ),
            (
                AnalogTaskKind::Warning,
                vec![text("high %g"), AnalogTaskArgument::Real(2.0)],
                Some(8)
            ),
            (AnalogTaskKind::Write, vec![text("no newline")], Some(9)),
        ]
    );
    assert!(published(&mut device).is_empty());
}

/// The accepted calls as the host receives them: typed, literals restored.
fn accepted(device: &mut rspice_veriloga::device::VerilogADevice) -> Vec<AnalogTaskInvocation> {
    let mut calls = Vec::new();
    device.visit_accepted_analog_tasks(&mut |event| calls.push(event.call));
    calls
}

fn kinds_and_arguments(
    calls: &[AnalogTaskInvocation],
) -> Vec<(AnalogTaskKind, Vec<AnalogTaskArgument>)> {
    calls
        .iter()
        .map(|call| (call.kind, call.arguments.to_vec()))
        .collect()
}

/// `$debug` writes at every evaluation, a point abandoned for another time
/// included; `$fdisplay`, like `$display`, writes once, from the accepted
/// point's last evaluation.
#[test]
fn debug_keeps_every_evaluation_and_fdisplay_only_the_accepted_one() {
    let fixture = fixture(
        "$debug(\"v=%g\", V(p,n)); $fdisplay(32'h8000_0001, \"f=%g\", V(p,n)); \
         $strobe(\"s=%g\", V(p,n));",
    );
    let mut device = fixture.device("EVERY_EVALUATION", &[1, 0]);
    device.try_set_time(1e-9).unwrap();
    for voltage in [0.25, 0.5] {
        device.update_voltages(&[voltage]);
        device.try_evaluate().unwrap();
    }
    // A rejected point: the next evaluation is at another time.
    device.try_set_time(0.5e-9).unwrap();
    for voltage in [0.125, 0.375] {
        device.update_voltages(&[voltage]);
        device.try_evaluate().unwrap();
    }
    device.try_advance_state().unwrap();
    let calls = accepted(&mut device);
    let real = |value: f64| AnalogTaskArgument::Real(value);
    let text = |value: &str| AnalogTaskArgument::String(value.into());
    let descriptor = AnalogTaskArgument::Integer(0x8000_0001);
    assert_eq!(
        kinds_and_arguments(&calls),
        vec![
            (AnalogTaskKind::Debug, vec![text("v=%g"), real(0.25)]),
            (AnalogTaskKind::Debug, vec![text("v=%g"), real(0.5)]),
            (AnalogTaskKind::Debug, vec![text("v=%g"), real(0.125)]),
            (AnalogTaskKind::Debug, vec![text("v=%g"), real(0.375)]),
            (
                AnalogTaskKind::FileDisplay,
                vec![descriptor, text("f=%g"), real(0.375)]
            ),
            (AnalogTaskKind::Strobe, vec![text("s=%g"), real(0.375)]),
        ]
    );
}

/// `$stop` journals its level as `$finish` does, and `$fatal` its level and
/// then its message's arguments, for the host to report and end the run.
#[test]
fn stop_and_fatal_journal_their_level_and_message() {
    let fixture = fixture(
        "if (V(p,n) > 0.5) $stop(2); if (V(p,n) > 0.75) $fatal(0, \"too high: %g\", V(p,n)); \
         $fclose(5);",
    );
    let mut device = fixture.device("CONTROL", &[1, 0]);
    device.update_voltages(&[1.0]);
    device.try_evaluate().unwrap();
    device.try_advance_state().unwrap();
    let calls = accepted(&mut device);
    assert_eq!(
        kinds_and_arguments(&calls),
        vec![
            (AnalogTaskKind::Stop, vec![AnalogTaskArgument::Integer(2)]),
            (
                AnalogTaskKind::Fatal,
                vec![
                    AnalogTaskArgument::Integer(0),
                    AnalogTaskArgument::String("too high: %g".into()),
                    AnalogTaskArgument::Real(1.0),
                ]
            ),
            (
                AnalogTaskKind::FileClose,
                vec![AnalogTaskArgument::Integer(5)]
            ),
        ]
    );
}

/// A string parameter or variable prints where `%s` takes it, beside the
/// numbers of the same call, whichever text the variable holds.
#[test]
fn string_parameters_and_variables_print_through_percent_s() {
    let fixture = DeviceFixture::compile(
        r#"`include "disciplines.vams"
module tasks(p,n);
inout p,n; electrical p,n;
parameter string label = "abc";
string kind;
analog begin
  if (V(p,n) > 0.5) kind = "high"; else kind = "low";
  $strobe("label=%s kind=%s v=%g", label, kind, V(p,n));
  I(p,n) <+ V(p,n);
end
endmodule"#,
    );
    let mut device = fixture.device("STRINGS", &[1, 0]);
    let real = |value: f64| AnalogTaskArgument::Real(value);
    let text = |value: &str| AnalogTaskArgument::String(value.into());
    for (voltage, kind) in [(1.0, "high"), (0.25, "low")] {
        device.update_voltages(&[voltage]);
        device.try_evaluate().unwrap();
        device.try_advance_state().unwrap();
        assert_eq!(
            kinds_and_arguments(&accepted(&mut device)),
            vec![(
                AnalogTaskKind::Strobe,
                vec![
                    text("label=%s kind=%s v=%g"),
                    text("abc"),
                    text(kind),
                    real(voltage)
                ]
            )],
            "{kind}"
        );
    }
}
