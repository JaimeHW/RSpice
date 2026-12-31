//! Analog occurrences wake digital processes in the unified circuit transaction.
use rspice_core::engine::TransientResult;
use rspice_core::{Engine, Netlist};
#[derive(Default)]
struct AcceptedEvents(
    std::sync::Mutex<Vec<(String, rspice_core::abort_signal::TransientEventChange)>>,
);
impl rspice_core::abort_signal::AbortSignal for AcceptedEvents {
    fn is_aborted(&self) -> bool {
        false
    }
    fn observe_transient_sample(&self, sample: rspice_core::abort_signal::TransientSample<'_>) {
        let changes = sample
            .event_changes
            .expect("engine provides accepted event history");
        let mut events = self.0.lock().unwrap();
        for &change in changes {
            assert!(change.time <= sample.time);
            events.push((sample.node_names[change.node - 1].clone(), change));
        }
    }
}
struct Source(std::path::PathBuf);
impl Source {
    fn new(text: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "rspice-analog-events-{}-{}.va",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::write(&path, text).unwrap();
        Self(path)
    }
    fn path(&self) -> String {
        self.0.to_string_lossy().replace('\\', "/")
    }
}
impl Drop for Source {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn voltage(result: &TransientResult, name: &str, time: f64) -> f64 {
    let node = result
        .node_names
        .iter()
        .position(|n| n.eq_ignore_ascii_case(name))
        .unwrap();
    let sample = result.time.iter().position(|t| *t >= time).unwrap();
    result
        .try_voltage_waveform(node + 1)
        .expect("node index in range")[sample]
}

/// Drive the same divider through the public trial protocol. Explicitly
/// reject each converged endpoint in the second run and resume from every
/// accepted state, including the points immediately before and on the edge.
fn retry_divider(label: &str, text: &str, initial: f64, expected: f64) {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    use rspice_veriloga::vm::IntegrationCoefficients;
    let mut reference = None;
    for retry in [false, true] {
        let mut host = MixedSignalHost::compile(
            text,
            Some("sample"),
            "sample",
            &[1],
            SchedulerLimits::default(),
        )
        .unwrap();
        let mut accepted = Vec::new();
        let mut previous = 0.0;
        let mut voltage = 0.0;
        for time in [0.0, 1e-9, 1.25e-9, 2e-9] {
            let dt = time - previous;
            let integration = if dt == 0.0 {
                IntegrationCoefficients::inactive()
            } else {
                IntegrationCoefficients::backward_euler(dt).unwrap()
            };
            for reject in [true, false] {
                if reject && !retry {
                    continue;
                }
                host.begin_trial(time, dt, integration, time == 0.0, false)
                    .unwrap();
                let mut candidate = voltage;
                for _ in 0..3 {
                    while host.settle_analog_bridges(&[candidate]).unwrap() {}
                    let mut slope = 0.001;
                    let mut rhs = 0.0;
                    host.stamp(
                        &[candidate],
                        |_, _, value| slope += value,
                        |_, value| rhs += value,
                    )
                    .unwrap();
                    candidate = rhs / slope;
                }
                let bound = host.analog_device().try_transient_bound_step().unwrap();
                let edge = host.candidate_discontinuity();
                if reject {
                    host.reject_trial().unwrap();
                    host.visit_accepted_analog_tasks(&mut |_| panic!("{label}: rejected callback"))
                        .unwrap();
                    continue;
                }
                host.accept_trial().unwrap();
                let mut calls = Vec::new();
                host.visit_accepted_analog_tasks(&mut |event| {
                    calls.push(format!("{:?}", event.call))
                })
                .unwrap();
                let timer = host.analog_device().try_transient_event_time().unwrap();
                let state = host.analog_device().checkpoint_state().unwrap().to_words();
                accepted.push((
                    candidate,
                    bound,
                    edge,
                    timer,
                    calls,
                    state,
                    host.read_digital("data").ok(),
                ));
                if retry {
                    let image = host.checkpoint().unwrap();
                    host.restore(&image).unwrap();
                }
                voltage = candidate;
            }
            if time == 0.0 {
                assert!(
                    (voltage - initial).abs() < 1e-7,
                    "{label} initial {voltage}"
                );
            }
            previous = time;
        }
        assert!((voltage - expected).abs() < 1e-7, "{label} final {voltage}");
        if let Some(original) = &reference {
            assert_eq!(
                &accepted, original,
                "{label}: retry changed accepted history"
            );
        } else {
            reference = Some(accepted);
        }
    }
}

fn event_divider(label: &str, text: &str, initial: f64, expected: f64) {
    retry_divider(label, text, initial, expected);
    let source = Source::new(text);
    let deck = Netlist::parse(&format!(
        "* {label}\nX1 p sample\nRp p 0 1k\n.va \"{}\" sample module=sample\n.end\n",
        source.path()
    ))
    .unwrap();
    use rspice_core::engine::{
        TransientCheckpoint, TransientCheckpointEncoding, TransientStartupMode,
    };
    let engine = Engine::default();
    let result = engine.run_tran(&deck, 2e-9, 25e-12).unwrap();
    let end = *result.time.last().unwrap();
    let edge = result.time.partition_point(|time| *time < 1e-9 - 1e-20);
    let points = [result.time[edge - 1], result.time[edge]];
    let (full, snapshots) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &deck,
            2e-9,
            25e-12,
            TransientStartupMode::OperatingPoint,
            &points,
            &rspice_core::NoAbort,
        )
        .unwrap();
    assert_eq!(full.time, result.time, "{label} changed checkpoint axis");
    assert_eq!(
        full.voltages, result.voltages,
        "{label} changed checkpoint voltage"
    );
    assert_eq!(snapshots.len(), 2);
    for (entry, index) in snapshots.iter().zip([edge - 1, edge]) {
        let bytes = entry
            .checkpoint
            .to_bytes(TransientCheckpointEncoding::Unpacked)
            .unwrap();
        let restored = TransientCheckpoint::from_bytes(&bytes).unwrap();
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&deck, &restored, 2e-9, 25e-12, &rspice_core::NoAbort)
            .unwrap();
        assert_eq!(resumed.time, full.time[index..], "{label} after restart");
        for (wave, original) in resumed.voltages.iter().zip(&full.voltages) {
            assert_eq!(wave, &original[index..], "{label} after restart");
        }
    }
    assert!((end - 2e-9).abs() < 1e-17);
    for (time, want) in [(0.0, initial), (end, expected)] {
        let actual = voltage(&result, "p", time);
        assert!(
            (actual - want).abs() < 1e-7,
            "{label} at {time} s gave {actual} V, expected {want}"
        );
    }
}

#[path = "../common/allocations.rs"]
#[allow(dead_code)]
mod allocations;

/// Whole-engine counterpart to the watcher microbenchmark. The two
/// models differ only in whether the private clock toggles. Measure
/// warm builds plus the accepted trajectory and check every output.
#[test]
#[ignore = "manual AMS event throughput experiment"]
fn sparse_watcher_throughput() {
    use std::fmt::Write;
    use std::time::Instant;
    let model = r#"`timescale 1ns/1ps
module clocked(p);
    inout p; electrical p;
    reg clk,d; real held=0;
    initial begin clk=0; d=0; repeat(20) #1 clk=~clk; end
    analog begin
        @(posedge clk) held=held+1.0+d;
        I(p)<+(V(p)-held)/1000;
    end
endmodule"#;
    let clocked = Source::new(model);
    let resting = Source::new(
        &model
            .replace("clocked", "resting")
            .replace("repeat(20) #1 clk=~clk;", ""),
    );
    for active in [0, 1, 16, 64] {
        let mut text = format!(
            "* watcher throughput\n.va \"{}\" clocked module=clocked\n.va \"{}\" resting module=resting\n",
            clocked.path(),
            resting.path()
        );
        for i in 0..64 {
            let kind = if i < active { "clocked" } else { "resting" };
            writeln!(&mut text, "X{i} p{i} {kind}\nR{i} p{i} 0 1k").unwrap();
        }
        text.push_str(".end\n");
        let deck = Netlist::parse(&text).unwrap();
        let engine = Engine::default();
        let mut reference = None;
        for run in 0..4 {
            let start = Instant::now();
            let (result, stats) =
                allocations::measured_stats(|| engine.run_tran(&deck, 21e-9, 0.5e-9).unwrap());
            let seconds = start.elapsed().as_secs_f64();
            let end = *result.time.last().unwrap();
            assert!((end - 21e-9).abs() < 1e-16);
            let steps = result.time.len();
            let mut waveform = Vec::new();
            for i in 0..64 {
                let node = format!("p{i}");
                let want = if i < active { 5.0 } else { 0.0 };
                assert!((voltage(&result, &node, end) - want).abs() < 1e-6);
                let slot = result
                    .node_names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case(&node))
                    .unwrap()
                    + 1;
                waveform.extend(
                    result
                        .try_voltage_waveform(slot)
                        .unwrap()
                        .iter()
                        .map(|v| v.to_bits()),
                );
            }
            if run == 0 {
                reference = Some((result.time, waveform));
            } else {
                assert_eq!(reference.as_ref().unwrap(), &(result.time, waveform));
                println!(
                    "active={active} run={run} steps={steps} seconds={seconds:.6} steps/s={:.2} allocations={} bytes={}",
                    steps as f64 / seconds,
                    stats.calls,
                    stats.bytes
                );
            }
        }
    }
}

#[test]
fn explicit_returns_chain_and_settle_across_multiple_instances() {
    let text = include_str!("fixtures/two.va")
        .replace("clk2<=1;", "")
        .replace("data=data*10+q;", "data=data*10+q; clk2=1;");
    let source = Source::new(&text);
    let deck = Netlist::parse(&format!(
        "* chained\nX1 p sample\nX2 r sample\nRp p 0 1k\nRr r 0 1k\n.va \"{}\" sample module=sample\n.end\n",source.path()
    )).unwrap();
    let result = Engine::default().run_tran(&deck, 2e-9, 25e-12).unwrap();
    for node in ["p", "r"] {
        // Both assignments wake a subscribed process before d<=1.
        let actual = voltage(&result, node, 1.7e-9);
        assert!((actual - 5.5).abs() < 1e-7, "{node} = {actual}");
    }
}

#[test]
fn active_assignments_agree_with_subscribers_before_coincident_timers() {
    let text = r#"`timescale 1ns/1ps
module sample(p);
    inout p; electrical p;
    reg clk;
    real q=0, prior=0;
    integer data=0;
    initial begin clk=0; #1 clk<=1; end
    always @(q) begin data=q; $display("D=%g",q); end
    analog begin
        @(timer(1n)) prior=5.0;
        @(posedge clk) begin q=1.0+prior; $display("A=%g",q); end
        I(p)<+(V(p)-(q-data))/1000.0;
    end
endmodule"#;
    let guarded = text.replace("clk) begin", "clk) if (prior==0) begin");
    let wrapped = format!(
        "{}\nmodule sample(p); inout p; electrical p; child inst(p); endmodule",
        text.replace("module sample", "module child")
    );
    for (label, source, trace) in [
        ("coincident", text.to_owned(), "D=1|A=1"),
        ("guard", guarded.clone(), "D=1|A=1"),
        (
            "guard-earlier",
            guarded.replace("timer(1n)", "timer(0.9n)"),
            "",
        ),
        (
            "guard-later",
            guarded.replace("timer(1n)", "timer(1.1n)"),
            "D=1|A=1",
        ),
        ("hierarchy", wrapped, "D=1|A=1"),
        (
            "silent",
            text.replace(" $display(\"D=%g\",q);", "")
                .replace(" $display(\"A=%g\",q);", ""),
            "",
        ),
        (
            "reverse",
            text.replace("@(timer(1n)) prior=5.0;", "")
                .replace("I(p)<+", "@(timer(1n)) prior=5.0; I(p)<+"),
            "D=1|A=1",
        ),
    ] {
        event_divider(label, &source, 0.0, 0.0);
        assert_eq!(divider_trace(&source).1, trace, "{label}");
    }
}

fn divider_trace(text: &str) -> (f64, String) {
    use rspice_core::config::{HdlOutputCollector, HdlStream};
    let source = Source::new(text);
    let deck = Netlist::parse(&format!(
        "* event trace\nX1 p sample\nRp p 0 1k\n.va \"{}\" sample module=sample\n.end\n",
        source.path()
    ))
    .unwrap();
    let collector = std::sync::Arc::new(HdlOutputCollector::new());
    let mut config = rspice_core::SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    let result = Engine::new(config).run_tran(&deck, 2e-9, 25e-12).unwrap();
    let messages = collector
        .take()
        .into_iter()
        .filter(|r| r.stream == HdlStream::Stdout)
        .map(|r| r.text.trim().to_owned())
        .collect::<Vec<_>>();
    (voltage(&result, "p", 1.9e-9), messages.join("|"))
}

#[test]
fn coincident_analog_terms_wake_a_digital_wait_once_per_solve() {
    let text = r#"`timescale 1ns/1ps
module sample(p);
    inout p; electrical p;
    reg clk=0;
    integer data=0;
    initial #1.25 clk=1;
    always @(timer(1n), posedge clk or timer(1n,5n)) data=data+1;
    analog I(p)<+(V(p)-data)/1000.0;
endmodule"#;
    // The two timers coincide, then the intervening digital term fires later.
    event_divider("timer union", text, 0.0, 1.0);
    let crossing = text.replace(
        "timer(1n), posedge clk or timer(1n,5n)",
        "above($abstime*1e9-0.9) or cross($abstime*1e9-0.9,+1)",
    );
    // Let the engine refine the crossing between the fixed trial points.
    assert!((divider_trace(&crossing).0 - 0.5).abs() < 1e-7);
}

#[test]
fn rearmed_waits_do_not_consume_another_copy_of_the_same_analog_event() {
    let text = r#"`timescale 1ns/1ps
module sample(p);
    inout p; electrical p;
    integer data=0, writes=0;
    real q=0;
    initial begin
        @(timer(1n)) data=1;
        @(timer(1n) or timer(1.25n)) data=2;
        @(timer(1.25n)) data=3;
    end
    always @(q) writes=writes+1;
    analog begin
        @(timer(1n)) begin q=1; q=2; end
        I(p)<+(V(p)-(10*writes+data))/1000.0;
    end
endmodule"#;
    // Each authored assignment wakes its subscriber. The successive waits
    // see the two distinct timer instants and stay blocked at the third wait.
    event_divider("rearmed timer", text, 0.0, 11.0);
}

#[test]
fn combined_timer_and_edge_fire_once_regardless_of_unrelated_active_rounds() {
    let text = r#"`timescale 1ns/1ps
module sample(p);
    inout p; electrical p;
    reg a,b,d;
    real q=0, unused=0;
    integer data=0;
    initial begin a=0; b=0; d=0; #1 a=1; d<=1; b<=1; end
    analog @(posedge a) unused=5;
    always @(q) begin data=data+1; $display("D=%g",q); end
    analog begin
        @(posedge b or timer(1n)) begin q=q+1.0; $display("A=%g",q); end
        I(p)<+(V(p)-q)/1000.0;
    end
endmodule"#;
    for (label, source, expected, trace) in [
        ("combined", text.to_owned(), 0.5, "D=1|A=1"),
        (
            "single",
            text.replace("analog @(posedge a) unused=5;", ""),
            0.5,
            "D=1|A=1",
        ),
        (
            "reverse",
            text.replace("posedge b or timer(1n)", "timer(1n) or posedge b"),
            0.5,
            "D=1|A=1",
        ),
        (
            "sample",
            text.replace("q=q+1.0", "q=q+1.0+d"),
            1.0,
            "D=2|A=2",
        ),
        (
            "two-edges",
            text.replace("timer(1n)", "posedge a"),
            1.0,
            "D=1|D=2|A=1|A=2",
        ),
        (
            "separate",
            text.replace("b<=1;", "#0.25 b<=1;"),
            1.0,
            "D=1|A=1|D=2|A=2",
        ),
    ] {
        event_divider(label, &source, 0.0, expected);
        assert_eq!(divider_trace(&source).1, trace, "{label}");
    }
}

#[test]
fn unrelated_rounds_preserve_ordinary_memory_tasks_and_random_stream() {
    let text = r#"`timescale 1ns/1ps
module sample(p);
    inout p; electrical p;
    reg a,b;
    real mem=0, q=0, unused=0;
    integer seed=77;
    initial begin a=0; b=0; #1 a=1; b<=1; end
    analog @(posedge a) unused=5;
    analog begin
        if ($abstime==1n) begin
            mem=mem+1.0;
            $display("mem=%g",mem);
        end
        @(posedge b) q=1.0;
        I(p)<+(V(p)-mem)/1000.0;
    end
endmodule"#;
    let single = text.replace("analog @(posedge a) unused=5;", "");
    let initial = text.replace("analog begin", "analog begin @(initial_step) mem=0.0;");
    for (label, source) in [
        ("one", single.as_str()),
        ("two", text),
        ("initial", initial.as_str()),
    ] {
        let (value, trace) = divider_trace(source);
        assert!((value - 0.5).abs() < 1e-7, "{label} = {value}");
        assert_eq!(trace, "mem=1");
        event_divider(label, source, 0.0, 0.5);
    }
    let shared = text.replace("unused=5;", "mem=5;");
    event_divider("ordinary write after event", &shared, 0.0, 3.0);
    assert_eq!(divider_trace(&shared).1, "mem=6");
    let hierarchy = format!(
        "{}\nmodule sample(p); inout p; electrical p; child inst(p); \
         analog if ($abstime==1n) $display(\"parent\"); endmodule",
        text.replace("module sample", "module child")
            .replace("$display(\"mem=%g\",mem);", "")
    );
    assert_eq!(divider_trace(&hierarchy).1, "parent");
    let draw = |source: &str| source.replace("mem+1.0", "$rdist_uniform(seed,0.0,1.0)");
    let reference = divider_trace(&draw(&single));
    assert!(reference.0 > 0.0 && reference.0 < 0.5);
    assert_eq!(divider_trace(&draw(text)), reference);
    event_divider("seed", &draw(text), 0.0, reference.0);
    let twice = text.replace("if ($abstime==1n)", "@(posedge a or posedge b)");
    assert_eq!(divider_trace(&twice).1, "mem=1|mem=2");
    event_divider("two genuine events", &twice, 0.0, 1.0);
}

