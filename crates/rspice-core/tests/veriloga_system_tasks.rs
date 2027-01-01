//! Verilog-AMS system tasks and functions in the analog context (LRM 2.4
//! sections 9.4 to 9.13), run by the engine.

#![cfg(feature = "veriloga")]

#[path = "common/model_outcome.rs"]
mod model_outcome;

use model_outcome::RunWithOutcome;
use rspice_core::config::{HdlOutputCollector, HdlOutputRecord, HdlStream};
use rspice_core::{Engine, Netlist, NoAbort, SimulationOutcome};
use std::path::PathBuf;
use std::sync::Arc;

/// A scratch directory of its own for each test.
fn scratch(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "rspice_va_system_tasks_{name}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

/// Run a transient of `body` in a one-port module across a ramp source, in
/// `directory`, and return the outcome and every HDL record.
fn run(
    directory: &std::path::Path,
    body: &str,
    stop: f64,
) -> (
    Result<SimulationOutcome<rspice_core::engine::TransientResult>, String>,
    Vec<HdlOutputRecord>,
) {
    run_with(directory, body, stop, |_| {})
}

/// [`run`], with the run's HDL options set by `hdl`.
fn run_with(
    directory: &std::path::Path,
    body: &str,
    stop: f64,
    hdl: impl FnOnce(&mut rspice_core::config::HdlRunConfig),
) -> (
    Result<SimulationOutcome<rspice_core::engine::TransientResult>, String>,
    Vec<HdlOutputRecord>,
) {
    let model = directory.join("tasks.va");
    std::fs::write(
        &model,
        format!(
            "`include \"disciplines.vams\"\nmodule tasks(x); inout x; electrical x;\n\
             integer fd, rc, k, seed, n, a, b, c, d, e, f, g, h, i, j; real r;\nanalog begin\n{body}\nI(x) <+ V(x) / 1k;\nend\nendmodule\n"
        ),
    )
    .unwrap();
    let deck = directory.join("deck.cir");
    std::fs::write(
        &deck,
        format!(
            "* system tasks\nvx s 0 pwl(0 0 {stop} 1)\nr1 s x 1k\nxa x tasks\n.hdl \"tasks.va\"\n.end\n"
        ),
    )
    .unwrap();
    let netlist = Netlist::parse_file(&deck).unwrap();
    let collector = Arc::new(HdlOutputCollector::new());
    let mut config = rspice_core::SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    config.hdl.deck_directory = Some(directory.to_path_buf());
    hdl(&mut config.hdl);
    let outcome = Engine::new(config)
        .run_with_outcome(&NoAbort, |engine, signal| {
            engine.run_tran_with_abort(&netlist, stop, stop / 100.0, signal)
        })
        .map_err(|error| error.to_string());
    (outcome, collector.take())
}

fn stdout(records: &[HdlOutputRecord]) -> Vec<String> {
    records
        .iter()
        .filter(|record| record.stream == HdlStream::Stdout)
        .map(|record| record.text.clone())
        .collect()
}

#[test]
fn instance_name_matches_console_scope_and_survives_variable_assignment() {
    let directory = scratch("instance_query");
    let (outcome, records) = run(
        &directory,
        r#"
        @(initial_step) begin
            string who;
            who = $simparam$str("instance");
            $display("scope %m %s %s %s", $simparam$str("module"), $simparam$str("instance"), who);
        end
    "#,
        1e-9,
    );
    outcome.unwrap();
    let rows = stdout(&records);
    assert!(
        rows.iter().any(|row| row.trim() == "scope xa tasks xa xa"),
        "{rows:?}"
    );
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn analog_monitor_follows_accepted_values_across_rejected_trials() {
    let directory = scratch("monitor_accepted");
    for registration in ["@(initial_step)", ""] {
        let body = format!(
            "{registration} $monitor(\"watch %.17g %.17g\", $abstime, r);\n\
             r = 2.0*V(x);\n@(cross(V(x)-0.25,+1)) a = 1;\n\
             $debug(\"trial %.17g\", $abstime);"
        );
        let (outcome, records) = run(&directory, &body, 10e-9);
        let SimulationOutcome::Completed(result) = outcome.unwrap() else {
            panic!("run ended early")
        };
        let samples = result.try_voltage_waveform_named("X").unwrap();
        let lines = stdout(&records);
        let observed: Vec<_> = lines
            .iter()
            .filter_map(|line| {
                let row = line.strip_prefix("watch ")?.trim();
                let (time, value) = row.split_once(' ').unwrap();
                Some((time.parse::<f64>().unwrap(), value.parse::<f64>().unwrap()))
            })
            .collect();
        assert_eq!(
            observed.len(),
            result.time.len(),
            "{registration}: {observed:?}"
        );
        for ((time, value), (&accepted, &volts)) in
            observed.iter().zip(result.time.iter().zip(samples))
        {
            assert_eq!(*time, accepted);
            assert!((value - 2.0 * volts).abs() < 1e-10);
        }
        assert!(
            lines
                .iter()
                .filter_map(|line| line.strip_prefix("trial "))
                .any(|time| !result.time.contains(&time.trim().parse::<f64>().unwrap()))
        );
    }
}

#[test]
fn analog_monitor_prints_bare_clocks_without_triggering_on_them() {
    let directory = scratch("monitor_clocks");
    for (expression, changes) in [
        ("$abstime", false),
        ("$realtime", false),
        ("2.0*$abstime", true),
    ] {
        let (outcome, records) = run(
            &directory,
            &format!("$monitor(\"watch %.17g %g\", {expression}, 7.0);"),
            1e-9,
        );
        let SimulationOutcome::Completed(result) = outcome.unwrap() else {
            panic!("run ended early")
        };
        let lines = stdout(&records);
        assert_eq!(
            lines.len(),
            if changes { result.time.len() } else { 1 },
            "{expression}: {lines:?}"
        );
        assert!(lines[0].starts_with("watch 0 7"), "{lines:?}");
    }
}

#[test]
fn analog_monitor_replacement_guards_inactive_expressions_and_stops_with_the_model() {
    let directory = scratch("monitor_control");
    let (outcome, records) = run(
        &directory,
        r#"
        @(initial_step) $monitor("first %.17g", V(x));
        @(cross(V(x)-0.1,+1)) $monitor("second %.17g", ln(V(x)));
        @(cross(V(x)-0.2,+1)) $monitoroff;
        @(cross(V(x)-0.3,+1)) $monitoron;
        @(cross(V(x)-0.4,+1)) $stop;
    "#,
        10e-9,
    );
    assert!(matches!(
        outcome.unwrap(),
        SimulationOutcome::Finished { .. }
    ));
    let rows: Vec<_> = records
        .iter()
        .filter(|r| r.stream == HdlStream::Stdout)
        .collect();
    assert!(rows.first().unwrap().text.starts_with("first "));
    assert!(rows.last().unwrap().text.starts_with("second "));
    for row in rows {
        let t = row.seconds * 1e9;
        assert!(!(4.01..5.99).contains(&t) && t <= 8.01, "{row:?}");
        if t < 1.99 {
            assert!(row.text.starts_with("first "), "{row:?}");
        }
        if t > 2.01 {
            assert!(row.text.starts_with("second "), "{row:?}");
        }
    }
}

#[test]
fn analog_file_monitor_stops_at_close() {
    let directory = scratch("monitor_close");
    let (outcome, records) = run(
        &directory,
        r#"
        @(initial_step) begin
          fd = $fopen("observe.txt", "w");
          $fmonitor(fd, "%.17g", $abstime + V(x));
        end
        @(cross(V(x)-0.25,+1)) $fclose(fd);
    "#,
        10e-9,
    );
    outcome.unwrap();
    let file = std::fs::read_to_string(directory.join("observe.txt")).unwrap();
    let rows: Vec<f64> = file.lines().map(|s| s.parse().unwrap()).collect();
    assert!(rows.len() > 2 && rows.iter().all(|v| *v < 0.251), "{file}");
    assert!(
        !records.iter().any(|r| r.text.contains("$fmonitor:")),
        "{records:?}"
    );
}

#[test]
fn analog_file_monitor_honors_a_lexically_earlier_close_before_descriptor_reuse() {
    let directory = scratch("monitor_reuse");
    let (outcome, records) = run(
        &directory,
        r#"
        @(cross(V(x)-0.25,+1)) $fclose(fd);
        @(initial_step) begin
          fd = $fopen("original.txt", "w");
          $fmonitor(fd, "%.17g", V(x));
        end
        @(cross(V(x)-0.3,+1)) begin
          fd = $fopen("next.txt", "w");
          $fdisplay(fd, "reopened");
        end
    "#,
        10e-9,
    );
    outcome.unwrap();
    let original = std::fs::read_to_string(directory.join("original.txt")).unwrap();
    assert!(
        original.lines().count() > 2
            && original
                .lines()
                .all(|line| line.parse::<f64>().unwrap() < 0.251),
        "{original}"
    );
    let reopened = std::fs::read_to_string(directory.join("next.txt")).unwrap();
    assert_eq!(reopened.trim(), "reopened");
    assert!(
        !records.iter().any(|r| r.text.contains("$fmonitor:")),
        "{records:?}"
    );
}

#[test]
fn analog_monitor_restores_each_instances_trigger_history_from_checkpoint() {
    let directory = scratch("monitor_resume");
    std::fs::write(
        directory.join("watch.va"),
        r#"`include "disciplines.vams"
module watch(x); inout x; electrical x;
analog begin
  @(initial_step) $monitor("%m %.17g %.17g", $abstime, V(x));
  I(x) <+ V(x)/1k;
end
endmodule
"#,
    )
    .unwrap();
    let deck = directory.join("deck.cir");
    std::fs::write(&deck, "* monitoring\n.hdl \"watch.va\"\nV1 a 0 1\nV2 b 0 pwl(0 0 10n 1)\nX1 a watch\nX2 b watch\n.end\n").unwrap();
    let netlist = Netlist::parse_file(&deck).unwrap();
    let collector = Arc::new(HdlOutputCollector::new());
    let mut config = rspice_core::SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    let engine = Engine::new(config);
    let (_, saved) = engine
        .run_tran_checkpointed_with_abort(&netlist, 5e-9, 1e-10, &NoAbort)
        .unwrap();
    let saved = saved.into_checkpoint().unwrap();
    let saved = rspice_core::engine::TransientCheckpoint::from_text(&saved.to_text()).unwrap();
    engine
        .run_tran_resume_with_abort(&netlist, &saved, 10e-9, 1e-10, &NoAbort)
        .unwrap();
    let mut active = Vec::new();
    let mut constant = 0;
    for line in stdout(&collector.take()) {
        let mut fields = line.split_whitespace();
        let name = fields.next().unwrap();
        let time = fields.next().unwrap().parse::<f64>().unwrap();
        let value = fields.next().unwrap().parse::<f64>().unwrap();
        if name.eq_ignore_ascii_case("x1") {
            constant += 1;
            assert_eq!(value, 1.0);
        } else {
            assert!(name.eq_ignore_ascii_case("x2"), "{line}");
            assert!((value - time * 1e8).abs() < 1e-10, "{line}");
            active.push(time);
        }
    }
    assert_eq!(constant, 1);
    assert!(
        active.windows(2).all(|pair| pair[0] < pair[1]),
        "{active:?}"
    );
    assert!(active.iter().any(|time| *time > 5e-9), "{active:?}");
}

/// `$debug` prints, `$fdisplay` to the standard output prints there, and
/// `$fwrite` to the standard error lands there.
#[test]
fn debug_and_standard_stream_file_output_print_from_accepted_points() {
    let directory = scratch("streams");
    let (outcome, records) = run(
        &directory,
        "@(initial_step) begin $debug(\"debug\"); $fdisplay(32'h8000_0001, \"out %0d\", 7); \
         $fwrite(32'h8000_0002, \"err\"); end",
        1e-9,
    );
    outcome.unwrap();
    let printed = stdout(&records);
    assert!(printed.iter().any(|text| text == "debug\n"), "{printed:?}");
    assert!(printed.iter().any(|text| text == "out 7\n"), "{printed:?}");
    assert!(
        records
            .iter()
            .any(|record| record.stream == HdlStream::Stderr && record.text == "err"),
        "{records:?}"
    );
}

/// `$fatal` ends the run at the accepted point with its formatted message
/// and source line, and reports the message as a fatal report, as a digital
/// `$fatal` does; `$stop` ends it as a stop (LRM 2.4 section 9.7).
#[test]
fn fatal_and_stop_end_the_run_with_their_source_line() {
    use rspice_core::ModelFinishTask;
    use rspice_core::config::HdlSeverity;
    let directory = scratch("control");
    for (body, task, message) in [
        (
            "@(cross(V(x) - 0.25, +1)) $fatal(1, \"crossed at %g\", 0.25);",
            ModelFinishTask::Fatal,
            Some("crossed at 0.25"),
        ),
        (
            "@(cross(V(x) - 0.25, +1)) $stop;",
            ModelFinishTask::Stop,
            None,
        ),
    ] {
        let (outcome, records) = run(&directory, body, 10e-9);
        let SimulationOutcome::Finished { finish, .. } = outcome.unwrap() else {
            panic!("{body}: the run must end at the call");
        };
        assert_eq!(finish.task, task, "{body}");
        assert_eq!(finish.message.as_deref(), message, "{body}");
        let source = finish.source.expect("the call's source");
        assert!(source.file.ends_with("tasks.va"), "{source:?}");
        assert_eq!(source.line, 5);
        let reported = records.iter().find(|record| {
            matches!(
                record.stream,
                HdlStream::Finish { .. }
                    | HdlStream::Diagnostic {
                        severity: HdlSeverity::Fatal
                    }
            )
        });
        let reported = reported.unwrap_or_else(|| panic!("{body}: {records:?}"));
        match message {
            Some(message) => {
                assert_eq!(
                    reported.stream,
                    HdlStream::Diagnostic {
                        severity: HdlSeverity::Fatal
                    }
                );
                assert_eq!(reported.text, message);
            }
            None => assert!(matches!(reported.stream, HdlStream::Finish { .. })),
        }
    }
}

/// `$random` and `$dist_*` in analog code draw IEEE 1364-2005 section
/// 17.9.3's sequence: the same values Icarus Verilog 13.0 prints for
///
/// ```verilog
/// seed = 42; a = $random(seed); ... j = $dist_erlang(seed, 2, 5);
/// s = 3; x = $random(s);
/// ```
///
/// and `$arandom("global")`, the design's stream, starts from the run's
/// `hdlseed`, as the digital kernel's `$random` does.
#[test]
fn random_and_integer_distributions_draw_what_icarus_draws() {
    let directory = scratch("random");
    let (outcome, records) = run_with(
        &directory,
        "@(initial_step) begin seed = 42;\n\
         a = $random(seed); b = $random(seed); c = $random(seed);\n\
         d = $dist_uniform(seed, -10, 10); e = $dist_normal(seed, 5, 3);\n\
         f = $dist_exponential(seed, 4); g = $dist_poisson(seed, 6);\n\
         h = $dist_chi_square(seed, 3); i = $dist_t(seed, 4); j = $dist_erlang(seed, 2, 5);\n\
         $display(\"%0d %0d %0d %0d %0d %0d %0d %0d %0d %0d seed=%0d\", a, b, c, d, e, f, g, h, i, j, seed);\n\
         n = $arandom(\"global\"); $display(\"hdlseed %0d\", n); end",
        1e-9,
        |hdl| hdl.seed = 3,
    );
    outcome.unwrap();
    let printed = stdout(&records);
    assert_eq!(
        printed,
        [
            "-2144582656 646214477 38602500 -5 7 1 4 7 -3 6 seed=2039465103\n",
            "hdlseed -2147276288\n",
        ],
        "{records:?}"
    );
}

/// `$fopen`, `$fscanf`, `$test$plusargs` and `$value$plusargs` read the run's
/// files and plusargs, `$fdisplay` and `$fstrobe` write through the same
/// table, and `$fstrobe` writes once per accepted point. A path outside the
/// run directory opens as 0 with a warning, as the digital kernel's does.
#[test]
fn files_and_plusargs_are_the_runs() {
    let directory = scratch("files");
    std::fs::write(directory.join("in.txt"), "3 2.5\n").unwrap();
    let (outcome, records) = run_with(
        &directory,
        "@(initial_step) begin fd = $fopen(\"out.txt\", \"w\");\n\
         k = $fopen(\"in.txt\", \"r\"); rc = $fscanf(k, \"%d %g\", n, r);\n\
         a = $test$plusargs(\"fast\"); b = $value$plusargs(\"gain=%d\", c);\n\
         e = $fopen(\"../escape.txt\", \"w\");\n\
         $fdisplay(fd, \"n=%0d r=%g rc=%0d fast=%0d gain=%0d/%0d escape=%0d\", n, r, rc, a, b, c, e);\n\
         $fclose(k); end\n\
         $fstrobe(fd, \"t\");",
        10e-9,
        |hdl| hdl.plusargs = vec!["+gain=7".into(), "+fast".into()],
    );
    let SimulationOutcome::Completed(result) = outcome.unwrap() else {
        panic!("the run completes");
    };
    let written = std::fs::read_to_string(directory.join("out.txt")).unwrap();
    // `$fdisplay` writes once, at the accepted first point; `$fstrobe` once
    // per accepted point.
    let (displayed, strobed): (Vec<&str>, Vec<&str>) =
        written.lines().partition(|line| *line != "t");
    assert_eq!(
        displayed,
        ["n=3 r=2.5 rc=2 fast=1 gain=1/7 escape=0"],
        "{written}"
    );
    assert!(written.starts_with(displayed[0]), "{written}");
    assert_eq!(strobed.len(), result.time.len(), "{written}");
    assert!(
        records.iter().any(
            |record| matches!(record.stream, HdlStream::Diagnostic { .. })
                && record.text.contains("$fopen(\"../escape.txt\")")
        ),
        "{records:?}"
    );
    assert!(!directory.join("../escape.txt").exists());
}

/// `$fdisplay` writes as `$display` does, once per accepted point: an
/// `@(initial_step)` call writes one line though the first point takes
/// several Newton evaluations, which the `$debug` beside it counts. The
/// module reads its file back and drives the number of lines it holds, which
/// the browser worker's twin of this test reads.
#[test]
fn an_initial_step_file_display_writes_once_however_many_evaluations_the_point_takes() {
    let directory = scratch("once");
    std::fs::write(directory.join("once.va"), ONCE_PER_POINT).unwrap();
    let deck = directory.join("deck.cir");
    std::fs::write(
        &deck,
        "* one write per accepted point\n.options limexp=legacy\n.hdl \"once.va\"\nxa q once\nr1 q 0 1k\n.end\n",
    )
    .unwrap();
    let netlist = Netlist::parse_file(&deck).unwrap();
    let collector = Arc::new(HdlOutputCollector::new());
    let mut config = rspice_core::SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    config.hdl.deck_directory = Some(directory.clone());
    let outcome = Engine::new(config)
        .run_with_outcome(&NoAbort, |engine, signal| {
            engine.run_tran_with_abort(&netlist, 1e-9, 1e-11, signal)
        })
        .unwrap();
    let SimulationOutcome::Completed(result) = outcome else {
        panic!("the run completes");
    };
    let records = collector.take();
    let evaluations = stdout(&records)
        .iter()
        .filter(|text| text.starts_with("evaluation"))
        .count();
    assert!(
        evaluations >= 2,
        "the first point takes several evaluations: {records:?}"
    );
    let written = std::fs::read_to_string(directory.join("once.txt")).unwrap();
    assert_eq!(written, "7\n");
    let q = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("q"))
        .unwrap();
    let lines = *result.voltages[q].last().unwrap();
    assert!((lines - 1.0).abs() < 1e-9, "V(q) = {lines}");
}

/// The same file-writing model switches its equation after an event. The
/// strict operator would miss iterations in the switched-off arm.
#[test]
fn a_runtime_guard_on_limexp_is_rejected_in_new_external_models() {
    let directory = scratch("guarded_limexp");
    let model = directory.join("once.va");
    std::fs::write(&model, ONCE_PER_POINT).unwrap();
    for option in ["", ".options limexp=strict\n"] {
        let deck = Netlist::parse(&format!(
            "guarded limexp\n{option}.hdl \"{}\"\nxa q once\nr1 q 0 1k\n.end\n",
            model.display().to_string().replace('\\', "/")
        ))
        .unwrap();
        let message = Engine::default()
            .run_dc_op(&deck)
            .expect_err("dynamic limexp")
            .to_string();
        assert!(
            message.contains("limexp")
                && message.contains("every Newton iteration")
                && message.contains("runtime control flow"),
            "{message}"
        );
    }
    std::fs::remove_file(model).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

/// A current source into a diode across the deck's 1k resistor, a first
/// point Newton solves in several evaluations, until the module reads back
/// how many lines its `@(initial_step)` wrote and drives that count.
const ONCE_PER_POINT: &str = "`include \"disciplines.vams\"\nmodule once(q); inout q; electrical q;\n\
     integer fd, k, n, a, b, c;\nanalog begin\n\
     @(initial_step) begin fd = $fopen(\"once.txt\", \"w\"); $fdisplay(fd, \"%0d\", 7);\n\
     $debug(\"evaluation at %g\", $abstime); $fclose(fd); end\n\
     @(timer(0.5n)) begin k = $fopen(\"once.txt\", \"r\"); n = $fscanf(k, \"%d %d %d\", a, b, c);\n\
     $fclose(k); end\n\
     if (n > 0) V(q) <+ n;\n\
     else I(q) <+ 1e-14 * (limexp(V(q) / 0.02585) - 1) - 5m;\nend\nendmodule\n";

/// `$debug` and `$fdebug` write at every evaluation, a rejected point's
/// included (LRM 2.4 sections 9.4.6 and 9.5.9): the step that overshoots a
/// `cross` event is rejected for one that lands on it, and its evaluations
/// print all the same, in the order they ran.
#[test]
fn debug_writes_at_every_evaluation_a_rejected_points_included() {
    let directory = scratch("debug");
    let (outcome, records) = run(
        &directory,
        "@(initial_step) fd = $fopen(\"debug.txt\", \"w\");\n\
         @(cross(V(x) - 0.25, +1)) a = 1;\n\
         $debug(\"debug %.17g\", $abstime); $fdebug(fd, \"%.17g\", $abstime);",
        10e-9,
    );
    let SimulationOutcome::Completed(result) = outcome.unwrap() else {
        panic!("the run completes");
    };
    let printed: Vec<f64> = stdout(&records)
        .iter()
        .filter_map(|text| text.strip_prefix("debug "))
        .map(|time| time.trim().parse().unwrap())
        .collect();
    for time in &result.time {
        assert!(
            printed.contains(time),
            "accepted {time} printed: {printed:?}"
        );
    }
    let rejected: Vec<f64> = printed
        .iter()
        .copied()
        .filter(|time| !result.time.contains(time))
        .collect();
    assert!(
        !rejected.is_empty(),
        "a rejected point prints: {printed:?} accepted {:?}",
        result.time
    );
    let written: Vec<f64> = std::fs::read_to_string(directory.join("debug.txt"))
        .unwrap()
        .lines()
        .map(|time| time.parse().unwrap())
        .collect();
    assert_eq!(written, printed);
}

/// A module that draws at a timer every nanosecond and prints what it drew:
/// a seedless `$random`, the design's stream, and a constant seed scoped to
/// the design and to the instance.
const DRAWS: &str = "`include \"disciplines.vams\"\nmodule draws(x); inout x; electrical x;\n\
     integer r, g; real dg, di;\nanalog begin\n\
     @(timer(0, 1n)) begin r = $random; g = $arandom(\"global\");\n\
     dg = $rdist_normal(7, 0, 1, \"global\"); di = $rdist_normal(7, 0, 1, \"instance\");\n\
     $display(\"%s %0d %0d %.17g %.17g\", $simparam$str(\"instance\"), r, g, dg, di); end\n\
     I(x) <+ V(x) / 1k;\nend\nendmodule\n\
     module pair(x); inout x; electrical x; draws xa(x); draws xb(x); endmodule\n";

/// What each instance of [`DRAWS`] printed, by instance, in a transient of
/// `instances` (deck lines) to `stop`; with `checkpoint`, the run stops there
/// and a second run resumes from its checkpoint.
fn draws_by_instance(
    name: &str,
    instances: &str,
    stop: f64,
    checkpoint: Option<f64>,
) -> std::collections::BTreeMap<String, Vec<String>> {
    let directory = scratch(name);
    std::fs::write(directory.join("draws.va"), DRAWS).unwrap();
    let deck = directory.join("deck.cir");
    std::fs::write(
        &deck,
        format!("* draws\n.hdl \"draws.va\"\nv1 s 0 1\n{instances}.end\n"),
    )
    .unwrap();
    let netlist = Netlist::parse_file(&deck).unwrap();
    let collector = Arc::new(HdlOutputCollector::new());
    let mut config = rspice_core::SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    config.hdl.deck_directory = Some(directory.clone());
    config.hdl.seed = 11;
    let engine = Engine::new(config);
    let step = 1e-10;
    match checkpoint {
        None => {
            engine
                .run_tran_with_abort(&netlist, stop, step, &NoAbort)
                .unwrap();
        }
        Some(at) => {
            let (_, saved) = engine
                .run_tran_checkpointed_with_abort(&netlist, at, step, &NoAbort)
                .unwrap();
            let saved = saved.into_checkpoint().unwrap();
            let saved =
                rspice_core::engine::TransientCheckpoint::from_text(&saved.to_text()).unwrap();
            engine
                .run_tran_resume_with_abort(&netlist, &saved, stop, step, &NoAbort)
                .unwrap();
        }
    }
    let mut draws = std::collections::BTreeMap::<String, Vec<String>>::new();
    for text in stdout(&collector.take()) {
        let (instance, values) = text.trim_end().split_once(' ').unwrap();
        draws
            .entry(instance.to_ascii_lowercase())
            .or_default()
            .push(values.to_owned());
    }
    draws
}

/// A `$random` without a seed draws from a stream of the instance's own,
/// fixed by the run's seed and the instance's name: two instances of one
/// module draw different values, a rerun draws the same, and listing the
/// instances in another order changes nothing. A `"global"` type string
/// draws from the design's stream, the same in every instance, and scopes a
/// constant seed to the design; `"instance"` scopes it to the instance.
#[test]
fn seedless_draws_are_per_instance_and_global_draws_are_the_designs() {
    let forward = "xa s draws\nxb s draws\n";
    let reversed = "xb s draws\nxa s draws\n";
    let draws = draws_by_instance("order", forward, 5e-9, None);
    assert_eq!(draws_by_instance("rerun", forward, 5e-9, None), draws);
    assert_eq!(draws_by_instance("reversed", reversed, 5e-9, None), draws);
    let (a, b) = (&draws["xa"], &draws["xb"]);
    assert!(a.len() >= 5, "{draws:?}");
    assert_eq!(a.len(), b.len(), "{draws:?}");
    for (a, b) in a.iter().zip(b) {
        let a: Vec<&str> = a.split(' ').collect();
        let b: Vec<&str> = b.split(' ').collect();
        assert_ne!(a[0], b[0], "seedless draws differ between instances");
        assert_eq!(a[1], b[1], "\"global\" draws are the design's");
        assert_eq!(a[2], b[2], "a \"global\" seed is the design's");
        assert_ne!(a[3], b[3], "an \"instance\" seed is the instance's");
    }
}

/// Run the operating point of one instance of `module reader(x)` with the
/// declarations and the `@(initial_step)` body given, and return what it
/// printed.
fn read_at_first_step(directory: &std::path::Path, declarations: &str, body: &str) -> Vec<String> {
    std::fs::write(
        directory.join("reader.va"),
        format!(
            "`include \"disciplines.vams\"\nmodule reader(x); inout x; electrical x;\n\
             {declarations}\nanalog begin\n@(initial_step) begin\n{body}\nend\n\
             I(x) <+ V(x) / 1k;\nend\nendmodule\n"
        ),
    )
    .unwrap();
    let deck = directory.join("deck.cir");
    std::fs::write(
        &deck,
        "* reads\n.hdl \"reader.va\"\nv1 x 0 1\nxa x reader\n.end\n",
    )
    .unwrap();
    let netlist = Netlist::parse_file(&deck).unwrap();
    let collector = Arc::new(HdlOutputCollector::new());
    let mut config = rspice_core::SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    config.hdl.deck_directory = Some(directory.to_path_buf());
    Engine::new(config).run_dc_op(&netlist).unwrap();
    stdout(&collector.take())
}

/// The usual table read: every line once, through `$fgets` and `$sscanf`
/// into the elements of an array, with comments told apart by the text only
/// the run knows (LRM 2.4 sections 9.5.4.1 and 9.5.4.2).
#[test]
fn a_table_is_read_line_by_line_at_the_first_step() {
    let directory = scratch("table");
    std::fs::write(
        directory.join("table.txt"),
        "# volts amps\n0.0 0.0\n0.5 2.5u\n1.0 4m\nEND",
    )
    .unwrap();
    let printed = read_at_first_step(
        &directory,
        "integer fd, n; real u[0:7], w[0:7]; string line, note;",
        "fd = $fopen(\"table.txt\", \"r\"); n = 0;\n\
         while ($fgets(line, fd) > 0) begin\n\
           if (line.substr(0, 0) == \"#\") begin note = {\"<\", line.substr(2, line.len() - 2), \">\"}; $display(\"%s\", note); end\n\
           else if ($sscanf(line, \"%r %r\", u[n], w[n]) == 2) n = n + 1;\n\
           else $display(\"last %s of %0d\", line, line.len());\n\
         end\n\
         $display(\"n=%0d eof=%0d %g %g %g\", n, $feof(fd) != 0, u[1], w[1], w[2]); $fclose(fd);",
    );
    assert_eq!(
        printed,
        [
            "<volts amps>\n",
            "last END of 3\n",
            "n=3 eof=1 0.5 2.5e-06 0.004\n"
        ]
    );
}

/// `$ftell`, `$fseek`, `$rewind` and `$ferror` (LRM 2.4 sections 9.5.5 to
/// 9.5.7), called as functions and, for the moves, as statements.
#[test]
fn a_file_is_searched_and_its_errors_are_named() {
    let directory = scratch("seek");
    std::fs::write(directory.join("in.txt"), "alpha 1\nbeta 2\n").unwrap();
    let printed = read_at_first_step(
        &directory,
        "integer fd, r, v, p; string word, why;",
        "fd = $fopen(\"in.txt\", \"r\"); $fgets(word, fd); p = $ftell(fd);\n\
         r = $fscanf(fd, \"%s %d\", word, v); $display(\"%0d %0d %s %0d\", p, r, word, v);\n\
         $rewind(fd); r = $fscanf(fd, \"%s\", word); $display(\"%0d %s\", r, word);\n\
         r = $fseek(fd, -2, 2); $fscanf(fd, \"%d\", v); $display(\"%0d %0d\", r, v);\n\
         r = $ferror(fd, why); $display(\"%0d <%s>\", r, why);\n\
         r = $ferror($fopen(\"absent.txt\", \"r\"), why); $display(\"%0d %s\", r != 0, why == \"\" ? \"none\" : \"named\");",
    );
    assert_eq!(
        printed,
        ["8 2 beta 2\n", "1 alpha\n", "0 2\n", "0 <>\n", "1 named\n"]
    );
}

/// A call made as a statement reads although nothing uses what it returned
/// or what it read: this skips the header lines of a table.
#[test]
fn a_line_nothing_reads_is_still_skipped() {
    let directory = scratch("skip");
    std::fs::write(directory.join("in.txt"), "10 title\n20 units\n30 data\n").unwrap();
    let printed = read_at_first_step(
        &directory,
        "integer fd, v; string line;",
        "fd = $fopen(\"in.txt\", \"r\"); repeat (2) $fgets(line, fd);\n\
         $fscanf(fd, \"%d\", v); $display(\"%0d\", v);",
    );
    assert_eq!(printed, ["30\n"]);
}

/// An instance finds its own line of a file by its name, spelled as the
/// deck spells it.
#[test]
fn a_name_read_from_a_file_equals_the_instances_own() {
    let directory = scratch("own_line");
    std::fs::write(directory.join("in.txt"), "xb 2\nXA 4\nxa 3\n").unwrap();
    let printed = read_at_first_step(
        &directory,
        "integer fd, v, mine; string own, name;",
        "own = $simparam$str(\"instance\"); fd = $fopen(\"in.txt\", \"r\");\n\
         while ($fscanf(fd, \"%s %d\", name, v) == 2) if (name == own) mine = v;\n\
         $display(\"%s %0d\", own, mine);",
    );
    assert_eq!(printed, ["xa 3\n"]);
}

/// LRM 2.4 section 9.5.9: a read outside an event happens once per accepted
/// point, though each point takes several evaluations.
#[test]
fn a_read_outside_an_event_takes_one_line_per_accepted_point() {
    let directory = scratch("per_point");
    let lines: String = (1..=5000).map(|line| format!("{line}\n")).collect();
    std::fs::write(directory.join("in.txt"), lines).unwrap();
    let (outcome, records) = run_with(
        &directory,
        "@(initial_step) fd = $fopen(\"in.txt\", \"r\");\n\
         rc = $fscanf(fd, \"%d\", n); $strobe(\"%0d\", n);\n\
         I(x) <+ V(x) * V(x) * V(x) / 1k;",
        10e-9,
        |_| {},
    );
    let SimulationOutcome::Completed(result) = outcome.unwrap() else {
        panic!("the run completes");
    };
    let expected: Vec<String> = (1..=result.time.len())
        .map(|line| format!("{line}\n"))
        .collect();
    assert_eq!(stdout(&records), expected);
}

/// A run resumed from a checkpoint reads on from the line the saved one
/// stopped at, and still holds the text it read before.
#[test]
fn a_resumed_run_reads_on_from_the_line_it_stopped_at() {
    let lines = |name: &str, checkpoint: Option<f64>| {
        let directory = scratch(name);
        let text: String = (1..=5000).map(|line| format!("line {line}\n")).collect();
        std::fs::write(directory.join("in.txt"), text).unwrap();
        std::fs::write(
            directory.join("reader.va"),
            "`include \"disciplines.vams\"\nmodule reader(x); inout x; electrical x;\n\
             integer fd; string first, line;\nanalog begin\n\
             @(initial_step) begin fd = $fopen(\"in.txt\", \"r\"); $fgets(first, fd); end\n\
             @(timer(1n, 1n)) begin $fgets(line, fd); $strobe(\"%s after %s\", line, first); end\n\
             I(x) <+ V(x) / 1k;\nend\nendmodule\n",
        )
        .unwrap();
        let deck = directory.join("deck.cir");
        std::fs::write(
            &deck,
            "* reads\n.hdl \"reader.va\"\nv1 x 0 1\nxa x reader\n.end\n",
        )
        .unwrap();
        let netlist = Netlist::parse_file(&deck).unwrap();
        let collector = Arc::new(HdlOutputCollector::new());
        let mut config = rspice_core::SimulationConfig::default();
        config.hdl.output = Some(collector.clone());
        config.hdl.deck_directory = Some(directory);
        let engine = Engine::new(config);
        let (stop, step) = (6.5e-9, 1e-10);
        if let Some(at) = checkpoint {
            let (_, saved) = engine
                .run_tran_checkpointed_with_abort(&netlist, at, step, &NoAbort)
                .unwrap();
            let saved = saved.into_checkpoint().unwrap().to_text();
            let saved = rspice_core::engine::TransientCheckpoint::from_text(&saved).unwrap();
            engine
                .run_tran_resume_with_abort(&netlist, &saved, stop, step, &NoAbort)
                .unwrap();
        } else {
            engine
                .run_tran_with_abort(&netlist, stop, step, &NoAbort)
                .unwrap();
        }
        stdout(&collector.take())
    };
    let whole = lines("reads_whole", None);
    let expected: Vec<String> = (2..=7)
        .map(|line| format!("line {line}\n after line 1\n\n"))
        .collect();
    assert_eq!(whole, expected);
    assert_eq!(lines("reads_resumed", Some(2.5e-9)), whole);
}

/// A file is named by a number and an instance only the run knows, written
/// straight into the `$fopen` or through a variable.
#[test]
fn a_file_is_named_by_a_number_and_by_its_instance() {
    let directory = scratch("numbered");
    read_at_first_step(
        &directory,
        "integer fd, n; string name;",
        "for (n = 1; n <= 3; n = n + 1) begin\n\
         fd = $fopen($sformatf(\"out_%0d.txt\", n), \"w\"); $fdisplay(fd, \"%0d\", n); $fclose(fd); end\n\
         name = {$simparam$str(\"instance\"), \".log\"};\n\
         fd = $fopen(name, \"w\"); $fdisplay(fd, \"log\"); $fclose(fd);",
    );
    let read = |file: &str| std::fs::read_to_string(directory.join(file)).unwrap();
    for n in 1..=3 {
        assert_eq!(read(&format!("out_{n}.txt")), format!("{n}\n"));
    }
    assert_eq!(read("xa.log"), "log\n");
}

/// The analog context has no `$fgetc`, `$ungetc` or `$fread` (LRM 2.4 table
/// 9-2).
#[test]
fn character_and_binary_reads_stay_refused_in_analog_code() {
    let directory = scratch("refused");
    for call in ["$fgetc(fd)", "$ungetc(65, fd)", "$fread(k, fd)"] {
        let (outcome, _) = run(&directory, &format!("rc = {call};"), 1e-9);
        let error = outcome.unwrap_err();
        let name = call.split('(').next().unwrap();
        assert!(error.contains(name), "{call}: {error}");
    }
}

/// A module placed inside another draws what the deck's own instance of that
/// name draws, and a resumed run goes on from there.
#[test]
fn a_module_inside_another_draws_as_if_the_deck_placed_it() {
    let placed = "xp s pack\n.subckt pack s\nxa s draws\nxb s draws\n.ends\n";
    let placed = draws_by_instance("placed", placed, 6e-9, None);
    assert_eq!(placed.len(), 2, "{placed:?}");
    let inside = "xp s pair\n";
    assert_eq!(draws_by_instance("inside", inside, 6e-9, None), placed);
    assert_eq!(
        draws_by_instance("inside_resumed", inside, 6e-9, Some(2.5e-9)),
        placed
    );
}

/// Two levels of modules, and two instances of one module: each reads its own
/// parameters, variables and name, in strings the compiler knows and in those
/// only the run does.
#[test]
fn modules_inside_another_keep_their_strings_apart() {
    let directory = scratch("inside_strings");
    std::fs::write(directory.join("names.txt"), "xt.m.b\nright\n").unwrap();
    std::fs::write(
        directory.join("inside.va"),
        "`include \"disciplines.vams\"\n\
         module leaf(x); inout x; electrical x; parameter string side = \"none\"; parameter integer n = 0;\n\
         string own, line, word, s; integer fd, k;\nanalog begin\n@(initial_step) begin\n\
         own = $simparam$str(\"instance\"); word = \"leaf\"; s = {side, $sformatf(\"%0d\", n)};\n\
         fd = $fopen({s, \".txt\"}, \"w\"); $fdisplay(fd, \"%s %s %s\", own, word, s); $fclose(fd);\n\
         fd = $fopen(\"names.txt\", \"r\"); k = $fscanf(fd, \"%s\", line); k = (line == own);\n\
         k = 2 * k + $fscanf(fd, \"%s\", line) - (line == side); $fclose(fd);\n\
         $display(\"%s %s %0d %0d %0d\", own, s, s == \"left1\", k, s.len());\nend\n\
         I(x) <+ V(x) / 1k;\nend\nendmodule\n\
         module middle(x); inout x; electrical x; string w; integer v;\n\
         leaf #(.side(\"left\"), .n(1)) a(x); leaf #(.side(\"right\"), .n(22)) b(x);\n\
         analog @(initial_step) begin w = \"middle\"; v = $sscanf(\"5 mid\", \"%d %s\", v, w);\n\
         $display(\"%s %s %0d\", $simparam$str(\"instance\"), w, v); end\nendmodule\n\
         module top(x); inout x; electrical x; string t, u; integer v;\nmiddle m(x);\n\
         analog @(initial_step) begin t = \"one\"; u = \"two\"; v = 7; t = {t, u, $sformatf(\"%0d\", v)};\n\
         $display(\"%s\", t); end\nendmodule\n",
    )
    .unwrap();
    let deck = directory.join("deck.cir");
    std::fs::write(
        &deck,
        "* inside\n.hdl \"inside.va\"\nv1 x 0 1\nxt x top\n.end\n",
    )
    .unwrap();
    let netlist = Netlist::parse_file(&deck).unwrap();
    let collector = Arc::new(HdlOutputCollector::new());
    let mut config = rspice_core::SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    config.hdl.deck_directory = Some(directory.clone());
    Engine::new(config).run_dc_op(&netlist).unwrap();
    let mut printed = stdout(&collector.take());
    printed.sort();
    assert_eq!(
        printed,
        [
            "onetwo7\n",
            "xt.m mid 2\n",
            "xt.m.a left1 1 1 5\n",
            "xt.m.b right22 0 2 7\n",
        ]
    );
    let read = |file: &str| std::fs::read_to_string(directory.join(file)).unwrap();
    assert_eq!(read("left1.txt"), "xt.m.a leaf left1\n");
    assert_eq!(read("right22.txt"), "xt.m.b leaf right22\n");
}

/// `%m` prints the full name of the module that makes the call (LRM 2.4
/// section 9.4.4), in every task that formats text.
#[test]
fn the_name_a_format_prints_is_the_calling_modules() {
    let directory = scratch("inside_names");
    let calls = "@(initial_step) begin\n\
         $display(\"display %m\"); $strobe(\"strobe %m\"); $write(\"write %m\\n\"); $monitor(\"monitor %m\");\n\
         $warning(\"warning %m\"); $display(\"%s\", $sformatf(\"sformatf %m %0d\", 3));\n\
         $swrite(s, \"swrite %m\"); $display(\"%s\", s); f = \"variable %m\"; s = $sformatf(f); $display(\"%s\", s);\n\
         k = $sscanf(\"\", \"%m\", s); $display(\"sscanf %s\", s);\n\
         k = $fopen($sformatf(\"%m.txt\"), \"w\"); $fdisplay(k, \"fdisplay %m\"); $fclose(k);\nend\n";
    std::fs::write(
        directory.join("names.va"),
        format!(
            "`include \"disciplines.vams\"\n\
             module leaf(x); inout x; electrical x; string s, f; integer k;\n\
             analog begin {calls} I(x) <+ V(x) / 1k; end\nendmodule\n\
             module middle(x); inout x; electrical x; string s, f; integer k;\nleaf a(x); leaf b(x);\n\
             analog begin {calls} end\nendmodule\n\
             module top(x); inout x; electrical x; string s, f; integer k;\nmiddle m(x);\n\
             analog begin {calls} end\nendmodule\n"
        ),
    )
    .unwrap();
    let deck = directory.join("deck.cir");
    std::fs::write(
        &deck,
        "* names\n.hdl \"names.va\"\nv1 x 0 1\nxt x top\n.end\n",
    )
    .unwrap();
    let netlist = Netlist::parse_file(&deck).unwrap();
    let collector = Arc::new(HdlOutputCollector::new());
    let mut config = rspice_core::SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    config.hdl.deck_directory = Some(directory.clone());
    Engine::new(config).run_dc_op(&netlist).unwrap();
    let mut printed: Vec<String> = collector
        .take()
        .iter()
        .map(|record| record.text.trim_end().to_owned())
        .collect();
    printed.sort();
    let mut expected = Vec::new();
    for name in ["xt", "xt.m", "xt.m.a", "xt.m.b"] {
        expected.extend(
            [
                "display", "fdisplay", "strobe", "write", "monitor", "warning", "swrite",
                "variable", "sscanf",
            ]
            .map(|task| format!("{task} {name}")),
        );
        expected.push(format!("sformatf {name} 3"));
        assert_eq!(
            std::fs::read_to_string(directory.join(format!("{name}.txt"))).unwrap(),
            format!("fdisplay {name}\n")
        );
    }
    expected.sort();
    assert_eq!(printed, expected);
}

/// A run resumed from a checkpoint draws exactly what the run it continues
/// would have: the streams and the internal seeds are in the checkpoint.
#[test]
fn a_resumed_run_draws_what_the_uninterrupted_run_draws() {
    let instances = "xa s draws\nxb s draws\n";
    let whole = draws_by_instance("whole", instances, 6e-9, None);
    let resumed = draws_by_instance("resumed", instances, 6e-9, Some(2.5e-9));
    assert_eq!(resumed, whole);
}

/// A module that opens files and reads one through names and formats held in
/// string parameters and string variables.
const STRING_NAMES: &str = "`include \"disciplines.vams\"\nmodule names(x); inout x; electrical x;\n\
     parameter string out_name = \"out.txt\"; parameter string in_name = \"in.txt\";\n\
     parameter string fmt = \"%d %d %d\"; parameter string other = \"other.txt\";\n\
     parameter integer pick = 1;\n\
     string s, f; integer fd, k, n, a, b, c;\nanalog begin\n@(initial_step) begin\n\
     fd = $fopen(out_name, \"w\"); $fdisplay(fd, \"parameter\"); $fclose(fd);\n\
     s = pick ? \"variable.txt\" : other;\n\
     fd = $fopen(s, \"w\"); $fdisplay(fd, \"variable\"); $fclose(fd);\n\
     f = fmt; k = $fopen(in_name, \"r\"); n = $fscanf(k, f, a, b, c); $fclose(k);\n\
     $display(\"n=%0d a=%0d b=%0d c=%0d\", n, a, b, c);\n\
     k = $fopen(in_name, \"r\"); n = $fscanf(k, fmt, a, b); $fclose(k);\n\
     $display(\"n=%0d a=%0d b=%0d\", n, a, b);\nend\n\
     I(x) <+ V(x) / 1k;\nend\nendmodule\n";

/// LRM 2.4 section 9.5.1: `$fopen`'s file name "is an expression that is a
/// string literal, string data type, or an integral data type containing a
/// character string". A name or a `$fscanf` format comes from a string
/// parameter, fixed when the module is elaborated, or from a string
/// variable, read when the call runs; an instance's override of the
/// parameter names its own file.
#[test]
fn file_names_and_formats_come_from_string_parameters_and_variables() {
    let directory = scratch("names");
    std::fs::write(directory.join("names.va"), STRING_NAMES).unwrap();
    std::fs::write(directory.join("in.txt"), "1 2 3\n").unwrap();
    let deck = directory.join("deck.cir");
    std::fs::write(
        &deck,
        "* string names\n.hdl \"names.va\"\nv1 x 0 1\nxa x names\n\
         xb x names out_name=\"override.txt\" other=\"chosen.txt\" pick=0\n.end\n",
    )
    .unwrap();
    let netlist = Netlist::parse_file(&deck).unwrap();
    let collector = Arc::new(HdlOutputCollector::new());
    let mut config = rspice_core::SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    config.hdl.deck_directory = Some(directory.clone());
    Engine::new(config).run_dc_op(&netlist).unwrap();
    let read = |file: &str| std::fs::read_to_string(directory.join(file)).unwrap();
    assert_eq!(read("out.txt"), "parameter\n");
    assert_eq!(read("variable.txt"), "variable\n");
    // `xb` names its overrides: one through the parameter, the other
    // through the variable the condition assigned it to.
    assert_eq!(read("override.txt"), "parameter\n");
    assert_eq!(read("chosen.txt"), "variable\n");
    assert_eq!(
        stdout(&collector.take()),
        [
            "n=3 a=1 b=2 c=3\n",
            "n=2 a=1 b=2\n",
            "n=3 a=1 b=2 c=3\n",
            "n=2 a=1 b=2\n"
        ]
    );
}

/// A module whose first point of every analysis opens a file descriptor and
/// a multichannel descriptor in write mode and writes a line to each.
const EVERY_ANALYSIS: &str = "`include \"disciplines.vams\"\nmodule log(x); inout x; electrical x;\n\
     integer fd, mcd;\nanalog begin\n\
     @(initial_step) begin fd = $fopen(\"log.txt\", \"w\"); mcd = $fopen(\"channel.txt\");\n\
     $fdisplay(fd, \"analysis\"); $fdisplay(mcd, \"analysis\"); end\n\
     I(x) <+ V(x) / 1k;\nend\nendmodule\n";

/// LRM 2.4 section 9.5.1.1: "If a file is opened in a write mode in the
/// first analysis and reopened in that write mode in following analysis,
/// then content written from the following analyses shall be appended to the
/// content written during the previous analyses." An `.op` and a `.tran`
/// on one engine write both their lines to each file; another engine is
/// another run, whose first analysis empties them.
#[test]
fn a_later_analysis_of_a_run_appends_to_what_an_earlier_one_wrote() {
    let directory = scratch("analyses");
    std::fs::write(directory.join("log.va"), EVERY_ANALYSIS).unwrap();
    let deck = directory.join("deck.cir");
    std::fs::write(
        &deck,
        "* every analysis writes\n.hdl \"log.va\"\nv1 s 0 1\nxa s log\n.end\n",
    )
    .unwrap();
    let netlist = Netlist::parse_file(&deck).unwrap();
    let mut config = rspice_core::SimulationConfig::default();
    config.hdl.deck_directory = Some(directory.clone());
    let read = |file: &str| std::fs::read_to_string(directory.join(file)).unwrap();
    let engine = Engine::new(config.clone());
    engine.run_dc_op(&netlist).unwrap();
    engine
        .run_tran_with_abort(&netlist, 1e-9, 1e-10, &NoAbort)
        .unwrap();
    assert_eq!(read("log.txt"), "analysis\nanalysis\n");
    assert_eq!(read("channel.txt"), "analysis\nanalysis\n");
    Engine::new(config).run_dc_op(&netlist).unwrap();
    assert_eq!(read("log.txt"), "analysis\n");
    assert_eq!(read("channel.txt"), "analysis\n");
}

/// A run is what its front end makes it: engines given one run's record are
/// its analyses, as one engine's are, so the `.op` one solves and the
/// `.tran` another solves write both their lines; an engine given a new
/// record is a new run.
#[test]
fn engines_given_one_run_record_append_as_one_engine_does() {
    let directory = scratch("run_record");
    std::fs::write(directory.join("log.va"), EVERY_ANALYSIS).unwrap();
    let deck = directory.join("deck.cir");
    std::fs::write(
        &deck,
        "* every analysis writes\n.hdl \"log.va\"\nv1 s 0 1\nxa s log\n.end\n",
    )
    .unwrap();
    let netlist = Netlist::parse_file(&deck).unwrap();
    let mut config = rspice_core::SimulationConfig::default();
    config.hdl.deck_directory = Some(directory.clone());
    config.hdl.run_files = Some(Default::default());
    let read = |file: &str| std::fs::read_to_string(directory.join(file)).unwrap();
    Engine::new(config.clone()).run_dc_op(&netlist).unwrap();
    Engine::new(config.clone())
        .run_tran_with_abort(&netlist, 1e-9, 1e-10, &NoAbort)
        .unwrap();
    assert_eq!(read("log.txt"), "analysis\nanalysis\n");
    assert_eq!(read("channel.txt"), "analysis\nanalysis\n");
    config.hdl.run_files = Some(Default::default());
    Engine::new(config).run_dc_op(&netlist).unwrap();
    assert_eq!(read("log.txt"), "analysis\n");
    assert_eq!(read("channel.txt"), "analysis\n");
}

/// A design whose digital half opens a file descriptor and a multichannel
/// descriptor, and whose analog half opens a file descriptor; each half
/// writes through every one of them.
const SHARED_DESCRIPTORS: &str = "`include \"disciplines.vams\"\n`timescale 1ns/1ns\n\
     module share(p, n); inout p, n; electrical p, n;\n\
     reg clk; integer count, fd, mcd, afd;\n\
     initial begin clk = 0; count = 0; fd = $fopen(\"digital_fd.txt\", \"w\");\n\
     mcd = $fopen(\"digital_mcd.txt\"); end\n\
     always #5 clk = ~clk;\n\
     always @(posedge clk) begin count = count + 1;\n\
     $fdisplay(fd, \"digital %0d\", count); $fdisplay(mcd, \"digital %0d\", count);\n\
     if (count > 1) $fdisplay(afd, \"digital %0d\", count); end\n\
     analog begin\n@(initial_step) afd = $fopen(\"analog_fd.txt\", \"w\");\n\
     @(timer(7n, 10n)) begin $fdisplay(fd, \"analog %g\", $abstime * 1e9);\n\
     $fdisplay(mcd, \"analog %g\", $abstime * 1e9); $fdisplay(afd, \"analog %g\", $abstime * 1e9); end\n\
     I(p, n) <+ V(p, n) / 1000000.0;\nend\nendmodule\n";

/// LRM 2.4 section 9.5.1.2: "The file I/O system functions and tasks in both
/// the analog and digital contexts can use file descriptors opened in either
/// context, if the file descriptors are opened for writing or appending."
/// Each file holds both halves' lines in the order the run wrote them.
#[test]
fn the_analog_and_digital_halves_write_through_each_others_descriptors() {
    let directory = scratch("shared");
    std::fs::write(directory.join("share.va"), SHARED_DESCRIPTORS).unwrap();
    let deck = directory.join("deck.cir");
    std::fs::write(
        &deck,
        "* shared descriptors\nx1 p 0 share\nrp p 0 1meg\n.va \"share.va\" share\n.end\n",
    )
    .unwrap();
    let netlist = Netlist::parse_file(&deck).unwrap();
    let collector = Arc::new(HdlOutputCollector::new());
    let mut config = rspice_core::SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    config.hdl.deck_directory = Some(directory.clone());
    Engine::new(config)
        .run_tran_with_abort(&netlist, 40e-9, 1e-9, &NoAbort)
        .unwrap();
    let records = collector.take();
    assert!(
        records
            .iter()
            .all(|record| !matches!(record.stream, HdlStream::Diagnostic { .. })),
        "{records:?}"
    );
    let read = |file: &str| std::fs::read_to_string(directory.join(file)).unwrap();
    let both =
        "digital 1\nanalog 7\ndigital 2\nanalog 17\ndigital 3\nanalog 27\ndigital 4\nanalog 37\n";
    assert_eq!(read("digital_fd.txt"), both);
    assert_eq!(read("digital_mcd.txt"), both);
    assert_eq!(
        read("analog_fd.txt"),
        both.strip_prefix("digital 1\n").unwrap()
    );
}

// A header-defined local tolerance causes real truncation retries. Every
// accepted point must consume exactly one input token and publish one record
// even across a serialized resume with both descriptors still open.
#[test]
fn nested_model_headers_and_file_effects_follow_accepted_integration_steps() {
    use rspice_core::engine::{SimulationConfig, TransientCheckpoint};
    use rspice_core::numerics::integration::IntegrationMethod;
    let directory = scratch("integration_journal");
    let headers = directory.join("model");
    std::fs::create_dir_all(&headers).unwrap();
    let input: String = (1..=2048).map(|line| format!("{line}\n")).collect();
    std::fs::write(directory.join("samples.txt"), input).unwrap();
    std::fs::write(
        headers.join("limits.vams"),
        r#"
`include "factor.vams"
`define TOL(x) ((x)*`FACTOR)
"#,
    )
    .unwrap();
    std::fs::write(
        directory.join("reader.va"),
        r#"
`include "disciplines.vams"
`include "model/limits.vams"
module reader(p);
    inout p; electrical p;
    parameter real requested=1 from (0:inf);
    aliasparam accuracy=requested;
    integer input_fd,output_fd,count,rc;
    analog begin
        @(initial_step) begin
            input_fd=$fopen("samples.txt","r");
            output_fd=$fopen("accepted.txt","w");
        end
        rc=$fscanf(input_fd,"%d",count);
        $fdisplay(output_fd,"%0d %.17g",count,$abstime);
        $strobe("%0d %.17g",count,$abstime);
        I(p)<+ -idt($abstime,0,0,`TOL(requested));
    end
endmodule
"#,
    )
    .unwrap();
    let deck = directory.join("deck.cir");
    std::fs::write(
        &deck,
        "* nested control\n.hdl \"reader.va\"\nR1 p 0 1\nXa p reader accuracy=0.01\n.end\n",
    )
    .unwrap();
    let run = |factor: &str| {
        std::fs::write(
            headers.join("factor.vams"),
            format!("`define FACTOR {factor}\n"),
        )
        .unwrap();
        let netlist = Netlist::parse_file(&deck).unwrap();
        let collector = Arc::new(HdlOutputCollector::new());
        let mut config = SimulationConfig {
            integration_method: IntegrationMethod::BackwardEuler,
            transient_initial_timestep: Some(0.125),
            transient_lte_reltol: Some(0.05),
            transient_lte_abstol: Some(10.),
            transient_trtol: Some(1e6),
            ..Default::default()
        };
        config.hdl.output = Some(collector.clone());
        config.hdl.deck_directory = Some(directory.clone());
        let engine = Engine::new(config);
        let (before, saved) = engine
            .run_tran_checkpointed_with_abort(&netlist, 0.5, 0.125, &NoAbort)
            .unwrap();
        let rejects = engine.convergence_quality().lte_rejections;
        let state =
            TransientCheckpoint::from_text(&saved.into_checkpoint().unwrap().to_text()).unwrap();
        let (after, _) = engine
            .run_tran_resume_with_abort(&netlist, &state, 1., 0.125, &NoAbort)
            .unwrap();
        assert!(rejects > 0, "provoke an actual rejected integration trial");
        assert_eq!(before.time.last(), after.time.first());
        let times: Vec<_> = before
            .time
            .iter()
            .chain(after.time.iter().skip(1))
            .copied()
            .collect();
        let file = std::fs::read_to_string(directory.join("accepted.txt")).unwrap();
        let console = stdout(&collector.take()).concat();
        assert_eq!(file.lines().count(), times.len());
        assert_eq!(
            file.lines().collect::<Vec<_>>(),
            console.lines().collect::<Vec<_>>()
        );
        for (i, (line, time)) in file.lines().zip(&times).enumerate() {
            let (count, stamp) = line.split_once(' ').unwrap();
            assert_eq!(count.parse::<usize>().unwrap(), i + 1, "read at {time}");
            assert_eq!(stamp.parse::<f64>().unwrap(), *time, "write {i}");
        }
        times.len()
    };
    let coarse = run("1.0");
    let fine = run("0.25");
    assert!(
        fine > 3 * coarse,
        "nested header change left {coarse} -> {fine} accepted points"
    );
}
