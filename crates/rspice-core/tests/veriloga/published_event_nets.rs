//! What a transient publishes of its event nets at each accepted point.
//!
//! A point looks up the nets something wrote since the last point and no
//! others, so a write that is not reported leaves the net's old value in every
//! later sample. Each deck here writes a net by a path that is easy to leave
//! out: a net no trace is kept for, a net whose own port did not move, a store
//! a checkpoint replaced, a net that changes between holding a number and
//! holding none.

use super::veriloga_source_fixture::Fixture;
use rspice_core::abort_signal::{AbortSignal, TransientSample};
use rspice_core::engine::{TransientResult, TransientStartupMode};
use rspice_core::xspice::{DigitalState, DigitalValue};
use rspice_core::{Engine, Netlist};
use std::sync::Mutex;

/// The event nets as one accepted point published them, by name.
#[derive(Clone, Debug, PartialEq)]
struct Published {
    time: f64,
    digital: Vec<(String, DigitalValue)>,
    real: Vec<(String, f64)>,
}

impl Published {
    fn state(&self, net: &str) -> Option<DigitalState> {
        let (_, value) = self.digital.iter().find(|(name, _)| name == net)?;
        Some(value.state)
    }

    fn real(&self, net: &str) -> Option<f64> {
        let (_, value) = self.real.iter().find(|(name, _)| name == net)?;
        Some(*value)
    }
}

/// Keeps what every accepted point published.
#[derive(Default)]
struct Recorder(Mutex<Vec<Published>>);

impl AbortSignal for Recorder {
    fn is_aborted(&self) -> bool {
        false
    }

    fn observe_transient_sample(&self, sample: TransientSample<'_>) {
        let name = |node: usize| sample.node_names[node - 1].to_ascii_lowercase();
        self.0.lock().unwrap().push(Published {
            time: sample.time,
            digital: sample
                .digital_values
                .iter()
                .map(|&(node, code)| {
                    let value = DigitalValue::from_event_code(code.0).expect("a published code");
                    (name(node), value)
                })
                .collect(),
            real: sample
                .real_values
                .iter()
                .map(|&(node, value)| (name(node), value))
                .collect(),
        });
    }
}

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).unwrap_or_else(|error| panic!("{error}\n{deck}"))
}

fn run(deck: &str, stop: f64, max_step: f64) -> (TransientResult, Vec<Published>) {
    let recorder = Recorder::default();
    let result = Engine::default()
        .run_tran_with_abort(&parse(deck), stop, max_step, &recorder)
        .unwrap_or_else(|error| panic!("{error}\n{deck}"));
    (result, recorder.0.into_inner().unwrap())
}

/// The states `net` was published in, one entry per change.
fn states(samples: &[Published], net: &str) -> Vec<Option<DigitalState>> {
    let mut states: Vec<_> = samples.iter().map(|sample| sample.state(net)).collect();
    states.dedup();
    states
}

/// An oscillator clocks a flip-flop that toggles, and a module follows the
/// flip-flop onto a net a buffer reads.
fn toggle_deck(fixture: &Fixture, cards: &str) -> String {
    let source = fixture.write(
        "follow.v",
        "`timescale 1ns/1ps\n\
         module follow(d, q);\n  input d; output q; reg q;\n  always @(d) q = d;\nendmodule\n\
         module watch(q);\n  input q; reg seen;\n  always @(q) seen = q;\nendmodule\n",
    );
    format!(
        "* a toggling flip-flop and a module that follows it\n\
         .hdl \"{}\"\n\
         vc cntl 0 0.5\n\
         aosc cntl dosc osc1\n\
         .model osc1 d_osc(cntl_array=[0 1] freq_array=[1e6 1e6] duty_cycle=0.5 init_phase=0 rise_delay=1e-10 fall_delay=1e-10)\n\
         aff nd dosc null null d nd flop\n\
         .model flop d_dff(clk_delay=9e-10 set_delay=1e-9 reset_delay=1e-9 ic=0 rise_delay=1e-10 fall_delay=1e-10)\n\
         xfol d q follow\n\
         abuf q e buf\n\
         .model buf d_buffer(rise_delay=1e-9 fall_delay=1e-9)\n\
         r1 cntl 0 1k\n\
         {cards}.end\n",
        source.display().to_string().replace('\\', "/")
    )
}

/// `.esave` limits the traces a run keeps, not what a live view is shown: the
/// samples of a run that traces one net are the samples of a run that traces
/// all of them, for the nets the code models write, for one a module writes and
/// a code model reads, and for one only modules touch.
#[test]
fn a_net_no_trace_is_kept_for_is_published_as_it_moves() {
    let fixture = Fixture::new("published_untraced");
    let modules = "xtwo q p follow\nxsee p watch\n";
    let (_, all) = run(&toggle_deck(&fixture, modules), 5e-6, 1e-7);
    let listed = format!("{modules}.esave dosc\n");
    let (result, one) = run(&toggle_deck(&fixture, &listed), 5e-6, 1e-7);
    let traced: Vec<_> = result
        .digital_traces
        .iter()
        .map(|trace| trace.node_name.to_ascii_lowercase())
        .collect();
    assert_eq!(traced, ["dosc"]);
    for net in ["d", "nd", "q", "e", "p"] {
        let states = states(&one, net);
        assert!(states.len() > 4, "{net} has to toggle: {states:?}");
    }
    assert_eq!(one, all);
}