#[test]
fn callback_counts_and_visible_values_follow_the_active_round() {
    let text = r#"`timescale 1ns/1ps
module sample(p);
    inout p; electrical p;
    reg clk,d;
    real q=0, alias_value=0;
    integer data=0;
    initial begin clk=0; d=0; #1 clk=1; d=1; end
    always @(q) begin data=data*10+q; $display("D=%g",q); end
    analog begin
        @(posedge clk) begin q=1.0; q=2.0; end
        I(p)<+(V(p)-data)/1000.0;
    end
endmodule"#;
    // Each assignment wakes a waiter. A waiter running after one analog
    // activation sees its final value. A later timer gives it a separate
    // activation, with the first value still visible on its first wake.
    let pair = "@(posedge clk) begin q=1.0; q=2.0; end";
    for trigger in ["posedge clk", "timer(1n)"] {
        let source = text.replace("posedge clk", trigger);
        assert_eq!(divider_trace(&source).1, "D=2|D=2");
        let repeated = source.replace("q=1.0; q=2.0;", "repeat(3) q=q+1.0;");
        assert_eq!(divider_trace(&repeated).1, "D=3|D=3|D=3");
        let separate = text.replace(pair, &format!("@({trigger}) q=1.0; @(timer(1.1n)) q=2.0;"));
        assert_eq!(divider_trace(&separate).1, "D=1|D=2");
    }
    // Outside the event a discrete alias samples the interval's left
    // limit. Inside the event both blocking assignments have settled.
    let outside = text.replace(pair, "alias_value=d; @(posedge clk) q=1+alias_value;");
    let inside = text.replace(
        pair,
        "@(posedge clk) begin alias_value=d; q=1+alias_value; end",
    );
    assert_eq!(divider_trace(&outside).1, "D=1");
    assert_eq!(divider_trace(&inside).1, "D=2");
}

#[test]
fn a_crossing_refined_after_the_clock_is_a_second_occurrence() {
    let text = r#"`timescale 1ns/1ps
module sample(p);
    inout p; electrical p;
    reg clk;
    real q=0;
    initial begin clk=0; #1 clk=1; end
    analog begin
        @(posedge clk or cross($abstime*1e9-1.0,+1)) begin
            q=q+1.0;
            $display("after=%g",$abstime>1n);
        end
        I(p)<+(V(p)-q)/1000.0;
    end
endmodule"#;
    // Exactly zero at the clock is not positive. The accepted point on
    // the other side of the root really is later, even inside one HDL tick.
    let (value, trace) = divider_trace(text);
    assert_eq!(trace, "after=0|after=1");
    assert!((value - 1.0).abs() < 1e-7);
    let coincident = text.replace("cross($abstime*1e9-1.0,+1)", "timer(1n)");
    assert_eq!(divider_trace(&coincident).1, "after=0");
}

#[test]
fn same_time_feedback_extends_a_trial_without_republishing_its_prefix() {
    let text = r#"`timescale 1ns/1ps
module sample(p);
    inout p; electrical p;
    reg clk;
    real q=0;
    integer data=0;
    initial begin clk=0; #1 clk=1; end
    always @(q) begin
        data=data+1;
        if (data<16) clk=~clk;
        $display("D=%g",q);
    end
    analog begin
        @(clk) if ($abstime>0.0) begin
            q=q+1.0;
            $display("A=%g",q);
            $bound_step(0.5n/q);
        end
        I(p)<+(V(p)-q)/1000.0;
    end
endmodule"#;
    let trace = ["D", "A"]
        .into_iter()
        .flat_map(|tag| (1..=16).map(move |i| format!("{tag}={i}")))
        .collect::<Vec<_>>()
        .join("|");
    assert_eq!(divider_trace(text).1, trace);
    event_divider("feedback", text, 0.0, 8.0);
}

#[test]
fn explicit_returns_do_not_override_independent_timer_or_crossing_reads() {
    let timer = include_str!("fixtures/timer.va");
    let edge = "analog @(posedge clk) q=5.0;";
    let shared = timer
        .replace("q=5.0;", "q=1.0+d;")
        .replace("V(p)-level", "V(p)-level-10.0*q");
    for (label, text, expected) in [
        ("timer-no-edge", timer.replace(edge, ""), 1.0),
        ("timer-early-edge", timer.to_owned(), 1.0),
        (
            "timer-late-edge",
            timer.replace("@(posedge clk)", "@(posedge d)"),
            1.0,
        ),
        ("timer-blocking", timer.replace("d<=1;", "d=1;"), 1.0),
        (
            "timer-after",
            timer
                .replace(edge, "")
                .replace("endmodule", &format!("{edge}\nendmodule")),
            1.0,
        ),
        ("timer-shared", shared.clone(), 6.0),
        (
            "cross-shared",
            shared.replace("timer(1n)", "cross($abstime*1e9-1.0,+1)"),
            6.0,
        ),
        (
            "timer-combined",
            shared.replace("posedge clk", "posedge clk or timer(1n)"),
            6.0,
        ),
        ("second-edge", shared.replace("timer(1n)", "posedge d"), 6.0),
    ] {
        event_divider(label, &text, 0.0, expected);
    }
}

#[test]
fn explicit_returns_capture_startup_inputs_once_at_zero_time() {
    let startup = include_str!("fixtures/startup.va");
    for (label, text, initial, expected) in [
        ("startup-edge", startup.to_owned(), 0.5, 0.5),
        ("startup-held", startup.replace("d<=1;", ""), 0.5, 0.5),
        (
            "startup-blocking",
            startup.replace("d<=1;", "d=1;"),
            1.0,
            1.0,
        ),
        ("startup-shifted", startup.replace("#0 ", "#1 "), 0.0, 0.5),
        (
            "startup-two",
            include_str!("fixtures/two.va").replace("#1 ", "#0 "),
            6.0,
            6.0,
        ),
    ] {
        event_divider(label, &text, initial, expected);
    }
}

#[test]
fn explicit_returns_wake_subscribers_before_inactive_and_nba() {
    let feedback = include_str!("fixtures/feedback.va");
    let two = include_str!("fixtures/two.va");
    for (label, text, expected) in [
        ("feedback-active", feedback.to_owned(), 0.5),
        ("feedback-held", feedback.replace("d<=1;", ""), 0.5),
        ("feedback-blocking", feedback.replace("d<=1;", "d=1;"), 1.0),
        (
            "feedback-delayed",
            feedback.replace("d<=1;", "#0.25 d<=1;"),
            0.5,
        ),
        (
            "feedback-inactive",
            feedback.replace("d<=1;", "#0 d=1;"),
            0.5,
        ),
        ("two-rounds", two.to_owned(), 6.0),
        ("two-separated", two.replace("d<=1;", "#0.25 d<=1;"), 6.0),
    ] {
        event_divider(label, &text, 0.0, expected);
    }
}

#[test]
fn absdelta_observers_preserve_active_returns_before_inactive_and_nba() {
    // Run the same divider through the interpolated timeline. A constant
    // observer has no electrical or logical connection to either clock.
    let observe = "integer unused; always @(absdelta(0.0,30,1p,1u)) unused=1;";
    for (label, text, expected) in [
        ("feedback", include_str!("fixtures/feedback.va"), 0.5),
        ("two rounds", include_str!("fixtures/two.va"), 6.0),
    ] {
        let reference = divider_trace(text).1;
        for variant in [text.to_owned(), text.replace("d<=1;", "#0 d=1;")] {
            // In the two-clock case #0 separates d from the first edge just
            // like the NBA did, then clk2 rises after d has been set.
            let observed = variant.replace("endmodule", &format!("{observe}\nendmodule"));
            event_divider(label, &observed, 0.0, expected);
            assert_eq!(divider_trace(&observed).1, reference, "{label}");
        }

        // An observer in an unrelated instance selects the same timeline
        // for the circuit. Only its own constant source drives that instance.
        let source = Source::new(&format!(
            "{text}\nmodule other(a); inout a; electrical a;\n{}\nanalog I(a)<+V(a)/1000; endmodule",
            observe.replace("0.0,30", "V(a),30"),
        ));
        let deck = Netlist::parse(&format!(
            "* independent observer\nX1 p sample\nRp p 0 1k\nX2 a other\nV1 a 0 1\n\
             .va \"{0}\" sample module=sample\n.va \"{0}\" other module=other\n.end\n",
            source.path()
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, 2e-9, 25e-12).unwrap();
        let actual = voltage(&result, "p", 1.7e-9);
        assert!((actual - expected).abs() < 1e-7, "{label} = {actual}");
    }
}

#[test]
fn an_interior_absdelta_edge_lands_before_promoting_the_trial_to_inactive() {
    // If the interior trial promotes #0 without the subscriber, the
    // while loop produces a spurious oscillation before the retry.
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module sample(a,p);
 input a; electrical a;
 inout p; electrical p;
 reg clk=0, d=0;
 integer data=0;
 real q;
 always @(absdelta(V(a),0.437,1p,1u)) if (!clk && V(a)>0.1) begin
   clk=1;
   d<=1;
   #0 while (data==0) #0 d=0;
 end
 always @(q) data=data+1+d;
 analog begin
   @(posedge clk) q=1.0+d;
   I(p)<+(V(p)-data)/1000;
 end
endmodule
"#,
    );
    let deck = Netlist::parse(&format!(
        "* interior edge with a subscriber\nV1 a 0 PWL(0 0 1n 1)\nX1 a p sample\n\
         Rp p 0 1k\n.va \"{}\" sample\n.end\n",
        source.path()
    ))
    .unwrap();
    let result = Engine::default().run_tran(&deck, 1.1e-9, 170e-12).unwrap();
    assert!(result.time.iter().any(|t| (t - 437e-12).abs() < 1e-17));
    let p = voltage(&result, "p", 1.0e-9);
    assert!(
        (p - 0.5).abs() < 1e-7,
        "expected exactly one pre-NBA subscriber, p={p}"
    );
}

#[test]
fn idt_reset_survives_release_in_a_later_region_of_the_same_instant() {
    for release in ["#0 clk=0;", "clk<=0;"] {
        let source = Source::new(&format!(
            r#"`timescale 1ns/1ps
module resetting(p,q);
    inout p,q; electrical p,q;
    reg clk=0;
    initial begin #400 clk=1; {release} end
    integer stage=0;
    real y,held;
    analog begin
        @(posedge clk) stage=1;
        @(negedge clk) if ($abstime>0) stage=2;
        y=idt(stage==0 ? 1e24 : 1e6,0.375,stage==1);
        @(negedge clk) held=y;
        V(p)<+y; V(q)<+held;
    end
endmodule"#
        ));
        let deck = Netlist::parse(&format!(
            "* reset in Active\nX1 p q resetting\n.va \"{}\" resetting module=resetting\n.end\n",
            source.path()
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, 2e-6, 100e-9).unwrap();
        assert!(
            (voltage(&result, "q", 2e-6) - 0.375).abs() < 1e-9,
            "{release}"
        );
        assert!(
            (voltage(&result, "p", 2e-6) - 1.975).abs() < 1e-9,
            "{release}"
        );
    }
}

#[test]
fn an_analog_digital_edge_samples_its_active_region_before_nonblocking_updates() {
    for (updates, expected) in [
        ("clk=1; d<=1;", 0.5),
        ("clk=1; d=1;", 1.0),
        ("clk=1;", 0.5),
        ("clk=1; d<=1; clk<=0;", 0.5),
        ("clk<=1; d<=1;", 1.0),
        // A #0 assignment resumes in Inactive, after this edge's
        // Active-region sample (Verilog-AMS 2023 §8.5.1, §8.5.3.6).
        ("clk=1; #0 d=1;", 0.5),
    ] {
        let source = Source::new(&format!(
            r#"`timescale 1ns/1ps
                module sample(p);
                    inout p; electrical p;
                    reg clk,d; real q;
                    initial begin clk=0; d=0; #1 {updates} end
                    analog begin
                        @(initial_step) q=0.0;
                        @(posedge clk) q=1.0+d;
                        I(p)<+(V(p)-q)/1000;
                    end
                endmodule"#
        ));
        let deck = Netlist::parse(&format!(
            "* event sampling\nX1 p sample\nRp p 0 1k\n.va \"{}\" sample module=sample\n.end\n",
            source.path()
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, 2e-9, 25e-12).unwrap();
        assert!(voltage(&result, "p", 0.6e-9).abs() < 1e-6);
        let actual = voltage(&result, "p", 1.6e-9);
        assert!(
            (actual - expected).abs() < 1e-6,
            "{updates} gave {actual} V"
        );
    }
}

#[test]
fn digital_timer_subscriptions_sample_the_incoming_deadline_and_rearm_on_settlement() {
    let source = Source::new(
        r#"
`timescale 1ps/1fs
module gated(out,tick,stamp);
 output out,tick,stamp; electrical out,tick,stamp;
 integer late=0, future=0, missed=0, at_edge=0;
 real programmed=1n, total=0, last=0;
 reg armed=0;
 initial #452 begin armed=1; programmed=451p; end
 always @(timer(451p,,,armed)) missed=missed+1;
 always @(timer(452p,,,armed)) missed=missed+1;
 always @(timer(452p,,,!armed)) at_edge=at_edge+1;
 always @(timer(programmed)) missed=missed+1;
 always @(timer(451p,400p,,armed)) begin late=late+1; last=$abstime; end
 always @(timer(452.25p,400p,0,armed)) begin future=future+1; total=total+$abstime; end
 analog begin
    V(out)<+late+10*future+100*missed+1000*at_edge;
    V(tick)<+last*1e9;
    V(stamp)<+total*1e9;
 end
endmodule
"#,
    );
    let deck = Netlist::parse(&format!(
        "digital timer gate\nX1 out tick stamp gated\n.va \"{}\" gated module=gated\n.end\n",
        source.path()
    ))
    .unwrap();
    for step in [300e-12, 5e-12, 0.5e-12] {
        let result = Engine::default().run_tran(&deck, 0.9e-9, step).unwrap();
        // Both 451 ps one-shots stay silent. At 452 ps only the previously
        // armed site fires. One late and two future ticks fire, including
        // the one just 250 fs after the digital write.
        for (name, expected) in [
            ("out", 1021.0),
            ("tick", 0.851),
            ("stamp", 0.45225 + 0.85225),
        ] {
            let actual = voltage(&result, name, 0.9e-9);
            assert!(
                (actual - expected).abs() < 1e-12,
                "{name} at {step}: {actual}"
            );
        }
    }
}

#[test]
fn digital_cross_and_above_controls_survive_a_later_disable() {
    // Use one detector per run. An independent request to refine the same
    // root can hide a lost subscription.
    for event in [
        "cross(V(a)-0.451,1,1p,1m,armed)",
        "above(V(a)-0.451,1p,1m,armed)",
        "cross(V(a)-0.451,armed?1:-1,1p,1m)",
    ] {
        let source = Source::new(&format!(
            r#"
`timescale 1ps/1fs
module digital_gate(a,counts,stamp);
 input a; output counts,stamp; electrical a,counts,stamp;
 integer hits=0; real at=0; reg armed=1;
 initial #452 armed=0;
 always @({event}) begin hits=hits+1; at=$abstime; end
 analog begin V(counts)<+hits; V(stamp)<+at*1e9; end
endmodule
"#
        ));
        let deck = Netlist::parse(&format!(
            "digital crossing gate\nV1 a 0 PWL(0 0 1n 1)\nX1 a counts stamp digital_gate\n.va \"{}\" digital_gate module=digital_gate\n.end\n",
            source.path()
        ))
        .unwrap();
        for step in [300e-12, 5e-12, 0.5e-12] {
            let result = Engine::default().run_tran(&deck, 0.9e-9, step).unwrap();
            let count = voltage(&result, "counts", 0.9e-9);
            let stamp = voltage(&result, "stamp", 0.9e-9);
            assert_eq!(count, 1.0, "{event} {step}");
            assert!(
                (0.451 - 1e-15..=0.452 + 1e-15).contains(&stamp),
                "{event} {step}: {stamp}"
            );
        }
    }
}

#[test]
fn analog_cross_and_timer_subscriptions_survive_hierarchy_and_independent_clocks() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module detector(a,p,t);
 input a; electrical a;
 inout p,t; electrical p,t;
 parameter real threshold=0.3573;
 integer crossings=0, ticks=0, future=0, early=0;
 real last=0;
 initial #358 future=1;
 always @(cross(V(a)-threshold,1,0.1p,1u) or cross(V(a)-threshold,-1,0.1p,1u)) begin crossings=crossings+1; last=$abstime; if ($abstime<358p) early=future; end
 always @(timer(210p,330p)) ticks=ticks+1;
 analog begin I(p)<+(V(p)-(crossings+10*ticks))/1000; I(t)<+(V(t)-(last*1e9+10*early))/1000; end
endmodule
module wrapper(a,p,q,tp,tq);
 input a; electrical a;
 inout p,q,tp,tq; electrical p,q,tp,tq;
 detector first(a,p,tp);
 detector #(.threshold(0.65)) second(a,q,tq);
endmodule
"#,
    );
    let deck=Netlist::parse(&format!("* event subscriptions in mixed children\nV1 a 0 pwl(0 0 1n 1 2n 0)\nX1 a p q tp tq wrapper\nRp p 0 1k\nRq q 0 1k\nRtp tp 0 1k\nRtq tq 0 1k\nVaux aux 0 pulse(0 1 0 1p 1p 500p 1n)\nRload aux load 100\nCload load 0 0.5p\n.va \"{}\" wrapper module=wrapper\n.end\n",source.path())).unwrap();
    for step in [70e-12, 23e-12] {
        let engine = Engine::default();
        let result = engine.run_tran(&deck, 1.8e-9, step).unwrap();
        if step == 70e-12 {
            assert!(
                engine.convergence_quality().timestep_reductions > 0,
                "exercise rejected candidates"
            );
        }
        assert!((voltage(&result, "tp", 0.42e-9) - 0.3573 / 2.0).abs() < 2e-4);
        let fallen = voltage(&result, "tp", 1.7e-9);
        assert!((fallen - 1.6427 / 2.0).abs() < 2e-4, "fall stamp={fallen}");
        for (time, p, q) in [
            (0.1e-9, 0.0, 0.0),
            (0.25e-9, 5.0, 5.0),
            (0.42e-9, 5.5, 5.0),
            (0.7e-9, 10.5, 10.5),
            (1.7e-9, 26.0, 26.0),
        ] {
            for (name, expected) in [("p", p), ("q", q)] {
                let actual = voltage(&result, name, time);
                assert!(
                    (actual - expected).abs() < 1e-6,
                    "step={step}, {name}@{time}: {actual} != {expected}"
                );
            }
        }
    }
}

#[test]
fn unchanged_analog_assignments_wake_repeat_controls_and_mixed_event_lists() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module sampled(a,p);
 input a; electrical a;
 inout p; electrical p;
 real sample=0;
 integer seen=0, repeated=0, started=0, combined=0;
 reg clock=0;
 initial #450 clock=1;
 analog @(timer(150p,300p)) sample=V(a);
 always @(sample) seen=seen+1;
 initial begin repeated=repeat(3) @(sample) 1; end
 always @(above(V(a)-0.5)) started=started+1;
 always @(sample or posedge clock) combined=combined+1;
 analog I(p)<+(V(p)-(seen+10*repeated+100*started+1000*combined))/1000;
endmodule
"#,
    );
    let deck=Netlist::parse(&format!("* identical sampled assignments remain events\nV1 a 0 1\nX1 a p sampled\nRp p 0 1k\n.va \"{}\" sampled\n.end\n",source.path())).unwrap();
    let result = Engine::default().run_tran(&deck, 1.1e-9, 70e-12).unwrap();
    // above fires at initialization; three identical assignments at 150,450,
    // 750 ps satisfy the repeat wait. The clock at 450 ps is another event.
    assert!((voltage(&result, "p", 0.1e-9) - 50.0).abs() < 1e-6);
    assert!((voltage(&result, "p", 0.25e-9) - 550.5).abs() < 1e-6);
    let final_value = voltage(&result, "p", 0.85e-9);
    assert!((final_value - 2056.5).abs() < 1e-6, "{final_value}");
}

#[test]
fn standalone_analog_occurrences_roll_back_with_waiting_processes() {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    use rspice_veriloga::vm::IntegrationCoefficients;
    let source = r#"
`timescale 1ps/1ps
module counter(a);
 inout a; electrical a;
 integer count=0;
 always @(timer(100p,100p)) count=count+1;
 analog I(a)<+V(a)/1000;
endmodule
"#;
    let array_source=source.replace("always @(timer(100p,100p)) count=count+1;", "integer data[-1:1]; integer selected=-1; initial #150 selected=0; analog @(timer(100p,100p)) data[selected]=0; always @(data[selected]) count=count+1;");
    for source in [source, array_source.as_str()] {
        let mut host =
            MixedSignalHost::compile(source, None, "counter", &[1], SchedulerLimits::default())
                .unwrap();
        let evaluate = |host: &mut MixedSignalHost, time: f64, step: f64| {
            host.begin_trial(
                time,
                step,
                IntegrationCoefficients::inactive(),
                time == 0.0,
                false,
            )
            .unwrap();
            for _ in 0..8 {
                host.stamp(&[0.0, 0.0], |_, _, _| {}, |_, _| {}).unwrap();
                if !host.settle_analog_bridges(&[0.0, 0.0]).unwrap() {
                    return;
                }
            }
            panic!("analog occurrence did not settle");
        };
        evaluate(&mut host, 0.0, 0.0);
        host.accept_trial().unwrap();
        evaluate(&mut host, 100e-12, 100e-12);
        assert_eq!(host.read_digital("count").unwrap(), format!("{:032b}", 1));
        host.reject_trial().unwrap();
        assert_eq!(host.read_digital("count").unwrap(), format!("{:032b}", 0));
        evaluate(&mut host, 100e-12, 100e-12);
        host.accept_trial().unwrap();
        assert_eq!(host.read_digital("count").unwrap(), format!("{:032b}", 1));
        evaluate(&mut host, 150e-12, 50e-12);
        host.accept_trial().unwrap();
        assert_eq!(host.read_digital("count").unwrap(), format!("{:032b}", 1));
        evaluate(&mut host, 200e-12, 50e-12);
        host.accept_trial().unwrap();
        assert_eq!(host.read_digital("count").unwrap(), format!("{:032b}", 2));
    }
}

/// A rejected Newton trial has no visible calls or clock updates. Replaying
/// it with a different analog input samples the accepted left limit exactly
/// once, even though the timer and both computed clock edges coincide.
#[test]
fn coincident_digital_and_timer_events_replay_transactionally() {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    use rspice_veriloga::vm::IntegrationCoefficients;
    use rspice_veriloga_runtime::AnalogTaskArgument;
    let source = r#"
`timescale 1ns/1ps
module latch(a);
 inout a; electrical a;
 reg [1:0] k=0;
 real held=0, count=0;
 initial #1 k<=3;
 analog begin
   @(posedge k[0] or posedge k[1] or timer(1n)) begin
     count=count+1;
     held=V(a)+k;
     $display("held %g %g",held,count);
   end
   I(a)<+held;
 end
endmodule"#;
    let mut host =
        MixedSignalHost::compile(source, None, "latch", &[1], SchedulerLimits::default()).unwrap();
    let trial = |host: &mut MixedSignalHost, time: f64, step: f64, input: f64, expected: f64| {
        host.begin_trial(
            time,
            step,
            IntegrationCoefficients::inactive(),
            time == 0.,
            false,
        )
        .unwrap();
        for _ in 0..3 {
            let mut rhs = 0.;
            host.stamp(&[input], |_, _, _| {}, |_, value| rhs += value)
                .unwrap();
            assert_eq!(rhs, expected);
            assert!(!host.settle_analog_bridges(&[input]).unwrap());
        }
    };
    trial(&mut host, 0., 0., 0., 0.);
    host.accept_trial().unwrap();
    trial(&mut host, 1e-9, 1e-9, 7., 0.);
    host.reject_trial().unwrap();
    assert_eq!(host.read_digital("k").unwrap(), "00");
    host.visit_accepted_analog_tasks(&mut |_| panic!("rejected task escaped"))
        .unwrap();
    trial(&mut host, 1e-9, 1e-9, 2., 0.);
    host.accept_trial().unwrap();
    assert_eq!(host.read_digital("k").unwrap(), "11");
    let mut calls = Vec::new();
    host.visit_accepted_analog_tasks(&mut |e| calls.push(e.call))
        .unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].time, 1e-9);
    assert!(
        calls[0]
            .arguments
            .ends_with(&[AnalogTaskArgument::Real(5.), AnalogTaskArgument::Real(1.)])
    );
    trial(&mut host, 1.001e-9, 1e-12, 0., -5.);
    host.accept_trial().unwrap();
    host.visit_accepted_analog_tasks(&mut |_| panic!("duplicate event call"))
        .unwrap();
}

/// An edge at the stop time still executes. There is no outgoing step on
/// which to observe it, so check task time and settled data independently.
#[test]
fn stop_time_edge_reports_the_settled_value_but_adds_no_charge() {
    use rspice_core::SimulationConfig;
    use rspice_core::config::{HdlOutputCollector, HdlStream};
    let source = Source::new(
        r#"
`timescale 1ns/1ps
module last(p);
 inout p; electrical p;
 reg k=0;
 reg [3:0] data=0;
 real s=0;
 initial begin #2 k<=1; data<=9; end
 analog begin
   @(posedge k) begin
     s=data;
     $display("sample %g %g",s,$abstime);
   end
   V(p)<+idt(s*1e9,0);
 end
endmodule"#,
    );
    let netlist = Netlist::parse(&format!(
        "* last edge\n.va \"{}\" module=last\nX1 p last\nRp p 0 1k\n.end\n",
        source.path()
    ))
    .unwrap();
    let collector = std::sync::Arc::new(HdlOutputCollector::new());
    let mut config = SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    let result = Engine::new(config)
        .run_tran(&netlist, 2e-9, 0.5e-9)
        .unwrap();
    assert!((result.time.last().unwrap() - 2e-9).abs() < 1e-18);
    assert_eq!(voltage(&result, "p", 2e-9), 0.);
    let records = collector.take();
    let printed: Vec<_> = records
        .iter()
        .filter(|r| r.stream == HdlStream::Stdout)
        .collect();
    assert_eq!(printed.len(), 1, "{records:?}");
    assert!((printed[0].seconds - 2e-9).abs() < 1e-18);
    let parts: Vec<_> = printed[0].text.split_whitespace().collect();
    assert_eq!(parts[..2], ["sample", "9"]);
    assert_eq!(parts[2].parse::<f64>().unwrap(), 2e-9);
}

#[test]
fn authored_threshold_subscription_drives_xspice_at_its_physical_crossing() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module helper(a);
 inout a; electrical a;
 analog I(a)<+V(a)/1e12;
endmodule
connectmodule threshold_adc(a,d);
 input a; electrical a;
 output d; logic d; reg d;
 parameter real threshold=0.65;
 initial d=0;
 always @(above(V(a)-threshold) or above(threshold-V(a))) d=(V(a)>=threshold);
endmodule
connectrules selected;
 connect threshold_adc;
endconnectrules
"#,
    );
    let deck = Netlist::parse(&format!(
        "* authored analog event with independent XSPICE propagation\nV1 din 0 pwl(0 0 1n 1 2n 0)\nA1 din dout buffer\n.model buffer d_buffer(rise_delay=17p fall_delay=17p)\n.va \"{}\" helper module=helper\n.end\n", source.path()
    )).unwrap();
    let result = Engine::default().run_tran(&deck, 1.6e-9, 70e-12).unwrap();
    let trace = &result
        .digital_traces
        .iter()
        .find(|trace| trace.node_name.eq_ignore_ascii_case("dout"))
        .unwrap()
        .points;
    use rspice_core::xspice::DigitalState;
    let rise = trace
        .iter()
        .find(|point| point.value.state == DigitalState::One)
        .unwrap();
    let fall = trace
        .iter()
        .find(|point| point.time > rise.time && point.value.state == DigitalState::Zero)
        .unwrap();
    assert!((rise.time - 667e-12).abs() < 1e-16, "{trace:?}");
    assert!((fall.time - 1367e-12).abs() < 1e-16, "{trace:?}");
}

#[test]
fn event_assigned_values_refresh_continuous_real_and_logic_drivers() {
    // These resistively loaded outputs hold between analog timer events. Read
    // the latest accepted point before the requested time, not a later event.
    let held_voltage = |result: &TransientResult, name: &str, time: f64| {
        let node = result
            .node_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(name))
            .unwrap();
        let sample = result.time.iter().rposition(|t| *t <= time).unwrap();
        result
            .try_voltage_waveform(node + 1)
            .expect("node index in range")[sample]
    };
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module held(a,p,q);
 input a; electrical a;
 inout p,q; electrical p,q;
 parameter real gain=1, start=157.3p;
 real sample=0.25, bias=0.1, unassigned;
 wreal held_value, offset;
 wire high=(sample>0.4);
 assign offset=bias+unassigned;
 assign held_value=gain*sample+offset;
 analog begin
   @(timer(start,200p)) sample=V(a);
   I(p)<+(V(p)-held_value)/1000;
   I(q)<+(V(q)-(high ? 1.0 : 0.0))/1000;
 end
endmodule
module pair(a,p,q,p2,q2);
 input a; electrical a;
 inout p,q,p2,q2; electrical p,q,p2,q2;
 held first(a,p,q);
 held #(.gain(2.0),.start(317.3p)) second(a,p2,q2);
endmodule
"#,
    );
    for (module, pins, extra) in [
        ("held", "a p q", ""),
        ("pair", "a p q p2 q2", "Rp2 p2 0 1k\nRq2 q2 0 1k\n"),
    ] {
        let deck = Netlist::parse(&format!(
            "* event-driven continuous assignments\nV1 a 0 pwl(0 0 1n 1)\nX1 {pins} {module}\nRp p 0 1k\nRq q 0 1k\n{extra}.va \"{}\" {module} module={module}\n.end\n", source.path()
        )).unwrap();
        let result = Engine::default().run_tran(&deck, 0.9e-9, 70e-12).unwrap();
        for (time, p, q) in [
            (0.1e-9, 0.175, 0.0),
            (0.2e-9, 0.2573 / 2.0, 0.0),
            (0.45e-9, 0.4573 / 2.0, 0.0),
            (0.65e-9, 0.6573 / 2.0, 0.5),
        ] {
            for (node, expected) in [("p", p), ("q", q)] {
                let actual = held_voltage(&result, node, time);
                assert!(
                    (actual - expected).abs() < 1e-7,
                    "{module} {node}@{time}: {actual} != {expected}"
                );
            }
        }
        if module == "pair" {
            for (time, expected) in [(0.1e-9, 0.30), (0.4e-9, 0.3673), (0.65e-9, 0.5673)] {
                assert!((held_voltage(&result, "p2", time) - expected).abs() < 1e-7);
            }
        }
    }
}

#[test]
fn event_loop_control_assignments_each_wake_a_waiting_process() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module loop_events(p,q);
 inout p,q; electrical p,q;
 integer k=0, seen=0, ready=0, zero=9, zero_events=0;
 analog @(timer(125p,500p)) for (k=0;k<3;k=k+1) begin end
 analog @(timer(125p,500p)) for(zero=5;zero<2;zero=zero+1) begin end
 always @(zero) zero_events=zero_events+1;
 always @(k) seen=seen+1;
 initial begin ready=repeat(4) @(k) 1; end
 analog I(p)<+(V(p)-(seen+10*ready+100*k))/1000;
 analog I(q)<+(V(q)-(zero+10*zero_events))/1000;
endmodule
"#,
    );
    let deck=Netlist::parse(&format!("* loop assignment occurrences\nX1 p q loop_events\nRp p 0 1k\nRq q 0 1k\n.va \"{}\" loop_events\n.end\n",source.path())).unwrap();
    let result = Engine::default().run_tran(&deck, 0.8e-9, 70e-12).unwrap();
    assert!(voltage(&result, "p", 0.05e-9).abs() < 1e-8);
    assert!((voltage(&result, "q", 0.05e-9) - 4.5).abs() < 1e-7);
    assert!((voltage(&result, "q", 0.2e-9) - 7.5).abs() < 1e-7);
    assert!((voltage(&result, "q", 0.7e-9) - 12.5).abs() < 1e-7);
    assert!(
        (voltage(&result, "p", 0.2e-9) - 157.0).abs() < 1e-7,
        "p={}",
        voltage(&result, "p", 0.2e-9)
    );
    assert!((voltage(&result, "p", 0.7e-9) - 159.0).abs() < 1e-7);
}

#[test]
fn continuously_evaluated_variables_cannot_silently_freeze_a_digital_driver() {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    for assignment in [
        "analog sample=V(a);",
        "analog initial sample=0.125; analog @(timer(1n)) sample=V(a);",
        r#"real unused;
        analog function real relay;
            output result;
            input value;
            real result, value;
            begin result=value; relay=0; end
        endfunction
        analog unused=relay(sample,V(a));"#,
        r#"real unused;
        analog function real relay;
            output result; input value;
            real result,value;
            begin result=value; relay=0; end
        endfunction
        analog @(timer(1n)) sample=0.5;
        analog unused=relay(sample,V(a));"#,
        r#"real unused;
        analog function real relay;
            output result; input value;
            real result,value;
            begin result=value; relay=0; end
        endfunction
        analog @(timer(1n)) unused=relay(sample,0.5);
        analog sample=V(a);"#,
    ] {
        let source = format!(
            r#"
module invalid(a);
 inout a; electrical a;
 real sample;
 wreal held_value;
 assign held_value=sample;
 {assignment}
endmodule
"#
        );
        for source in [
            source.clone(),
            source.replace(
                "assign held_value=sample;",
                "reg tick=0; real observed; always @* observed=sample+(tick ? 1 : 0);",
            ),
        ] {
            let error = MixedSignalHost::compile(
                &source,
                None,
                "invalid",
                &[1],
                SchedulerLimits::default(),
            )
            .expect_err("an unclocked analog variable is not an event-driven source");
            assert!(
                error
                    .to_string()
                    .contains("also assigned outside analog event statements"),
                "{error}"
            );
        }
    }
}

#[test]
fn function_copy_outs_publish_guarded_assignment_events_without_local_shadows() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module function_events(p,q);
 inout p,q; electrical p,q;
 real sample=0.25, accum=0, unused;
 integer calls=0, seen=0, ready=0, accum_seen=0;
 wreal held_value;
 analog function real relay;
   output result; input value;
   real result,value;
   begin result=value; relay=0; end
 endfunction
 analog function real add;
   inout result; input value;
   real result,value;
   begin result=result+value; add=0; end
 endfunction
 analog @(timer(125p,250p)) begin
   calls=calls+1;
   unused=(calls<3) ? relay(sample,0.75) : 0;
   unused=(calls==2) ? add(accum,0.5) : 0;
   begin : shadow
     real sample;
     sample=12;
     unused=relay(sample,14);
   end
 end
 always @(sample) seen=seen+1;
 initial ready=repeat(2) @(sample) 1;
 always @(accum) accum_seen=accum_seen+1;
 assign held_value=sample;
 analog I(p)<+(V(p)-(seen+10*ready+100*held_value))/1000;
 analog I(q)<+(V(q)-(accum+10*accum_seen))/1000;
endmodule
"#,
    );
    let deck = Netlist::parse(&format!(
        "* function assignment occurrences\nX1 p q function_events\nRp p 0 1k\nRq q 0 1k\n.va \"{}\" function_events\n.end\n", source.path()
    )).unwrap();
    let result = Engine::default().run_tran(&deck, 0.8e-9, 70e-12).unwrap();
    for (time, p, q) in [
        (0.05e-9, 12.5, 0.0),
        (0.2e-9, 38.0, 0.0),
        (0.4e-9, 43.5, 5.25),
        (0.7e-9, 43.5, 5.25),
    ] {
        for (name, expected) in [("p", p), ("q", q)] {
            let actual = voltage(&result, name, time);
            assert!(
                (actual - expected).abs() < 1e-7,
                "{name}@{time}: {actual} != {expected}"
            );
        }
    }
}

#[test]
fn a_reentered_named_analog_block_keeps_its_initialized_storage() {
    let source = Source::new(
        r#"`timescale 1ps/1ps
module storage(p,q);
 inout p,q; electrical p,q;
 parameter real seed=2.25;
 real sample=0;
 integer seen=0;
 analog @(timer(125p,250p)) begin : holder
   real c=seed;
   integer n=3;
   real bank[0:1]='{1,5};
   c=c+1;
   n=n+1;
   bank[1]=bank[1]+1;
   sample=c+10*n+100*bank[1];
 end
 always @(sample) seen=seen+1;
 analog V(p)<+sample;
 analog V(q)<+seen;
endmodule"#,
    );
    let deck = Netlist::parse(&format!(
        "* static block locals\nX1 p q storage seed=3.5\nRp p 0 1k\nRq q 0 1k\n.va \"{}\" storage\n.end\n",
        source.path()
    ))
    .unwrap();
    let result = Engine::default().run_tran(&deck, 1e-9, 70e-12).unwrap();
    for i in 1..=4 {
        let time = (i as f64 - 0.2) * 250e-12;
        let sample = 533.5 + 111.0 * i as f64;
        assert!((voltage(&result, "p", time) - sample).abs() < 1e-8);
        assert!((voltage(&result, "q", time) - i as f64).abs() < 1e-8);
    }
}