/// A net a module's `reg` port drives beside a code model carries the value
/// the two resolve to, which moves with the code model while the port holds.
#[test]
fn a_held_port_publishes_the_value_its_net_resolves_to() {
    let fixture = Fixture::new("published_contention");
    let source = fixture.write(
        "hold.v",
        "`timescale 1ns/1ps\nmodule hold(q);\n  output q; reg q;\n  initial q = 1;\nendmodule\n",
    );
    let deck = format!(
        "* a code model contends with a port that holds a one\n\
         .hdl \"{}\"\n\
         .param vcc=1.8\n\
         vin in 0 pulse(0 1 5n 1n 1n 9n 100n)\n\
         aadc [in] [q] adc\n\
         .model adc adc_bridge (in_low=0.4 in_high=0.6)\n\
         xhold q hold\n\
         rq q 0 1k\n\
         .end\n",
        source.display().to_string().replace('\\', "/")
    );
    let (_, samples) = run(&deck, 30e-9, 1e-9);
    assert_eq!(
        states(&samples, "q"),
        [
            Some(DigitalState::Unknown),
            Some(DigitalState::One),
            Some(DigitalState::Unknown),
        ]
    );
}

/// A net that goes from high impedance to a number and back holds a number
/// only in between: it has an entry among the published numbers for exactly
/// that long, and its state trace carries both ends.
#[test]
fn a_released_real_net_leaves_the_published_numbers_and_returns_to_them() {
    let fixture = Fixture::new("published_release");
    let source = fixture.write(
        "release.va",
        "`timescale 1ns/1ps\n\
         module release_source(q);\n  output q; wreal4state q; reg drive;\n\
         \x20 assign q = drive ? 2.5 : `wrealZState;\n\
         \x20 initial begin drive = 0; #1 drive = 1; #1 drive = 0; #1 drive = 1; end\n\
         endmodule\n\
         module release_sink(q);\n  input q; wreal4state q; reg seen;\n\
         \x20 always @(q) seen = 1;\n\
         endmodule\n",
    );
    let path = source.display().to_string().replace('\\', "/");
    let deck = format!(
        "* a real net released and driven again\n\
         xs data release_source\nxr data release_sink\nr1 idle 0 1k\n\
         .va \"{path}\" release_source module=release_source\n\
         .va \"{path}\" release_sink module=release_sink\n.end\n"
    );
    let (result, samples) = run(&deck, 4e-9, 0.1e-9);
    let mut held: Vec<_> = samples.iter().map(|sample| sample.real("data")).collect();
    held.dedup();
    assert_eq!(held, [None, Some(2.5), None, Some(2.5)]);
    let trace: Vec<_> = result
        .digital_trace_named("data$state")
        .expect("the net's states are traced")
        .iter()
        .map(|point| point.value.state)
        .collect();
    use DigitalState::{HighZ, One};
    assert_eq!(trace, [HighZ, One, HighZ, One]);
}

/// A plain NaN equals nothing, itself included, so the trace of a net that
/// holds one records it at every point, though nothing writes the net there.
#[test]
fn a_real_net_holding_a_plain_nan_is_recorded_at_every_point() {
    let fixture = Fixture::new("published_nan");
    let source = fixture.write(
        "nan.va",
        "`timescale 1ns/1ps\n\
         module nan_source(q);\n  output q; wreal q; real v;\n\
         \x20 assign q = v;\n\
         \x20 initial begin v = 1.0; #1 v = $sqrt(-1.0); #2 v = 3.0; end\n\
         endmodule\n\
         module nan_sink(q);\n  input q; wreal q; reg seen;\n\
         \x20 always @(q) seen = 1;\n\
         endmodule\n",
    );
    let path = source.display().to_string().replace('\\', "/");
    let deck = format!(
        "* a real net that is not a number for two nanoseconds\n\
         xs data nan_source\nxr data nan_sink\nr1 idle 0 1k\n\
         .va \"{path}\" nan_source module=nan_source\n\
         .va \"{path}\" nan_sink module=nan_sink\n.end\n"
    );
    let (result, samples) = run(&deck, 4e-9, 0.1e-9);
    let held: Vec<_> = samples
        .iter()
        .filter(|sample| sample.real("data").is_some_and(f64::is_nan))
        .map(|sample| sample.time)
        .collect();
    assert!(
        held.len() > 10,
        "the net holds it for many points: {held:?}"
    );
    let trace = result
        .real_traces
        .iter()
        .find(|trace| trace.node_name.eq_ignore_ascii_case("data"))
        .expect("the net is traced");
    let recorded: Vec<_> = trace
        .points
        .iter()
        .filter(|point| point.value.is_nan())
        .map(|point| point.time)
        .collect();
    assert_eq!(recorded, held);
}