#[test]
fn inout_copy_out_follows_assignments_in_each_nested_activation() {
    let source = Source::new(
        r#"`timescale 1ps/1ps
module touch(p,q);
 inout p,q; electrical p,q;
 real sample=7, unused;
 integer calls=0, seen=0;
 analog function real update;
   input n; integer n;
   inout x; real x;
   begin
     if(n==2) x=x;
     if(n==3) x=x+1;
     update=x;
   end
 endfunction
 analog function real relay;
   input n; integer n;
   inout x; real x;
   begin relay=update(n,x); end
 endfunction
 analog @(timer(125p,250p)) begin
   calls=calls+1;
   unused=relay(calls,sample);
 end
 always @(sample) seen=seen+1;
 analog V(p)<+sample;
 analog V(q)<+seen;
endmodule"#,
    );
    let deck = Netlist::parse(&format!(
        "* inout write events\nX1 p q touch\nRp p 0 1k\nRq q 0 1k\n.va \"{}\" touch\n.end\n",
        source.path()
    ))
    .unwrap();
    let result = Engine::default().run_tran(&deck, 1e-9, 70e-12).unwrap();
    for (time, sample, seen) in [
        (0.2e-9, 7.0, 0.0),
        (0.45e-9, 7.0, 1.0),
        (0.7e-9, 8.0, 2.0),
        (0.95e-9, 8.0, 2.0),
    ] {
        assert!((voltage(&result, "p", time) - sample).abs() < 1e-8);
        assert!((voltage(&result, "q", time) - seen).abs() < 1e-8);
    }
}

#[test]
fn implicit_sensitivity_subscribes_to_analog_assignments_with_lexical_scope() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module implicit_events(a,p,q,h);
 input a; electrical a;
 inout p,q,h; electrical p,q,h;
 real sample=0.25, analog_shadow, observed=0, captured=0;
 integer seen=0, shadow_value=0;
 reg tick=0;
 initial begin #100 tick=1; #300 tick=0; end
 initial captured=repeat(2) @* sample;
 always @* begin observed=sample; if (sample>0.5) seen=seen+1; end
 always @* begin : lexical
   real analog_shadow;
   analog_shadow=tick ? 2 : 4;
   shadow_value=analog_shadow;
 end
 analog begin
   analog_shadow=V(a);
   @(timer(125p,250p)) sample=0.75;
   I(p)<+(V(p)-(observed+10*seen))/1000;
   I(q)<+(V(q)-shadow_value)/1000;
   I(h)<+(V(h)-captured)/1000;
 end
endmodule
module wrapper(a,p,q,h);
 input a; electrical a;
 inout p,q,h; electrical p,q,h;
 implicit_events child(a,p,q,h);
endmodule
"#,
    );
    for module in ["implicit_events", "wrapper"] {
        let deck = Netlist::parse(&format!(
            "* implicit analog subscriptions\nV1 a 0 1\nX1 a p q h {module}\nRp p 0 1k\nRq q 0 1k\nRh h 0 1k\n.va \"{}\" {module} module={module}\n.end\n",source.path()
        )).unwrap();
        let result = Engine::default().run_tran(&deck, 0.8e-9, 70e-12).unwrap();
        for (time, p, q, h) in [
            (0.2e-9, 5.375, 1.0, 0.0),
            (0.45e-9, 10.375, 2.0, 0.125),
            (0.7e-9, 15.375, 2.0, 0.125),
        ] {
            for (node, expected) in [("p", p), ("q", q), ("h", h)] {
                let actual = voltage(&result, node, time);
                assert!(
                    (actual - expected).abs() < 1e-7,
                    "{module} {node}@{time}: {actual} != {expected}"
                );
            }
        }
    }
}

#[test]
fn loop_body_and_function_writes_control_the_actual_iteration_count() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module changing_loops(p,q);
 inout p,q; electrical p,q;
 integer k=0,j=0,k_seen=0,j_seen=0;
 real unused;
 analog function real advance;
   inout value; integer value;
   begin value=value+1; advance=0; end
 endfunction
 analog @(timer(125p,500p)) begin
   for(k=0;k<5;k=k+1) k=k+1;
   for(j=0;j<5;j=j+1) unused=advance(j);
 end
 always @(k) k_seen=k_seen+1;
 always @(j) j_seen=j_seen+1;
 analog I(p)<+(V(p)-(100*k+k_seen))/1000;
 analog I(q)<+(V(q)-(100*j+j_seen))/1000;
endmodule
"#,
    );
    let deck = Netlist::parse(&format!(
        "* loop body mutates its counter\nX1 p q changing_loops\nRp p 0 1k\nRq q 0 1k\n.va \"{}\" changing_loops\n.end\n",source.path()
    )).unwrap();
    let result = Engine::default().run_tran(&deck, 0.8e-9, 70e-12).unwrap();
    for (time, expected) in [(0.2e-9, 303.5), (0.7e-9, 307.0)] {
        for node in ["p", "q"] {
            let actual = voltage(&result, node, time);
            assert!(
                (actual - expected).abs() < 1e-7,
                "{node}@{time}: {actual} != {expected}"
            );
        }
    }
}

#[test]
fn event_wait_rearming_preserves_nonblocking_and_continuous_feedback() {
    for feedback in [
        "reg q=0; initial #100 q=1; always @(q) q<=~q;",
        "reg seed=0; wire q; initial #100 seed=1; assign q=seed ? ((q===1'b1) ? 1'b0 : 1'b1) : 1'b0;",
    ] {
        let source = Source::new(&format!(
            r#"
`timescale 1ps/1ps
module feedback(p);
 inout p; electrical p;
 {feedback}
 analog I(p)<+V(p)/1000;
endmodule
"#
        ));
        let deck = Netlist::parse(&format!(
            "* genuine event feedback\nX1 p feedback\nRp p 0 1k\n.va \"{}\" feedback\n.end\n",
            source.path()
        ))
        .unwrap();
        let error = Engine::default()
            .run_tran(&deck, 0.2e-9, 70e-12)
            .unwrap_err();
        assert!(
            error.to_string().contains("did not settle"),
            "{feedback}: {error}"
        );
    }
}

#[test]
fn constant_loop_event_sites_keep_independent_subscriptions() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module event_sites(p);
 inout p; electrical p;
 integer k, sample=0, seen=0;
 analog for(k=0;k<2;k=k+1) @(timer((k+1)*125p)) sample=sample+1;
 always @(sample) seen=seen+1;
 analog I(p)<+(V(p)-(sample+10*seen))/1000;
endmodule
"#,
    );
    let deck=Netlist::parse(&format!(
        "* independent unrolled event sites\nX1 p event_sites\nRp p 0 1k\n.va \"{}\" event_sites\n.end\n",source.path()
    )).unwrap();
    let result = Engine::default().run_tran(&deck, 0.4e-9, 40e-12).unwrap();
    for (time, expected) in [(0.18e-9, 5.5), (0.3e-9, 11.0)] {
        let actual = voltage(&result, "p", time);
        assert!(
            (actual - expected).abs() < 1e-7,
            "p@{time}: {actual} != {expected}"
        );
    }
}

#[test]
fn array_assignment_events_select_cells_and_retain_continuous_driver_values() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module array_events(p,q,r,s);
 inout p,q,r,s; electrical p,q,r,s;
 real samples[1:-1]='{0.0,0.0,0.0};
 integer writer=-1, selected=-1, negative_seen=0, selected_seen=0, all_seen=0;
 real implicit_value=0;
 wreal held_value;
 initial begin #160 selected=0; #50 selected=-1; #100 selected=1; #200 selected=0; #100 selected=1; end
 analog @(timer(125p,250p)) begin
   samples[writer]=0.75;
   samples[writer]=0.75;
   writer=writer+1;
   if (writer>1) writer=-1;
 end
 always @(samples[-1]) negative_seen=negative_seen+1;
 always @(samples[selected]) selected_seen=selected_seen+1;
 always @(samples) all_seen=all_seen+1;
 always @* implicit_value=samples[selected];
 assign held_value=samples[selected];
 analog I(p)<+(V(p)-held_value)/1000;
 analog I(q)<+(V(q)-(negative_seen+10*selected_seen))/1000;
 analog I(r)<+(V(r)-all_seen)/1000;
 analog I(s)<+(V(s)-implicit_value)/1000;
endmodule
module wrapper(p,q,r,s);
 inout p,q,r,s; electrical p,q,r,s;
 array_events child(p,q,r,s);
endmodule
"#,
    );
    for module in ["array_events", "wrapper"] {
        let deck=Netlist::parse(&format!(
            "* array occurrences and held values\nX1 p q r s {module}\nRp p 0 1k\nRq q 0 1k\nRr r 0 1k\nRs s 0 1k\n.va \"{}\" {module} module={module}\n.end\n",source.path()
        )).unwrap();
        let result = Engine::default().run_tran(&deck, 0.8e-9, 23e-12).unwrap();
        for (time, held, q, r) in [
            (0.14e-9, 0.375, 11.0, 1.0),
            (0.18e-9, 0.0, 11.0, 1.0),
            (0.25e-9, 0.375, 11.0, 1.0),
            (0.4e-9, 0.0, 11.0, 2.0),
            (0.55e-9, 0.375, 11.0, 2.0),
            (0.7e-9, 0.375, 21.0, 3.0),
        ] {
            for (node, expected) in [("p", held), ("q", q), ("r", r), ("s", held)] {
                let index = result
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(node))
                    .unwrap();
                let point = result
                    .time
                    .iter()
                    .rposition(|value| *value <= time)
                    .unwrap();
                let actual = result
                    .try_voltage_waveform(index + 1)
                    .expect("node index in range")[point];
                assert!(
                    (actual - expected).abs() < 1e-7,
                    "{module} {node}@{time}: {actual} != {expected}"
                );
            }
        }
    }
}

#[test]
fn array_write_occurrence_uses_the_address_before_the_write_changes_it() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module indexed_write(p,q);
 inout p,q; electrical p,q;
 integer address[0:1]='{0,0}; integer first=0,second=0;
 analog @(timer(125p,250p)) address[address[0]]=1;
 always @(address[0]) first=first+1;
 always @(address[1]) second=second+1;
 analog I(p)<+(V(p)-first)/1000;
 analog I(q)<+(V(q)-second)/1000;
endmodule
"#,
    );
    let deck=Netlist::parse(&format!(
        "* stable assignment address\nX1 p q indexed_write\nRp p 0 1k\nRq q 0 1k\n.va \"{}\" indexed_write\n.end\n",source.path()
    )).unwrap();
    let result = Engine::default().run_tran(&deck, 0.8e-9, 50e-12).unwrap();
    for (time, q) in [(0.2e-9, 0.0), (0.45e-9, 0.5), (0.7e-9, 1.0)] {
        assert!((voltage(&result, "p", time) - 0.5).abs() < 1e-7);
        assert!((voltage(&result, "q", time) - q).abs() < 1e-7);
    }
}

#[test]
fn analog_array_event_ownership_is_checked_per_selected_element() {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    let source = r#"
`timescale 1ps/1ps
module cells(a,p);
 input a; electrical a;
 inout p; electrical p;
 real data[0:1]='{0.0,0.0}; integer seen=0;
 wreal held;
 analog begin data[1]=V(a); @(timer(125p)) data[0]=0.75; I(p)<+(V(p)-(held+seen))/1000; end
 always @(data[0]) seen=seen+1;
 assign held=data[0];
endmodule
"#;
    let input = Source::new(source);
    let deck = Netlist::parse(&format!(
        "* independent cell ownership\nV1 a 0 1\nX1 a p cells\nRp p 0 1k\n.va \"{}\" cells\n.end\n",
        input.path()
    ))
    .unwrap();
    let result = Engine::default().run_tran(&deck, 0.3e-9, 40e-12).unwrap();
    assert!((voltage(&result, "p", 0.2e-9) - 0.875).abs() < 1e-7);
    for invalid in [
        source.replace("@(data[0])", "@(data[1])"),
        source.replace("assign held=data[0]", "assign held=data[1]"),
        source.replace(
            "always @(data[0]) seen=seen+1;",
            "real observed; reg tick=0; always @* observed=data[1]+(tick?1:0);",
        ),
    ] {
        let error = MixedSignalHost::compile(
            &invalid,
            None,
            "invalid",
            &[1, 2],
            SchedulerLimits::default(),
        )
        .expect_err("continuous cell must not acquire an assignment-event dependency");
        assert!(
            error
                .to_string()
                .contains("also assigned outside analog event statements"),
            "{error}"
        );
    }
}

#[test]
fn absdelta_operand_plans_survive_hierarchy_and_circuit_linking() {
    use rspice_veriloga::canonical_ir::digital::{DigitalAnalogProbeTarget, DigitalAnalogQuantity};
    use rspice_veriloga::canonical_ir::digital_link::{DigitalLinkInstance, link_digital_plans};
    use rspice_veriloga::{CompilerOptions, NoPipelineControl, VerilogACompiler};
    let source = r#"
`timescale 1ns/1ps
module observer(a);
 input a; electrical a;
 parameter real increment=0.1;
 real sampled=0;
 always @(absdelta(V(a),increment,,1u,V(a)>=increment)) sampled=V(a);
endmodule
module wrapper(a,b);
 input a,b; electrical a,b;
 observer #(.increment(0.25)) first(a);
 observer #(.increment(0.5)) second(b);
endmodule
"#;
    let artifact = VerilogACompiler::new(CompilerOptions::default())
        .compile_canonical_ir_module(source, Some("wrapper"))
        .unwrap();
    let plan = &artifact.digital;
    assert_eq!(plan.absdelta.len(), 2);
    let linked = link_digital_plans(
        &[
            DigitalLinkInstance {
                name: "left",
                plan,
                ports: &[],
            },
            DigitalLinkInstance {
                name: "right",
                plan,
                ports: &[],
            },
        ],
        &[],
        &NoPipelineControl,
    )
    .unwrap();
    assert_eq!(linked.plan.absdelta.len(), 4);
    let mut signals = std::collections::BTreeSet::new();
    let mut operands = std::collections::BTreeSet::new();
    for observer in &linked.plan.absdelta {
        assert!(signals.insert(observer.signal));
        assert_eq!(observer.enable_bounds.len(), 1);
        assert!(observer.enable_bounds[0].1);
        for id in observer
            .operands
            .into_iter()
            .chain(observer.enable_bounds.iter().map(|(id, _)| *id))
        {
            assert!(operands.insert(id));
            let probe = linked.plan.analog_probe(id).unwrap();
            assert_eq!(probe.quantity, DigitalAnalogQuantity::RealVariable);
            assert!(!probe.retained && probe.event_signal.is_none());
            let DigitalAnalogProbeTarget::Variable { name } = &probe.target else {
                panic!("operand must name evaluated analog storage")
            };
            assert!(name.starts_with("left.") || name.starts_with("right."));
        }
    }
    linked.plan.validate().unwrap();
    let mut corrupted = linked.plan.clone();
    let invalid = rspice_veriloga::canonical_ir::ids::DigitalAnalogProbeId::new(u32::MAX);
    corrupted.absdelta[0].operands[0] = invalid;
    assert!(corrupted.validate().is_err());
    let mut corrupted = linked.plan;
    corrupted.absdelta[0].enable_bounds[0].0 = invalid;
    assert!(corrupted.validate().is_err());
}

#[test]
fn absdelta_does_not_resample_nonlinear_or_stateful_enable_expressions() {
    use rspice_veriloga::{CompilerOptions, VerilogACompiler};
    let source = r#"
module observer(a);
 input a; electrical a;
 integer seed=13;
 real sampled=0;
 always @(absdelta(V(a),0.1,,,V(a)*V(a) > 0.25)) sampled=V(a);
 always @(absdelta(V(a),0.1,,,V(a) > $rdist_uniform(seed,0,1))) sampled=V(a);
 analog I(a)<+0;
endmodule
"#;
    let report = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    })
    .compile_runtime(source, Some("observer"))
    .unwrap();
    assert_eq!(report.canonical_ir.digital.absdelta.len(), 2);
    for observer in &report.canonical_ir.digital.absdelta {
        assert!(observer.enable_bounds.is_empty());
    }
    // Materialization replaces each random call with a read of a temporary.
    // Count the actual system function sites rather than the resulting reads.
    assert_eq!(report.model.analog_system_calls.len(), 1);
    assert_eq!(
        report.model.analog_system_calls[0].site.function,
        rspice_veriloga_runtime::AnalogSystemFunction::RdistUniform
    );
}

#[test]
fn absdelta_invalid_source_is_explicit() {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    use rspice_veriloga::{CompilerOptions, VerilogACompiler};
    let source = "module observer(a); input a; electrical a; real sampled=0; always @(absdelta(V(a),0.1)) sampled=V(a); endmodule";
    MixedSignalHost::compile(source, None, "observer", &[1], SchedulerLimits::default())
        .expect("standalone observers use the shared coordinator");
    for event in [
        "absdelta(V(a))",
        "absdelta(,0.1)",
        "absdelta(V(a),)",
        "absdelta(V(a),0.1,0,0,1,2)",
        "posedge absdelta(V(a),0.1)",
    ] {
        let invalid = source.replace("absdelta(V(a),0.1)", event);
        assert!(
            VerilogACompiler::new(CompilerOptions::default())
                .compile_canonical_ir(&invalid)
                .is_err(),
            "accepted {event}"
        );
    }
}

#[test]
fn absdelta_shared_circuit_samples_interpolated_values_and_resolves_feedback() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module observer(a,p,t);
 input a; electrical a;
 inout p,t; electrical p,t;
 parameter real delta=0.25;
 real sampled=0,last=0; integer count=0,clock=0,seen_clock=0;
 initial #650 clock=1;
 always @(absdelta(V(a),delta,1p,1u)) begin
   sampled=V(a); last=$abstime; count=count+1; seen_clock=clock;
 end
 analog begin I(p)<+(V(p)-(10*count+sampled))/1000; I(t)<+(V(t)-(last*1e9+10*seen_clock))/1000; end
endmodule
module wrapper(a,p,q,t,u);
 input a; electrical a;
 inout p,q,t,u; electrical p,q,t,u;
 observer #(.delta(0.25)) first(a,p,t);
 observer #(.delta(0.4)) second(a,q,u);
endmodule
"#,
    );
    let deck=Netlist::parse(&format!("* interpolated observers and feedback\nV1 a 0 PWL(0 0 1n 1)\nX1 a p q t u wrapper\nRp p 0 1k\nRq q 0 1k\nRt t 0 1k\nRu u 0 1k\n.va \"{}\" wrapper module=wrapper\n.end\n",source.path())).unwrap();
    let result = Engine::default().run_tran(&deck, 1.1e-9, 170e-12).unwrap();
    for (time, p, q, t, u) in [
        (0.2e-9, 5.0, 5.0, 0.0, 0.0),
        (0.3e-9, 10.125, 5.0, 0.125, 0.0),
        (0.55e-9, 15.25, 10.2, 0.25, 0.2),
        (0.85e-9, 20.375, 15.4, 5.375, 5.4),
        (1.05e-9, 25.5, 15.4, 5.5, 5.4),
    ] {
        for (node, expected) in [("p", p), ("q", q), ("t", t), ("u", u)] {
            let index = result
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(node))
                .unwrap();
            let point = result
                .time
                .iter()
                .rposition(|value| *value <= time)
                .unwrap();
            let actual = result
                .try_voltage_waveform(index + 1)
                .expect("node index in range")[point];
            assert!(
                (actual - expected).abs() < 1e-4,
                "{node}@{time}: {actual} != {expected}"
            );
        }
    }
}

#[test]
fn absdelta_live_threshold_and_fixed_controls_observe_the_instantaneous_ramp() {
    let source = Source::new(
        r#"
`timescale 1ps/1fs
module samples(a,moving,fixed,events);
 input a; electrical a;
 output moving,fixed,events; wreal moving,fixed,events;
 real live,held,count=0;
 assign moving=live; assign fixed=held; assign events=count;
 always @(absdelta(V(a),0.75-0.5*V(a),1p,1u,1)) begin
   live=1+V(a); count=count+1;
 end
 always @(absdelta(V(a),0.3,1p,1u,1)) held=1+V(a);
 analog I(a)<+0;
endmodule
module consume(a,moving,fixed,events);
 input a; electrical a;
 input moving,fixed,events; wreal moving,fixed,events;
 analog I(a)<+0;
endmodule
"#,
    );
    let deck=Netlist::parse(&format!(
        "* live threshold\nV1 a 0 PWL(0 0 1n 1)\nX1 a moving fixed events samples\nX2 a moving fixed events consume\n.va \"{}\" samples module=samples\n.va \"{}\" consume module=consume\n.end\n",
        source.path(),source.path()
    )).unwrap();
    for step_ps in [1000.0, 500.0, 300.0, 200.0, 100.0, 20.0, 5.0, 0.5] {
        let result = Engine::default()
            .run_tran(&deck, 1.1e-9, step_ps * 1e-12)
            .unwrap();
        assert_eq!(
            result
                .real_trace_named("events")
                .unwrap()
                .last()
                .unwrap()
                .value,
            3.0
        );
        for (name, expected) in [
            ("moving", &[0.0, 500.0, 2500.0 / 3.0][..]),
            ("fixed", &[0.0, 300.0, 600.0, 900.0][..]),
        ] {
            let trace = result.real_trace_named(name).unwrap();
            let samples: Vec<_> = trace.iter().filter(|p| p.value >= 1.0).collect();
            assert_eq!(
                samples.len(),
                expected.len(),
                "{name} {step_ps} ps {trace:?}"
            );
            let mut previous = 0.0;
            for (index, (point, &ps)) in samples.iter().zip(expected).enumerate() {
                let value = point.value - 1.0;
                assert!(
                    (point.time * 1e12 - ps).abs() <= 0.003 && (value - ps * 1e-3).abs() <= 3e-6,
                    "{name} {step_ps} ps {trace:?}"
                );
                if index != 0 {
                    let threshold = if name == "moving" {
                        0.75 - 0.5 * value
                    } else {
                        0.3
                    };
                    assert!(
                        (value - previous - threshold).abs() <= 1e-6,
                        "{name} {step_ps} ps {trace:?}"
                    );
                }
                previous = value;
            }
        }
        if step_ps >= 500.0 {
            assert!(
                result
                    .time
                    .windows(2)
                    .any(|pair| pair[1] - pair[0] > 250e-12),
                "observations alone cannot force analog samples: {:?}",
                result.time
            );
        }
    }
}

#[test]
fn absdelta_interpolates_enable_edges_and_enclosed_windows_without_analog_steps() {
    let source = Source::new(
        r#"
`timescale 1ps/1fs
module samples(a,late,early,narrow,gap);
 input a; electrical a;
 output late,early,narrow,gap; wreal late,early,narrow,gap;
 parameter real level=0.451;
 real r,f,w,g;
 assign late=r; assign early=f; assign narrow=w; assign gap=g;
 always @(absdelta(V(a),0.1,1p,1u,V(a)>level)) r=1+V(a);
 always @(absdelta(V(a),0.1,1p,1u,level>=V(a))) f=1+V(a);
 always @(absdelta(V(a),0.1,1p,1u,V(a)>=0.450999 && V(a)<0.451001)) w=1+V(a);
 always @(absdelta(V(a),0.1,1p,1u,$abstime<251p || $abstime>=351p)) g=1+V(a);
 analog I(a)<+0;
endmodule
module consume(a,late,early,narrow,gap);
 input a; electrical a;
 input late,early,narrow,gap; wreal late,early,narrow,gap;
 analog I(a)<+0;
endmodule
"#,
    );
    let deck = Netlist::parse(&format!(
        "* gated observations\nV1 a 0 PWL(0 0 1n 1)\nX1 a late early narrow gap samples\nX2 a late early narrow gap consume\n.va \"{}\" samples module=samples\n.va \"{}\" consume module=consume\n.end\n",
        source.path(), source.path()
    )).unwrap();
    for step_ps in [1000.0, 300.0, 5.0, 0.5] {
        let result = Engine::default()
            .run_tran(&deck, 0.9e-9, step_ps * 1e-12)
            .unwrap();
        for (name, expected) in [
            ("late", &[451.0, 551.0, 651.0, 751.0, 851.0][..]),
            ("early", &[0.0, 100.0, 200.0, 300.0, 400.0][..]),
            ("narrow", &[450.999][..]),
            (
                "gap",
                &[0.0, 100.0, 200.0, 351.0, 451.0, 551.0, 651.0, 751.0, 851.0][..],
            ),
        ] {
            let trace = result.real_trace_named(name).unwrap();
            let samples: Vec<_> = trace.iter().filter(|p| p.value >= 1.0).collect();
            assert_eq!(
                samples.len(),
                expected.len(),
                "{name} {step_ps} ps {trace:?}"
            );
            for (sample, &ps) in samples.iter().zip(expected) {
                assert!(
                    (sample.time * 1e12 - ps).abs() <= 0.001
                        && (sample.value - 1.0 - ps * 1e-3).abs() <= 1e-6,
                    "{name} {step_ps} ps {trace:?}"
                );
            }
        }
        if step_ps >= 300.0 {
            assert!(
                result
                    .time
                    .windows(2)
                    .any(|pair| pair[1] - pair[0] > 150e-12),
                "{:?}",
                result.time
            );
        }
    }
}

#[test]
fn absdelta_digital_only_observation_does_not_force_analog_sampling_steps() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module observer(a,ok,done,r);
 input a; electrical a;
 output ok,done; reg ok=1,done=0;
 output r; wreal r;
 real derived,sampled,observed; integer count=0;
 assign r=sampled;
 analog derived=2*V(a);
 always @(absdelta(V(a),0.125,1p,1u)) begin
   sampled=V(a); observed=derived; count=count+1;
   if (sampled-$abstime*1e9>1u || $abstime*1e9-sampled>1u) ok=0;
   if (observed-2*$abstime*1e9>2u || 2*$abstime*1e9-observed>2u) ok=0;
   if (count==9) done=1;
   if (count>9) ok=0;
 end
endmodule
module flag_reader(a,ok,done,r);
 input a; electrical a;
 input ok,done; input r; wreal r;
 integer flags=0;
 always @(ok or done) flags=ok+2*done;
 analog I(a)<+0;
endmodule
"#,
    );
    let deck = Netlist::parse(&format!(
        "* pure observer\nV1 a 0 PWL(0 0 1n 1)\nX1 a ok done r observer\nX2 a ok done r flag_reader\n.va \"{}\" observer module=observer\n.va \"{}\" flag_reader module=flag_reader\n.end\n",
        source.path(), source.path()
    ))
    .unwrap();
    let captured = AcceptedEvents::default();
    let result = Engine::default()
        .run_tran_with_abort(&deck, 1.1e-9, 400e-12, &captured)
        .unwrap();
    assert!(
        result
            .time
            .windows(2)
            .any(|pair| pair[1] - pair[0] > 150e-12),
        "observer must leave intervals spanning multiple sample events: {:?}",
        result.time
    );
    let real = result.real_trace_named("r").unwrap();
    let published = captured.0.lock().unwrap();
    let live: Vec<_> = published
        .iter()
        .filter_map(|(name, change)| {
            if !name.eq_ignore_ascii_case("r") {
                return None;
            }
            match change.value {
                rspice_core::abort_signal::TransientEventValue::Real(value) => {
                    Some((change.time, value))
                }
                _ => None,
            }
        })
        .collect();
    assert_eq!(
        live,
        real.iter()
            .map(|point| (point.time, point.value))
            .collect::<Vec<_>>()
    );
    let changes: Vec<_> = real.iter().filter(|point| point.time > 20e-12).collect();
    assert_eq!(changes.len(), 8, "{real:?}");
    for (index, point) in changes.iter().enumerate() {
        let expected = (index + 1) as f64 * 0.125;
        assert!((point.time - expected * 1e-9).abs() < 1e-15, "{real:?}");
        assert!((point.value - expected).abs() < 1e-6, "{real:?}");
    }
    for node in ["ok", "done"] {
        let trace = result
            .digital_traces
            .iter()
            .find(|trace| trace.node_name.eq_ignore_ascii_case(node))
            .unwrap_or_else(|| panic!("missing {node} trace: {:?}", result.digital_traces));
        assert_eq!(
            trace.points.last().unwrap().value.state,
            rspice_core::xspice::DigitalState::One,
            "{node}: {:?}",
            trace.points
        );
    }
}

#[test]
fn absdelta_without_expr_tol_ignores_a_wiggle_below_the_voltage_tolerance() {
    // A 10 nV ripple on 1 V reverses direction twenty times in 1 us. With
    // `expr_tol` omitted the event is located to the solver's absolute
    // voltage tolerance (vntol, 1 uV by default), so only the initial event
    // fires; the same observer with an explicit 100 pV tolerance sees the
    // reversals, which shows the ripple is there to see.
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module observer(a,r,f);
 input a; electrical a;
 output r,f; wreal r,f;
 real coarse=0,fine=0;
 assign r=coarse;
 assign f=fine;
 always @(absdelta(V(a),0.25)) coarse=coarse+1;
 always @(absdelta(V(a),0.25,,0.1n)) fine=fine+1;
endmodule
"#,
    );
    let deck = Netlist::parse(&format!(
        "* ripple\nV1 a 0 SIN(1 10n 10MEG)\nX1 a r f observer\n.va \"{}\" observer module=observer\n.end\n",
        source.path()
    ))
    .unwrap();
    let result = Engine::default()
        .run_tran_with_abort(&deck, 1e-6, 5e-9, &AcceptedEvents::default())
        .unwrap();
    let last = |name: &str| {
        result
            .real_trace_named(name)
            .unwrap()
            .last()
            .map(|point| point.value)
            .unwrap()
    };
    assert_eq!(last("r"), 1.0, "{:?}", result.real_trace_named("r"));
    assert!(last("f") > 10.0, "{:?}", result.real_trace_named("f"));
}

#[test]
fn absdelta_xspice_delays_interleave_and_physical_fanout_refines() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module sampler(a,q,valid);
 input a; electrical a;
 input valid; integer seen_valid=0;
 always @(valid) seen_valid=valid;
 output q; reg q=0;
 always @(absdelta(V(a),0.125,1p,1u)) q=~q;
endmodule
module receiver(a,b,c,valid);
 input a; electrical a;
 input b,c; output valid; reg valid=0;
 parameter real ADC_DELAY=0;
 integer count=0,adc_count=0,bad=0; real last=0,last_adc=0,sampled=0;
 always @(c) if ($abstime>20p) begin adc_count=adc_count+1; last_adc=$abstime; end
 analog I(a)<+0;
 always @(b) if ($abstime>20p) begin
   count=count+1; last=$abstime; sampled=V(a);
   if ($abstime<1n && (sampled-$abstime*1e9>1u || $abstime*1e9-sampled>1u)) bad=1;
 end
 initial begin
   #1080;
   valid=(count==8 && adc_count==8 && bad==0 && last-1017p<=1f && 1017p-last<=1f
      && last_adc-(1017p+ADC_DELAY)<=1f && (1017p+ADC_DELAY)-last_adc<=1f);
 end
endmodule
"#,
    );
    for physical in [false, true] {
        let dac = if physical {
            "Adac [b] [out] dac\n.model dac dac_bridge(out_low=0 out_high=1 t_rise=1p t_fall=1p)\nRload out 0 1k\nAadc [out] [returned] adc\n.model adc adc_bridge(in_low=0.5 in_high=0.5 rise_delay=1p fall_delay=1p)\n"
        } else {
            ""
        };
        let (returned, adc_delay) = if physical {
            ("returned", "1.5p")
        } else {
            ("b", "0")
        };
        let deck = Netlist::parse(&format!(
            "* interpolated HDL/XSPICE timeline\nV1 a 0 PWL(0 0 1n 1)\nXsample a q valid sampler\nAbuf q b buffer\nXreceive a b {returned} valid receiver ADC_DELAY={adc_delay}\n.model buffer d_buffer(rise_delay=17p fall_delay=17p)\n{dac}.va \"{}\" sampler module=sampler\n.va \"{}\" receiver module=receiver\n.end\n",
            source.path(),source.path()
        )).unwrap();
        let captured = AcceptedEvents::default();
        let result = Engine::default()
            .run_tran_with_abort(&deck, 1.1e-9, 400e-12, &captured)
            .unwrap_or_else(|error| panic!("physical={physical}: {error}"));
        let published = captured.0.lock().unwrap();
        for trace in &result.digital_traces {
            let live: Vec<_> = published
                .iter()
                .filter_map(|(name, change)| {
                    if name != &trace.node_name {
                        return None;
                    }
                    match change.value {
                        rspice_core::abort_signal::TransientEventValue::Digital(code) => {
                            Some((change.time, code.0))
                        }
                        _ => None,
                    }
                })
                .collect();
            let retained: Vec<_> = trace
                .points
                .iter()
                .map(|point| (point.time, point.value.event_code()))
                .collect();
            assert_eq!(live, retained, "physical={physical}, {}", trace.node_name);
        }
        let valid = result
            .digital_traces
            .iter()
            .find(|trace| trace.node_name.eq_ignore_ascii_case("valid"))
            .unwrap();
        assert_eq!(
            valid.points.last().unwrap().value.state,
            rspice_core::xspice::DigitalState::One,
            "physical={physical}: {:?}",
            result.digital_traces
        );
        for (node, delay) in [
            ("q", 0.0),
            ("b", 17e-12),
            (returned, 17e-12 + if physical { 1.5e-12 } else { 0.0 }),
        ] {
            let trace = result.digital_trace_named(node).unwrap();
            let changes: Vec<_> = trace.iter().filter(|point| point.time > 20e-12).collect();
            assert_eq!(changes.len(), 8, "physical={physical}, {node}: {trace:?}");
            for (index, point) in changes.iter().enumerate() {
                let expected_time = (index + 1) as f64 * 125e-12 + delay;
                let expected_state = if index % 2 == 0 {
                    rspice_core::xspice::DigitalState::Zero
                } else {
                    rspice_core::xspice::DigitalState::One
                };
                assert!(
                    (point.time - expected_time).abs() < 1e-15,
                    "physical={physical}, {node}: {trace:?}"
                );
                assert_eq!(
                    point.value.state, expected_state,
                    "physical={physical}, {node}: {trace:?}"
                );
            }
        }
        if physical {
            for (time, expected) in [(0.2e-9, 0.0), (0.3e-9, 1.0), (0.45e-9, 0.0), (0.57e-9, 1.0)] {
                let node = result
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("out"))
                    .unwrap();
                let point = result
                    .time
                    .iter()
                    .rposition(|value| *value <= time)
                    .unwrap();
                let actual = result
                    .try_voltage_waveform(node + 1)
                    .expect("node index in range")[point];
                assert!(
                    (actual - expected).abs() < 1e-4,
                    "out@{time}: {actual} != {expected}"
                );
            }
        } else {
            assert!(
                result
                    .time
                    .windows(2)
                    .any(|pair| pair[1] - pair[0] > 150e-12),
                "digital propagation must not force a sample grid: {:?}",
                result.time
            );
        }
    }
}

#[test]
fn explicit_adc_roots_attach_to_real_only_mixed_domains() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module real_source(r);
 output r; wreal r;
 real level=0;
 initial begin #125 level=1; #125 level=0; end
 assign r=level;
endmodule
"#,
    );
    let deck=Netlist::parse(&format!(
        "* real-only mixed domain with explicit converter\nXreal r real_source\nAconvert r converted rv\n.model rv real_to_v(transition_time=1p)\nRload converted 0 1k\nAadc [converted] [d] adc\n.model adc adc_bridge(in_low=0.5 in_high=0.5 rise_delay=1p fall_delay=1p)\n.va \"{}\" real_source\n.end\n",source.path()
    )).unwrap();
    let result = Engine::default().run_tran(&deck, 300e-12, 70e-12).unwrap();
    let trace = result.digital_trace_named("d").unwrap();
    let rise = trace
        .iter()
        .find(|point| point.value.state == rspice_core::xspice::DigitalState::One)
        .unwrap();
    let fall = trace
        .iter()
        .find(|point| {
            point.time > rise.time && point.value.state == rspice_core::xspice::DigitalState::Zero
        })
        .unwrap();
    assert!((rise.time - 126.5e-12).abs() < 1e-15, "{trace:?}");
    assert!((fall.time - 251.5e-12).abs() < 1e-15, "{trace:?}");
}

#[test]
fn absdelta_interval_budget_reaches_engine_execution_as_a_resource_error() {
    let source = Source::new(
        r#"
module observer(a);
 input a; electrical a; integer count=0;
 always @(absdelta(V(a),0.125)) count=count+1;
endmodule
"#,
    );
    let deck = Netlist::parse(&format!(
        "* interval budget\nV1 a 0 PWL(0 0 1n 1)\nX1 a observer\n.va \"{}\" observer module=observer\n.end\n", source.path()
    )).unwrap();
    let mut config = rspice_core::SimulationConfig::default();
    config.resource_limits.max_mixed_interval_events = 0;
    let error = Engine::new(config)
        .run_tran(&deck, 1e-9, 400e-12)
        .unwrap_err();
    assert!(
        matches!(error, rspice_core::SimulationError::ResourceLimit(error)
        if error.resource == rspice_core::ResourceKind::MixedIntervalEvents
            && error.limit == 0 && error.requested == 1),
        "{error}"
    );
}

#[test]
fn selected_assignments_and_forces_reach_ams_after_the_event_step_only_in_extension_mode() {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    use rspice_veriloga::vm::IntegrationCoefficients;
    use rspice_veriloga::{CompilerOptions, NoPipelineControl, VerilogACompiler};

    let source = r#"`timescale 1ps/1ps
module partial(p);
 inout p; electrical p;
 reg [3:0] bits = 0;
 reg [1:0] stimulus = 1;
 initial begin
    #10 assign bits[3:2] = stimulus;
    #10 force bits[2:1] = 3;
    #10 stimulus = 2;
    #10 release bits[2:1];
    #10 deassign bits[3:2];
    bits = 1;
 end
 analog I(p) <+ V(p)-bits;
endmodule"#;
    let compile = |icarus_extensions| {
        VerilogACompiler::new(CompilerOptions {
            enable_ams: true,
            icarus_extensions,
            ..Default::default()
        })
        .compile_runtime(source, None)
    };
    let error = compile(false).unwrap_err().to_string();
    assert!(
        error.contains("bit- or part-select of the variable"),
        "{error}"
    );
    let runtime = compile(true).unwrap();
    let mut host = MixedSignalHost::from_compiled(
        "partial",
        std::sync::Arc::new(runtime.model),
        &runtime.canonical_ir,
        &[1],
        SchedulerLimits::default(),
        &NoPipelineControl,
    )
    .unwrap();
    host.begin_analog_analysis_in_phase(2, rspice_veriloga_runtime::AnalogAnalysisPhase::Point)
        .unwrap();
    host.start_digital_execution().unwrap();
    let mut previous = 0.;
    for (ps, expected, accept) in [
        (0, 0., true),
        (10, 0., true),
        (11, 4., true),
        (20, 4., false),
        (19, 4., true),
        (20, 4., true),
        (21, 6., true),
        (30, 6., true),
        (31, 14., true),
        (40, 14., true),
        // Release exposes the active assign on bit 2 and retains bit 1.
        (41, 10., true),
        (50, 10., true),
        (51, 1., true),
    ] {
        let time = f64::from(ps) * 1e-12;
        host.begin_trial(
            time,
            time - previous,
            IntegrationCoefficients::inactive(),
            ps == 0,
            false,
        )
        .unwrap();
        settle_standalone_observer(&mut host, &[0.]);
        let mut rhs = 0.;
        host.stamp(&[0.], |_, _, _| {}, |_, value| rhs += value)
            .unwrap();
        assert!((rhs - expected).abs() < 1e-9, "{ps}ps: {rhs} != {expected}");
        if accept {
            host.accept_trial().unwrap();
            previous = time;
        } else {
            host.reject_trial().unwrap();
        }
    }
}

fn settle_standalone_observer(
    host: &mut rspice_core::xspice::verilog::MixedSignalHost,
    solution: &[f64],
) {
    for _ in 0..8 {
        host.stamp(solution, |_, _, _| {}, |_, _| {}).unwrap();
        if !host.settle_analog_bridges(solution).unwrap() {
            return;
        }
    }
    panic!("standalone observer did not settle");
}

#[test]
fn local_event_operands_cross_timer_and_scope_survive_hierarchy() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
(* rspice_vams_2023_event_tolerances *) module local_detector(a,out);
 input a; electrical a; inout out; electrical out;
 parameter real BASE=0.125;
 real threshold=99;
 integer hits=0, nested_hits=0, ticks=0;
 initial begin : watch_input
   real threshold=BASE;
   integer direction=1;
   real tolerance=1p;
   reg [1:0] enabled=1;
   repeat (2) begin
     @(cross(V(a)-threshold,direction,tolerance,1u,enabled[0])) begin
       hits=hits+1; threshold=threshold+0.25;
     end
   end
   begin : nested
     real threshold=BASE+0.625;
     @(cross(V(a)-threshold,1,1p,1u)) nested_hits=nested_hits+1;
   end
 end
 initial begin : clocked
   real start=125p, period=500p;
   repeat (3) @(timer(start,period,1p,1)) ticks=ticks+1;
 end
 analog I(out)<+(V(out)-(hits+10*nested_hits+100*ticks))/1000;
endmodule
module local_wrapper(a,p,q);
 input a; electrical a; inout p,q; electrical p,q;
 local_detector first(a,p);
 local_detector #(.BASE(0.2)) second(a,q);
endmodule
"#,
    );
    let deck = Netlist::parse(&format!(
        "* local event operand bindings\nV1 a 0 pwl(0 0 1n 1)\nX1 a p q local_wrapper\nRp p 0 1k\nRq q 0 1k\n.va \"{}\" local_wrapper module=local_wrapper\n.end\n", source.path()
    )).unwrap();
    let result = Engine::default().run_tran(&deck, 0.95e-9, 70e-12).unwrap();
    // `None` is a step solved at the first instant after its event rather
    // than at the event's completion. p's first crossing has its root on the
    // timer's 125 ps grid point, and a crossing fires strictly past its root
    // (VAMS-LRM 2.4 5.10.3.1), one solver floor later: the two events are no
    // longer one instant, so the tick is solved at that landing and the hit
    // at its completion. At 625 ps the threshold p's first loop left behind
    // (0.375 + 0.25) has its root on the timer's next grid point, and its
    // landing one floor later is the first instant after that tick, for both
    // instances.
    for (name, expected_times) in [
        (
            "p",
            vec![
                Some(0.0),
                None,
                Some(125e-12),
                Some(375e-12),
                None,
                Some(750e-12),
            ],
        ),
        (
            "q",
            vec![
                Some(0.0),
                None,
                Some(200e-12),
                Some(450e-12),
                None,
                Some(825e-12),
            ],
        ),
    ] {
        let node = result
            .node_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(name))
            .unwrap();
        let wave = result
            .try_voltage_waveform(node + 1)
            .expect("node index in range");
        let times: Vec<_> = result
            .time
            .iter()
            .zip(wave.iter())
            .enumerate()
            .filter(|(i, (_, v))| *i == 0 || (**v - wave[*i - 1]).abs() > 0.25)
            .map(|(_, (&t, _))| t)
            .collect();
        assert_eq!(times.len(), expected_times.len(), "{name}: {times:?}");
        // The counts step at each event's own timepoint, which the analog
        // block reads at the left limit; the new count acts from the first
        // instant after it and is first solved at the step's completion, one
        // picosecond on, as a D/A edge's is.
        // A step solved at the first instant after a tick is one solver
        // floor (1e-20 s) past it, inside the tolerance below.
        let mut first_instants = [125e-12, 625e-12].into_iter();
        for (index, (&actual, expected)) in times.iter().zip(expected_times).enumerate() {
            let expected = match expected {
                None => first_instants.next().unwrap(),
                Some(expected) if index == 0 => expected,
                Some(expected) => expected + 1e-12,
            };
            assert!(
                (actual - expected).abs() < 2e-15,
                "{name}: {actual} != {expected}"
            );
        }
    }
    for (time, p, q) in [
        (0.15e-9, 50.5, 50.0),
        (0.4e-9, 51.0, 50.5),
        (0.65e-9, 101.0, 101.0),
        (0.79e-9, 106.0, 101.0),
        (0.88e-9, 106.0, 106.0),
    ] {
        for (name, expected) in [("p", p), ("q", q)] {
            let node = result
                .node_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case(name))
                .unwrap();
            let sample = result.time.iter().rposition(|t| *t <= time).unwrap();
            let actual = result
                .try_voltage_waveform(node + 1)
                .expect("node index in range")[sample];
            assert!(
                (actual - expected).abs() < 1e-5,
                "{name}@{time}: {actual} != {expected}"
            );
        }
    }
}