/// Resuming replaces the stores the nets are read from after the run has
/// started to follow them. The resumed run publishes at every point what the
/// run it continues published there, nets that never move again included.
#[test]
fn a_resumed_run_publishes_every_net_the_checkpoint_held() {
    let fixture = Fixture::new("published_resume");
    let deck = parse(&toggle_deck(&fixture, ".esave dosc\n"));
    let whole = Recorder::default();
    let (_, checkpoints) = Engine::default()
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &deck,
            5e-6,
            1e-7,
            TransientStartupMode::OperatingPoint,
            &[2.7e-6],
            &whole,
        )
        .expect("the whole run completes");
    let checkpoint = &checkpoints[0].checkpoint;
    let resumed = Recorder::default();
    Engine::default()
        .run_tran_resume_with_abort(&deck, checkpoint, 5e-6, 1e-7, &resumed)
        .expect("the resumed run completes");
    let mut whole = whole.0.into_inner().unwrap();
    whole.retain(|sample| sample.time >= checkpoint.time);
    assert_eq!(
        states(&whole, "q").len(),
        3,
        "q toggles twice after the checkpoint"
    );
    assert_eq!(resumed.0.into_inner().unwrap(), whole);
}

/// An event the schedule lands on a hair before its own instant is published
/// at that instant, not at the accepted point that delivered it, and the point
/// after it adds nothing. The samples show the new value from the delivering
/// point on.
#[test]
fn an_event_delivered_ahead_of_its_instant_is_published_once_at_it() {
    let fixture = Fixture::new("published_ahead");
    let event = 1.000_000_000_5e-9;
    let rows = fixture.write("rows.stim", "0 0s\n1.0000000005e-9 1s\n3e-9 0s\n");
    let deck = format!(
        "* an event half an attosecond after a source edge\n\
         vin in 0 pulse(0 1 1n 1n 1n 5n 20n)\n\
         r1 in 0 1k\n\
         asrc [d] src\n\
         .model src d_source (input_file=\"{}\")\n\
         .end\n",
        rows.display().to_string().replace('\\', "/")
    );
    let (result, samples) = run(&deck, 4e-9, 1e-9);
    let trace: Vec<_> = result
        .digital_trace_named("d")
        .expect("d is traced")
        .iter()
        .map(|point| (point.time, point.value.state))
        .collect();
    use DigitalState::{One, Zero};
    assert_eq!(trace[..2], [(0.0, Zero), (event, One)]);
    assert_eq!(trace.len(), 3, "{trace:?}");
    let released = trace[2].0;
    let landing = samples
        .iter()
        .position(|sample| sample.time == 1e-9)
        .expect("a point lands on the source's edge");
    assert!(
        samples[landing + 1].time < released,
        "a point follows the event"
    );
    for sample in &samples {
        let held = sample.time >= 1e-9 && sample.time < released;
        assert_eq!(
            sample.state("d"),
            Some(if held { One } else { Zero }),
            "{:e}",
            sample.time
        );
    }
}

/// Nets first given a value after the start take their places by node, among
/// the traces of one instant and in every sample, not by the order their
/// drivers ran in: `w1` is driven ahead of `w2`, which the deck names first.
#[test]
fn nets_first_valued_after_the_start_are_published_in_node_order() {
    let deck = "* gains that answer a nanosecond after the start\n\
                vin in 0 pulse(0 1 5n 1n 1n 20n 100n)\n\
                r1 in 0 1k\n\
                aadc [in] [en] adc\n\
                .model adc adc_bridge (in_low=0.4 in_high=0.6)\n\
                alast w2 y gain\n\
                afirst s w1 gain\n\
                asecond s w2 gain\n\
                .model gain real_gain (gain=1)\n\
                alevel en en s level\n\
                .model level d_to_real (zero=-1 one=1)\n\
                .end\n";
    let (result, samples) = run(deck, 10e-9, 1e-9);
    let traced: Vec<_> = result
        .real_traces
        .iter()
        .map(|trace| (trace.node_name.to_ascii_lowercase(), trace.points[0].time))
        .collect();
    let names: Vec<_> = traced.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["s", "w2", "w1", "y"]);
    assert!(
        traced[1].1 > 0.0 && traced[1].1 == traced[2].1,
        "w2 and w1 first take a value at one later instant: {traced:?}"
    );
    let published = |sample: &Published| {
        let names = sample.real.iter().map(|(name, _)| name.clone());
        names.collect::<Vec<_>>()
    };
    assert!(published(&samples[0]).is_empty());
    assert_eq!(
        published(&samples[samples.len() - 1]),
        ["w2", "y", "s", "w1"]
    );
}