#[test]
fn live_absdelta_retries_and_checkpoint_replay_only_supported_events() {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    use rspice_veriloga::vm::IntegrationCoefficients;
    let source = r#"
`timescale 1ps/1fs
module observer(a);
 input a; electrical a;
 integer count=0, gated=0;
 always @(absdelta(V(a),0.75-0.5*V(a),1p,1u)) count=count+1;
 always @(absdelta(V(a),0.1,1p,1u,V(a)>0.451 && V(a)<0.881)) gated=gated+1;
 analog I(a)<+0;
endmodule
"#;
    let compile = || {
        MixedSignalHost::compile(source, None, "observer", &[1], SchedulerLimits::default())
            .unwrap()
    };
    let count = |host: &MixedSignalHost| {
        u32::from_str_radix(&host.read_digital("count").unwrap(), 2).unwrap()
    };
    let trial = |host: &mut MixedSignalHost, start: f64, end: f64, expected| {
        host.begin_trial(
            end * 1e-9,
            (end - start) * 1e-9,
            IntegrationCoefficients::inactive(),
            end == 0.0,
            false,
        )
        .unwrap();
        settle_standalone_observer(host, &[end]);
        assert_eq!(count(host), expected, "{start}..{end}");
        let gated = u32::from_str_radix(&host.read_digital("gated").unwrap(), 2).unwrap();
        let expected = [0.451, 0.551, 0.651, 0.751, 0.851]
            .into_iter()
            .filter(|&time| time <= end)
            .count();
        assert_eq!(gated as usize, expected, "gate {start}..{end}");
    };
    let mut host = compile();
    trial(&mut host, 0.0, 0.0, 1);
    host.accept_trial().unwrap();
    trial(&mut host, 0.0, 0.93, 3);
    host.reject_trial().unwrap();
    assert_eq!(count(&host), 1);
    trial(&mut host, 0.0, 0.55, 2);
    host.accept_trial().unwrap();
    let mut resumed = compile();
    resumed.restore(&host.checkpoint().unwrap()).unwrap();
    for candidate in [&mut host, &mut resumed] {
        trial(candidate, 0.55, 1.0, 3);
        candidate.reject_trial().unwrap();
        assert_eq!(count(candidate), 2);
        trial(candidate, 0.55, 0.82, 2);
        candidate.accept_trial().unwrap();
        trial(candidate, 0.82, 0.9, 3);
        candidate.accept_trial().unwrap();
        trial(candidate, 0.9, 1.0, 3);
        candidate.accept_trial().unwrap();
    }
}

#[test]
fn local_event_operands_absdelta_arrays_restore_and_resume() {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    use rspice_veriloga::vm::IntegrationCoefficients;
    let source = r#"
`timescale 1ps/1ps
module local_observer(a);
 input a; electrical a;
 integer count=0;
 initial begin : observe
   real step[3:2]='{0.25,0.5};
   integer index=3;
   reg [1:0] enabled=1;
   forever begin
     @(absdelta(V(a),step[index],1p,1u,enabled[0])) begin
       count=count+1;
       if (count==3) index<=2;
     end
   end
 end
endmodule
"#;
    let compile = || {
        MixedSignalHost::compile(
            source,
            None,
            "local_observer",
            &[1],
            SchedulerLimits::default(),
        )
        .unwrap()
    };
    let mut host = compile();
    let begin = |host: &mut MixedSignalHost, time, dt| {
        host.begin_trial(
            time,
            dt,
            IntegrationCoefficients::inactive(),
            time == 0.0,
            false,
        )
        .unwrap()
    };
    let count = |host: &MixedSignalHost| {
        u32::from_str_radix(&host.read_digital("count").unwrap(), 2).unwrap()
    };
    begin(&mut host, 0.0, 0.0);
    settle_standalone_observer(&mut host, &[0.0]);
    host.accept_trial().unwrap();
    assert_eq!(count(&host), 1);
    begin(&mut host, 0.5e-9, 0.5e-9);
    settle_standalone_observer(&mut host, &[0.5]);
    assert_eq!(count(&host), 3);
    host.reject_trial().unwrap();
    assert_eq!(count(&host), 1);
    begin(&mut host, 0.5e-9, 0.5e-9);
    settle_standalone_observer(&mut host, &[0.5]);
    host.accept_trial().unwrap();
    assert_eq!(count(&host), 3);
    let checkpoint = host.checkpoint().unwrap();
    let mut resumed = compile();
    resumed.restore(&checkpoint).unwrap();
    for candidate in [&mut host, &mut resumed] {
        begin(candidate, 1e-9, 0.5e-9);
        settle_standalone_observer(candidate, &[1.0]);
        candidate.accept_trial().unwrap();
        assert_eq!(count(candidate), 4);
    }
}

#[test]
fn local_event_operands_do_not_capture_shadowed_electrical_nodes() {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    for function in ["cross(V(a),1)", "absdelta(V(a),0.1)"] {
        let source = format!(
            "module local_shadow(a); input a; electrical a; initial begin : body real a=0; @({function}) a=1; end endmodule"
        );
        let error = MixedSignalHost::compile(
            &source,
            None,
            "local_shadow",
            &[1],
            SchedulerLimits::default(),
        )
        .expect_err("a local cannot name a probe node")
        .to_string();
        assert!(
            error.contains("is a variable local to a process, not a net or a branch"),
            "{error}"
        );
    }
}

/// An apparent landing across a whole nanosecond can be a rounded
/// secant on a flat tail. Reject that trial, solve the one near-side
/// probe requested for this ramp and return the remaining interval.
/// The original endpoint must then be accepted without further cuts.
fn verify_stair_landing(
    host: &mut rspice_core::xspice::verilog::MixedSignalHost,
    time: f64,
    level: f64,
) -> f64 {
    use rspice_veriloga::vm::IntegrationCoefficients;
    let start = time - 1e-9;
    let floor = rspice_veriloga_runtime::GENERATED_DDT_TIMESTEP_FLOOR;
    host.begin_trial(
        time,
        1e-9,
        IntegrationCoefficients::inactive(),
        false,
        false,
    )
    .unwrap();
    settle_standalone_observer(host, &[level]);
    let error = host.accept_trial().unwrap_err().to_string();
    assert!(error.contains("refinement boundary"), "{error}");
    let near = host
        .boundary_refinement_time(floor, false)
        .unwrap()
        .expect("verify the broad chord");
    assert!(near > start && (floor..=2.0 * floor).contains(&(time - near)));
    host.reject_trial().unwrap();
    host.begin_trial(
        near,
        near - start,
        IntegrationCoefficients::inactive(),
        false,
        false,
    )
    .unwrap();
    settle_standalone_observer(host, &[level * (near / time)]);
    host.accept_trial().unwrap();
    time - near
}

#[test]
fn local_event_operands_retract_counter_without_replaying_and_survive_rejection() {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    use rspice_veriloga::vm::IntegrationCoefficients;
    let source = r#"
`timescale 1ps/1ps
module local_above(a);
 input a; electrical a; integer count=0;
 initial begin : body
   real threshold=0.25;
   repeat(2) @(above(V(a)-threshold)) begin
     count=count+1; threshold=threshold+0.25;
   end
 end
endmodule
"#;
    let mut host = MixedSignalHost::compile(
        source,
        None,
        "local_above",
        &[1],
        SchedulerLimits::default(),
    )
    .unwrap();
    host.set_analog_step_floor(rspice_veriloga_runtime::GENERATED_DDT_TIMESTEP_FLOOR);
    let begin = |host: &mut MixedSignalHost, time, dt| {
        host.begin_trial(
            time,
            dt,
            IntegrationCoefficients::inactive(),
            time == 0.0,
            false,
        )
        .unwrap()
    };
    let count = |host: &MixedSignalHost| {
        u32::from_str_radix(&host.read_digital("count").unwrap(), 2).unwrap()
    };
    begin(&mut host, 0.0, 0.0);
    settle_standalone_observer(&mut host, &[0.0]);
    host.accept_trial().unwrap();
    // Each sample lands just past its threshold, inside the crossing's
    // default tolerance: one on the threshold has not crossed it (VAMS-LRM
    // 2.4 5.10.3.1).
    let past = |threshold: f64| threshold * (1.0 + 8.0 * f64::EPSILON);
    let dt = verify_stair_landing(&mut host, 1e-9, past(0.25));
    assert_eq!(count(&host), 0);
    for reject in [true, false] {
        begin(&mut host, 1e-9, dt);
        settle_standalone_observer(&mut host, &[past(0.25)]);
        assert_eq!(count(&host), 1);
        if reject {
            host.reject_trial().unwrap();
            assert_eq!(count(&host), 0);
        } else {
            host.accept_trial().unwrap();
        }
    }
    let checkpoint = host.checkpoint().unwrap();
    for replay in 0..2 {
        if replay == 1 {
            host.restore(&checkpoint).unwrap();
        }
        assert_eq!(
            host.analog_step_floor(),
            rspice_veriloga_runtime::GENERATED_DDT_TIMESTEP_FLOOR
        );
        let dt = verify_stair_landing(&mut host, 2e-9, past(0.5));
        assert_eq!(count(&host), 1);
        begin(&mut host, 2e-9, dt);
        settle_standalone_observer(&mut host, &[past(0.5)]);
        host.accept_trial().unwrap();
        assert_eq!(count(&host), 2);
    }
}

/// A process's event expression waits on what the process settled. Its body
/// moves a module-scope threshold at the crossing, and the very next timepoint
/// must compare against the moved one: read at its left limit, the threshold
/// would leave the expression at zero across the edge and the next crossing
/// would never arm.
#[test]
fn a_process_event_operand_reads_the_value_its_own_body_settled() {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    use rspice_veriloga::vm::IntegrationCoefficients;
    let source = r#"
`timescale 1ps/1ps
module stair(a);
 input a; electrical a; integer count=0; real threshold=0.25;
 always @(above(V(a)-threshold)) begin
   count=count+1; threshold=threshold+0.25;
 end
endmodule
"#;
    let mut host =
        MixedSignalHost::compile(source, None, "stair", &[1], SchedulerLimits::default()).unwrap();
    // A standalone host can run without a circuit publishing a step floor.
    // Its retries must still leave a usable model integration interval.
    let read = |host: &MixedSignalHost, name| {
        u32::from_str_radix(&host.read_digital(name).unwrap(), 2).unwrap()
    };
    host.begin_trial(0.0, 0.0, IntegrationCoefficients::inactive(), true, false)
        .unwrap();
    settle_standalone_observer(&mut host, &[0.0]);
    host.accept_trial().unwrap();
    // Each timepoint lands just past the next threshold, inside the
    // crossing's default tolerance (64 ulps of the clock's scale). A
    // verified landing fires there, but a sample on the threshold has not
    // crossed it (VAMS-LRM 2.4 5.10.3.1). Every one is a crossing only if the
    // previous one's write is already in the guard.
    let past = |threshold: f64| threshold * (1.0 + 8.0 * f64::EPSILON);
    for (index, (level, count)) in [(past(0.25), 1), (past(0.5), 2), (past(0.75), 3)]
        .into_iter()
        .enumerate()
    {
        let time = (index + 1) as f64 * 1e-9;
        let dt = verify_stair_landing(&mut host, time, level);
        assert_eq!(read(&host, "count"), count - 1);
        host.begin_trial(time, dt, IntegrationCoefficients::inactive(), false, false)
            .unwrap();
        settle_standalone_observer(&mut host, &[level]);
        host.accept_trial().unwrap();
        assert_eq!(read(&host, "count"), count, "count at {time}");
    }
}

#[test]
fn multidimensional_assignment_events_keep_selected_and_whole_array_occurrences() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module matrix_events(p,q,r,s);
 inout p,q,r,s; electrical p,q,r,s;
 real samples[1:-1][4:3]='{'{0.0,0.0},'{0.0,0.0},'{0.0,0.0}};
 integer writer=-1, selected=-1, column=3, fixed_seen=0, selected_seen=0, all_seen=0;
 real implicit_value=0; wreal held_value;
 initial begin #90 column=5; #70 selected=0; column=3; #50 selected=-1; #100 selected=1; #200 selected=0; #100 selected=1; end
 analog @(timer(125p,250p)) begin
   samples[writer][3]=0.75; samples[writer][3]=0.75;
   writer=writer+1; if (writer>1) writer=-1;
 end
 analog @(timer(175p,250p)) samples[writer][4]=0.25;
 always @(samples[-1][3]) fixed_seen=fixed_seen+1;
 always @(samples[selected][column]) selected_seen=selected_seen+1;
 always @(samples) all_seen=all_seen+1;
 always @* implicit_value=samples[selected][3];
 assign held_value=samples[selected][3];
 analog I(p)<+(V(p)-held_value)/1000;
 analog I(q)<+(V(q)-(fixed_seen+10*selected_seen))/1000;
 analog I(r)<+(V(r)-all_seen)/1000;
 analog I(s)<+(V(s)-implicit_value)/1000;
endmodule
module wrapper(p,q,r,s); inout p,q,r,s; electrical p,q,r,s; matrix_events child(p,q,r,s); endmodule
"#,
    );
    for module in ["matrix_events", "wrapper"] {
        let deck = Netlist::parse(&format!(
            "* selected matrix occurrences\nX1 p q r s {module}\nRp p 0 1k\nRq q 0 1k\nRr r 0 1k\nRs s 0 1k\n.va \"{}\" {module} module={module}\n.end\n",source.path())).unwrap();
        let result = Engine::default().run_tran(&deck, 0.8e-9, 23e-12).unwrap();
        for (time, held, q, r) in [
            (0.14e-9, 0.375, 1.0, 1.0),
            (0.18e-9, 0.0, 1.0, 1.5),
            (0.25e-9, 0.375, 1.0, 1.5),
            (0.4e-9, 0.0, 1.0, 2.5),
            (0.55e-9, 0.375, 1.0, 3.0),
            (0.7e-9, 0.375, 11.0, 4.5),
        ] {
            for (node, expected) in [("p", held), ("q", q), ("r", r), ("s", held)] {
                let actual = voltage(&result, node, time);
                assert!(
                    (actual - expected).abs() < 1e-7,
                    "{module} {node}@{time}: {actual} != {expected}"
                );
            }
        }
    }
}

#[test]
fn multidimensional_assignment_events_capture_addresses_and_restore_trials() {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    use rspice_veriloga::vm::IntegrationCoefficients;
    let source = r#"
`timescale 1ps/1ps
module matrix(a); inout a; electrical a;
 integer address[0:1][0:1]='{'{0,0},'{0,0}};
 integer first=0,second=0,count=0,selected=0;
 initial #150 selected=1;
 analog @(timer(100p,100p)) address[address[0][0]][0]=1;
 always @(address[0][0]) first=first+1;
 always @(address[1][0]) second=second+1;
 always @(address[selected][0]) count=count+1;
 analog I(a)<+V(a)/1000;
endmodule
"#;
    let compile = || {
        MixedSignalHost::compile(source, None, "matrix", &[1], SchedulerLimits::default()).unwrap()
    };
    let evaluate = |host: &mut MixedSignalHost, time, step| {
        host.begin_trial(
            time,
            step,
            IntegrationCoefficients::inactive(),
            time == 0.0,
            false,
        )
        .unwrap();
        settle_standalone_observer(host, &[0.0]);
    };
    let values = |host: &MixedSignalHost| {
        ["first", "second", "count"]
            .map(|name| u32::from_str_radix(&host.read_digital(name).unwrap(), 2).unwrap())
    };
    let mut host = compile();
    evaluate(&mut host, 0.0, 0.0);
    host.accept_trial().unwrap();
    evaluate(&mut host, 100e-12, 100e-12);
    assert_eq!(values(&host), [1, 0, 1]);
    host.reject_trial().unwrap();
    assert_eq!(values(&host), [0, 0, 0]);
    evaluate(&mut host, 100e-12, 100e-12);
    host.accept_trial().unwrap();
    evaluate(&mut host, 150e-12, 50e-12);
    host.accept_trial().unwrap();
    assert_eq!(values(&host), [1, 0, 1]);
    let checkpoint = host.checkpoint().unwrap();
    let mut restored = compile();
    restored.restore(&checkpoint).unwrap();
    for candidate in [&mut host, &mut restored] {
        evaluate(candidate, 200e-12, 50e-12);
        candidate.accept_trial().unwrap();
        assert_eq!(values(candidate), [1, 1, 2]);
        evaluate(candidate, 300e-12, 100e-12);
        candidate.accept_trial().unwrap();
        assert_eq!(values(candidate), [1, 2, 3]);
    }
}

#[test]
fn multidimensional_assignment_events_preserve_wide_coordinates_and_cell_ownership() {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    let source = r#"
`timescale 1ps/1ps
module cells(a,p); input a; electrical a; inout p; electrical p;
 real data[64'sh0020000000000001:64'sh0020000000000002][-1:0];
 integer seen=0, selected=-1; wreal held;
 initial selected=-1;
 analog begin
   data[64'sh0020000000000002][0]=V(a);
   @(timer(125p)) begin data[64'sh0020000000000001][-1]=0.75; data[64'sh0020000000000001][0]=0.5; end
   I(p)<+(V(p)-(held+seen))/1000;
 end
 always @(data[64'sh0020000000000001][selected]) seen=seen+1;
 assign held=data[64'sh0020000000000001][selected];
endmodule
"#;
    let input = Source::new(source);
    let deck=Netlist::parse(&format!("* exact matrix event identities\nV1 a 0 1\nX1 a p cells\nRp p 0 1k\n.va \"{}\" cells\n.end\n",input.path())).unwrap();
    let result = Engine::default().run_tran(&deck, 0.3e-9, 40e-12).unwrap();
    assert!((voltage(&result, "p", 0.2e-9) - 0.875).abs() < 1e-7);
    for invalid in [
        source.replace(
            "@(data[64'sh0020000000000001][selected])",
            "@(data[64'sh0020000000000002][0])",
        ),
        source.replace(
            "assign held=data[64'sh0020000000000001][selected]",
            "assign held=data[64'sh0020000000000002][0]",
        ),
        source.replace(
            "assign held=data[64'sh0020000000000001][selected]",
            "assign held=data[64'sh0020000000000002][selected]",
        ),
        source.replace(
            "assign held=data[64'sh0020000000000001][selected];",
            "real observed; reg tick=0; always @* observed=data[64'sh0020000000000002][0]+tick;",
        ),
    ] {
        let error = MixedSignalHost::compile(
            &invalid,
            None,
            "invalid",
            &[1, 2],
            SchedulerLimits::default(),
        )
        .expect_err("continuous cells cannot provide assignment events");
        assert!(
            error
                .to_string()
                .contains("also assigned outside analog event statements"),
            "{error}"
        );
    }
}

#[test]
fn assignment_occurrences_preserve_source_order_across_cells_and_rearmed_controls() {
    let source_text = r#"
`timescale 1ps/1ps
module ordered(p);
 inout p; electrical p;
 real sample[0:0][0:1];
 integer total=0, selected=1, selected_seen=0, done=0;
 analog @(timer(100p,200p)) begin
   sample[0][1]=0.25; sample[0][0]=0.5;
   sample[0][1]=0.25; sample[0][0]=0.5;
 end
 always @(sample) total=total+1;
 always @(sample[0][selected]) begin selected_seen=selected_seen+1; selected=1-selected; end
 initial begin
   @(sample[0][1]); @(sample[0][0]);
   @(sample[0][1]); @(sample[0][0]); done=1;
 end
 analog I(p)<+(V(p)-(total+10*done+100*selected_seen))/1000;
endmodule
module wrapper(p); inout p; electrical p; ordered child(p); endmodule
"#;
    let source = Source::new(source_text);
    for module in ["ordered", "wrapper"] {
        let deck = Netlist::parse(&format!("* ordered analog occurrences\nX1 p {module}\nRp p 0 1k\n.va \"{}\" {module} module={module}\n.end\n", source.path())).unwrap();
        let result = Engine::default().run_tran(&deck, 0.5e-9, 35e-12).unwrap();
        for (time, expected) in [(0.05e-9, 0.0), (0.15e-9, 207.0), (0.35e-9, 409.0)] {
            let actual = voltage(&result, "p", time);
            assert!(
                (actual - expected).abs() < 1e-7,
                "{module}@{time}: {actual} != {expected}"
            );
        }
    }
    use rspice_core::xspice::{event_scheduler::SchedulerLimits, verilog::MixedSignalHost};
    use rspice_veriloga::vm::IntegrationCoefficients;
    let compile = || {
        MixedSignalHost::compile(
            source_text,
            Some("ordered"),
            "ordered",
            &[1],
            SchedulerLimits::default(),
        )
        .unwrap()
    };
    let evaluate = |host: &mut MixedSignalHost, time, step| {
        host.begin_trial(
            time,
            step,
            IntegrationCoefficients::inactive(),
            time == 0.0,
            false,
        )
        .unwrap();
        settle_standalone_observer(host, &[0.0]);
    };
    let counts = |host: &MixedSignalHost| {
        ["total", "selected_seen", "done"]
            .map(|name| u32::from_str_radix(&host.read_digital(name).unwrap(), 2).unwrap())
    };
    let mut host = compile();
    evaluate(&mut host, 0.0, 0.0);
    host.accept_trial().unwrap();
    evaluate(&mut host, 100e-12, 100e-12);
    assert_eq!(counts(&host), [4, 4, 1]);
    host.reject_trial().unwrap();
    assert_eq!(counts(&host), [0, 0, 0]);
    evaluate(&mut host, 100e-12, 100e-12);
    host.accept_trial().unwrap();
    assert_eq!(counts(&host), [4, 4, 1]);
    let checkpoint = host.checkpoint().unwrap();
    let mut restored = compile();
    restored.restore(&checkpoint).unwrap();
    for candidate in [&mut host, &mut restored] {
        evaluate(candidate, 300e-12, 200e-12);
        candidate.accept_trial().unwrap();
        assert_eq!(counts(candidate), [8, 8, 1]);
    }
}

#[test]
fn whole_array_values_copy_before_writes_across_domains_and_hierarchy() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module arrays(inp,p); inout inp,p; electrical inp,p;
 real a[2:1][-1:0], b[5:6][4:3], one[4:3], forward[-2:-1];
 real sampled[0:1];
 analog begin
   a='{'{V(inp),2*V(inp)},'{3*V(inp),4*V(inp)}};
   b=a;
   b='{'{b[5][3],b[5][4]},'{b[6][3],b[6][4]}};
   one='{b[5][4],b[6][3]}; forward=one;
   I(p)<+(V(p)-(sampled[0]+10*sampled[1]))/1000;
 end
 initial begin
   sampled='{0.0,0.0};
   #100; sampled=forward;
   #100; sampled='{sampled[1],sampled[0]};
 end
endmodule
module wrapped(inp,p); inout inp,p; electrical inp,p; arrays child(inp,p); endmodule
"#,
    );
    for module in ["arrays", "wrapped"] {
        let deck = Netlist::parse(&format!("* whole array mixed feedback\nVin inp 0 2\nX1 inp p {module}\nRp p 0 1k\n.va \"{}\" {module} module={module}\n.end\n", source.path())).unwrap();
        let result = Engine::default().run_tran(&deck, 0.35e-9, 25e-12).unwrap();
        for (time, expected) in [(50e-12, 0.0), (150e-12, 32.0), (250e-12, 23.0)] {
            let actual = voltage(&result, "p", time);
            assert!(
                (actual - expected).abs() < 1e-8,
                "{module}@{time}: {actual} != {expected}"
            );
        }
    }
}

#[test]
fn whole_array_values_keep_wide_bits_locals_and_deferred_captures() {
    let text = r#"
`timescale 1ps/1ps
module arrays(p); inout p; electrical p;
 reg [69:0] words[3:2], copied[-1:0];
 integer values[1:0], delayed[0:1], latched[4:3], blocking[0:1];
 integer matrix[1:0][-2:-1], mirror[4:5][3:2];
 integer score=0, scalar_latched; reg clock=0;
 initial begin #50 clock=1; #50 clock=0; #50 clock=1; end
 initial begin: local_scope
   reg [69:0] local_words[8:9];
   words='{70'h20000000000000000x,70'h10000000000000000z};
   copied=words; local_words=copied;
   words='{words[2],words[3]};
   matrix='{'{1,2},'{3,4}}; mirror=matrix;
   mirror='{'{mirror[4][2],mirror[4][3]},'{mirror[5][2],mirror[5][3]}};
   if ((local_words[8]===70'h20000000000000000x) &&
       (words[3]===70'h10000000000000000z) && mirror[4][3]==2 && mirror[5][2]==3) score=score+1;
   values='{1,2}; delayed<=#100 values;
   latched<=repeat(2) @(posedge clock) values;
   scalar_latched<=repeat(2) @(posedge clock) values[1];
   values='{9,8};
   blocking=repeat(2) @(posedge clock) values;
   if (delayed[0]==1 && delayed[1]==2 && blocking[0]==9 && blocking[1]==8)
      score=score+2;
   #1;
   if (latched[4]==1 && latched[3]==2 && scalar_latched==1 && local_words[9]===70'h10000000000000000z)
      score=score+4;
 end
 analog I(p)<+(V(p)-score)/1000;
endmodule
"#;
    let source = Source::new(text);
    let deck = Netlist::parse(&format!(
        "* array captured waits\nX1 p arrays\nRp p 0 1k\n.va \"{}\" arrays\n.end\n",
        source.path()
    ))
    .unwrap();
    let result = Engine::default().run_tran(&deck, 250e-12, 20e-12).unwrap();
    for (time, expected) in [(25e-12, 0.5), (175e-12, 3.5)] {
        assert!((voltage(&result, "p", time) - expected).abs() < 1e-9);
    }
    use rspice_core::xspice::{event_scheduler::SchedulerLimits, verilog::MixedSignalHost};
    use rspice_veriloga::vm::IntegrationCoefficients;
    let compile = || {
        MixedSignalHost::compile(text, None, "arrays", &[1], SchedulerLimits::default()).unwrap()
    };
    let advance = |host: &mut MixedSignalHost, time, step| {
        host.begin_trial(
            time,
            step,
            IntegrationCoefficients::inactive(),
            time == 0.0,
            false,
        )
        .unwrap();
        settle_standalone_observer(host, &[0.0]);
        host.accept_trial().unwrap();
    };
    let mut host = compile();
    advance(&mut host, 0.0, 0.0);
    advance(&mut host, 50e-12, 50e-12);
    let checkpoint = host.checkpoint().unwrap();
    let mut restored = compile();
    restored.restore(&checkpoint).unwrap();
    for candidate in [&mut host, &mut restored] {
        for (time, step) in [(100e-12, 50e-12), (150e-12, 50e-12), (151e-12, 1e-12)] {
            advance(candidate, time, step);
        }
        assert_eq!(
            u32::from_str_radix(&candidate.read_digital("score").unwrap(), 2).unwrap(),
            7
        );
    }
}

#[test]
fn whole_array_values_publish_event_owned_cells_and_reject_incompatible_values() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module arrays(p); inout p; electrical p;
 real data[4:3]; integer count=0;
 analog @(timer(100p)) begin data='{0.25,0.5}; data='{data[3],data[4]}; end
 always @(data[4]) count=count+1;
 analog I(p)<+(V(p)-(count+10*data[4]+100*data[3]))/1000;
endmodule
"#,
    );
    let deck = Netlist::parse(&format!(
        "* array assignment occurrences\nX1 p arrays\nRp p 0 1k\n.va \"{}\" arrays\n.end\n",
        source.path()
    ))
    .unwrap();
    let result = Engine::default().run_tran(&deck, 200e-12, 20e-12).unwrap();
    assert!((voltage(&result, "p", 150e-12) - 16.0).abs() < 1e-9);
    let compiler = rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    // The reasons of the analog and the discrete domain. A discrete process
    // refuses the real operands of a concatenation first (IEEE 1364-2005
    // section 5.1.1).
    for (declarations, assignment, reasons) in [
        ("real a[0:1],b[0:2];", "a=b;", ["equal extents"; 2]),
        ("real a[0:1][0:1],b[0:3];", "a=b;", ["equal extents"; 2]),
        ("real a[0:1]; integer b[0:1];", "a=b;", ["equivalent"; 2]),
        ("real a[0:1];", "a='{1.0};", ["requires 2 elements"; 2]),
        (
            "real a[0:1];",
            "a={1.0,2.0};",
            ["assignment pattern", "section 5.1.1"],
        ),
    ] {
        for (domain, reason) in ["analog", "initial"].into_iter().zip(reasons) {
            let text =
                format!("module invalid; {declarations} {domain} begin {assignment} end endmodule");
            let error = compiler
                .compile_runtime_with_qualifications(
                    &text,
                    None,
                    rspice_veriloga::RuntimeQualificationOptions::NONE,
                )
                .unwrap_err();
            assert!(
                error.to_string().contains(reason),
                "{domain} {assignment}: {error}"
            );
        }
    }
}

#[test]
fn whole_array_assignment_events_group_members_across_loops_hierarchy_and_replay() {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    use rspice_veriloga::vm::IntegrationCoefficients;
    let text = r#"
`timescale 1ps/1ps
module aggregate(p); inout p; electrical p;
 parameter integer N=2;
 real data[4:3]; integer whole=0,selected=0,paired=0,k,rounds=N,enabled=1;
 initial begin #150 enabled=0; #100 enabled=1; end
 analog @(timer(100p,100p)) if (enabled) begin
   for (k=0; k<rounds; k=k+1) data='{0.25,0.5};
   data[4]=0.25;
   data='{data[3],data[4]};
 end
 always @(data) whole=whole+1;
 always @(data[4]) selected=selected+1;
 initial forever begin @(data[4]); @(data[3]); paired=paired+1; end
 analog I(p)<+(V(p)-(whole+10*selected+100*paired))/1000;
endmodule
module wrapper(p,q); inout p,q; electrical p,q;
 aggregate first(p); aggregate #(.N(1)) second(q);
endmodule
"#;
    // Shared circuit execution: two flattened children must retain their own
    // assignment identities. Cells wake together, source assignments separately.
    let source = Source::new(text);
    let deck = Netlist::parse(&format!(
        "* aggregate source events\nX1 p q wrapper\nRp p 0 1k\nRq q 0 1k\n.va \"{}\" wrapper module=wrapper\n.end\n", source.path()
    )).unwrap();
    let result = Engine::default().run_tran(&deck, 350e-12, 30e-12).unwrap();
    for (time, p, q) in [
        (120e-12, 122.0, 66.5),
        (220e-12, 122.0, 66.5),
        (320e-12, 244.0, 133.0),
    ] {
        for (node, expected) in [("p", p), ("q", q)] {
            let actual = voltage(&result, node, time);
            assert!(
                (actual - expected).abs() < 1e-8,
                "{node}@{time}: {actual} != {expected}"
            );
        }
    }
    // Standalone publication uses the same grouping and rolls back notifications.
    let compile = || {
        MixedSignalHost::compile(
            text,
            Some("aggregate"),
            "aggregate",
            &[1],
            SchedulerLimits::default(),
        )
        .unwrap()
    };
    let evaluate = |host: &mut MixedSignalHost, time, step| {
        host.begin_trial(
            time,
            step,
            IntegrationCoefficients::inactive(),
            time == 0.0,
            false,
        )
        .unwrap();
        settle_standalone_observer(host, &[0.0]);
    };
    let values = |host: &MixedSignalHost| {
        ["whole", "selected", "paired"]
            .map(|name| u32::from_str_radix(&host.read_digital(name).unwrap(), 2).unwrap())
    };
    let mut host = compile();
    evaluate(&mut host, 0.0, 0.0);
    host.accept_trial().unwrap();
    evaluate(&mut host, 100e-12, 100e-12);
    assert_eq!(values(&host), [4, 4, 2]);
    host.reject_trial().unwrap();
    assert_eq!(values(&host), [0, 0, 0]);
    evaluate(&mut host, 100e-12, 100e-12);
    host.accept_trial().unwrap();
    let checkpoint = host.checkpoint().unwrap();
    let mut restored = compile();
    restored.restore(&checkpoint).unwrap();
    for candidate in [&mut host, &mut restored] {
        for (time, step, expected) in [
            (150e-12, 50e-12, [4, 4, 2]),
            (200e-12, 50e-12, [4, 4, 2]),
            (250e-12, 50e-12, [4, 4, 2]),
            (300e-12, 50e-12, [8, 8, 4]),
        ] {
            evaluate(candidate, time, step);
            candidate.accept_trial().unwrap();
            assert_eq!(values(candidate), expected);
        }
    }
}

#[test]
fn replicated_array_patterns_capture_typed_values_and_specialize_hierarchy() {
    let text = r#"
`timescale 1ps/1ps
module patterns(a,p); input a; electrical a; inout p; electrical p;
 parameter integer N=2;
 real data[N-1:0][1:0]='{N{'{2{0.25}}}};
 real copied[N-1:0][1:0]='{N{'{2{1.0}}}};
 reg [69:0] bits[1:0]='{2{{35{2'bxz}}}};
 integer seen=0,checks=0;
 initial begin : locals
   real localdata[3:2][4:3]='{2{'{2{0.125}}}};
   #50;
   if (localdata[3][4]==0.125 && localdata[2][3]==0.125 && bits[0]==={35{2'bxz}} && bits[1]==={35{2'bxz}}) checks=1;
   copied <= #50 '{N{'{2{V(a)}}}};
   bits <= #80'{2{{35{2'b10}}}};
   #51;
   if (copied[N-1][1]==0.5 && copied[0][0]==0.5) checks=checks+2;
   localdata='{2{'{2{copied[N-1][1]}}}};
   #50;
   if (localdata[3][4]==0.5 && localdata[2][3]==0.5 && bits[0]==={35{2'b10}} && bits[1]==={35{2'b10}}) checks=checks+4;
 end
 analog @(timer(75p)) data='{N{'{2{V(a)}}}};
 always @(data) seen=seen+1;
 analog I(p)<+(V(p)-(checks+10*seen+data[N-1][1]+data[0][0]))/1000;
endmodule
module wrapper(a,p,q); input a; electrical a; inout p,q; electrical p,q;
 patterns first(a,p); patterns #(.N(3)) second(a,q);
endmodule
"#;
    let source = Source::new(text);
    let deck=Netlist::parse(&format!(
        "* replicated array values\nV1 a 0 pwl(0 0 50p 0.5 100p 1)\nX1 a p q wrapper\nRp p 0 1k\nRq q 0 1k\n.va \"{}\" wrapper module=wrapper\n.end\n",source.path())).unwrap();
    let result = Engine::default().run_tran(&deck, 200e-12, 20e-12).unwrap();
    for node in ["p", "q"] {
        for (time, expected) in [(20e-12, 0.25), (120e-12, 7.25), (180e-12, 9.25)] {
            let actual = voltage(&result, node, time);
            assert!(
                (actual - expected).abs() < 1e-8,
                "{node}@{time}: {actual} != {expected}"
            );
        }
    }
}

#[test]
fn replicated_array_patterns_validate_counts_shapes_and_lexical_scope() {
    let compiler = rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    for (count, reason) in [
        ("-1", "non-negative"),
        ("2.0", "integer constant"),
        ("2'bx", "integer constant"),
        ("4294967296", "extent"),
        ("1", "requires 2 elements"),
    ] {
        for domain in ["analog", "initial"] {
            let text =
                format!("module bad; real data[0:1]; {domain} data='{{{count}{{1.0}}}}; endmodule");
            let error = compiler
                .compile_runtime_with_qualifications(
                    &text,
                    None,
                    rspice_veriloga::RuntimeQualificationOptions::NONE,
                )
                .unwrap_err()
                .to_string();
            assert!(error.contains(reason), "{domain} {count}: {error}");
        }
    }
    for domain in ["analog", "initial"] {
        let text = format!(
            "module shadow; parameter integer N=2; real data[0:1]; {domain} begin : scope integer N; N=2; data='{{N{{1.0}}}}; end endmodule"
        );
        let error = compiler
            .compile_runtime_with_qualifications(
                &text,
                None,
                rspice_veriloga::RuntimeQualificationOptions::NONE,
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains("integer constant"), "{domain}: {error}");
    }
    // A huge repetition of an empty body must not iterate or allocate by count.
    // This extends the parameter-pattern zero-replication contract to variables.
    for domain in ["analog", "initial"] {
        let text = format!(
            "module empty; real data[0:1]; {domain} data='{{64'd9223372036854775807{{0{{9.0}}}},1.0,2.0}}; endmodule"
        );
        compiler
            .compile_runtime_with_qualifications(
                &text,
                None,
                rspice_veriloga::RuntimeQualificationOptions::NONE,
            )
            .unwrap();
    }
}

#[test]
fn parameter_array_values_feed_analog_and_digital_hierarchy() {
    let source = Source::new(
        r#"
`timescale 1ps/1ps
module coefficients(p); inout p; electrical p;
 parameter integer N=2;
 parameter real gain=1.0;
 parameter real taps[N-1:0][1:0]='{N{'{gain,gain+1.0}}};
 parameter integer weights[N-1:0]='{N{2}};
 real copied[0:N-1][3:4];
 integer observed=0;
 initial begin
   copied=taps;
   observed=weights[0];
   #50 copied <= #25 taps;
   #26 if (copied[0][4] == taps[N-1][0]) observed=observed+10;
 end
 analog I(p)<+(V(p)-(taps[N-1][1]+copied[0][3]+observed))/1000;
endmodule
module wrapper(p,q); inout p,q; electrical p,q;
 coefficients first(p);
 coefficients #(.N(3), .gain(2.0), .taps('{3{'{4.0,5.0}}}), .weights('{3{3}})) second(q);
endmodule
"#,
    );
    let deck = Netlist::parse(&format!(
        "* shared parameter arrays\nX1 p q wrapper\nRp p 0 1k\nRq q 0 1k\n.va \"{}\" wrapper module=wrapper\n.end\n", source.path()
    )).unwrap();
    let result = Engine::default().run_tran(&deck, 120e-12, 10e-12).unwrap();
    for (node, initial, settled) in [("p", 2.0, 7.0), ("q", 5.5, 10.5)] {
        assert!(
            (voltage(&result, node, 20e-12) - initial).abs() < 1e-8,
            "{node} initialization"
        );
        assert!(
            (voltage(&result, node, 100e-12) - settled).abs() < 1e-8,
            "{node} delayed copy"
        );
    }
}

fn audit_clock(event: &str) {
    let source = Source::new(&format!(
        r#"`timescale 1ns/1ps
module dut(p);inout p; electrical p;reg [1:0] clk=0;wire low;
 real s=0; assign low=clk[0];always #1 clk=clk+1;
 analog begin @(posedge {event}) s=s+1; V(p)<+s; end
endmodule"#
    ));
    let netlist = Netlist::parse(&format!(
        "* selected clock\nX1 p dut\nRp p 0 1k\n.va \"{}\" dut module=dut\n.tran .1n 6n 0 .1n\n.end\n",
        source.path()
    )).unwrap();
    let result = Engine::default().run_tran(&netlist, 6e-9, 0.1e-9).unwrap();
    for (tick, hits) in [0., 1., 1., 2., 2., 3.].into_iter().enumerate() {
        // Only a rising edge requires an analog landing. Lookahead may
        // correctly skip unrelated falling-edge ticks.
        if tick % 2 == 1 {
            assert!(
                result
                    .time
                    .iter()
                    .any(|t| (*t - tick as f64 * 1e-9).abs() < 1e-20),
                "{event}: missing rising edge {tick}"
            );
        }
        let actual = voltage(&result, "p", (tick as f64 + 0.5) * 1e-9);
        assert!(
            (actual - hits).abs() < 1e-8,
            "{event} t={tick}.5 ns: {actual} != {hits}"
        );
    }
}

#[test]
fn audit_clock_bit() {
    audit_clock("clk[0]");
}

#[test]
fn audit_clock_alias() {
    audit_clock("low");
}

#[test]
fn computed_edges_survive_same_tick_pulses_and_rejected_trials() {
    check_computed_edges("", "clk[0]");
}

#[test]
fn pure_function_edges_survive_same_tick_pulses_and_rejected_trials() {
    check_computed_edges(
        "function automatic choose(input i); choose = clk[i]; endfunction
         function watch(input i); watch = choose(i); endfunction",
        "watch(1'b0)",
    );
}

fn check_computed_edges(functions: &str, operand: &str) {
    use rspice_core::xspice::event_scheduler::SchedulerLimits;
    use rspice_core::xspice::verilog::MixedSignalHost;
    use rspice_veriloga::vm::IntegrationCoefficients;
    let source = format!(
        r#"`timescale 1ps/1ps
module pulses(p);
 inout p; electrical p;
 reg [1:0] clk=0;
 {functions}
 real pos=0, neg=0, changes=0;
 initial begin #100 clk=1; clk=0; clk=1; #50 clk=3; #50 clk=0; end
 analog begin
    @(posedge {operand}) pos=pos+1;
    @(negedge {operand}) neg=neg+1;
    @({operand}) changes=changes+1;
    I(p)<+V(p)-(100*pos+10*neg+changes);
 end
endmodule"#
    );
    let mut host =
        MixedSignalHost::compile(&source, None, "pulses", &[1], SchedulerLimits::default())
            .unwrap();
    let evaluate = |host: &mut MixedSignalHost, time: f64, step: f64, expected: f64| {
        host.begin_trial(
            time,
            step,
            IntegrationCoefficients::inactive(),
            time == 0.,
            false,
        )
        .unwrap();
        settle_standalone_observer(host, &[0.]);
        let mut rhs = 0.;
        host.stamp(&[0.], |_, _, _| {}, |_, value| rhs += value)
            .unwrap();
        assert!((rhs - expected).abs() < 1e-9, "{time}: {rhs} != {expected}");
    };
    evaluate(&mut host, 0., 0., 0.);
    host.accept_trial().unwrap();
    evaluate(&mut host, 100e-12, 100e-12, 0.);
    host.reject_trial().unwrap();
    evaluate(&mut host, 50e-12, 50e-12, 0.);
    host.accept_trial().unwrap();
    // Both polarities occurred. Each guard runs once at the coupled point,
    // and the selection finishes high despite the first pulse. The trial
    // landing on either edge still stamps the pre-event contribution.
    evaluate(&mut host, 100e-12, 50e-12, 0.);
    host.accept_trial().unwrap();
    evaluate(&mut host, 101e-12, 1e-12, 111.);
    host.accept_trial().unwrap();
    evaluate(&mut host, 150e-12, 49e-12, 111.);
    host.accept_trial().unwrap();
    evaluate(&mut host, 200e-12, 50e-12, 111.);
    host.accept_trial().unwrap();
    evaluate(&mut host, 201e-12, 1e-12, 122.);
    host.accept_trial().unwrap();
}
